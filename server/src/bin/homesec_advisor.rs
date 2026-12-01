// homesec advisor サービス本体。
//
// design doc `docs/superpowers/specs/2026-08-17-homesec-advisor-design.md` §3・§10、
// plan `docs/superpowers/plans/2026-08-17-homesec-advisor.md` Task 6 の実装。
//
// `server/src/main.rs`(CS/urtect 本体)の起動配線パターンをそのまま踏襲するが、advisor は
// MCP endpoint・OAuth 認可サーバ・署名鍵を一切持たない(design doc §9 不変条件2)。管理画面の
// 認証は GIS(ブラウザで Google token 取得)→ 既存 `require_google_auth` の Bearer 検証のみで
// 完結する。

use anyhow::{Context, Result};
use axum_server::tls_rustls::RustlsConfig;
use clap::Parser;
use cs_support_mcp::{
    admin::{admin_router, mount_admin_api, AdminState},
    advisor::api::{advisor_api_router, AdvisorApiState},
    agent::{read_access_token, RuntimeClients, ACCESS_TOKEN_ENV, ACCESS_TOKEN_FILE_ENV},
    config::{AdvisorConfig, AppConfig, ProjectConfig},
    harness::{egress::NgDictionary, Harness},
    llm::AnthropicClient,
    mcp::ToolService,
    oauth::{middleware::AuthState, verifier::GoogleTokenVerifier},
    staticui,
};
use std::{
    env, fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;

#[derive(Debug, Parser)]
struct Args {
    #[arg(long, default_value = "config.toml")]
    config: PathBuf,
    #[arg(long, env = "VEGAPUNK_BEARER_TOKEN")]
    vegapunk_bearer_token: Option<String>,
    #[arg(long, env = "VEGAPUNK_BEARER_TOKEN_FILE")]
    vegapunk_bearer_token_file: Option<PathBuf>,
    #[arg(long, env = ACCESS_TOKEN_ENV, hide_env_values = true)]
    access_vegapunk_bearer_token: Option<String>,
    #[arg(long, env = ACCESS_TOKEN_FILE_ENV)]
    access_vegapunk_bearer_token_file: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let args = Args::parse();
    let config = Arc::new(AppConfig::load(&args.config)?);

    // project 0 件の fail-closed 起動検査(main.rs 由来、codex レビュー指摘)。
    //
    // `mount_admin_api` はエイリアス mount 条件を `project_count == 1`、警告を `> 1` でしか
    // 判定しておらず、0 件はどちらにも該当しない。0 件のまま起動すると admin API
    // (`/{project_id}/admin/api` およびそのエイリアス)は一切登録されない一方、`/admin` の SPA
    // フォールバックだけは無条件に mount されるため、設定不備が `200 text/html` として
    // 隠蔽され、運用者はログを見ない限り気づけない。
    if config.projects.is_empty() {
        anyhow::bail!(
            "config has no [[projects]] entries; add at least one [[projects]] section \
             (required: project_id, schema) to {} before starting the server",
            args.config.display()
        );
    }

    // fail-closed 起動検査(main.rs 54-84行と同じ規律)。
    //
    // homesec_advisor は /{project_id}/api/reply 専用のバイナリ(design doc §3.1)。
    // [api] enabled = false のまま起動すると、プロセスは正常に立ち上がり /healthz /livez も
    // 200 を返すが、肝心の /api/reply ルート自体が登録されず、LINE からの全メッセージが
    // 404 になる。しかも起動ログに警告が出ないため、この状態に気づく手段が無い
    // (codex レビュー2巡目 Warning)。この検査を通った後は `config.api.enabled` は常に
    // true であることが保証されるため、以降の起動検査・配線からは `config.api.enabled` の
    // 条件分岐そのものを取り除く。
    if !config.api.enabled {
        anyhow::bail!(
            "[api] enabled = false but homesec_advisor exists only to serve \
             /{{project_id}}/api/reply (design doc §3.1); set [api] enabled = true in the \
             config file, or run a different binary if you only need the admin/static routes"
        );
    }

    // `[api] fallback_reply_text` は検査しない: advisor の fallback 文は
    // `advisor::canned::FALLBACK_TEXT` 固定で、この config 値を一切読まないため
    // (CS 本体 `main.rs` はこの値を使うので、あちらでは検査が必要)。既定値は
    // 「お問い合わせありがとうございます…」という企業CS定型句で、design doc §2.1 の
    // ペルソナ規則が禁止する文面そのものでもある(codex レビュー2巡目 Warning)。
    // advisor は営業時間を前提に連絡希望を伺うため、営業時間未登録の宣言は受け付けない。
    anyhow::ensure!(
        config.api.business_hours_registered,
        "homesec_advisor needs registered business hours; remove [api] \
         business_hours_registered = false and write [api.business_hours]"
    );
    validate_business_hours_config(&config.api.business_hours)?;
    let advisor_cfg = config
        .advisor
        .clone()
        .ok_or_else(|| anyhow::anyhow!("[advisor] section is required for homesec_advisor"))?;

    let bearer_token = read_bearer_token(&args)?;
    let access_token = read_access_token(
        args.access_vegapunk_bearer_token.as_deref(),
        args.access_vegapunk_bearer_token_file.as_deref(),
    )?;
    let clients = RuntimeClients::connect(&config, &bearer_token, access_token.as_deref())?;
    let vegapunk = clients.business.clone();
    let config_dir = args
        .config
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let harness = Arc::new(
        Harness::build(&config, Arc::new(vegapunk.clone()), &config_dir)
            .context("build harness")?,
    );

    // Issue #50 CS サポートモード(design doc §13.1)。`Harness::build` は内部で
    // `authn::Authenticator::new(config.projects.iter().map(|p| p.schema.clone()).collect())`
    // を呼ぶ(`harness/mod.rs`、変更不可)。上の `harness` は `config.projects`(homesec 1件)
    // から構築されているため、これへ urtect schema で `Harness::begin` すると
    // `scope::resolve_scope` が権限エラーになる。対処: ロード済みの `config` を clone し、
    // `.projects` だけを `support_schema` 1 件に差し替えた別の `AppConfig` を作り、それで
    // もう一度 `Harness::build` を呼ぶ(上の `harness` は admin/advisor 本来のパイプライン用に
    // そのまま残す)。`[harness]`/`[llm]` セクションは `config` と共有するため、CS(cloudrun)と
    // 揃えた検索スコア v2・下書き生成設定がそのまま support_harness にも適用される
    // (`config.homesec.toml` の `[harness]` コメント参照)。
    //
    // 追記(レビュー指摘1、Critical): `[harness]` セクションをそのまま clone すると、
    // `harness`(advisor 本体用)と `support_harness` が同一の `audit_log_path` /
    // `search_improvement_queue_path` を指してしまう。`harness::audit::WormAuditLog`
    // (`server/src/harness/audit.rs`、変更不可)は `state: Mutex<(File, String)>` の
    // `prev_hash` をプロセスメモリ上でだけ管理する append-only hash chain で、この `Mutex` は
    // `WormAuditLog` インスタンスごとに独立している。同じファイルへ 2 インスタンスが交互に
    // 追記すると、互いの追記が相手の `prev_hash` 更新を知らないまま次の行を書くため
    // chain が破綻する。`WormAuditLog::open` は起動のたびに全行の chain を検証する
    // fail closed 実装なので、一度壊れると次回起動から `Harness::build` が恒久的に
    // 失敗するようになる(audit.rs のコメントが明記する GCS FUSE 永続マウント運用では、
    // 壊れた chain は再起動をまたいで残り続ける)。今はまだ `run_support_turn` の
    // 呼び出し元が無いため support_harness 側は書き込みを行わず発火していないが、
    // 実ハンドラへ配線した瞬間に両方が書き込むようになる。
    //
    // 対処: `support_audit_log_path` / `support_search_improvement_queue_path` を
    // `[advisor]` の必須キーとして追加し(`config::AdvisorConfig`)、
    // `config.homesec.toml` で `[harness]` とは別のパスを明示設定させる
    // (`Harness::build` に渡す前に上書きする。パスをここで暗黙に導出せず設定ファイルへ
    // 必須化したのは、運用者が値を目で確認できるようにするため)。
    let support_config = build_support_config(&config, &advisor_cfg);
    let support_harness = Arc::new(
        Harness::build(&support_config, Arc::new(vegapunk.clone()), &config_dir)
            .context("build CS support-mode harness (design doc §13.1)")?,
    );

    // `CS_SUPPORT_GOOGLE_OAUTH_CLIENT_SECRET` と署名鍵は要求しない(advisor は OAuth AS を
    // 持たない。管理画面のトークン検証は Google tokeninfo 照会のみで完結する)。
    let public_host = require_nonempty_env(
        "CS_SUPPORT_PUBLIC_DOMAIN",
        env::var("CS_SUPPORT_PUBLIC_DOMAIN").ok(),
        "set it to the public hostname this service is served from (e.g. the Cloud Run service URL host) before starting the server",
    )?;
    validate_public_host(&public_host)?;
    let google_client_id = require_nonempty_env(
        "CS_SUPPORT_GOOGLE_OAUTH_CLIENT_ID",
        env::var("CS_SUPPORT_GOOGLE_OAUTH_CLIENT_ID").ok(),
        "set it to the Google OAuth Client ID from Google Cloud Console before starting the server",
    )?;
    let verifier = Arc::new(GoogleTokenVerifier::new(google_client_id));

    // advisor 専用の LLM クライアント(`AdvisorApiState.llm`、advisor 自身の
    // understand/draftgen パイプライン用)。`Harness.reply_drafter` とは別物: こちらは
    // `config.homesec.toml` の `[harness] customer_reply_draft_enabled = true`(Issue #50
    // CS サポートモードで CS(cloudrun)と揃えた)により `Some` になる。`[harness]` は
    // `harness`(admin 用)/`support_harness` の両方で共有しているため両方の `reply_drafter`
    // が `Some` になるが、admin 経路(`admin.rs`)は `Harness::evaluate` を呼ばないため
    // `harness.reply_drafter` が `Some` でも実害は無い(詳細: `advisor/api.rs` の
    // `AdvisorApiState` doc コメント)。
    let llm = AnthropicClient::from_config(&config.llm)
        .context("configure llm client")?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "[llm] enabled = true is required for homesec_advisor (understand/draft calls \
                 need a concrete AnthropicClient)"
            )
        })?;

    // advisor 専用の NG 辞書(`Harness.ng` は CS 用の語彙のため使わない)。相対パスは
    // config_dir 基準(`staticui::resolve_admin_static_dir` と同じ規約を流用する)。
    let ng_dictionary_path =
        staticui::resolve_admin_static_dir(&config_dir, &advisor_cfg.ng_dictionary_path);
    let ng = Arc::new(
        NgDictionary::from_path(&ng_dictionary_path).with_context(|| {
            format!(
                "load advisor ng dictionary {}",
                ng_dictionary_path.display()
            )
        })?,
    );

    // 製品カード画像ディレクトリ(`cards::select_cards` の存在確認と `/static/products`
    // 配信の両方が同じ絶対パスを参照する)。
    let images_dir = staticui::resolve_admin_static_dir(&config_dir, &advisor_cfg.images_dir);

    let bind_addr: SocketAddr = config.bind_addr.parse()?;

    // 監視対象の監査ログ(Issue #62)。advisor 本体用と CS 連携用(support_harness)の
    // 2 つを両方監視する。`/livez` `/healthz` はいずれかが poisoned なら 503 を返し、
    // 下の起動処理はいずれかが poisoned になったら自分でプロセスを終了させる。
    let worm_logs_for_shutdown = vec![harness.worm.clone(), support_harness.worm.clone()];
    let mut app = cs_support_mcp::health::health_router(worm_logs_for_shutdown.clone());

    // admin-ui（Issue #34）は `apiBase` をビルド時に `/admin/api`(project 非依存)で
    // ハードコードしている。project が 2 件以上だと、この 1 パスがどの project を指すか
    // 一意に決まらないため `mount_admin_api`（下のループ内）はエイリアスを mount しない。
    // homesec_advisor は OAuth AS を持たないため main.rs の C5 warn（RFC 8707 `resource`
    // 必須化）に相当するものは存在しない。ここで揃えるのは、あくまで main.rs の
    // admin/api エイリアス無効化 warn と同じ流儀（config を触った時点で運用者が気づけるよう
    // 起動時に 1 回警告する）だけである。
    if config.projects.len() > 1 {
        tracing::warn!(
            project_count = config.projects.len(),
            "more than one project is configured, so the /admin/api convenience alias (used by \
             the bundled admin dashboard's build-time-fixed apiBase) is disabled; requests to \
             /admin/api/* will NOT be rejected, they will silently fall through to the /admin \
             SPA fallback (200 text/html) and the admin UI will fail to parse it as JSON; there \
             is currently no working admin UI for a multi-project deployment — fixing this \
             requires either a per-project build with a project-scoped apiBase or a runtime \
             apiBase resolution mechanism, neither of which exists today (see the project-routing \
             notes in CLAUDE.md)"
        );
    }

    // `/{project_id}/admin/api`(GIS + require_google_auth で保護)。project は実質 1 件だが、
    // main.rs と同じ「複数 project を想定したループ」の形で書く。
    for project in config.projects.iter() {
        let auth_state = AuthState {
            verifier: verifier.clone(),
            store: clients.actor_grants(),
            schema: project.schema.clone(),
            // advisor は `.well-known/oauth-protected-resource` を公開しない(MCP endpoint を
            // 持たないため)。この値は 401 応答の `WWW-Authenticate: Bearer resource_metadata=…`
            // にしか使われず、admin-ui は GIS で直接サインインするためこの discovery
            // フローを踏まない。main.rs の MCP 用 URL 形をそのまま流用し、他の値を
            // 独自に発明しない(CS との一貫性を優先する判断。存在しないパスを指すが、
            // 機能上の実害は無い)。
            resource_metadata_url: format!(
                "https://{public_host}/.well-known/oauth-protected-resource/{}/mcp",
                project.project_id
            ),
        };
        let admin_state = AdminState {
            schema: project.schema.clone(),
            manual_schema: project.manual_schema,
            harness: harness.clone(),
        };
        let admin_guarded = admin_router(admin_state).layer(axum::middleware::from_fn_with_state(
            auth_state,
            cs_support_mcp::oauth::middleware::require_google_auth,
        ));
        app = mount_admin_api(
            app,
            &project.project_id,
            config.projects.len(),
            admin_guarded,
        );
    }

    // `/admin` の静的配信(認証なし。design doc: アプリシェルに秘密は含まれない)。project が
    // ちょうど 1 件のときは、上のループで project 非依存の `/admin/api` エイリアス
    // （`admin::mount_admin_api`、Issue #34）も mount 済みで、それはこの `/admin` の直下
    // （`/admin/api`）に重なる。ここで `/admin` を `nest_service` してもエイリアスが SPA
    // フォールバックに飲み込まれないのは、axum(matchit) が登録順によらずより具体的な
    // 静的セグメント（`/admin/api/...`）をワイルドカード（`/admin/...`）より優先するという
    // 実装依存の優先順位のおかげ。契約とテストは `admin::mount_admin_api` の doc コメントと
    // `admin::tests::mount_admin_api_tests` を参照。
    let admin_static_dir =
        staticui::resolve_admin_static_dir(&config_dir, &config.admin_static_dir);
    app = app.nest_service("/admin", staticui::admin_static_router(&admin_static_dir));

    // `/static/products`(製品カード画像。design doc §3.3: 認証不要)。
    let static_products = axum::Router::new().fallback_service(ServeDir::new(&images_dir));
    app = app.nest_service("/static/products", static_products);

    // `/{project_id}/api/reply`(design doc §3.3)。`config.api.enabled` は起動時検査
    // (冒頭の `if !config.api.enabled { bail! }`)で既に true であることが保証済みなので、
    // ここでは条件分岐しない。
    // Issue #50 バッチ1: `support_tools` は `vegapunk.clone()` を先に済ませておく(下の
    // struct literal で `vegapunk,` フィールドが値を move するため)。
    let support_tools = ToolService::new(vegapunk.clone());
    let state = AdvisorApiState {
        config: config.clone(),
        harness: harness.clone(),
        llm,
        ng,
        agents: clients.agent_registry(),
        vegapunk,
        images_dir,
        public_host,
        support_harness,
        support_tools,
        support_schema: advisor_cfg.support_schema,
        support_manual_schema: advisor_cfg.support_manual_schema,
    };
    app = app.merge(advisor_api_router(state));

    // TraceLayer は全ルート登録後に適用する(axum の Router::layer はその時点で登録済みの
    // ルートにしか掛からないため。先頭で適用すると health 以外の全経路 —— とりわけ
    // /{project_id}/api/reply(LLM・vegapunk・永続化を含む最重要経路)—— が HTTP トレース
    // 対象から外れる。codex レビュー2巡目 / reviewer 一次レビュー独立指摘)。
    //
    // 注意: `server/src/main.rs`(CS 本体)は同じ「先頭で layer」の形をしているが、CS の
    // 既存挙動を変えないため(design doc §9 不変条件1)ここでは main.rs を変更しない。
    // この修正は homesec_advisor.rs に閉じる。
    let app = app.layer(TraceLayer::new_for_http());

    // 監査ログが poisoned になったときの graceful shutdown 上限(Issue #62、既定 30 秒)。
    let poisoned_shutdown_grace_period =
        Duration::from_secs(config.harness.poisoned_shutdown_grace_period_secs);

    if let (Some(cert), Some(key)) = (&config.tls_cert_path, &config.tls_key_path) {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let tls_config = RustlsConfig::from_pem_file(cert, key)
            .await
            .with_context(|| format!("load TLS cert={cert} key={key}"))?;
        tracing::info!(%bind_addr, cert, key, "starting homesec_advisor over HTTPS");
        // Issue #62: `Handle` が無いと poisoned 検知後に graceful shutdown を発動する
        // 手段が無い。`graceful_shutdown(Some(duration))` は axum-server 自身が
        // 「接続終了を待ちつつ duration を超えたら強制終了する」を実装済み
        // (design doc §3.2 の実装指定)。
        let handle = axum_server::Handle::new();
        tokio::spawn({
            let handle = handle.clone();
            let worm_logs = worm_logs_for_shutdown.clone();
            async move {
                cs_support_mcp::shutdown::wait_and_report_poisoned(
                    worm_logs,
                    poisoned_shutdown_grace_period,
                )
                .await;
                handle.graceful_shutdown(Some(poisoned_shutdown_grace_period));
            }
        });
        axum_server::bind_rustls(bind_addr, tls_config)
            .handle(handle)
            .serve(app.into_make_service())
            .await?;
        // ここに到達するのは poisoned 検知による graceful shutdown が完了した場合のみ
        // (通知を受け取るまでは待ち受けを止めない。design doc §3.2)。
        std::process::exit(cs_support_mcp::shutdown::POISONED_EXIT_CODE);
    } else {
        let listener = tokio::net::TcpListener::bind(bind_addr).await?;
        tracing::info!(%bind_addr, "starting homesec_advisor over HTTP");
        let worm_logs = worm_logs_for_shutdown.clone();
        // 通知を受け取ったこの時点から grace period を計測し、超えたら強制終了する
        // (プロセス起動時点から計測しない。design doc §3.2)。`std::process::exit` は
        // バイナリ側に残す(design doc §2.2)。
        let shutdown_signal = cs_support_mcp::shutdown::poisoned_shutdown_signal(
            worm_logs,
            poisoned_shutdown_grace_period,
            || std::process::exit(cs_support_mcp::shutdown::POISONED_EXIT_CODE),
        );
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_signal)
            .await?;
        // ここに到達するのは poisoned 検知による graceful shutdown が grace period 内に
        // 完了した場合のみ。
        std::process::exit(cs_support_mcp::shutdown::POISONED_EXIT_CODE);
    }
}

/// support_harness 用の `AppConfig` を組み立てる(Issue #50 design doc §13.1、レビュー指摘1)。
///
/// `.projects` を `advisor_cfg.support_schema` 1 件に差し替えるのに加えて、
/// `[harness].audit_log_path` / `search_improvement_queue_path` を
/// `advisor_cfg.support_audit_log_path` / `support_search_improvement_queue_path` へ
/// 上書きする。これを怠ると、同一プロセス内の advisor 本体用 `Harness` と
/// `support_harness` が同じ WORM 監査ログファイルへ別々の `Mutex` から追記することになり、
/// `harness::audit::WormAuditLog` の hash chain が破損する(呼び出し元の doc コメント、
/// および `server/src/harness/audit.rs` 参照)。
///
/// 同じ理由で `[harness].signal_lexicon_path` / `ng_dictionary_path` も
/// `advisor_cfg.support_signal_lexicon_path` / `support_ng_dictionary_path` へ上書きする
/// (Issue #50 バッチ2 レビュー指摘)。これらは `Harness::admit_known_resolution`
/// (admin 画面の KR 登録経路)が `self.lexicon.class_of()` / `egress_gate(..., &self.ng)` で
/// 参照する。上書きを怠ると、advisor 本体用 `Harness` の KR 登録検査までこの support 用
/// (urtect 向け)辞書を見てしまい、homesec 向けの KR 登録が urtect 向け語彙・NG 辞書で
/// 検査される。
///
/// 純関数として切り出しているのは、実ファイル・vegapunk 接続を要する `Harness::build` を
/// 呼ばずにこのパス導出だけを単体テストできるようにするため。
fn build_support_config(config: &AppConfig, advisor_cfg: &AdvisorConfig) -> AppConfig {
    let mut support_config = config.clone();
    support_config.projects = vec![ProjectConfig {
        project_id: advisor_cfg.support_schema.clone(),
        schema: advisor_cfg.support_schema.clone(),
        bearer_token: None,
        manual_schema: advisor_cfg.support_manual_schema,
        project_id_env: None,
    }];
    support_config.harness.audit_log_path = advisor_cfg.support_audit_log_path.clone();
    support_config.harness.search_improvement_queue_path =
        advisor_cfg.support_search_improvement_queue_path.clone();
    support_config.harness.signal_lexicon_path = advisor_cfg.support_signal_lexicon_path.clone();
    support_config.harness.ng_dictionary_path = advisor_cfg.support_ng_dictionary_path.clone();
    support_config
}

/// `server/src/main.rs::read_bearer_token` の複製(423行目付近)。
fn read_bearer_token(args: &Args) -> Result<String> {
    if let Some(token) = &args.vegapunk_bearer_token {
        return Ok(token.clone());
    }
    if let Some(path) = &args.vegapunk_bearer_token_file {
        return fs::read_to_string(path)
            .with_context(|| format!("read vegapunk bearer token file {}", path.display()))
            .map(|s| s.trim().to_string());
    }
    Ok(String::new())
}

/// `server/src/main.rs::require_nonempty_env` の複製(460行目付近)。
///
/// `env::var(name)` は「設定されているが空文字」の場合 `Ok(String::new())` を返すため、
/// ここで未設定(`None`)と空文字(`Some("")`)を同じ扱いで fail closed にする。
fn require_nonempty_env(name: &str, value: Option<String>, guidance: &str) -> Result<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .with_context(|| format!("{name} is required and must not be empty; {guidance}"))
}

/// `CS_SUPPORT_PUBLIC_DOMAIN` は「スキーム無しのホスト名(必要なら :port)」である契約。
/// `api.rs` がこの値を `format!("https://{host}{path}")` で製品カードの画像 URL に埋めるため、
/// スキーム付き・パス付き・空白混入の値を通すと、顧客の LINE カルーセルに壊れた URL が
/// 配信される(起動時には何も起きず、画像が出ないという形でしか気づけない。codex レビュー
/// 2巡目 Warning)。
fn validate_public_host(value: &str) -> Result<()> {
    if value.is_empty() {
        anyhow::bail!(
            "CS_SUPPORT_PUBLIC_DOMAIN must not be empty; set it to a scheme-less hostname \
             (e.g. \"example.com\" or \"127.0.0.1:3443\")"
        );
    }
    if value.contains("://") || value.starts_with("http:") || value.starts_with("https:") {
        anyhow::bail!(
            "CS_SUPPORT_PUBLIC_DOMAIN=\"{value}\" must be a scheme-less hostname, but contains \
             a URL scheme; api.rs builds product card image URLs as \
             https://{{CS_SUPPORT_PUBLIC_DOMAIN}}{{path}}, so a scheme here produces a broken \
             \"https://https://...\" URL delivered to the customer's LINE carousel; fix it to \
             just the hostname, e.g. \"example.com\""
        );
    }
    if value.contains('/') {
        anyhow::bail!(
            "CS_SUPPORT_PUBLIC_DOMAIN=\"{value}\" must be a scheme-less hostname, but contains \
             a path; fix it to just the hostname (and :port if needed), e.g. \"example.com\" \
             or \"127.0.0.1:3443\""
        );
    }
    if value.contains('?') || value.contains('#') {
        anyhow::bail!(
            "CS_SUPPORT_PUBLIC_DOMAIN=\"{value}\" must be a scheme-less hostname, but contains \
             a query string or fragment; fix it to just the hostname (and :port if needed), \
             e.g. \"example.com\""
        );
    }
    if value
        .chars()
        .any(|c| c.is_ascii_whitespace() || c.is_control())
    {
        anyhow::bail!(
            "CS_SUPPORT_PUBLIC_DOMAIN=\"{value}\" contains whitespace or control characters; \
             fix it to just the hostname (and :port if needed), e.g. \"example.com\""
        );
    }
    Ok(())
}

/// `server/src/main.rs::validate_business_hours_config` の複製(478行目付近)。
///
/// メッセージ文面は複製元と異なる: `homesec_advisor` は `main()` 冒頭の fail-closed
/// 検査で `[api] enabled = false` のとき起動時に bail するため、複製元が案内する
/// 「`[api] enabled = false` で回避する」は advisor では存在しない回避策になる。
/// ここでは config の値を直す具体的な直し方だけを案内する。
fn validate_business_hours_config(cfg: &cs_support_mcp::config::BusinessHoursConfig) -> Result<()> {
    if !matches!(cfg.days.as_str(), "mon-fri" | "everyday") {
        anyhow::bail!(
            "[api.business_hours] days \"{}\" is neither \"mon-fri\" nor \"everyday\"; fix the \
             config value to one of \"mon-fri\" or \"everyday\"",
            cfg.days
        );
    }
    cfg.tz.parse::<chrono_tz::Tz>().map_err(|_| {
        anyhow::anyhow!(
            "[api.business_hours] tz \"{}\" is not a valid IANA timezone name; fix the config \
             value to a valid IANA timezone name, e.g. \"Asia/Tokyo\"",
            cfg.tz
        )
    })?;
    chrono::NaiveTime::parse_from_str(&cfg.start, "%H:%M").map_err(|_| {
        anyhow::anyhow!(
            "[api.business_hours] start \"{}\" is not \"HH:MM\"; fix the config value to the \
             \"HH:MM\" format, e.g. \"10:00\"",
            cfg.start
        )
    })?;
    chrono::NaiveTime::parse_from_str(&cfg.end, "%H:%M").map_err(|_| {
        anyhow::anyhow!(
            "[api.business_hours] end \"{}\" is not \"HH:MM\"; fix the config value to the \
             \"HH:MM\" format, e.g. \"18:00\"",
            cfg.end
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_nonempty_env_rejects_missing_value() {
        let err = require_nonempty_env("EXAMPLE_VAR", None, "set it before starting the server")
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("EXAMPLE_VAR"), "message was: {msg}");
        assert!(msg.contains("must not be empty"), "message was: {msg}");
    }

    #[test]
    fn require_nonempty_env_rejects_empty_string_value() {
        let err = require_nonempty_env(
            "EXAMPLE_VAR",
            Some(String::new()),
            "set it before starting the server",
        )
        .unwrap_err();
        assert!(err.to_string().contains("EXAMPLE_VAR"));
    }

    #[test]
    fn require_nonempty_env_trims_and_accepts_padded_value() {
        let got = require_nonempty_env(
            "EXAMPLE_VAR",
            Some("  abc  ".to_string()),
            "set it before starting the server",
        )
        .unwrap();
        assert_eq!(got, "abc");
    }

    // ---- validate_public_host (codex レビュー2巡目 Warning) ----

    #[test]
    fn validate_public_host_rejects_a_value_with_a_scheme() {
        let err = validate_public_host("https://example.com").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("scheme"), "message was: {msg}");
    }

    #[test]
    fn validate_public_host_rejects_a_value_with_a_path() {
        let err = validate_public_host("example.com/path").unwrap_err();
        assert!(err.to_string().contains("path"));
    }

    #[test]
    fn validate_public_host_accepts_a_bare_hostname() {
        assert!(validate_public_host("example.com").is_ok());
    }

    #[test]
    fn validate_public_host_accepts_a_hostname_with_a_port() {
        // ローカル開発の形(CLAUDE.md のローカル起動手順が使う)。
        assert!(validate_public_host("127.0.0.1:3443").is_ok());
    }

    #[test]
    fn validate_public_host_accepts_a_cloud_run_hostname() {
        assert!(
            validate_public_host("cs-support-mcp-235108918288.asia-northeast1.run.app").is_ok()
        );
    }

    #[test]
    fn validate_public_host_rejects_a_value_containing_whitespace() {
        let err = validate_public_host("example.com ").unwrap_err();
        assert!(err.to_string().contains("whitespace"));
    }

    fn valid_business_hours() -> cs_support_mcp::config::BusinessHoursConfig {
        cs_support_mcp::config::BusinessHoursConfig::default()
    }

    #[test]
    fn validate_business_hours_config_accepts_the_default_config() {
        assert!(validate_business_hours_config(&valid_business_hours()).is_ok());
    }

    #[test]
    fn validate_business_hours_config_rejects_invalid_days() {
        let mut cfg = valid_business_hours();
        cfg.days = "weekends-only".to_string();
        let err = validate_business_hours_config(&cfg).unwrap_err();
        assert!(
            err.to_string().contains("days"),
            "error must name the offending field: {err}"
        );
    }

    #[test]
    fn validate_business_hours_config_rejects_invalid_tz() {
        let mut cfg = valid_business_hours();
        cfg.tz = "Not/A/Timezone".to_string();
        let err = validate_business_hours_config(&cfg).unwrap_err();
        assert!(
            err.to_string().contains("tz"),
            "error must name the offending field: {err}"
        );
    }

    #[test]
    fn validate_business_hours_config_rejects_invalid_start() {
        let mut cfg = valid_business_hours();
        cfg.start = "not-a-time".to_string();
        let err = validate_business_hours_config(&cfg).unwrap_err();
        assert!(
            err.to_string().contains("start"),
            "error must name the offending field: {err}"
        );
    }

    #[test]
    fn validate_business_hours_config_rejects_invalid_end() {
        let mut cfg = valid_business_hours();
        cfg.end = "25:99".to_string();
        let err = validate_business_hours_config(&cfg).unwrap_err();
        assert!(
            err.to_string().contains("end"),
            "error must name the offending field: {err}"
        );
    }

    #[test]
    fn validate_business_hours_config_errors_do_not_suggest_disabling_the_api() {
        // homesec_advisor は [api] enabled = false のとき main() 冒頭で bail する。
        // この案内を残すと、運用者は「回避策」に従って次回起動で別のエラーに突き当たる
        // (CLAUDE.md: すべてのエラーパスに、運用者が次のアクションを判断できる情報を含める)。
        let cases = [
            {
                let mut cfg = valid_business_hours();
                cfg.days = "weekends-only".to_string();
                cfg
            },
            {
                let mut cfg = valid_business_hours();
                cfg.tz = "Not/A/Timezone".to_string();
                cfg
            },
            {
                let mut cfg = valid_business_hours();
                cfg.start = "not-a-time".to_string();
                cfg
            },
            {
                let mut cfg = valid_business_hours();
                cfg.end = "25:99".to_string();
                cfg
            },
        ];
        for cfg in cases {
            let err = validate_business_hours_config(&cfg).unwrap_err();
            let msg = err.to_string();
            assert!(
                !msg.contains("enabled = false"),
                "error must not suggest a nonexistent workaround (homesec_advisor bails at \
                 startup when [api] enabled = false): {msg}"
            );
        }
    }

    #[test]
    fn read_bearer_token_prefers_the_direct_arg_over_the_file() {
        let dir = std::env::temp_dir().join(format!(
            "homesec-advisor-bearer-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("token-file");
        std::fs::write(&path, "file-token\n").expect("write token file");
        let args = Args {
            config: PathBuf::from("config.toml"),
            vegapunk_bearer_token: Some("direct-token".to_string()),
            vegapunk_bearer_token_file: Some(path),
            access_vegapunk_bearer_token: None,
            access_vegapunk_bearer_token_file: None,
        };
        assert_eq!(read_bearer_token(&args).unwrap(), "direct-token");
    }

    #[test]
    fn read_bearer_token_falls_back_to_the_file_and_trims_it() {
        let dir = std::env::temp_dir().join(format!(
            "homesec-advisor-bearer-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("token-file");
        std::fs::write(&path, "  file-token  \n").expect("write token file");
        let args = Args {
            config: PathBuf::from("config.toml"),
            vegapunk_bearer_token: None,
            vegapunk_bearer_token_file: Some(path),
            access_vegapunk_bearer_token: None,
            access_vegapunk_bearer_token_file: None,
        };
        assert_eq!(read_bearer_token(&args).unwrap(), "file-token");
    }

    #[test]
    fn read_bearer_token_returns_empty_string_when_neither_is_set() {
        let args = Args {
            config: PathBuf::from("config.toml"),
            vegapunk_bearer_token: None,
            vegapunk_bearer_token_file: None,
            access_vegapunk_bearer_token: None,
            access_vegapunk_bearer_token_file: None,
        };
        assert_eq!(read_bearer_token(&args).unwrap(), "");
    }

    /// `[advisor]` セクション欠落は起動を fail closed で止める(この判定自体は `main()` の
    /// 冒頭にインラインで書いており、`Option::ok_or_else` の単純な組み合わせなので独立した
    /// 関数へは切り出していない。ここでは `AppConfig` の当該フィールドが実際に `None` に
    /// なる config で、`main()` が使うのと同じ判定式を再現して固定する)。
    #[test]
    fn advisor_section_missing_is_detected_as_none() {
        let toml = r#"
bind_addr = "127.0.0.1:3443"
vegapunk_endpoint = "http://x:6840"
[[projects]]
project_id = "p"
schema = "s"
"#;
        let cfg: cs_support_mcp::config::AppConfig = toml::from_str(toml).unwrap();
        let result: Result<cs_support_mcp::config::AdvisorConfig> = cfg
            .advisor
            .ok_or_else(|| anyhow::anyhow!("[advisor] section is required for homesec_advisor"));
        let err = result.unwrap_err();
        assert!(err.to_string().contains("[advisor] section is required"));
    }

    /// レビュー指摘1(Critical): 同一プロセス内の 2 つの `Harness` が同じ WORM 監査ログ
    /// ファイルを共有すると hash chain が壊れる(`Harness::build` 呼び出し元の doc コメント、
    /// `server/src/harness/audit.rs` 参照)。`build_support_config` が
    /// `[harness].audit_log_path` / `search_improvement_queue_path` を
    /// `[advisor].support_audit_log_path` / `support_search_improvement_queue_path` へ
    /// 確実に上書きすることを、実ファイル・vegapunk 接続を要さない純関数テストで固定する。
    #[test]
    fn build_support_config_uses_distinct_audit_and_queue_paths() {
        let toml = r#"
bind_addr = "127.0.0.1:3443"
vegapunk_endpoint = "http://x:6840"

[[projects]]
project_id = "homesec"
schema = "homesec"
manual_schema = "manual_v1"

[harness]
audit_log_path = "/data/audit/audit.jsonl"
search_improvement_queue_path = "/data/audit/search-improvement-queue.jsonl"

[advisor]
handoff_contact_text = "案内文"
images_dir = "data/homesec/images"
ng_dictionary_path = "data/homesec/ng.json"
support_schema = "urtect"
support_manual_schema = "manual_v1"
support_audit_log_path = "/data/audit/audit-support.jsonl"
support_search_improvement_queue_path = "/data/audit/search-improvement-queue-support.jsonl"
support_signal_lexicon_path = "data/urtect/signal-lexicon.json"
support_ng_dictionary_path = "data/urtect/ng-dictionary.json"
"#;
        let config: cs_support_mcp::config::AppConfig = toml::from_str(toml).unwrap();
        let advisor_cfg = config
            .advisor
            .clone()
            .expect("[advisor] section must parse to Some");

        let support_config = build_support_config(&config, &advisor_cfg);

        // 本体: support_harness 用パスは advisor 本体用パスと必ず異なる。
        assert_ne!(
            support_config.harness.audit_log_path, config.harness.audit_log_path,
            "support_harness と advisor 本体の Harness が同じ audit_log_path を指すと \
             WORM 監査ログの hash chain が壊れる"
        );
        assert_ne!(
            support_config.harness.search_improvement_queue_path,
            config.harness.search_improvement_queue_path
        );
        // support_harness 用パスは [advisor] の support_* 値そのもの。
        assert_eq!(
            support_config.harness.audit_log_path,
            "/data/audit/audit-support.jsonl"
        );
        assert_eq!(
            support_config.harness.search_improvement_queue_path,
            "/data/audit/search-improvement-queue-support.jsonl"
        );
        // projects は support_schema 1 件に差し替わる(既存の呼び出し元と同じ契約)。
        assert_eq!(support_config.projects.len(), 1);
        assert_eq!(support_config.projects[0].project_id, "urtect");
        assert_eq!(support_config.projects[0].schema, "urtect");
    }

    /// Issue #50 バッチ2 レビュー指摘: `[harness].signal_lexicon_path` /
    /// `ng_dictionary_path` を support 用の urtect 辞書で丸ごと上書きしてしまうと、
    /// advisor 本体の `Harness::admit_known_resolution`（admin 画面の KR 登録経路）まで
    /// urtect 向け語彙・NG 辞書で検査されてしまう。`build_support_config` が
    /// `[harness].signal_lexicon_path` / `ng_dictionary_path` を
    /// `[advisor].support_signal_lexicon_path` / `support_ng_dictionary_path` へ確実に
    /// 上書きし、advisor 本体用の値（config.homesec.toml の既定値のまま）とは別になることを
    /// 純関数テストで固定する（`build_support_config_uses_distinct_audit_and_queue_paths` と
    /// 同じパターン）。
    #[test]
    fn build_support_config_uses_distinct_lexicon_and_ng_paths() {
        let toml = r#"
bind_addr = "127.0.0.1:3443"
vegapunk_endpoint = "http://x:6840"

[[projects]]
project_id = "homesec"
schema = "homesec"
manual_schema = "manual_v1"

[harness]
audit_log_path = "/data/audit/audit.jsonl"
search_improvement_queue_path = "/data/audit/search-improvement-queue.jsonl"

[advisor]
handoff_contact_text = "案内文"
images_dir = "data/homesec/images"
ng_dictionary_path = "data/homesec/ng.json"
support_schema = "urtect"
support_manual_schema = "manual_v1"
support_audit_log_path = "/data/audit/audit-support.jsonl"
support_search_improvement_queue_path = "/data/audit/search-improvement-queue-support.jsonl"
support_signal_lexicon_path = "data/urtect/signal-lexicon.json"
support_ng_dictionary_path = "data/urtect/ng-dictionary.json"
"#;
        let config: cs_support_mcp::config::AppConfig = toml::from_str(toml).unwrap();
        let advisor_cfg = config
            .advisor
            .clone()
            .expect("[advisor] section must parse to Some");

        // advisor 本体用 Harness は [harness] にこれらのキーを書いていないので、
        // AppConfig 全体のデフォルトに倒れる。ただしこのデフォルト
        // （`data/signal-lexicon.json` / `data/ng-dictionary.json`）は「homesec 向けとして
        // 妥当だから」使うわけではない。実体は旧 sivira-cs-demo（食品・サプリメント・化粧品
        // ドメイン）向けの fixture であり、homesec（ホームセキュリティ機器）向けでも
        // urtect（防犯カメラ）向けでもない（`server/src/harness/signal.rs` の
        // `bundled_urtect_lexicon_path` doc コメント参照）。`Harness::admit_known_resolution`
        // は語彙外の signal を "unknown signal (not in vocabulary)" で拒否するため、admin
        // 画面から homesec 固有の signal 語彙で KR 登録すると弾かれうる既知の制約が残る
        // （通るのは `human_handoff_request` / `unclassified_risk` など語彙非依存のものに
        // 限られる）。それでも urtect 向け辞書で検査してしまう事故よりは安全という消極的な
        // 理由でこの既定値を使う。homesec 専用辞書の新規作成は本バッチのスコープ外。
        assert_eq!(
            config.harness.signal_lexicon_path,
            "data/signal-lexicon.json"
        );
        assert_eq!(config.harness.ng_dictionary_path, "data/ng-dictionary.json");

        let support_config = build_support_config(&config, &advisor_cfg);

        // support_harness 用パスは advisor 本体用パスと必ず異なる。
        assert_ne!(
            support_config.harness.signal_lexicon_path, config.harness.signal_lexicon_path,
            "support_harness と advisor 本体の Harness が同じ signal_lexicon_path を指すと \
             homesec 向け KR 登録が urtect 向け語彙で検査されてしまう"
        );
        assert_ne!(
            support_config.harness.ng_dictionary_path, config.harness.ng_dictionary_path,
            "support_harness と advisor 本体の Harness が同じ ng_dictionary_path を指すと \
             homesec 向け KR 登録が urtect 向け NG 辞書で検査されてしまう"
        );
        // support_harness 用パスは [advisor] の support_* 値そのもの（urtect 用）。
        assert_eq!(
            support_config.harness.signal_lexicon_path,
            "data/urtect/signal-lexicon.json"
        );
        assert_eq!(
            support_config.harness.ng_dictionary_path,
            "data/urtect/ng-dictionary.json"
        );
    }
}
