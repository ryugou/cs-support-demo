//! A new CS window served from its own config (`config.marty.toml`) next to the URTECT service
//! (`config.cloudrun.toml`), both through `POST /{project_id}/api/reply` on one vegapunk.
//!
//! The new window shares the common decision flow and declares only its own settings and data,
//! so it must answer, confirm names, ask for the product and hand off on its own data, and must
//! never show the URTECT products, referral, business hours or rules.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use super::fake_vegapunk::NodeRecord;
use super::llm_stub::{LlmKind, LlmRequest};
use super::temp_dir::TempDir;
use super::{Fixture, ReplyHarness, PROJECT_ID};
use crate::agent::fixture::seed_agent;
use crate::agent::AgentKind;
use crate::api::{api_router, ApiState};
use crate::config::{AppConfig, BusinessHoursConfig};
use crate::harness::Harness;
use crate::mcp::ToolService;

const WINDOW_PROJECT_ID: &str = "7c1e9a52-3d4b-4f6a-8e2c-5b9d0a1f3e47";
const WINDOW_PROJECT_ENV: &str = "CS_SUPPORT_PROJECT_ID";
const REPLY_BODY_LIMIT_BYTES: usize = 1 << 20;

const DRIVER: &str = "MT-D01";
const DRIVER_NAME: &str = "マーティ ドライバー D1";
const IRON: &str = "MT-I07";
const GRIP_BODY: &str = "グリップは1年または40ラウンドを目安に交換してください。";
const GRIP_ANSWER: &str = "グリップは1年または40ラウンドを目安に交換をおすすめしています。";
/// Hours a test window registers to show that registered hours stay announced as before. The
/// committed `config.marty.toml` registers none.
const TEST_WINDOW_HOURS: &str = "毎日 09:00〜17:00";
/// Rules of a test window, used only to show that a window's own rules apply. The committed
/// `data/marty/rules.json` declares none.
const TEST_WINDOW_RULES: &str = "src/reply_test_harness/fixtures/window-rules.json";

const URTECT_HOURS: &str = "平日 10:00〜18:00";
const URTECT_INITIAL_COST_ACK: &str = "初期費用はお客様の状況によって異なります";
const URTECT_NAMES: [&str; 4] = ["ADC-V724", "ADC-VC729P", "Alarm.com", "URTECT"];

fn urtect_fixture() -> Fixture {
    Fixture::new()
        .products_f_p7()
        .bundled_rules()
        .manual_section(
            "sec-sd-not-recognized",
            "SDカードが認識されない",
            "SDカードを一度抜き差ししてください。",
            &["ADC-V724"],
            &["sd_not_recognized"],
        )
}

fn window_fixture(schema: &str, rules_file: &str) -> Fixture {
    Fixture::for_schema(schema)
        .product(DRIVER, DRIVER_NAME, &[])
        .product(IRON, "マーティ アイアン 7番", &[])
        .rules_file(rules_file)
        .manual_section(
            "sec-grip",
            "グリップの交換時期",
            GRIP_BODY,
            &[DRIVER, IRON],
            &[],
        )
}

/// The new window's service: its own config, harness and audit log, sharing the vegapunk, the
/// agent registry and the LLM stub of the URTECT service in `ReplyHarness`.
struct WindowService {
    state: ApiState,
    project_id: String,
    schema: String,
    token: String,
    audit_log_path: PathBuf,
    _dir: TempDir,
}

/// Test-only settings of the window service; the default is the committed config and data.
#[derive(Default)]
struct WindowOptions {
    /// Hours registered for the test (`None` keeps the committed unregistered hours).
    hours: Option<BusinessHoursConfig>,
    /// Rules file seeded for the test (`None` keeps `data/marty/rules.json`).
    rules_file: Option<&'static str>,
    extend_fixture: Option<fn(Fixture) -> Fixture>,
}

impl WindowService {
    async fn start(h: &ReplyHarness) -> Self {
        Self::start_with(h, WindowOptions::default()).await
    }

    async fn start_with(h: &ReplyHarness, options: WindowOptions) -> Self {
        let mut config: AppConfig = toml::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/config.marty.toml"
        )))
        .expect("parse config.marty.toml");
        config
            .resolve_project_ids(|var| {
                (var == WINDOW_PROJECT_ENV).then(|| WINDOW_PROJECT_ID.to_string())
            })
            .expect("the window takes its project id from the environment");
        assert_eq!(config.projects.len(), 1, "the window serves one project");
        let project_id = config.projects[0].project_id.clone();
        let schema = config.projects[0].schema.clone();
        let fixture = window_fixture(
            &schema,
            options.rules_file.unwrap_or("data/marty/rules.json"),
        );
        match options.extend_fixture {
            Some(extend) => extend(fixture),
            None => fixture,
        }
        .seed(h.store());

        let dir = TempDir::new();
        let api_key_file = dir.path().join("llm-api-key");
        std::fs::write(&api_key_file, "stub-key\n").expect("write the stub LLM key file");
        config.llm.endpoint = h.llm().endpoint.clone();
        config.llm.api_key_file = Some(api_key_file.to_string_lossy().to_string());
        let audit_log_path = dir.path().join("audit.jsonl");
        config.harness.audit_log_path = audit_log_path.to_string_lossy().to_string();
        config.harness.search_improvement_queue_path =
            dir.path().join("queue.jsonl").to_string_lossy().to_string();
        if let Some(hours) = options.hours {
            config.api.business_hours_registered = true;
            config.api.business_hours = hours;
        }

        let client = h.vegapunk_client();
        let harness = Harness::build(
            &config,
            Arc::new(client.clone()),
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
        )
        .expect("build the window harness from config.marty.toml");
        let token = seed_agent(h.store(), &project_id, &schema, AgentKind::CsSupport, None);
        let state = ApiState {
            config: Arc::new(config),
            harness: Arc::new(harness),
            tools: ToolService::new(client),
            agents: h.api_state().agents,
        };
        Self {
            state,
            project_id,
            schema,
            token,
            audit_log_path,
            _dir: dir,
        }
    }

    fn audit_decision(&self, audit_event_id: &str) -> Option<String> {
        let body = std::fs::read_to_string(&self.audit_log_path).ok()?;
        body.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event_id"] == audit_event_id)
            .and_then(|event| event["decision"].as_str().map(ToString::to_string))
    }
}

async fn post(
    state: &ApiState,
    project_id: &str,
    token: &str,
    body: serde_json::Value,
) -> (StatusCode, String) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/{project_id}/api/reply"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("build the reply request");
    let response = api_router(state.clone())
        .oneshot(request)
        .await
        .expect("the router never fails");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), REPLY_BODY_LIMIT_BYTES)
        .await
        .expect("read the reply body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[derive(Debug)]
struct WindowTurn {
    reply_text: String,
    case_id: String,
    reply_kind: Option<String>,
    decision: Option<String>,
    llm_requests: Vec<LlmRequest>,
}

impl WindowTurn {
    fn requests_of(&self, kind: LlmKind) -> Vec<&LlmRequest> {
        self.llm_requests
            .iter()
            .filter(|r| r.kind == kind)
            .collect()
    }
}

/// One customer conversation with the new window, carrying `case_id` and history like the LINE
/// adapter does.
struct WindowConversation<'a> {
    h: &'a ReplyHarness,
    window: &'a WindowService,
    case_id: Option<String>,
    history: Vec<serde_json::Value>,
}

impl<'a> WindowConversation<'a> {
    fn new(h: &'a ReplyHarness, window: &'a WindowService) -> Self {
        Self {
            h,
            window,
            case_id: None,
            history: Vec::new(),
        }
    }

    async fn say(&mut self, message: &str) -> WindowTurn {
        let mut body = serde_json::json!({"message": message});
        if !self.history.is_empty() {
            body["history"] = serde_json::Value::Array(self.history.clone());
        }
        if let Some(case_id) = &self.case_id {
            body["case_id"] = serde_json::Value::String(case_id.clone());
        }
        let before = self.h.llm().request_count();
        let (status, text) = post(
            &self.window.state,
            &self.window.project_id,
            &self.window.token,
            body,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{message}: {text}");
        let parsed: serde_json::Value = serde_json::from_str(&text).expect("a JSON reply");
        let reply_text = parsed["reply_text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let case_id = parsed["case_id"].as_str().unwrap_or_default().to_string();
        let recorded = last_turn(self.h, &self.window.schema, &case_id);
        let turn = WindowTurn {
            reply_kind: recorded
                .as_ref()
                .and_then(|t| t.attr("reply_kind"))
                .map(ToString::to_string),
            decision: recorded
                .as_ref()
                .and_then(|t| t.attr("audit_event_id"))
                .and_then(|id| self.window.audit_decision(id)),
            llm_requests: self.h.llm().requests()[before..].to_vec(),
            reply_text,
            case_id,
        };
        println!("window turn message={message:?} {turn:?}");
        self.case_id = Some(turn.case_id.clone());
        self.history
            .push(serde_json::json!({"role": "customer", "text": message}));
        self.history
            .push(serde_json::json!({"role": "assistant", "text": turn.reply_text}));
        turn
    }
}

fn last_turn(h: &ReplyHarness, schema: &str, case_id: &str) -> Option<NodeRecord> {
    h.store()
        .nodes_of_type(schema, "ConversationTurn")
        .into_iter()
        .filter(|turn| turn.attr("case_id") == Some(case_id))
        .max_by_key(|turn| {
            turn.attr("seq")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0)
        })
}

/// Asserts that neither the reply nor any LLM request of the turn carries a URTECT name.
fn assert_no_urtect(turn: &WindowTurn) {
    for name in URTECT_NAMES.iter().chain([&URTECT_HOURS]) {
        assert!(
            !turn.reply_text.contains(name),
            "the window reply shows {name:?}: {turn:?}"
        );
        for request in &turn.llm_requests {
            assert!(
                !request.system.contains(name) && !request.user.contains(name),
                "a {:?} request of the window carries {name:?}: {}\n{}",
                request.kind,
                request.system,
                request.user
            );
        }
    }
}

async fn start() -> (ReplyHarness, WindowService) {
    let h = ReplyHarness::start(urtect_fixture()).await;
    let window = WindowService::start(&h).await;
    h.llm().respond_classify(&[], true);
    (h, window)
}

#[tokio::test]
async fn the_window_answers_from_its_own_manual_with_the_common_flow() {
    let (h, window) = start().await;
    h.llm().respond_text(LlmKind::Reply, GRIP_ANSWER);

    let turn = WindowConversation::new(&h, &window)
        .say(&format!("{DRIVER}のグリップはいつ交換すればいいですか"))
        .await;

    assert_eq!(turn.reply_kind.as_deref(), Some("answer"), "{turn:?}");
    assert_eq!(turn.decision.as_deref(), Some("allowed:Manual"), "{turn:?}");
    assert_eq!(turn.reply_text, GRIP_ANSWER);
    let draft = turn.requests_of(LlmKind::Reply);
    assert_eq!(draft.len(), 1, "{turn:?}");
    assert!(draft[0].user.contains(GRIP_BODY), "{}", draft[0].user);
    assert!(draft[0].user.contains(DRIVER), "{}", draft[0].user);
    assert_no_urtect(&turn);
    assert!(h
        .case_attributes_in(&window.schema, &turn.case_id)
        .is_some());
    assert!(
        h.case_attributes(&turn.case_id).is_none(),
        "the window case must not be written to the URTECT schema"
    );
}

#[tokio::test]
async fn the_window_confirms_a_mistyped_product_against_its_own_names() {
    let (h, window) = start().await;

    let turn = WindowConversation::new(&h, &window)
        .say("マーティ ドライパー D1のグリップはいつ交換すればいいですか")
        .await;

    assert_eq!(turn.reply_kind.as_deref(), Some("name_confirm"), "{turn:?}");
    let confirmation = turn.requests_of(LlmKind::NameConfirmation);
    assert_eq!(confirmation.len(), 1, "{turn:?}");
    assert!(
        confirmation[0].user.contains(DRIVER_NAME),
        "{}",
        confirmation[0].user
    );
    assert_no_urtect(&turn);
}

#[tokio::test]
async fn the_window_asks_which_of_its_products_when_the_product_is_unknown() {
    let (h, window) = start().await;

    let turn = WindowConversation::new(&h, &window)
        .say("グリップが滑るようになりました")
        .await;

    assert_eq!(turn.reply_kind.as_deref(), Some("clarify"), "{turn:?}");
    assert_eq!(
        turn.decision.as_deref(),
        Some("escalate:layer3:product_unidentified"),
        "{turn:?}"
    );
    let hearing = turn.requests_of(LlmKind::ProductIdentification);
    assert_eq!(hearing.len(), 1, "{turn:?}");
    let prompt = format!("{}\n{}", hearing[0].system, hearing[0].user);
    assert!(prompt.contains(DRIVER) && prompt.contains(IRON), "{prompt}");
    assert_no_urtect(&turn);
}

/// Words that announce a time or ask for one; a window without registered hours shows none.
const TIME_WORDS: [&str; 6] = [
    "対応時間",
    "時間外",
    "ご希望時間帯",
    "営業時間",
    "翌営業",
    "〜",
];

/// Asserts that a handoff reply names neither a time nor a request for one.
fn assert_no_time_promise(turn: &WindowTurn) {
    for word in TIME_WORDS {
        assert!(
            !turn.reply_text.contains(word),
            "a window without registered hours must not show {word:?}: {turn:?}"
        );
    }
    assert!(
        !regex::Regex::new(r"\d{1,2}:\d{2}")
            .expect("time pattern")
            .is_match(&turn.reply_text),
        "a window without registered hours must not show a clock time: {turn:?}"
    );
}

/// Asks the window the same unanswerable question until it hands off, and returns every turn.
async fn until_handoff(conv: &mut WindowConversation<'_>, question: &str) -> Vec<WindowTurn> {
    let mut turns = Vec::new();
    for _ in 0..5 {
        let turn = conv.say(question).await;
        assert_no_urtect(&turn);
        let escalated = turn.reply_kind.as_deref() == Some("escalation");
        turns.push(turn);
        if escalated {
            break;
        }
    }
    turns
}

#[tokio::test]
async fn the_window_hears_first_then_hands_off_without_promising_a_time() {
    let (h, window) = start().await;
    let mut conv = WindowConversation::new(&h, &window);
    let question = format!("{IRON}のシャフトの重さを教えてください");

    let turns = until_handoff(&mut conv, &question).await;

    let kinds: Vec<_> = turns.iter().map(|t| t.reply_kind.as_deref()).collect();
    assert_eq!(kinds.first(), Some(&Some("clarify")), "{kinds:?}");
    let last = turns.last().expect("at least one turn");
    assert_eq!(last.reply_kind.as_deref(), Some("escalation"), "{kinds:?}");
    assert!(
        last.decision
            .as_deref()
            .is_some_and(|d| d.starts_with("escalate:layer3")),
        "{last:?}"
    );
    assert!(last.reply_text.contains("受付番号: "), "{last:?}");
    assert_no_time_promise(last);
    let case = h
        .case_attributes_in(&window.schema, &last.case_id)
        .expect("the window case is stored");
    assert_ne!(
        case.attr("awaiting_time_pref"),
        Some("true"),
        "a window without registered hours must not wait for a preferred contact time"
    );

    // 希望時間帯を伺っていないので、次の発話を時間帯として受け付けず、受付済みとして応じる。
    let follow_up = conv.say("平日の午後でお願いします").await;
    assert_eq!(
        follow_up.reply_kind.as_deref(),
        Some("escalation"),
        "{follow_up:?}"
    );
    assert!(follow_up.reply_text.contains("受付番号: "), "{follow_up:?}");
    assert_no_time_promise(&follow_up);
    assert_no_urtect(&follow_up);
}

#[tokio::test]
async fn a_window_with_registered_hours_still_announces_them() {
    let h = ReplyHarness::start(urtect_fixture()).await;
    let window = WindowService::start_with(
        &h,
        WindowOptions {
            hours: Some(BusinessHoursConfig {
                days: "everyday".to_string(),
                start: "09:00".to_string(),
                end: "17:00".to_string(),
                tz: "Asia/Tokyo".to_string(),
            }),
            ..WindowOptions::default()
        },
    )
    .await;
    h.llm().respond_classify(&[], true);
    let mut conv = WindowConversation::new(&h, &window);

    let turns = until_handoff(
        &mut conv,
        &format!("{IRON}のシャフトの重さを教えてください"),
    )
    .await;

    let last = turns.last().expect("at least one turn");
    assert_eq!(last.reply_kind.as_deref(), Some("escalation"), "{last:?}");
    assert!(last.reply_text.contains(TEST_WINDOW_HOURS), "{last:?}");
    assert!(last.reply_text.contains("ご希望時間帯"), "{last:?}");
}

#[tokio::test]
async fn the_window_has_no_rules_of_its_own_and_hands_off_an_explicit_request() {
    let (h, window) = start().await;

    let initial_cost = WindowConversation::new(&h, &window)
        .say("初期費用はいくらですか")
        .await;
    assert!(
        !initial_cost.reply_text.contains(URTECT_INITIAL_COST_ACK),
        "the URTECT initial-cost rule must not apply: {initial_cost:?}"
    );
    assert!(
        !initial_cost
            .decision
            .as_deref()
            .is_some_and(|d| d.contains("layer1") || d.contains("layer2")),
        "{initial_cost:?}"
    );
    assert_no_urtect(&initial_cost);

    let electrical = WindowConversation::new(&h, &window)
        .say(&format!("{DRIVER}の保管場所の電気工事について"))
        .await;
    assert!(
        !electrical
            .decision
            .as_deref()
            .is_some_and(|d| d.contains("layer1") || d.contains("layer2")),
        "the URTECT prohibited domain must not apply: {electrical:?}"
    );

    // 健康の話題にも、依頼されていない禁止領域・自動取次を持たない。
    let injury = WindowConversation::new(&h, &window)
        .say(&format!("{DRIVER}で練習していたら手首を痛めました"))
        .await;
    assert!(
        !injury
            .decision
            .as_deref()
            .is_some_and(|d| d.contains("layer1") || d.contains("layer2")),
        "the window must not carry an unrequested health rule: {injury:?}"
    );
    assert_no_urtect(&injury);

    // 明示の有人希望は、窓口のルールではなく全窓口共通の取次で取り次ぐ。
    let handoff = WindowConversation::new(&h, &window)
        .say("担当者につないでください")
        .await;
    assert_eq!(
        handoff.reply_kind.as_deref(),
        Some("escalation"),
        "{handoff:?}"
    );
    assert!(
        handoff
            .decision
            .as_deref()
            .is_some_and(|d| d.starts_with("escalate:layer1")),
        "{handoff:?}"
    );
    assert!(handoff.reply_text.contains("受付番号: "), "{handoff:?}");
    assert_no_time_promise(&handoff);
    assert_no_urtect(&handoff);
}

#[tokio::test]
async fn a_window_applies_the_rules_its_fixture_declares() {
    let h = ReplyHarness::start(urtect_fixture()).await;
    let window = WindowService::start_with(
        &h,
        WindowOptions {
            rules_file: Some(TEST_WINDOW_RULES),
            ..WindowOptions::default()
        },
    )
    .await;
    h.llm().respond_classify(&[], true);

    let rule = WindowConversation::new(&h, &window)
        .say(&format!("{DRIVER}を返品したいです"))
        .await;
    assert_eq!(rule.reply_kind.as_deref(), Some("escalation"), "{rule:?}");
    assert!(
        rule.decision
            .as_deref()
            .is_some_and(|d| d.starts_with("escalate:layer1")),
        "{rule:?}"
    );

    let domain = WindowConversation::new(&h, &window)
        .say(&format!("{DRIVER}のヘッドが割れた"))
        .await;
    assert_eq!(
        domain.reply_kind.as_deref(),
        Some("escalation"),
        "{domain:?}"
    );
    assert!(
        domain
            .decision
            .as_deref()
            .is_some_and(|d| d.starts_with("escalate:layer2")),
        "{domain:?}"
    );
    assert!(
        domain.requests_of(LlmKind::Reply).is_empty(),
        "a prohibited domain must not draft an answer: {domain:?}"
    );
    assert_no_time_promise(&domain);
}

#[tokio::test]
async fn each_window_keeps_its_own_out_of_scope_reply() {
    let (h, window) = start().await;

    let window_turn = WindowConversation::new(&h, &window)
        .say("ADC-V724の録画が止まりました")
        .await;
    assert_eq!(
        window_turn.reply_kind.as_deref(),
        Some("out_of_scope"),
        "{window_turn:?}"
    );
    assert!(
        window_turn
            .reply_text
            .ends_with(&format!("{DRIVER}、{IRON} です。")),
        "{window_turn:?}"
    );
    assert!(
        !window_turn.reply_text.contains("Alarm.com"),
        "{window_turn:?}"
    );

    let urtect_turn = h.conversation().say("ADC-VDB101の録画が止まりました").await;
    assert_eq!(urtect_turn.reply_kind.as_deref(), Some("out_of_scope"));
    let referral = super::urtect_out_of_scope_referral().expect("URTECT declares a referral");
    assert!(
        urtect_turn.reply_text.ends_with(&referral),
        "{}",
        urtect_turn.log_line()
    );
    for name in [DRIVER, IRON, DRIVER_NAME] {
        assert!(
            !urtect_turn.reply_text.contains(name),
            "{}",
            urtect_turn.log_line()
        );
    }
}

#[tokio::test]
async fn a_window_token_never_reaches_the_other_service() {
    let (h, window) = start().await;
    let body = serde_json::json!({"message": format!("{DRIVER}のグリップの交換時期は？")});
    let urtect_token = h.token(PROJECT_ID).to_string();

    let (status, text) = post(&h.api_state(), PROJECT_ID, &window.token, body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    let (status, text) = post(
        &h.api_state(),
        &window.project_id,
        &window.token,
        body.clone(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the URTECT service does not serve the window: {text}"
    );
    let (status, text) = post(
        &window.state,
        &window.project_id,
        &urtect_token,
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    let (status, text) = post(&window.state, PROJECT_ID, &urtect_token, body).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the window service does not serve URTECT: {text}"
    );
    assert!(h
        .store()
        .nodes_of_type(&window.schema, "support_case")
        .is_empty());
    assert!(h
        .store()
        .nodes_of_type(PROJECT_ID, "support_case")
        .is_empty());
}

#[tokio::test]
async fn the_reply_only_routes_serve_the_reply_api_and_health_and_nothing_else() {
    let (h, window) = start().await;
    h.llm().respond_text(LlmKind::Reply, GRIP_ANSWER);
    let app = crate::api::reply_only_router(
        window.state.clone(),
        vec![window.state.harness.worm.clone()],
    );
    let send = |method: &str, uri: String, token: Option<&str>, body: String| {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        request
            .header("content-type", "application/json")
            .body(Body::from(body))
            .expect("build the request")
    };
    let status = |request: Request<Body>| {
        let app = app.clone();
        async move {
            app.oneshot(request)
                .await
                .expect("the router never fails")
                .status()
        }
    };
    let body =
        serde_json::json!({"message": format!("{DRIVER}のグリップはいつ交換すればいいですか")})
            .to_string();
    let reply_uri = format!("/{}/api/reply", window.project_id);

    // 本人キーは応答し、別の窓口のキーとキー無しは拒否する（既存 CS と同じ認可）。
    assert_eq!(
        status(send(
            "POST",
            reply_uri.clone(),
            Some(&window.token),
            body.clone()
        ))
        .await,
        StatusCode::OK
    );
    let urtect_token = h.token(PROJECT_ID).to_string();
    assert_eq!(
        status(send(
            "POST",
            reply_uri.clone(),
            Some(&urtect_token),
            body.clone()
        ))
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(send("POST", reply_uri.clone(), None, body.clone())).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(send(
            "POST",
            format!("/{PROJECT_ID}/api/reply"),
            Some(&urtect_token),
            body
        ))
        .await,
        StatusCode::NOT_FOUND,
        "the window service does not serve URTECT"
    );
    // 応答は監査ログに残る（既存 CS と同じ監査）。
    assert!(
        std::fs::read_to_string(&window.audit_log_path).is_ok_and(|log| !log.trim().is_empty()),
        "the reply must be audited"
    );

    for path in ["/livez", "/healthz"] {
        assert_eq!(
            status(send("GET", path.to_string(), None, String::new())).await,
            StatusCode::OK,
            "{path}"
        );
    }
    let pid = &window.project_id;
    for (method, path) in [
        ("POST", format!("/{pid}/mcp")),
        ("GET", format!("/{pid}/mcp")),
        ("GET", "/admin".to_string()),
        ("GET", "/admin/index.html".to_string()),
        ("GET", "/admin/api/cases".to_string()),
        ("GET", format!("/{pid}/admin/api/cases")),
        (
            "GET",
            format!("/.well-known/oauth-protected-resource/{pid}/mcp"),
        ),
        ("GET", "/.well-known/oauth-authorization-server".to_string()),
        ("GET", "/oauth/authorize".to_string()),
        ("POST", "/oauth/register".to_string()),
        ("POST", "/oauth/token".to_string()),
        ("GET", "/oauth/callback".to_string()),
    ] {
        assert_eq!(
            status(send(
                method,
                path.clone(),
                Some(&window.token),
                String::new()
            ))
            .await,
            StatusCode::NOT_FOUND,
            "{method} {path} must not be served in reply-only mode"
        );
    }
}

#[test]
fn the_committed_window_config_declares_no_hours_no_rules_and_semantic_search() {
    let config: AppConfig = toml::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/config.marty.toml"
    )))
    .expect("parse config.marty.toml");
    assert!(
        config.api.registered_business_hours().is_none(),
        "config.marty.toml must not ship hours the window's operator has not decided"
    );
    config
        .api
        .validate_business_hours_declaration()
        .expect("unregistered hours without [api.business_hours]");
    assert!(config.api.enabled);
    assert!(config.harness.vector_route_enabled);
    assert!(config.harness.out_of_scope_referral_text.is_none());
    assert!(!config.jev.enabled);
    assert_eq!(
        config.projects[0].project_id_env.as_deref(),
        Some(WINDOW_PROJECT_ENV)
    );

    let rules: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/marty/rules.json"
    )))
    .expect("parse data/marty/rules.json");
    assert_eq!(
        rules,
        serde_json::json!({"escalation_rules": [], "prohibited_domains": []}),
        "the window starts with no rules of its own"
    );
    let lexicon = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/marty/signal-lexicon.json"
    ));
    assert!(
        !lexicon.contains("injury_or_health"),
        "no unrequested health signal"
    );
}

mod catalog_evidence;
