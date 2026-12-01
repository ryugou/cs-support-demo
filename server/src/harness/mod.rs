pub mod audit;
pub mod authn;
pub mod case_switch;
pub mod clarify;
pub mod correction;
pub mod decision;
pub mod egress;
pub mod escalation_reply;
pub mod extraction;
pub mod grading;
pub mod handoff_items;
pub mod hours;
pub mod knowledge;
/// Judge that selects the known resolution applicable to a question from the signal-matched candidates.
pub mod kr_applicability;
mod kr_selection;
/// Confirms the registered name meant by a customer notation that is one typo away from it.
pub mod name_confirmation;
pub mod product_gate;
pub(crate) mod prompt_input;
#[cfg(test)]
mod real_llm_smoke;
pub mod reply;
pub mod rules;
mod schema_cache;
pub mod scope;
pub mod signal;
mod supplementary_search;
pub mod time_pref;

use self::kr_selection::KrTurn;
use crate::config::AppConfig;
use crate::mcp::ToolService;
use crate::model::SectionHit;
use crate::vegapunk::VegapunkClient;
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// evaluate 経路の manual 検索 top_k（vector_hits / search_with_snapshot の両方で使う）。
/// tool handler 側の `unwrap_or(5)`（リクエストの既定値）とは別物で、対象外。
const EVALUATE_TOP_K: usize = 5;

/// AuthN → (A) scope → 取得 → 正規化 → 会話層 → (B) 3 層判定 → 記録 を束ねる本体。
/// tool handler はここを経由し、判定ロジックを直書きしない（S1-0 三原則 1）。
pub struct Harness {
    pub authenticator: authn::Authenticator,
    /// admission 検証（admit_known_resolution / validate_rule_vocabulary）専用の
    /// 決定論 lexicon 直参照。signal 抽出そのものは `extractor` を使う（S1-11 改訂）。
    pub normalizer: Arc<dyn signal::SignalNormalizer>,
    pub lexicon: Arc<signal::LexiconNormalizer>,
    /// signal 抽出の入口（lexicon ∪ LLM のハイブリッド、LLM 不達時は lexicon フォールバック）。
    /// `evaluate` / `root_cause_probe` はここ経由で signal を得る（S1-11 改訂）。
    pub extractor: Arc<dyn extraction::AsyncSignalExtractor>,
    /// 取扱製品への言及抽出の入口（Issue #52: signals 抽出から分離した独立コンポーネント）。
    /// `evaluate` のみが使う（catalog 注入が必要なのは質問側ゲート二段目のみのため）。
    /// Degrades to an empty list when no LLM is configured or the call fails, independently of signals.
    /// An empty list is treated as no product identified, so a product-dependent turn gets a hearing
    /// question (fail-closed).
    pub product_reference_extractor: extraction::ProductReferenceExtractor,
    pub ng: egress::NgDictionary,
    pub worm: Arc<audit::WormAuditLog>,
    pub knowledge: Option<knowledge::KnowledgeStore>,
    pub thresholds: decision::Thresholds,
    pub grading: grading::GradingThresholds,
    pub queue_path: PathBuf,
    /// grade 更新（read-modify-write）のプロセス内直列化。単一インスタンス運用が前提。
    // TODO: bind to vegapunk atomic increment/CAS — backend 側の原子更新が使えるようになったら置き換える。
    pub grade_lock: tokio::sync::Mutex<()>,
    /// manual_v1 スキーマ向けの manual 取得。project.manual_schema が LegacySection のみの
    /// 構成では未使用（None でも動く）。
    pub manual: Option<crate::manual::retrieval::ManualStore>,
    /// 材料 corpus の共有ローダ。`evaluate`（ManualV1）が manual_corpus / live_corpus を、
    /// ManualStore が manual_corpus を、同一インスタンス経由で使い TTL キャッシュを共有する。
    /// LegacySection 専用構成（テスト含む）では未使用（None でも動く）。
    pub corpus: Option<Arc<crate::corpus::CorpusLoader>>,
    /// 第3層エスカレーションの既定 route（config.harness.default_escalation_route）。
    pub default_route: String,
    /// 意味検索（ベクトル経路）を manual retrieval に合成するか
    /// （config.harness.vector_route_enabled、urtect design §2.3）。
    pub vector_route_enabled: bool,
    /// 顧客向け返信文の**下書き**生成に使う LLM（デモ用）。
    /// `harness.customer_reply_draft_enabled = false`（既定）なら `None` で、
    /// `evaluate` は下書きを作らない。詳細は `harness::reply` の doc を参照。
    pub reply_drafter: Option<crate::llm::AnthropicClient>,
    /// 返信文下書きの `max_tokens`（config.harness.customer_reply_draft_max_tokens）。
    pub reply_draft_max_tokens: u32,
    /// 取扱製品スコープ（Issue #28）。vegapunk の Product ノード一覧を TTL 10 分でキャッシュし、
    /// 質問側ゲート（`api.rs`）・材料選別・プロンプト注入・応答側ゲートの前提として使う。
    /// `manual` / `corpus` と同じ理由（VegapunkClient を要求するため、実接続を張れない同期
    /// テストの `harness_for_test()` では構築できない）で `Option` にしてある。本番は
    /// `Harness::build` が常に `Some` を設定する。
    pub product_gate: Option<product_gate::ProductGate>,
    /// Jev（TypeSafe System One）shadow 判定クライアント（Issue #56）。`config.jev.enabled =
    /// false`（既定）なら `None`。Issue #58 時点では `api.rs::reply_handler` が、ヒアリング契約
    /// `product_and_symptom` を宣言した第1層ルール（`warranty-failure`）の聞き返し判定にのみ使う
    /// （他の呼び出し経路からは一切参照されない、shadow-only のまま）。
    pub jev_client: Option<crate::jev::JevClient>,
    /// Judges which known-resolution candidates apply to the inquiry. `None` when `[llm] enabled = false`,
    /// in which case no known resolution is ever applied.
    pub kr_applicability: Option<Arc<dyn kr_applicability::JudgeKrApplicability>>,
    /// Known-resolution ids that are never offered to the judge, to `decide`, to
    /// `search_known_resolutions`, or to the homesec advisor's own match
    /// (`config.harness.excluded_known_resolution_ids`).
    pub excluded_known_resolution_ids: Vec<String>,
    pub(crate) warned_unmatched_excluded_ids: std::sync::Mutex<std::collections::HashSet<String>>,
}

#[derive(Debug, Clone)]
pub struct RequestContext {
    pub actor: authn::Actor,
    pub scope: scope::AccessScope,
    pub schema: String,
    pub request_id: String,
    /// project 設定から解決した manual スキーマ種別。evaluate の manual 取得経路を分岐する。
    pub manual_schema: crate::config::ManualSchemaKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionBasis {
    TurnOnly,
    Accumulated,
}

pub struct EvaluationOutcome {
    pub decision: decision::AnswerDecision,
    /// 今ターンで抽出した signal
    pub signals: signal::SignalSet,
    pub accumulated_signals: signal::SignalSet,
    /// 会話の継続キー。新規作成時は採番して返す
    pub case_id: String,
    /// Whether the user may be asked a clarifying question this turn.
    /// True only for a layer-1 advisory rule with missing information, a layer-3 gray decision
    /// (`InsufficientDirectness` / `UnknownAddedSignal`), or `ProductUnidentified`.
    /// Always false for layer-1 mandatory rules and layer 2.
    /// The `clarification_allowed()` function is the source of truth for this contract.
    pub clarification_allowed: bool,
    pub hits: Vec<SectionHit>,
    pub audit_event_id: String,
    /// S1-1 取得段: 参考として返す類似の過去事例（自 case は除外）。
    /// あくまで client 向けの参考情報であり、3 層判定（decide）の入力には使わない
    /// （判定材料は KR/manual のみという定義を変えない）。
    pub related_cases: Vec<RelatedCase>,
    /// 今ターンの signal 抽出がどの経路を通ったか（S1-11 改訂・WORM 監査にも記録済み）。
    pub extraction_mode: extraction::ExtractionMode,
    /// Draft of the customer-facing reply (demo simulation output), not an authoritative answer.
    ///
    /// `None` when `harness.customer_reply_draft_enabled = false` (the default), when no LLM is
    /// configured, or when generation fails. On the MCP `ProductUnidentified` path it is never
    /// `None`: it holds the generated product-identification hearing, or the fallback clarify
    /// text when generation or the egress gate rejects it.
    pub customer_reply_draft: Option<String>,
    /// 上記の下書きが `max_tokens` で**途中で切れている**か。
    ///
    /// 切れ目がたまたま「。」の直後に落ちると下書きは完成文に見えるため、これを client へ
    /// 伝えないと、**末尾の注意書きだけが落ちた案内**がそのまま顧客へ送られうる。
    /// 下書きが無いとき（`customer_reply_draft` が `None`）は常に `false`。
    pub customer_reply_draft_truncated: bool,
    /// 今ターンでLLMが抽出した製品参照（Issue #28 §3.1 二段目）。Issue #52 で signal 抽出とは
    /// 独立した専用のLLM呼び出し（`product_reference_extractor`）へ分離した（両者は
    /// `tokio::join!` で並列発行され、抽出層の中では一方の失敗はもう一方に影響しない）。
    /// ここでの判定（foreign→取扱外）は行わない（判定はapi.rs側。MCP経由の呼び出しでは
    /// 何も強制しない。design doc §3.1）。
    ///
    /// **`extraction_mode == LexiconFallback` のターンは常に空になる**（Issue #52
    /// フォローアップの Critical 是正）。signals 抽出が lexicon フォールバックへ落ちている
    /// 状態で、独立した LLM 呼び出しの foreign 判定だけを根拠に質問側ゲート二段目が
    /// `evaluate()` の fail-closed 判定（全件エスカレーション）を破棄することを防ぐための
    /// harness 側 policy。詳細は本ファイルの `adopt_product_references_for_extraction_mode`
    /// を参照。
    pub product_references: Vec<product_gate::ProductReference>,
    /// 今ターンに新規追加された signal（累積 signal 集合への差分）。Issue #28 C1 是正:
    /// 二段目(foreign)確定時に `Harness::demote_case_to_out_of_scope` へ渡し、破棄した
    /// ターンの signal を `excluded_signals` 属性として記録するために使う。
    pub new_signals: signal::SignalSet,
    /// 取り次ぐ項目の顧客提示用ラベル列（design doc
    /// `2026-10-07-partial-answer-with-handoff-design.md` §2・§3.3）。`decision` が `Allowed`、
    /// または第3層の取次のときは常に空。`api.rs::build_escalation_reply_text` が、部分回答の
    /// 下書きに続ける取次の一文（`escalation_reply::build_handoff_sentence`）を組み立てるために
    /// 使う。
    pub handoff_items: Vec<String>,
    pub partial_answer: bool,
    pub decision_basis: DecisionBasis,
    /// The known resolution the applicability judge selected this turn, if any.
    pub applicable_known_resolution: Option<rules::KnownResolution>,
    /// Whether a layer-1 mandatory rule or a layer-2 prohibited domain decided this turn's escalation.
    pub immediate_handoff: bool,
}

/// 参考情報として返す過去事例の最小ビュー（S1-1 取得段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedCase {
    pub case_id: String,
    pub question: String,
    pub last_decision: String,
}

/// [`Harness::register_known_resolution`] のエラー分類。呼び出し側（MCP tool / 管理 API）が
/// 「担当者の入力が悪い(admission 拒否、400 相当)」と「インフラ側の失敗(vegapunk gRPC、
/// 500 相当)」を区別してレスポンスを返せるようにする。admission 検証
/// （`admit_known_resolution`）の失敗は前者、insert/audit の失敗は後者。
#[derive(Debug)]
pub enum RegisterKnownResolutionError {
    /// signals/answer/rationale_text/manual_section_keys が admission 要件
    /// （role・語彙・NG 語・根拠アンカー等）を満たさない。担当者が入力を直せば解消する。
    Admission(anyhow::Error),
    /// vegapunk への insert/audit 呼び出しが失敗した。担当者の入力とは無関係。
    Infra(anyhow::Error),
}

impl std::fmt::Display for RegisterKnownResolutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Admission(err) | Self::Infra(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for RegisterKnownResolutionError {}

/// support_case ノードに永続化する会話状態（会話フロー v1.1 design doc §6）。
/// すべて加算属性・後方互換（欠落は既定値）。
#[derive(Debug, Clone, PartialEq)]
pub struct CaseConvState {
    /// 聞き返し回数。エスカレーション応答送信時に 0 へリセットする（design doc §3）。
    pub clarify_turns: u32,
    /// 次の顧客発話を希望時間帯の返信として解釈するか（design doc §5）。
    pub awaiting_time_pref: bool,
    /// `awaiting_time_pref` 中に `is_time_preference = false` と分類された連続回数
    /// （2 回連続で自動解除、design doc §5）。
    pub time_pref_false_count: u32,
    /// 担当者への申し送り用の希望時間帯（時間外希望は付記を含む）。
    pub preferred_contact_time: Option<String>,
    /// `awaiting_time_pref` 中に希望時間帯の抽出インフラが失敗（LLM 呼び出しエラー・
    /// 応答 parse 失敗）した連続回数。`time_pref_false_count`（真の分類結果が false だった
    /// 回数）とは別枠で数える。3 回に達したら `awaiting_time_pref = false` かつ
    /// `time_pref_false_count = 0` へ自動解除し、自身も 0 へリセットする（design doc §5）。
    /// この判定自体は `Harness` ではなくオーケストレーション層（`api.rs`）の責務で、
    /// ここは読み書きの器のみを持つ。
    pub time_pref_extraction_error_count: u32,
    /// エスカレーション応答（受付番号付き）を実際に顧客へ送ったか（reviewer 一次レビュー
    /// Critical 2）。`awaiting_time_pref`（時間帯受付の帳簿フラグ）とは独立に永続する。
    ///
    /// `awaiting_time_pref` は「確定済みか」の代理指標として使えない: `time_pref.rs` の
    /// false 分類 2 連続、および `api.rs` / `advisor/cs_support.rs` の抽出インフラ失敗 3 連続の
    /// どちらでも `awaiting_time_pref = false` へ自動解除される（`time_pref_false_count = 0` は
    /// 伴うが `preferred_contact_time` は設定されない）。この自動解除は「時間帯を聞くのをやめる」
    /// だけの意味であり、「エスカレーション自体が確定していない」ことは意味しない。しかし
    /// 旧 `is_already_escalated()` はこの解除をもって確定前に戻ったと誤判定し、2 ターンごとに
    /// フルブロック（LLM 受け止め文 + 受付番号 + 時間帯依頼 + 時間外案内）を再掲していた。
    /// このフラグはエスカレーション応答の送信そのものにのみ紐づき、時間帯受付の状態遷移からは
    /// 一切影響を受けない。
    pub escalation_confirmed: bool,
}

impl CaseConvState {
    /// エスカレーション確定済み（受付番号発行済み）case かどうかを判定する（Issue #54、
    /// reviewer 一次レビュー Critical 2 で `escalation_confirmed` を正本にした）。
    ///
    /// `escalation_confirmed` が正本: `api.rs::arm_time_pref_solicitation` /
    /// `advisor/cs_support.rs::arm_time_pref_solicitation`（どちらもエスカレーション応答の
    /// 送信時にのみ呼ばれる）が立てる。時間帯受付の帳簿フラグ（`awaiting_time_pref`）とは
    /// 独立に永続するため、`awaiting_time_pref` が自動解除されても確定済み判定は揺らがない。
    ///
    /// 後半 2 項（`awaiting_time_pref` / `preferred_contact_time`）は、このフラグを導入する
    /// 前に作られた既存 case（`escalation_confirmed` 属性を持たない）への後方互換としてのみ
    /// 残す。新規 case は `escalation_confirmed` だけで判定が閉じる。
    ///
    /// **残存ギャップ（reviewer 第2ラウンド Suggestion 4、運用者向け）**: `awaiting_time_pref`
    /// が既に自動解除済みで、かつ `preferred_contact_time` も未確定のまま `escalation_confirmed`
    /// 属性を持たずにデプロイをまたいだ既存 case（Critical 2 が問題にしていたまさにその状態）は、
    /// デプロイ直後は 3 項すべて false になる。この state のまま次に `EscalationReply` に落ちる
    /// と、`is_already_escalated() == false` と誤判定されるため、フルブロック（受け止め文の
    /// LLM 生成 + 決定的ブロック）が同じ受付番号で 1 回だけ再掲される。ただしその 1 回の送信で
    /// `arm_time_pref_solicitation` が `escalation_confirmed = true` を立てるため、以後は収束し
    /// 再発しない。「まだ直っていない」という誤認を避けるため、この 1 回限りの再掲は許容している
    /// ことを明記する。
    pub fn is_already_escalated(&self) -> bool {
        self.escalation_confirmed
            || self.awaiting_time_pref
            || self.preferred_contact_time.is_some()
    }
}

/// support_case の属性 map から [`CaseConvState`] を復元する純関数。
///
/// 欠落・parse 失敗は既定値（0 / false / None）に倒す。数値の parse 失敗を warn しないのは、
/// `knowledge.rs` の `approval_count` / `rejection_count` 読み取りと同じ規律に合わせるため
/// （読み取り側で毎回 warn すると、既存 case（この 4 属性を持たない）を読むたびに warn が出る）。
pub(crate) fn conv_state_from_attrs(
    attrs: &std::collections::HashMap<String, String>,
) -> CaseConvState {
    let get = |key: &str| attrs.get(key).map(String::as_str).unwrap_or("");
    CaseConvState {
        clarify_turns: get("clarify_turns").parse().unwrap_or(0),
        awaiting_time_pref: get("awaiting_time_pref") == "true",
        time_pref_false_count: get("time_pref_false_count").parse().unwrap_or(0),
        preferred_contact_time: attrs
            .get("preferred_contact_time")
            .filter(|s| !s.is_empty())
            .cloned(),
        time_pref_extraction_error_count: get("time_pref_extraction_error_count")
            .parse()
            .unwrap_or(0),
        escalation_confirmed: get("escalation_confirmed") == "true",
    }
}

/// Issue #28 C1 是正: `demote_case_to_out_of_scope` が `excluded_signals`（CSV 属性）へ
/// 書いた signal を、今後の累積 signal 集合から除外する。HAS_SIGNAL 辺自体は削除できない
/// （VegapunkClient に delete API が無い）ため、snapshot から復元した signal 集合に対して
/// 差し引くことで「破棄したターンの signal を累積に残さない」を実現する。
///
/// **除外は永久ではない**: 今ターンに実際に観測された signal は [`prune_excluded_signals`] が
/// `excluded_signals` 属性そのものから取り除く（`evaluate()` 内で本関数の直後に適用する）。
/// そのため、破棄したターンの signal がその後の会話で正当に再言及されれば、次ターン以降は
/// 通常どおり累積へ反映される（レビュー修正1: 除外を永久に効かせると、正当な再言及があっても
/// hazard signal が累積から落ち続け、`decision::classify_stakes` が fail-open してしまう）。
fn exclude_recorded_signals(
    signals: signal::SignalSet,
    attrs: &std::collections::HashMap<String, String>,
) -> signal::SignalSet {
    let excluded = knowledge::csv_signals(
        attrs
            .get("excluded_signals")
            .map(String::as_str)
            .unwrap_or(""),
    );
    signals.difference(&excluded).cloned().collect()
}

/// レビュー修正1: 今ターンに実際に観測された signal（`observed`。lexicon ∪ LLM 抽出の結果）を
/// `excluded_signals` 属性から取り除く純関数。
///
/// `exclude_recorded_signals` は「その場（prior_signals 復元時）で見えないようにする」だけで、
/// `excluded_signals` 属性自体は `evaluate()` の末尾で毎ターンそのまま書き戻される。これを
/// 呼ばないと、二段目(foreign)確定で一度除外された signal が、後続ターンで正当に再観測されても
/// 永久に累積へ反映されなくなる（hazard signal が消えたまま Stakes が下がり、本来
/// エスカレーションすべき会話が自動回答へ倒れる fail-open）。
///
/// `excluded_signals` 属性が最初から存在しない case には新しく属性を増やさない（無関係な case に
/// 空文字属性を生やさない）。属性が存在し、かつ差し引きで内容が変わる場合のみ更新する。除外集合の
/// 全要素が再観測されて空集合になった場合もキーは残し、値を空文字にする（`csv_signals` は空文字を
/// 「除外なし」として読むため、以降のターンでも安全に扱える）。
fn prune_excluded_signals(
    attrs: &mut std::collections::HashMap<String, String>,
    observed: &signal::SignalSet,
) {
    let Some(current) = attrs.get("excluded_signals") else {
        return;
    };
    let excluded = knowledge::csv_signals(current);
    let pruned: signal::SignalSet = excluded.difference(observed).cloned().collect();
    if pruned.len() == excluded.len() {
        // observed との交差が無い → 内容は変わらない。無用な書き込みをしない。
        return;
    }
    attrs.insert(
        "excluded_signals".to_string(),
        knowledge::signals_to_csv(&pruned),
    );
}

/// [`CaseConvState`] を support_case の属性 map へ書き戻す全属性を組み立てる純関数。
///
/// read-merge-write: 既存属性（`question` / `actor` 等、この 6 キー以外)を土台に、
/// 会話状態の 6 キーだけを重ねる（`merge_outcome_attributes` と同じ形。vegapunk の
/// `UpsertNodes` は全置換のため、部分送信すると既存属性が消える）。
fn merge_conv_state_attributes(
    existing: &std::collections::HashMap<String, String>,
    state: &CaseConvState,
) -> std::collections::HashMap<String, String> {
    let mut merged = existing.clone();
    merged.insert("clarify_turns".to_string(), state.clarify_turns.to_string());
    merged.insert(
        "awaiting_time_pref".to_string(),
        state.awaiting_time_pref.to_string(),
    );
    merged.insert(
        "time_pref_false_count".to_string(),
        state.time_pref_false_count.to_string(),
    );
    merged.insert(
        "preferred_contact_time".to_string(),
        state.preferred_contact_time.clone().unwrap_or_default(),
    );
    merged.insert(
        "time_pref_extraction_error_count".to_string(),
        state.time_pref_extraction_error_count.to_string(),
    );
    merged.insert(
        "escalation_confirmed".to_string(),
        state.escalation_confirmed.to_string(),
    );
    merged
}

/// [`Harness::save_conv_state`] が使う判定を独立させた純関数（テスト容易性のため、
/// 実際の `KnowledgeStore::load_case` 呼び出しから切り離してある）。
///
/// `existing` は `load_case` の結果そのもの。`None`（case 未存在）を許してしまうと、会話状態
/// 4 属性だけを持つ `case_id` 属性なしの support_case ノードを書くことになり、以後
/// `load_case` / `load_cases` のどちらからも二度と見えなくなる（Warning 2 の回帰防止）。
fn require_existing_case_attrs(
    existing: Option<std::collections::HashMap<String, String>>,
    case_id: &str,
    schema: &str,
) -> Result<std::collections::HashMap<String, String>> {
    existing.ok_or_else(|| {
        anyhow!(
            "save_conv_state: case {case_id} not found in schema {schema}; the caller must \
             create the case (Harness::evaluate) before saving conversation state"
        )
    })
}

/// outcome 確定時に answer_attempt へ書き戻す全属性を組み立てる純関数。
///
/// read-merge-write: 既存属性（draft / case_id / known_resolution_id / 起票者の
/// actor・actor_email 等）を土台に、outcome 側の属性を重ねる。
///
/// 承認者は安定 ID（`outcome_actor`）と email（`outcome_actor_email`）の両方を書く。
/// ID だけだと、同じノード上に隣接する起票者の `actor_email` が承認者の email と
/// 誤読される。承認者は昇格・降格を駆動するガバナンス上の主体であり、
/// 「誰が承認したか」を人間が読める形で残す必要がある。
/// なお email は「認証時点の当時の値」であり、同一人物判定には使わない（authn.rs）。
fn merge_outcome_attributes(
    attempt: &std::collections::HashMap<String, String>,
    attempt_id: &str,
    outcome: grading::AnswerOutcome,
    actor: &authn::Actor,
    note: Option<&str>,
) -> std::collections::HashMap<String, String> {
    let mut merged = attempt.clone();
    merged.insert("attempt_id".to_string(), attempt_id.to_string());
    merged.insert("outcome".to_string(), outcome.as_str().to_string());
    merged.insert("outcome_actor".to_string(), actor.sub.clone());
    merged.insert("outcome_actor_email".to_string(), actor.email.clone());
    merged.insert(
        "outcome_note".to_string(),
        note.unwrap_or_default().to_string(),
    );
    merged
}

fn is_product_identified(
    allowlist: &product_gate::ProductAllowlist,
    resolved_matched_models: &[String],
    product_key: Option<&str>,
) -> bool {
    !resolved_matched_models.is_empty()
        || product_key
            .and_then(|k| allowlist.canonical_model(k))
            .is_some()
}

async fn window_matched_models(
    allowlist: &product_gate::ProductAllowlist,
    window: &PastTurnsWindow<'_>,
) -> Vec<String> {
    if window.extraction_mode != extraction::ExtractionMode::Hybrid {
        return Vec::new();
    }
    let turns = reply::customer_history_window(window.history).turns;
    if turns.is_empty() {
        return Vec::new();
    }
    let text = turns.join("\n");
    let refs = window
        .extractor
        .extract(&text, allowlist.display_list(), window.request_id)
        .await;
    let (refs, _discarded) =
        adopt_product_references_for_extraction_mode(window.extraction_mode, refs);
    let refs = match_product_names(window.product_name_matching, allowlist, &text, refs);
    case_switch::partition_matched_models(allowlist, &refs).0
}

fn match_product_names(
    matching: name_confirmation::ProductNameMatching,
    allowlist: &product_gate::ProductAllowlist,
    text: &str,
    refs: Vec<product_gate::ProductReference>,
) -> Vec<product_gate::ProductReference> {
    match matching {
        name_confirmation::ProductNameMatching::LlmReferencesOnly => refs,
        name_confirmation::ProductNameMatching::RegisteredNames => {
            name_confirmation::screen_product_references(allowlist, text, refs)
        }
    }
}

struct PastTurnsWindow<'a> {
    extractor: &'a extraction::ProductReferenceExtractor,
    extraction_mode: extraction::ExtractionMode,
    history: &'a [reply::ReplyHistoryTurn],
    request_id: &'a str,
    product_name_matching: name_confirmation::ProductNameMatching,
}

async fn identify_product(
    allowlist: &product_gate::ProductAllowlist,
    resolved_matched_models: &[String],
    product_key: Option<&str>,
    window: Option<&PastTurnsWindow<'_>>,
) -> bool {
    if is_product_identified(allowlist, resolved_matched_models, product_key) {
        return true;
    }
    match window {
        Some(window) => !window_matched_models(allowlist, window).await.is_empty(),
        None => false,
    }
}

/// 聞き返し可否（決定論、Issue #54 で契約を更新）:
/// - 第1層（明示エスカレーションルール）は `missing` が非空（情報不足）のときだけ許可する。
///   `decision::decide` は第1層マッチ時にも `evidence_sufficient` で情報充足度を評価しており、
///   製品未特定・症状要点不足などで `missing` が積まれた場合は、聞き返しを一切せず即時
///   エスカレーションへ倒すべきではない。
/// - 第3層グレー（`InsufficientDirectness` / `UnknownAddedSignal`）は常に許可（変更なし）。
/// - 第2層（禁止ドメイン）は `missing` の値に関わらず常に不許可（fail-closed の核。第2層は
///   `decide()` が `missing: Vec::new()` を返す不変条件と対で成立しているが、この関数側でも
///   `layer: 2` を `_ => false` に明示的に落とすことで、万一 `missing` を持つようになっても
///   揺るがないようにする）。
///
/// **この関数が契約そのもの。** `evaluate()` はこの関数を呼ぶだけで、判定式をインラインに
/// 複製しない。テスト（本ファイル `mod tests`）もこの関数を呼ぶこと。式をテスト側に複製すると、
/// ここを書き換えて `match` の条件を変えてもテストが検出できなくなる（Critical 1 の回帰）。
fn clarification_allowed(decision: &decision::AnswerDecision) -> bool {
    match decision {
        decision::AnswerDecision::Escalate {
            layer: 1, missing, ..
        } => !missing.is_empty(),
        decision::AnswerDecision::Escalate {
            layer: 3,
            reason:
                decision::EscalateReason::InsufficientDirectness
                | decision::EscalateReason::UnknownAddedSignal
                | decision::EscalateReason::ProductUnidentified,
            ..
        } => true,
        _ => false,
    }
}

/// Issue #28 codex レビュー採用1(Critical): `hits` をカバレッジ判定(`decision::decide`)へ渡す
/// 前に、材料テキスト(title_ja + body_ja + body_en のうち空でないもの全て)が「取扱外型番のみを
/// 言及し、取扱型番の言及が1つも無い」節を除外する。汎用材料(型番言及なし)は通す。
///
/// **この関数を `evaluate()` 内、`best_manual_score` / `best_manual_sections` の算出より前に
/// 呼ぶことが本修正の核心。** 以前は同じ除外判定を `reply::build_reply_brief_with_resolution`
/// （判定確定・下書き生成の直前）でしか行っておらず、材料が全除外されても `decide()` には
/// フィルタ前の `best_manual_score` がそのまま渡っていた。取扱外型番のみを言及する記事が
/// たまたま高スコアで検索に掛かると、判定は `Allowed` のまま確定し、その後ろで下書きの材料が
/// 0 件になるという矛盾（「回答してよい」+「材料なし」）が起きていた。ここで先に除外すれば、
/// 全除外時は `section_hits` が空になり、以降の `best_manual_score` / `best_manual_sections` の
/// 計算・`decide()` が自然にカバレッジ不足として扱う（聞き返し/エスカレーションへ倒れる）。
///
/// `title_ja` / `body_ja` / `body_en` のうち空でないものすべてを半角スペース区切りで連結して
/// から `out_of_scope_material_exclusion` に渡す（検査対象に `title_ja` も含めるのは codex
/// レビュー採用4）。`body_ja` と `body_en` のどちらか一方だけを選ぶ（`Option::or`）実装は、
/// `body_ja = Some("")`（翻訳が `missing` / `stale` の section で実際に起きる。`body_ja` 属性が
/// 空文字のまま `body_en` にだけ本文がある）のとき `Some("")` を有効値として選んでしまい
/// `body_en` を一切検査しない fail-open だった（2026-08-14 修正。回帰テスト
/// `filter_out_of_scope_hits_excludes_when_japanese_body_is_empty_and_english_body_has_only_
/// out_of_scope_model` 参照）。ゲートは「検査漏れゼロ」が最優先の fail-closed 判定なので、
/// 利用可能なテキストは全部見る。`out_of_scope_material_exclusion` は「取扱内型番の言及が1つ
/// でもあれば除外しない」仕様なので、検査対象を広げても取扱内記事を過剰に除外することはない
/// （取扱内の言及も同時に拾えるため）。
///
/// **一方、抜粋生成側（`reply::build_reply_brief_with_resolution` の `.or()`）は `body_ja` /
/// `body_en` のどちらか一方だけを選ぶ実装のまま変更していない**（Issue #28 のスコープ外。LLM へ
/// 渡す材料の選び方を変えるのは別途判断が必要）。ここでの不整合に見える差は意図的なもの:
/// ゲートは「除外すべきか」を判定するために広く検査するが、抜粋生成は「顧客に見せる1つの本文」
/// を選ぶ処理であり目的が異なる。
///
/// 除外時は debug ログ（section_key / 検出型番）を出す。監査ログ（WORM）ではなく debug に
/// 留めるのは、除外そのものが「異常」ではなく検索結果の通常のノイズだから
/// （§3.2 は「除外時は debug ログ」と定める）。
fn filter_out_of_scope_hits(
    hits: Vec<SectionHit>,
    allowlist: &product_gate::ProductAllowlist,
) -> Vec<SectionHit> {
    hits.into_iter()
        .filter(|h| {
            // title_ja は常に含める。body_ja / body_en は Some かつ非空のものだけ追加する
            // （`Option::or` で一方だけ選ぶと `body_ja = Some("")` のとき body_en が一切検査
            // されない fail-open になる。上の doc コメント参照）。
            let combined = [
                Some(h.title_ja.as_str()),
                h.body_ja.as_deref(),
                h.body_en.as_deref(),
            ]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
            match allowlist.out_of_scope_material_exclusion(&combined) {
                Some(detected) => {
                    tracing::debug!(
                        section_key = %h.section_key,
                        model = %detected,
                        "excluding manual hit from the coverage decision and reply draft: it \
                         mentions only out-of-scope product model(s) (title_ja/body_ja/body_en) \
                         and no in-scope model"
                    );
                    false
                }
                None => true,
            }
        })
        .collect()
}

/// Issue #52 フォローアップ（signals/product_references 分離時の Critical 是正）: signals 抽出が
/// `ExtractionMode::LexiconFallback` に落ちたターンは、独立した LLM 呼び出しで得た
/// `product_references` を採用しない。戻り値は `(採用する product_references, 捨てた件数)`。
///
/// 抽出の 2 呼び出し（signals / product_references）は互いに独立している
/// （`extraction::extract_signals_and_product_references` の doc、Issue #52 要件3）。しかし
/// signals 抽出が LexiconFallback へ落ちている＝今ターンの理解が lexicon の床しか無い状態で
/// あり、その状態で「別の LLM 呼び出しの foreign 判定」だけを根拠に `evaluate()` の
/// fail-closed 判定（全件エスカレーション）を破棄させてはならない。質問側ゲート二段目
/// （`api.rs::second_stage_short_circuit` / `advisor/cs_support.rs` の同等処理）は
/// `product_references` に確信度の高い foreign 参照があると `evaluate()` のエスカレーション
/// 判定を破棄して取扱外の定型応答を返すため、signals が劣化したターンではこの短絡を
/// 起こさせない。これは PR #30 が product_references を signal 抽出へ同乗させていた頃と
/// 同一の end-to-end 挙動（signals 抽出失敗時は product_references が必ず空だった）であり、
/// Issue #52 は挙動を変えない refactor である。
///
/// この関数は allow-list である: `product_references` を採用してよいのは、signals 抽出が
/// LLM で成功した（`ExtractionMode::Hybrid`）ターンだけだと**この関数自身**が表明する。他の
/// すべてのモードでは discard する。
///
/// `ExtractionMode::LexiconOnly`（LLM 未設定）は、現状 `ProductReferenceExtractor::extract`
/// が `llm: None` のとき既に空配列を返すため、この関数を通す前から実害は無い。しかしそれは
/// **呼び出し元という別コンポーネントの実装詳細**であり、`Harness` は `extractor` /
/// `product_reference_extractor` をどちらも `pub` フィールドとして持つ（本ファイル冒頭の
/// struct 定義参照）。将来「`extractor` は LLM 無しで `ExtractionMode::LexiconOnly` を返す
/// 一方、`product_reference_extractor` には LLM を設定する」という組み合わせで `Harness` が
/// 構築されると、この関数を変更していなくても `LexiconOnly` の下で非空の
/// `product_references` が質問側ゲート二段目まで到達しうる。安全境界は他コンポーネントの
/// 実装保証に委ねず、この関数自身で閉じる。
///
/// PR #30 以前（signals 抽出への同乗時代）は LLM 未設定時も `product_references` は必ず
/// 空だった。deny-list（`LexiconFallback` だけを弾く）ではなく allow-list（`Hybrid` だけを
/// 通す）にするのは、この過去挙動への復元としても忠実な表現だからである。
///
/// `match` に `_ =>` のワイルドカードを使わない: `ExtractionMode` に将来バリアントが増えたとき、
/// 網羅性検査でコンパイルエラーにして「新しいモードで product_references を採用してよいか」の
/// 再検討をこの関数の変更者に強制するため。
///
/// Issue #61: `/api/reply` の製品切り替え検知も、この関数を適用した後の参照で判定する
/// （`evaluate()` が採用しない参照で case を切り替えないため）。そのため `pub(crate)`。
pub(crate) fn adopt_product_references_for_extraction_mode(
    extraction_mode: extraction::ExtractionMode,
    product_references: Vec<product_gate::ProductReference>,
) -> (Vec<product_gate::ProductReference>, usize) {
    match extraction_mode {
        extraction::ExtractionMode::Hybrid => (product_references, 0),
        extraction::ExtractionMode::LexiconOnly | extraction::ExtractionMode::LexiconFallback => {
            let discarded = product_references.len();
            (Vec::new(), discarded)
        }
    }
}

/// 製品切り替え検知（Issue #61）が読む、旧 case の属性。空文字は「無い」を表す。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaseSwitchContext {
    /// `product_models`（CSV）。
    pub product_models: String,
    /// `end_user_id`。切り替え時に新 case へ継承する（design doc §2.3 手順1）。
    pub end_user_id: String,
}

/// `Harness::evaluate()` に渡された case_id が既存 case として解決できなかった場合の挙動。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownCaseIdPolicy {
    /// MCP 経路(`evaluate_answerability`)の従来挙動。未知 case_id を `Err` にする。
    /// CS 担当の case_id 打ち間違いを黙って新規 case へ合流させず、即エラーで気づけるようにする。
    Reject,
    /// `/api/reply` 契約限定(design doc §2)。未知 case_id をエラーにせず新規 case として
    /// 処理する。クライアント保持の case_id がサーバ再起動・保存漏れで失効するのは通常運用。
    StartNew,
}

/// `Harness::evaluate` が返信文下書き（`customer_reply_draft`）を生成する条件（Issue #78）。
///
/// 既定値は設けない。`evaluate` の全呼び出し箇所（`rmcp_server.rs` / `api.rs` /
/// `advisor/cs_support.rs`）が明示的に渡す。`/api/reply` と homesec 経由（`SkipWhenUnused`）は
/// 応答側が下書きを使わないと確定しているターン（条件は `SkipWhenUnused` を参照）では、その
/// LLM 呼び出しをそもそも発行しない。MCP
/// `evaluate_answerability`（`Always`）は `customer_reply_draft` が出力契約の一部であり、
/// 取次時も返す。詳細は design doc
/// `docs/superpowers/specs/2026-10-05-skip-unused-draft-and-ack-log-design.md` §2。
#[derive(Debug, Clone, Copy)]
pub enum ReplyDraftPolicy<'a> {
    /// 判定によらず生成する。
    Always,
    /// 応答側が下書きを使わないと確定しているターンでは生成しない。次のいずれかのとき生成しない。
    /// - 判定が取次（`AnswerDecision::Escalate`）
    /// - 抽出モードが `ExtractionMode::LexiconFallback`（判定によらない。`decide_reply_action` が
    ///   判定によらず `EscalationReply` へ倒すため、下書きは参照されない）
    /// - 二段目ゲート（確定した取扱外製品への言及）が打ち切る（判定によらない。応答側が
    ///   evaluate() の結果を捨てて定型応答を返すため、下書きは参照されない）
    ///
    /// `response_allowlist` は、応答側が二段目ゲート（取扱外製品の打ち切り）に渡すのと同じ
    /// allowlist。事前判定を応答側と同じ入力で行い、両者の判定を必ず一致させるために呼び出し側が
    /// 渡す（`evaluate` 内で取得した allowlist は事前判定に使わない）。
    SkipWhenUnused {
        response_allowlist: &'a product_gate::ProductAllowlist,
        already_escalated: bool,
        partial_answer_enabled: bool,
    },
}

/// 二段目ゲート（確定した取扱外製品への言及）が、応答側で打ち切るかどうかを事前に求める純関数
/// （Issue #83）。述語は応答側と同一の `product_gate::confirmed_foreign_reference` で、
/// 方針に載せられた `response_allowlist` を使う。`Always` は結果を使わないため `false`。
/// 述語はログを出さない版（`find_confirmed_foreign_reference`）を呼び、veto の警告は応答側の
/// 判定で 1 回だけ出す。
fn second_stage_short_circuits(
    policy: &ReplyDraftPolicy<'_>,
    product_references: &[product_gate::ProductReference],
    question: &str,
) -> bool {
    match policy {
        ReplyDraftPolicy::Always => false,
        ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist, ..
        } => {
            // ログを出さない版を使う。veto の警告は応答側の判定で 1 回だけ出す。
            product_gate::find_confirmed_foreign_reference(
                product_references,
                question,
                response_allowlist,
            )
            .confirmed
            .is_some()
        }
    }
}

fn customer_reply_draft_fields(
    identification_question: Option<String>,
    reply_draft: Option<crate::llm::ReplyDraft>,
) -> (Option<String>, bool) {
    if let Some(question) = identification_question {
        return (Some(question), false);
    }
    let truncated = reply_draft.as_ref().is_some_and(|d| d.truncated);
    (reply_draft.map(|d| d.text), truncated)
}

/// `policy` と確定した `decision`・抽出モード・二段目ゲートが打ち切るかどうか
/// （`second_stage_short_circuits`）から、`Harness::draft_customer_reply` を呼ぶかどうかを決める
/// 純関数（Issue #78, #83）。`partial_answer_ok`（部分回答の可否）は Escalate の省略だけを緩める。
/// `evaluate` 本体から切り出してあるのは、`harness_for_test()` が
/// `knowledge: None` で構築されており `evaluate()` 自体を通すテストの土台が無いため
/// （design doc §4）。
pub fn should_draft_reply(
    policy: &ReplyDraftPolicy<'_>,
    decision: &decision::AnswerDecision,
    extraction_mode: extraction::ExtractionMode,
    second_stage_short_circuits: bool,
    partial_answer_ok: bool,
) -> bool {
    match policy {
        ReplyDraftPolicy::Always => !decision.is_product_unidentified(),
        ReplyDraftPolicy::SkipWhenUnused { .. } => {
            let is_allowed = matches!(decision, decision::AnswerDecision::Allowed { .. });
            let is_forced_escalation_by_extraction_failure =
                extraction_mode == extraction::ExtractionMode::LexiconFallback;
            // 部分回答（`partial_answer_ok`）が緩めるのは「Escalate のときは生成しない」だけ。
            // LexiconFallback（api.rs が判定によらず取次へ倒す）と二段目ゲートの打ち切り
            // （応答側が evaluate 結果を捨てる）による省略は、部分回答でも残す。
            !(is_forced_escalation_by_extraction_failure || second_stage_short_circuits)
                && (is_allowed || partial_answer_ok)
        }
    }
}

/// 下書きを生成するか・部分回答モードか、をまとめて決めた結果（design doc §3.1・§3.6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReplyDraftPlan {
    generate: bool,
    partial_answer_ok: bool,
}

pub(crate) fn classifier_window(
    already_escalated: bool,
    history: &[reply::ReplyHistoryTurn],
) -> Vec<String> {
    if already_escalated {
        Vec::new()
    } else {
        reply::customer_history_window(history).turns
    }
}

fn already_escalated_for_policy(policy: &ReplyDraftPolicy<'_>) -> bool {
    match policy {
        ReplyDraftPolicy::Always => false,
        ReplyDraftPolicy::SkipWhenUnused {
            already_escalated, ..
        } => *already_escalated,
    }
}

/// §10.2 の signal 誘導補助検索を行うかどうか。既知解決（KR）を載せた取次では、材料が KR の
/// 回答だけで補助検索の結果は使われないため行わない。
fn should_search_handoff_signals(
    decision: &decision::AnswerDecision,
    handoff_items: &[handoff_items::HandoffItem],
) -> bool {
    decision.known_resolution_id().is_none()
        && handoff_items::is_partial_answer_candidate(decision, handoff_items)
}

fn partial_answer_enabled_for_policy(policy: &ReplyDraftPolicy<'_>) -> bool {
    match policy {
        ReplyDraftPolicy::Always => true,
        ReplyDraftPolicy::SkipWhenUnused {
            partial_answer_enabled,
            ..
        } => *partial_answer_enabled,
    }
}

fn audit_node_ids(
    schema: &str,
    decision: &decision::AnswerDecision,
    manual_ids: Vec<String>,
    case_id: &str,
    related_case_ids: &[&str],
) -> (Vec<String>, Vec<String>) {
    let mut retrieved = manual_ids;
    retrieved.push(knowledge::harness_node_id(schema, "support_case", case_id));
    retrieved.extend(
        related_case_ids
            .iter()
            .map(|id| knowledge::harness_node_id(schema, "support_case", id)),
    );
    let mut governing = Vec::new();
    if let Some(kr_id) = decision.known_resolution_id() {
        retrieved.push(knowledge::harness_node_id(schema, "KnownResolution", kr_id));
        governing.push(kr_id.to_string());
    }
    (governing, retrieved)
}

fn decide_signals_for_policy<'a>(
    policy: &ReplyDraftPolicy<'_>,
    signals: &'a signal::SignalSet,
    accumulated: &'a signal::SignalSet,
) -> (&'a signal::SignalSet, DecisionBasis) {
    if already_escalated_for_policy(policy) {
        (signals, DecisionBasis::TurnOnly)
    } else {
        (accumulated, DecisionBasis::Accumulated)
    }
}

fn append_turn_only_suffix(label: String, basis: DecisionBasis) -> String {
    if matches!(basis, DecisionBasis::TurnOnly) {
        format!("{label}:turn_only")
    } else {
        label
    }
}

/// design doc §3.1「見送りの記録」。第1・2層の Escalate で部分回答を見送ったとき、満たさなかった
/// 条件を info で 1 行出す。第3層・Allowed・見送っていないターンでは何も出さない。発話本文は
/// 引数に取らない。`evaluate()` とテストが同じ関数を呼ぶための切り出し（`plan_reply_draft` と同様）。
#[allow(clippy::too_many_arguments)]
fn record_partial_answer_skip(
    request_id: &str,
    case_id: &str,
    decision: &decision::AnswerDecision,
    handoff_items: &[handoff_items::HandoffItem],
    best_manual_score: Option<f32>,
    thresholds: &decision::Thresholds,
    policy: &ReplyDraftPolicy<'_>,
    draft_generation_enabled: bool,
) {
    if let Some(reason) = handoff_items::partial_answer_skip_reason(
        decision,
        handoff_items,
        best_manual_score,
        thresholds,
        partial_answer_enabled_for_policy(policy),
        draft_generation_enabled,
    ) {
        let message = match reason {
            handoff_items::PartialAnswerSkipReason::HearingDeclared => {
                "partial-answer draft was not attempted for a layer-1/2 escalate because the \
                 matched rule declares a hearing contract; whether this turn becomes a \
                 Clarify or stays an Escalate is decided afterward by api.rs via Jev's \
                 has_enough_info judgment, so it cannot be assumed to end up on the \
                 acknowledgement-text path. The customer utterance is not logged"
            }
            handoff_items::PartialAnswerSkipReason::NoHandoffItems
            | handoff_items::PartialAnswerSkipReason::InsufficientRelevance
            | handoff_items::PartialAnswerSkipReason::PartialAnswerDisabled
            | handoff_items::PartialAnswerSkipReason::DraftGenerationDisabled => {
                "partial-answer draft was not attempted for a layer-1/2 escalate; the reply \
                 uses the acknowledgement text (/api/reply) or a handoff-only draft (MCP \
                 Always policy). The customer utterance is not logged"
            }
        };
        tracing::info!(
            request_id = %request_id,
            case_id = %case_id,
            best_manual_score = ?best_manual_score,
            low_threshold = thresholds.low,
            reason = ?reason,
            "{message}"
        );
    }
}

fn is_partial_answer_draft(partial_answer_ok: bool, customer_reply_draft: Option<&str>) -> bool {
    partial_answer_ok && customer_reply_draft.is_some()
}

#[allow(clippy::too_many_arguments)]
fn plan_reply_draft(
    policy: &ReplyDraftPolicy<'_>,
    decision: &decision::AnswerDecision,
    handoff_items: &[handoff_items::HandoffItem],
    extraction_mode: extraction::ExtractionMode,
    second_stage_short_circuits: bool,
    best_manual_score: Option<f32>,
    thresholds: &decision::Thresholds,
    draft_generation_enabled: bool,
) -> ReplyDraftPlan {
    let partial_answer_ok = handoff_items::can_draft_partial_answer(
        decision,
        handoff_items,
        best_manual_score,
        thresholds,
        partial_answer_enabled_for_policy(policy),
        draft_generation_enabled,
    );
    let generate = should_draft_reply(
        policy,
        decision,
        extraction_mode,
        second_stage_short_circuits,
        partial_answer_ok,
    );
    ReplyDraftPlan {
        generate,
        partial_answer_ok,
    }
}

pub fn suppressed_ack_rule_ids(
    decision: &decision::AnswerDecision,
    rules: &[rules::EscalationRule],
    signals: &signal::SignalSet,
) -> Option<Vec<String>> {
    if !matches!(
        decision,
        decision::AnswerDecision::Escalate { layer: 1, .. }
    ) {
        return None;
    }
    let matched = rules::matching_layer1_rules(rules, signals);
    if matched.len() < 2 || !matched.iter().any(|rule| rule.customer_ack.is_some()) {
        return None;
    }
    let mut ids: Vec<String> = matched.into_iter().map(|rule| rule.id.clone()).collect();
    ids.sort();
    Some(ids)
}

impl Harness {
    pub fn build(
        config: &AppConfig,
        client: Arc<VegapunkClient>,
        config_dir: &Path,
    ) -> Result<Self> {
        anyhow::ensure!(
            config
                .projects
                .iter()
                .all(|p| p.schema != knowledge::ACTOR_SCHEMA),
            "invalid project schema: reserved for the Google actor allowlist"
        );
        anyhow::ensure!(
            config
                .projects
                .iter()
                .all(|p| p.schema != crate::agent::AGENT_SCHEMA),
            "invalid project schema: reserved for the agent registry"
        );
        let resolve_path = |p: &str| {
            let path = Path::new(p);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                config_dir.join(path)
            }
        };
        let lexicon = Arc::new(signal::LexiconNormalizer::from_path(&resolve_path(
            &config.harness.signal_lexicon_path,
        ))?);
        // LLM signal 抽出（S1-11 改訂）。`enabled = true` かつ鍵が解決できない場合は
        // `from_config` が Err を返し、ここで起動が fail closed する。
        let anthropic_client = crate::llm::AnthropicClient::from_config(&config.llm)
            .context("configure llm signal extraction client")?;
        // 返信文下書き（デモ用）は同じクライアントを使い回す。`customer_reply_draft_enabled`
        // が true でも `[llm] enabled = false` なら client が無いので、下書きは黙って出ない
        // （signal 抽出が lexicon 単独へフォールバックするのと同じ degrade。起動は止めない）。
        let reply_drafter = if config.harness.customer_reply_draft_enabled {
            // max_tokens = 0 は API エラーになるだけで、毎回 warn + null という分かりにくい
            // 壊れ方をする。設定ミスは起動時に気づける形で弾く。
            anyhow::ensure!(
                config.harness.customer_reply_draft_max_tokens > 0,
                "harness.customer_reply_draft_max_tokens must be greater than 0 when \
                 customer_reply_draft_enabled = true (got 0; every draft would fail at the API \
                 and silently return null)"
            );
            if anthropic_client.is_none() {
                tracing::warn!(
                    "harness.customer_reply_draft_enabled = true ですが [llm] enabled = false の\
                     ため下書きは生成されません（customer_reply_draft は常に null になります）"
                );
            }
            anthropic_client.clone()
        } else {
            None
        };
        let kr_applicability = anthropic_client.clone().map(|client| {
            Arc::new(kr_applicability::AnthropicKrApplicability::new(client))
                as Arc<dyn kr_applicability::JudgeKrApplicability>
        });
        let llm_classifier: Option<Arc<dyn extraction::ClassifyLlm>> =
            anthropic_client.clone().map(|client| {
                Arc::new(extraction::AnthropicSignalClassifier::new(
                    client,
                    lexicon.vocabulary_for_prompt(),
                )) as Arc<dyn extraction::ClassifyLlm>
            });
        let extractor: Arc<dyn extraction::AsyncSignalExtractor> = Arc::new(
            extraction::HybridExtractor::new(lexicon.clone(), llm_classifier),
        );
        // 製品参照抽出（Issue #52: signals 抽出から分離した独立コンポーネント）。同じ
        // AnthropicClient を使い回す（signal 抽出・返信文下書きと同じ「クライアントは共有し、
        // 呼び出しごとに system prompt を分ける」設計）。`enabled = false` なら signals と
        // 同じく `None` になり、evaluate は製品参照抽出を試みず常に空配列を返す。
        let product_reference_classifier: Option<Arc<dyn extraction::ClassifyProductReferences>> =
            anthropic_client.map(|client| {
                Arc::new(extraction::AnthropicProductReferenceClassifier::new(client))
                    as Arc<dyn extraction::ClassifyProductReferences>
            });
        let product_reference_extractor =
            extraction::ProductReferenceExtractor::new(product_reference_classifier);
        // 材料 corpus ローダは 1 インスタンスを ManualStore と evaluate で共有し、
        // manual_corpus の TTL キャッシュを read 経路・評価経路の双方で使い回す。
        let corpus = Arc::new(crate::corpus::CorpusLoader::new(client.clone()));
        // Jev（Issue #56 shadow クライアント、Issue #58 で、ヒアリング契約
        // `product_and_symptom` を宣言した第1層ルールの聞き返し判定にのみ接続）。
        // `enabled = false` なら `from_config` が `Ok(None)` を返す。`enabled = true` で
        // 鍵が解決できない場合は起動時 fail closed する（`anthropic_client` と同じ規律）。
        let jev_client = crate::jev::JevClient::from_config(&config.jev, config_dir)
            .context("configure jev client")?;
        let out_of_scope_referral = match &config.harness.out_of_scope_referral_text {
            Some(text) => {
                let trimmed = text.trim();
                anyhow::ensure!(
                    !trimmed.is_empty(),
                    "harness.out_of_scope_referral_text is blank; remove the key to append no \
                     referral, or write the sentence for this window"
                );
                Some(trimmed.to_string())
            }
            None => None,
        };
        Ok(Self {
            authenticator: authn::Authenticator::new(
                config.projects.iter().map(|p| p.schema.clone()).collect(),
            ),
            normalizer: lexicon.clone(),
            lexicon,
            extractor,
            product_reference_extractor,
            ng: egress::NgDictionary::from_path(&resolve_path(&config.harness.ng_dictionary_path))?,
            worm: Arc::new(audit::WormAuditLog::open(&resolve_path(
                &config.harness.audit_log_path,
            ))?),
            knowledge: Some(knowledge::KnowledgeStore::new(client.clone())),
            thresholds: (&config.harness.thresholds).into(),
            grading: (&config.harness.grading).into(),
            queue_path: resolve_path(&config.harness.search_improvement_queue_path),
            grade_lock: tokio::sync::Mutex::new(()),
            manual: Some(crate::manual::retrieval::ManualStore::new(
                client.clone(),
                corpus.clone(),
                config.harness.manual_scoring_v2_enabled,
            )),
            corpus: Some(corpus),
            default_route: config.harness.default_escalation_route.clone(),
            vector_route_enabled: config.harness.vector_route_enabled,
            reply_drafter,
            reply_draft_max_tokens: config.harness.customer_reply_draft_max_tokens,
            product_gate: Some(
                product_gate::ProductGate::new(client)
                    .with_out_of_scope_referral(out_of_scope_referral),
            ),
            jev_client,
            kr_applicability,
            excluded_known_resolution_ids: config.harness.excluded_known_resolution_ids.clone(),
            warned_unmatched_excluded_ids: Default::default(),
        })
    }

    fn stakes_input_for_turn(
        &self,
        domains: &[rules::ProhibitedDomain],
        accumulated: &signal::SignalSet,
        question: &str,
    ) -> decision::StakesInput {
        let mandatory_domains: Vec<rules::ProhibitedDomain> = domains
            .iter()
            .filter(|d| d.binding == rules::Binding::Mandatory)
            .cloned()
            .collect();
        decision::StakesInput {
            mandatory_domain_near: rules::match_layer2(&mandatory_domains, accumulated, question)
                .is_some(),
            ng_near_hit: self.ng.near_hit(question),
            hazard_signal_count: accumulated
                .iter()
                .filter(|s| self.lexicon.class_of(s) == Some(signal::SignalClass::Hazard))
                .count(),
        }
    }

    fn knowledge(&self) -> Result<&knowledge::KnowledgeStore> {
        self.knowledge
            .as_ref()
            .ok_or_else(|| anyhow!("knowledge store is not configured"))
    }

    fn corpus(&self) -> Result<&crate::corpus::CorpusLoader> {
        self.corpus
            .as_deref()
            .ok_or_else(|| anyhow!("corpus loader is not configured"))
    }

    fn product_gate(&self) -> Result<&product_gate::ProductGate> {
        self.product_gate
            .as_ref()
            .ok_or_else(|| anyhow!("product gate is not configured"))
    }

    /// 取扱製品 allowlist（Issue #28 design doc §2）。schema 単位に TTL 10 分でキャッシュされる。
    /// 質問側ゲート（`api.rs`）・材料選別・プロンプト注入・応答側ゲートの共通入口。
    pub async fn product_allowlist(
        &self,
        schema: &str,
    ) -> Result<Arc<product_gate::ProductAllowlist>> {
        self.product_gate()?.allowlist(schema).await
    }

    pub(crate) async fn registered_companies(
        &self,
        schema: &str,
    ) -> Arc<Vec<name_confirmation::company::RegisteredCompany>> {
        let Some(gate) = self.product_gate.as_ref() else {
            return Arc::default();
        };
        match gate.companies(schema).await {
            Ok(companies) => companies,
            Err(err) => {
                tracing::warn!(
                    schema,
                    error = ?err,
                    "failed to read company names; confirming names without company names"
                );
                Arc::default()
            }
        }
    }

    /// tool handler から材料ストアへアクセスするための入口（判定は持たない）。
    pub fn store(&self) -> Result<&knowledge::KnowledgeStore> {
        self.knowledge()
    }

    /// support_case の会話状態（会話フロー v1.1）を読む。case 未存在は全既定値として扱う
    /// （エラーにしない。新規会話・古い case（この 4 属性を持たない）の両方が該当する）。
    pub async fn load_conv_state(
        &self,
        ctx: &RequestContext,
        case_id: &str,
    ) -> Result<CaseConvState> {
        Ok(conv_state_from_attrs(
            &self.load_case_attributes(ctx, case_id).await?,
        ))
    }

    pub(crate) async fn load_case_attributes(
        &self,
        ctx: &RequestContext,
        case_id: &str,
    ) -> Result<std::collections::HashMap<String, String>> {
        Ok(self
            .knowledge()?
            .load_case(&ctx.schema, case_id)
            .await?
            .unwrap_or_default())
    }

    /// support_case の会話状態を保存する。read-merge-write で既存属性（`question` 等）を保ち、
    /// 会話状態 4 属性だけを上書きしたうえで全属性を明示再送する（vegapunk 0.2.0 の
    /// `UpsertNodes` は全置換のため、部分送信は既存属性を消す。`backfill_concept_keys` と
    /// 同じ流儀）。
    ///
    /// **契約: 呼び出し側は case が既に存在する状態でだけ呼ぶこと。** `evaluate()` は冒頭で
    /// case 属性を読み、末尾で全属性を再送する（新規 case ならその時点で `record` 済み）。この
    /// 順序を守らずに case 未作成のタイミングで本メソッドを呼ぶと、[`require_existing_case_attrs`]
    /// が `Err` にする（Warning 2 の回帰防止）。
    ///
    /// **契約（lost update）: 本メソッドは `evaluate()` と並行に、または `evaluate()` の実行中に
    /// 呼んではならない。必ず `evaluate()` が完了した後に呼ぶこと。** `evaluate()` は関数冒頭で
    /// 読んだ case 属性のスナップショットを保持したまま vegapunk 検索・LLM 抽出を挟み、最後に
    /// **全属性を再送**する（read-merge-write の「read」が古いまま「write」される）。
    /// `evaluate()` の実行中に本メソッドが割り込むと、本メソッドが書いた会話状態 4 属性を、
    /// 後から確定する `evaluate()` の書き込みが古いスナップショットで上書きし、会話状態が
    /// 消える（逆順・非重複なら問題ない）。呼び出し側（Part B のオーケストレーション）はこの
    /// 順序を守ること。
    /// 黙って `unwrap_or_default()` していた旧実装は、case が無いと会話状態 4 属性だけを持つ
    /// `case_id` 属性なしの support_case ノードを書いていた。このノードは `case_id eq` で
    /// 検索する `knowledge::load_case` にも、`attrs.get("case_id")?` で filter_map する
    /// `load_cases` にも二度と見えなくなり、会話状態が保存されたつもりで毎ターン既定値へ戻る
    /// （聞き返しの 3 ターン上限が機能しなくなる）。加えて schema 上 `case_id` は
    /// required（`schema/cs-support.yml`）であり、無属性ノードはスキーマ違反でもある。
    /// **なので握りつぶさず fail closed する。**
    pub async fn save_conv_state(
        &self,
        ctx: &RequestContext,
        case_id: &str,
        state: &CaseConvState,
    ) -> Result<()> {
        let knowledge = self.knowledge()?;
        let existing = knowledge.load_case(&ctx.schema, case_id).await?;
        let existing = require_existing_case_attrs(existing, case_id, &ctx.schema)?;
        let merged = merge_conv_state_attributes(&existing, state);
        knowledge
            .record(
                &ctx.schema,
                "support_case",
                case_id,
                merged.into_iter().collect(),
            )
            .await
    }

    /// 監査イベントの共通入口。ctx 由来の provenance フィールドをここで一元的に埋める。
    pub async fn audit(
        &self,
        ctx: &RequestContext,
        decision: impl Into<String>,
        route: Option<String>,
        governing_norm_ids: Vec<String>,
    ) -> Result<String> {
        self.audit_with_nodes(ctx, decision, route, governing_norm_ids, Vec::new(), None)
            .await
    }

    /// 監査イベントの入口（retrieved_node_ids・extraction_mode を additive に受け取る版）。
    /// WORM の同期ファイル書き込み（hash chain のため直列）は spawn_blocking で
    /// async ワーカーから隔離する（tool handler をブロックしない）。
    ///
    /// `extraction_mode`: 今ターンの signal 抽出がどの経路を通ったか。抽出を行わない
    /// tool（resolve_product / get_section / get_product / search_past_cases /
    /// legacy search_manual 等）は `None` を渡す（WORM には `"not_applicable"` と記録
    /// される、`extraction::audit_extraction_mode` 参照）。抽出を伴う経路（evaluate、
    /// signal 抽出統一後の search_manual / search_known_resolutions）は `Some(mode)`
    /// を渡す。
    pub async fn audit_with_nodes(
        &self,
        ctx: &RequestContext,
        decision: impl Into<String>,
        route: Option<String>,
        governing_norm_ids: Vec<String>,
        retrieved_node_ids: Vec<String>,
        extraction_mode: Option<extraction::ExtractionMode>,
    ) -> Result<String> {
        let draft = audit::AuditDraft {
            request_id: ctx.request_id.clone(),
            schema: ctx.schema.clone(),
            actor: ctx.actor.sub.clone(),
            actor_email: ctx.actor.email.clone(),
            used_scope: ctx.scope.clone(),
            retrieved_node_ids,
            decision: decision.into(),
            route,
            governing_norm_ids,
            extraction_mode: extraction::audit_extraction_mode(extraction_mode),
            jev_has_enough_info: None,
        };
        let worm = self.worm.clone();
        tokio::task::spawn_blocking(move || worm.append(draft))
            .await
            .context("join audit write task")?
    }

    /// Issue #58: ヒアリング契約 `product_and_symptom` を宣言した第1層ルールの聞き返し判定に
    /// Jev の `has_enough_info` を使ったターンのみ、
    /// `evaluate()` が既に書いた通常の監査行（`allowed:*` / `escalate:*`）に加えて、この判定
    /// 固有の監査行を追記する。`audit_with_nodes`（多数の呼び出し元を持つ共通メソッド）の
    /// シグネチャは変更しない方針のため、専用の薄いメソッドとして分離する。
    ///
    /// `decision` は `"jev_hearing:clarify"` / `"jev_hearing:escalate"` のような grep しやすい
    /// ラベルを渡すこと（呼び出し元 `api.rs::reply_handler` 参照）。
    ///
    /// この監査書き込みの失敗は reply_handler 全体を失敗させない（`record_out_of_scope_case` と
    /// 同じ「応答継続を優先する」設計判断）。ただし失敗を握りつぶさず `tracing::warn!` に残す
    /// （運用者が「この聞き返し判定に監査記録が無い」ことを事後に追えるようにするため）。
    pub async fn record_jev_hearing_decision(
        &self,
        ctx: &RequestContext,
        decision: impl Into<String>,
        jev_has_enough_info: f64,
    ) {
        let decision = decision.into();
        let draft = audit::AuditDraft {
            request_id: ctx.request_id.clone(),
            schema: ctx.schema.clone(),
            actor: ctx.actor.sub.clone(),
            actor_email: ctx.actor.email.clone(),
            used_scope: ctx.scope.clone(),
            retrieved_node_ids: Vec::new(),
            decision: decision.clone(),
            route: None,
            governing_norm_ids: Vec::new(),
            extraction_mode: extraction::audit_extraction_mode(None),
            jev_has_enough_info: Some(jev_has_enough_info),
        };
        let worm = self.worm.clone();
        match tokio::task::spawn_blocking(move || worm.append(draft)).await {
            Ok(Ok(_event_id)) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    error = ?err,
                    request_id = %ctx.request_id,
                    schema = %ctx.schema,
                    decision = %decision,
                    "failed to append jev hearing audit event; the reply itself was not \
                     affected, but this turn's jev_has_enough_info has NO audit record. If this \
                     failure originated in the WORM audit write step (see error field), the \
                     in-process WORM audit log is now poisoned and every subsequent audit append \
                     (all decisions, not just jev hearing) will be refused until the process \
                     restarts"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = ?err,
                    request_id = %ctx.request_id,
                    schema = %ctx.schema,
                    decision = %decision,
                    "jev hearing audit write task panicked or was cancelled; the reply itself \
                     was not affected, but this turn's jev_has_enough_info has NO audit record"
                );
            }
        }
    }

    /// Issue #61 design doc §2.1〜§2.3: 製品切り替えの検知に必要な case の属性
    /// （`product_models` と `end_user_id`）だけを 1 回の読み取りで得る（read-only。書き込みは
    /// 行わない）。case 未存在・属性未設定のいずれも空文字として扱う
    /// （`product_models` の空は design doc §2.1「まだ確定した型番が無い」）。
    pub async fn load_case_switch_context(
        &self,
        ctx: &RequestContext,
        case_id: &str,
    ) -> Result<CaseSwitchContext> {
        let attrs = self.knowledge()?.load_case(&ctx.schema, case_id).await?;
        let attr = |key: &str| {
            attrs
                .as_ref()
                .and_then(|a| a.get(key).cloned())
                .unwrap_or_default()
        };
        Ok(CaseSwitchContext {
            product_models: attr("product_models"),
            end_user_id: attr("end_user_id"),
        })
    }

    /// Issue #61 design doc §2.3 手順1・4: 製品切り替えが検知されたターンに、新しく作られた
    /// case（`new_case_id`。`evaluate()` が `UnknownCaseIdPolicy` とは無関係に `case_id: None`
    /// で呼ばれたときに作る新規 case）へ `previous_case_id` 属性を書き戻し（read-merge-write）、
    /// 切り替えの監査イベントを 1 件記録する。呼び出し元（`api.rs::reply_handler`）は
    /// `evaluate()` が新 case を作って返した**後**に呼ぶこと（`new_case_id` が存在することを
    /// 前提にする）。
    ///
    /// 書き込み・監査のいずれかが失敗しても応答自体は失敗させない（`record_out_of_scope_case`
    /// と同じ「ターン欠落より応答継続を優先する」設計判断）。失敗は握りつぶさず
    /// `tracing::error!` に残す。
    ///
    /// 発話本文は記録しない（design doc §2.3 手順4）。監査には旧 case_id・新 case_id・理由
    /// （`product_switch`）・旧 case の `product_models`・今ターンの `Matched` 型番だけを積む
    /// （`message` / `question` はこのメソッドの引数に無く、渡す経路自体が存在しない）。
    pub async fn record_case_switch(
        &self,
        ctx: &RequestContext,
        previous_case_id: &str,
        new_case_id: &str,
        previous_product_models: &str,
        matched_models: &[String],
    ) {
        // 属性書き込みと監査は独立に試行する（片方の失敗でもう片方を飛ばさない）。
        // 書き込み失敗時も「切り替えが起きた」事実は監査に残す必要がある。
        if let Err(err) = self
            .write_previous_case_id(ctx, previous_case_id, new_case_id)
            .await
        {
            tracing::error!(
                error = ?err,
                request_id = %ctx.request_id,
                schema = %ctx.schema,
                previous_case_id,
                new_case_id,
                "failed to write the previous_case_id attribute for a case switch; the customer \
                 still received a response under the new case_id, but the new case has no link \
                 to the old one — investigate vegapunk/knowledge connectivity (the audit event \
                 is attempted independently)"
            );
        }
        let fields = case_switch_audit_fields(
            &ctx.schema,
            previous_case_id,
            new_case_id,
            previous_product_models,
            matched_models,
        );
        if let Err(err) = self
            .audit_with_nodes(
                ctx,
                fields.decision,
                None,
                fields.governing_norm_ids,
                fields.retrieved_node_ids,
                None,
            )
            .await
        {
            tracing::error!(
                error = ?err,
                request_id = %ctx.request_id,
                schema = %ctx.schema,
                previous_case_id,
                new_case_id,
                "failed to append the case switch audit event; the customer still received a \
                 response, but this switch has NO audit record. If this failure originated in \
                 the WORM audit write step (see error field), the in-process WORM audit log is \
                 now poisoned and every subsequent audit append will be refused until the \
                 process restarts"
            );
        }
    }

    /// 新 case（`new_case_id`）のみへ `previous_case_id` を read-merge-write する。旧 case には
    /// 一切書き込まない（design doc §4）。
    async fn write_previous_case_id(
        &self,
        ctx: &RequestContext,
        previous_case_id: &str,
        new_case_id: &str,
    ) -> Result<()> {
        let knowledge = self.knowledge()?;
        let existing = knowledge
            .load_case(&ctx.schema, new_case_id)
            .await?
            .ok_or_else(|| {
                anyhow!(
                    "record_case_switch: new case {new_case_id} not found in schema {}; \
                     evaluate() must create the case before this method is called",
                    ctx.schema
                )
            })?;
        let merged = merge_case_switch_attributes(&existing, previous_case_id);
        knowledge
            .record(
                &ctx.schema,
                "support_case",
                new_case_id,
                merged.into_iter().collect(),
            )
            .await?;
        Ok(())
    }

    /// record_answer_outcome の本体（遵守事項 3）。attempt の存在検証 → outcome の
    /// write-once 強制 → outcome 記録 → KR 紐づけ（サーバ記録）があれば grade 更新、を
    /// grade_lock の同一クリティカルセクションで行う（重複加算・TOCTOU を封鎖）。
    /// 戻り値: (格付けが変わった場合の新 grade, 対象 KR id)。
    pub async fn record_answer_outcome(
        &self,
        ctx: &RequestContext,
        attempt_id: &str,
        outcome: grading::AnswerOutcome,
        note: Option<&str>,
    ) -> Result<(Option<rules::Grade>, Option<String>)> {
        // プロセス内直列化（backend atomic は TODO）。ただし正しさはロックに依存しない:
        // カウントは attempt 群からの再計算（導出）なので、再送・部分失敗のどこから
        // やり直しても同じ結果になる（増分方式の多重加算・欠落の両方が構造的に消える）。
        let _guard = self.grade_lock.lock().await;
        let store = self.knowledge()?;
        let attempt = store
            .load_attempt(&ctx.schema, attempt_id)
            .await?
            .ok_or_else(|| anyhow!("unknown attempt_id: {attempt_id}"))?;
        // KR 紐づけはサーバ記録（attempt.known_resolution_id）のみを使う
        let kr_id = attempt
            .get("known_resolution_id")
            .filter(|kr_id| !kr_id.is_empty())
            .cloned();
        // outcome は write-once。同一 outcome の再送のみ冪等に受理する
        // （部分失敗後の再開経路。導出方式なので再計算しても増えない）。
        if let Some(recorded) = attempt.get("outcome").filter(|o| !o.is_empty()) {
            if recorded != outcome.as_str() {
                return Err(anyhow!(
                    "outcome {recorded} is already recorded for attempt {attempt_id}; \
                     outcomes are write-once"
                ));
            }
        } else {
            // read-merge-write: 既存属性（draft / case_id / known_resolution_id 等）を
            // ベースに outcome を重ねて全属性を再送する（全属性置換セマンティクスでも安全）。
            let merged = merge_outcome_attributes(&attempt, attempt_id, outcome, &ctx.actor, note);
            store
                .record(
                    &ctx.schema,
                    "answer_attempt",
                    attempt_id,
                    merged.into_iter().collect(),
                )
                .await?;
        }
        let new_grade = match &kr_id {
            Some(kr_id) => self.recompute_grade(ctx, kr_id).await?,
            None => None,
        };
        Ok((new_grade, kr_id))
    }

    /// KR の承認/却下カウント・承認者集合を attempt 群から導出し直し、regrade 純関数で
    /// 昇格・降格を判定して永続化する。格付けが変わった場合のみ Some を返す。
    /// 導出＝再計算なので何度呼んでも同じ結果（冪等）。呼び出し元が grade_lock を保持していること。
    async fn recompute_grade(
        &self,
        ctx: &RequestContext,
        kr_id: &str,
    ) -> Result<Option<rules::Grade>> {
        let store = self.knowledge()?;
        let resolutions = store.load_known_resolutions(&ctx.schema).await?;
        let kr = resolutions
            .iter()
            .find(|kr| kr.id == kr_id)
            .ok_or_else(|| anyhow!("known_resolution not found: {kr_id} (check the id; the record may also have been skipped as invalid at load, see the load warn)"))?;
        let attempts = store.load_attempts_for_kr(&ctx.schema, kr_id).await?;
        let counts = grading::derive_outcome_counts(&attempts);
        // 旧形式 actor は名寄せ不能なため昇格判定の母集団から外している（grading.rs）。
        // 除外が無音だと「承認は積んだのに昇格しない」理由を運用者が辿れないので、
        // 除外が起きた回だけ kr_id と件数を残す。
        if counts.legacy_excluded_count > 0 {
            tracing::warn!(
                kr_id = %kr_id,
                schema = %ctx.schema,
                legacy_excluded_approvers = counts.legacy_excluded_count,
                approver_count = counts.approver_count,
                approver_set_len = counts.approver_set.len(),
                promote_approvers = self.grading.promote_approvers,
                "legacy google:{{email}} approvers are excluded from approver diversity; \
                 promotion may be blocked. approver_set is persisted in full; only the \
                 diversity count is reduced."
            );
        }
        let regraded = grading::regrade(
            kr.grade,
            counts.approval_count,
            counts.rejection_count,
            counts.approver_count,
            &self.grading,
        );
        // 永続化には除外前の全承認者を渡す。除外後の集合を書き戻すと、cutover 前に
        // 記録済みの承認者が次の outcome 記録で静かに消える（W2）。
        store
            .update_known_resolution_grade(
                &ctx.schema,
                kr_id,
                counts.approval_count,
                counts.rejection_count,
                &counts.approver_set,
                regraded,
            )
            .await?;
        Ok((regraded != kr.grade).then_some(regraded))
    }

    /// add_known_resolution の admission 判定（S1-5 / GMR の進化の入口）。
    /// 役割・語彙・NG 語のガードをここで一元化し、通過時は signal 集合を返す。
    pub fn admit_known_resolution(
        &self,
        ctx: &RequestContext,
        signals: &[String],
        answer: &str,
        rationale_text: Option<&str>,
        manual_section_keys: &[String],
    ) -> Result<signal::SignalSet> {
        // authoritative の担い手のみ（supervisor / admin）
        if !ctx.actor.role.can_register_known_resolution() {
            anyhow::bail!(
                "permission_denied: add_known_resolution requires supervisor or admin role"
            );
        }
        if answer.trim().is_empty() {
            anyhow::bail!("invalid answer: empty");
        }
        let answer_chars = answer.chars().count();
        if answer_chars > reply::MAX_EXCERPT_CHARS {
            anyhow::bail!(
                "invalid answer: exceeds {} characters (got {answer_chars})",
                reply::MAX_EXCERPT_CHARS
            );
        }
        // legacy schema (sivira) には Rationale ノード型が無いため、rationale_text を
        // サイレントに落とすのではなく admission 側で拒否する（build 側は無視するだけになる）。
        if ctx.manual_schema == crate::config::ManualSchemaKind::LegacySection
            && rationale_text.is_some()
        {
            anyhow::bail!("rationale_text is not supported on legacy schemas");
        }
        // 監査可能性: KR は最低 1 つの根拠アンカー（BASED_ON/BECAUSE の結線元）を持つこと。
        // manual_section_keys が空で、かつ rationale_text も無い KR は traceable evidence を
        // 一切持たないため拒否する（legacy は rationale_text 不可なので実質 section 必須）。
        if manual_section_keys.is_empty() && rationale_text.is_none() {
            anyhow::bail!(
                "known resolution requires at least one evidence anchor: \
                 provide manual_section_keys and/or rationale_text"
            );
        }
        // 語彙外 signal は照合不能なので拒否
        if signals.is_empty() {
            anyhow::bail!("signals must not be empty");
        }
        let mut set = signal::SignalSet::new();
        for value in signals {
            let sig = signal::Signal::new(value);
            if self.lexicon.class_of(&sig).is_none() {
                anyhow::bail!("unknown signal (not in vocabulary): {value}");
            }
            set.insert(sig);
        }
        // egress を通らない回答文は知識として登録させない（登録しても emit 時に必ず
        // block / abstain される＝危険なだけの知識になるため、入口で一貫して拒否する）。
        // binding は build_known_resolution_graph が advisory 固定で書く（mandatory は自動で書けない）。
        match egress::egress_gate(
            answer,
            &egress::EmitContext {
                channel: egress::EmitChannel::Operator,
            },
            &self.ng,
        ) {
            egress::EgressVerdict::Block { term } => {
                anyhow::bail!("answer contains blocked term: {term}")
            }
            egress::EgressVerdict::Abstain { term } => {
                anyhow::bail!(
                    "answer contains implied-efficacy term: {term}; \
                     rephrase the answer so it passes the egress gate before registering"
                )
            }
            egress::EgressVerdict::Pass => {}
        }
        Ok(set)
    }

    /// 第1・2層ルールが参照する signal が語彙に存在することを検証する（fail closed）。
    ///
    /// `verify_deploy` バイナリ（Issue #40 のデプロイ後スモーク CLI）は `cs_support_mcp` を
    /// 外部クレートとして `use` する別クレート（`server/Cargo.toml` の `[[bin]]`）であり、
    /// `pub(crate)` は定義クレート内でのみ可視なため別クレートからは呼べない。crate 境界を
    /// 越えて再利用するため `pub` にする。
    pub fn validate_rule_vocabulary(
        &self,
        rules: &[rules::EscalationRule],
        domains: &[rules::ProhibitedDomain],
    ) -> Result<()> {
        for rule in rules {
            for sig in &rule.condition {
                if self.lexicon.class_of(sig).is_none() {
                    return Err(anyhow!(
                        "escalation_rule {} references a signal not in the vocabulary: {}",
                        rule.id,
                        sig.as_str()
                    ));
                }
            }
        }
        for domain in domains {
            for sig in &domain.domain_signals {
                if self.lexicon.class_of(sig).is_none() {
                    return Err(anyhow!(
                        "prohibited_domain {} references a signal not in the vocabulary: {}",
                        domain.id,
                        sig.as_str()
                    ));
                }
            }
        }
        Ok(())
    }

    /// Starts a request for an authorized actor in the requested project.
    ///
    /// # Errors
    /// Returns an error when the actor has no grant for the project.
    pub fn begin(
        &self,
        actor: &authn::Actor,
        project_schema: &str,
        project_manual_schema: crate::config::ManualSchemaKind,
    ) -> Result<RequestContext> {
        let access = scope::resolve_scope(actor, project_schema)?;
        Ok(RequestContext {
            schema: access.enforced_schema().to_string(),
            actor: actor.clone(),
            scope: access,
            request_id: uuid::Uuid::new_v4().to_string(),
            manual_schema: project_manual_schema,
        })
    }

    pub(crate) fn begin_service(
        &self,
        principal: authn::ServicePrincipal,
        schema: &str,
        manual_schema: crate::config::ManualSchemaKind,
    ) -> Result<RequestContext> {
        self.begin(
            &self.authenticator.service_actor(principal),
            schema,
            manual_schema,
        )
    }

    /// design doc `2026-10-07-partial-answer-with-handoff-design.md` §10.2: 取り次ぐ項目の signal
    /// ごとに、lexicon の語彙（description + surface_forms）を検索語にした補助検索を
    /// `manual_search_hits` で行い、signal と検索結果の組を signal の順（`SignalSet` の順）で返す。
    /// 検索の失敗はここでは握りつぶさず `Err` のまま返し、畳み込み
    /// （`supplementary_search::fold_signal_search_results`）が warn して続行する。lexicon に
    /// signal 自体が未登録、または description/surface_forms が両方空の場合（実運用では起きない
    /// はずだが起きても質問文検索の結果だけで続行する。design doc §10.4）は、その signal を
    /// warn して飛ばす。
    #[allow(clippy::too_many_arguments)]
    async fn search_handoff_signals(
        &self,
        ctx: &RequestContext,
        handoff_items: &[handoff_items::HandoffItem],
        accumulated: &signal::SignalSet,
        product_key: Option<&str>,
        manual_corpus: Option<&crate::proto::graphrag::GetGraphSnapshotResponse>,
        live_snapshot: &crate::proto::graphrag::GetGraphSnapshotResponse,
        tools: &ToolService,
    ) -> Vec<(signal::Signal, supplementary_search::SignalSearchResult)> {
        let handoff_signals: signal::SignalSet = handoff_items
            .iter()
            .flat_map(|item| item.signals.iter().cloned())
            .collect();
        let mut results = Vec::new();
        for signal in handoff_signals {
            let Some(term) = self.lexicon.supplementary_search_term_of(&signal) else {
                tracing::warn!(
                    request_id = %ctx.request_id,
                    signal = signal.as_str(),
                    "no supplementary search term for a handoff signal (lexicon has no \
                     description/surface_forms); skipping the signal-guided supplementary \
                     search for this signal"
                );
                continue;
            };
            let result = self
                .manual_search_hits(
                    ctx,
                    &term,
                    accumulated,
                    product_key,
                    manual_corpus,
                    live_snapshot,
                    tools,
                )
                .await;
            results.push((signal, result));
        }
        results
    }

    /// manual 検索を manual_schema で分岐して呼ぶ 1 か所(design doc
    /// `2026-10-07-partial-answer-with-handoff-design.md` §10.2)。`evaluate()` の質問文検索・
    /// signal 誘導の補助検索の両方がここを呼ぶ(KM-9: 同じ分岐ロジックを複製しない)。各分岐の
    /// 挙動は既存どおり(ManualV1: ManualStore の意味検索 + 決定論検索の max、LegacySection:
    /// tools.search_manual_with_snapshot)で、呼び出しを 1 か所へ集約するだけ。`live_snapshot`
    /// は参照で受け、LegacySection 分岐の中でだけ呼び出しごとに `.clone()` する(消費される
    /// 関数のため)。ctx/query/accumulated/product_key/manual_corpus/live_snapshot/tools の
    /// 7 引数(+ self)は、質問文検索・signal 誘導の補助検索の両方の呼び出しに必要な値を
    /// そのまま渡せる最小構成で、入力構造体への集約は挙動不変・最小差分の範囲を超えるため
    /// 意図した引数数として許可する(`manual/retrieval.rs::search_with_snapshot` の同種の
    /// `#[allow]` と同じ判断)。
    #[allow(clippy::too_many_arguments)]
    async fn manual_search_hits(
        &self,
        ctx: &RequestContext,
        query: &str,
        accumulated: &signal::SignalSet,
        product_key: Option<&str>,
        manual_corpus: Option<&crate::proto::graphrag::GetGraphSnapshotResponse>,
        live_snapshot: &crate::proto::graphrag::GetGraphSnapshotResponse,
        tools: &ToolService,
    ) -> Result<(Vec<SectionHit>, Vec<String>)> {
        match ctx.manual_schema {
            crate::config::ManualSchemaKind::ManualV1 => {
                let store = self
                    .manual
                    .as_ref()
                    .ok_or_else(|| anyhow!("manual store not configured"))?;
                let vector_hits = store
                    .vector_hits(
                        self.vector_route_enabled,
                        &ctx.schema,
                        query,
                        EVALUATE_TOP_K,
                    )
                    .await;
                let manual_corpus = manual_corpus
                    .ok_or_else(|| anyhow!("manual corpus missing for ManualV1 evaluate"))?;
                let hits = store.search_with_snapshot(
                    &ctx.schema,
                    query,
                    accumulated,
                    None,
                    EVALUATE_TOP_K,
                    manual_corpus,
                    &vector_hits,
                )?;
                let ids = hits
                    .iter()
                    .map(|h| {
                        crate::manual::schema_ids::manual_node_id(
                            &ctx.schema,
                            "ManualSection",
                            &h.section_key,
                        )
                    })
                    .collect();
                let converted = hits.into_iter().map(SectionHit::from).collect();
                Ok((converted, ids))
            }
            crate::config::ManualSchemaKind::LegacySection => {
                let hits = tools
                    .search_manual_with_snapshot(
                        &ctx.schema,
                        query,
                        product_key,
                        5,
                        live_snapshot.clone(),
                    )
                    .await?;
                let ids = hits
                    .iter()
                    .map(|h| crate::ingest::section_node_id(&ctx.schema, &h.section_key))
                    .collect();
                Ok((hits, ids))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn evaluate(
        &self,
        ctx: &RequestContext,
        question: &str,
        context_text: &str,
        product_key: Option<&str>,
        case_id: Option<&str>,
        tools: &ToolService,
        history: &[reply::ReplyHistoryTurn],
        is_continuation: bool,
        unknown_case_id_policy: UnknownCaseIdPolicy,
        // Issue #31 design doc §2: 匿名化済みエンドユーザー識別子。新規 case 作成時のみ
        // case 属性 `end_user_id` に設定する（既存 case への上書きはしない）。MCP 経路
        // （`rmcp_server.rs`）は常に `None` を渡す（design doc §3: 対象は /api/reply 経路のみ）。
        end_user_id: Option<&str>,
        // Issue #78: 返信文下書き（customer_reply_draft）を生成するかどうかの方針。各呼び出し
        // 箇所が明示的に渡す（既定値は無い）。design doc
        // `2026-10-05-skip-unused-draft-and-ack-log-design.md` §2.2 の表を参照。
        policy: ReplyDraftPolicy<'_>,
        // Issue #61: 呼び出し元が同じ発話・同じ取扱一覧で抽出済みの結果（signal + **生の**
        // 製品参照）。`Some` なら内部の抽出（LLM 呼び出し）を一切行わずこの値を使う
        // （1 ターンの抽出を 1 回に保つ）。`None` なら従来どおり内部で抽出する。`Some` でも
        // 製品参照の採用可否（`adopt_product_references_for_extraction_mode`）は内部抽出と同じく
        // ここで 1 度だけ適用する（呼び出し元の切り替え判定は同じ関数を別のコピーに適用するだけで、
        // 渡す値は生のまま）。
        supplied_extraction: Option<extraction::TurnExtraction>,
        product_name_matching: name_confirmation::ProductNameMatching,
    ) -> Result<EvaluationOutcome> {
        let knowledge = self.knowledge()?;
        // [取得] scope は ctx.schema として全検索に注入済み（tenant=schema）。
        // 独立な読み取りは並列に発行し、graph snapshot は 1 回だけ取得して
        // KR 復元・マニュアル検索・case signal 復元で共有する（重複取得を避ける）。
        let (rules, domains) = tokio::try_join!(
            knowledge.load_escalation_rules(&ctx.schema),
            knowledge.load_prohibited_domains(&ctx.schema),
        )?;
        // ルールの signal が語彙外だと「決してマッチしないルール」＝サイレントな
        // fail open になるため、判定前に語彙と突合して fail closed にする。
        self.validate_rule_vocabulary(&rules, &domains)?;
        // 明示の有人希望は全窓口共通の意図として取り次ぐ（窓口のルールが同じ取次を宣言して
        // いればそれを使う。`rules::with_common_explicit_handoff`）。
        let rules = rules::with_common_explicit_handoff(
            rules,
            |name| self.lexicon.contains_signal(name),
            &self.default_route,
        );
        // 判定入力（support_case / Signal / HAS_SIGNAL）に使う live corpus と、マニュアル検索に
        // 使う corpus を manual_schema で分けて取得する。graph_snapshot(5000) の全件依存・
        // truncate 停止を ManualV1 で撤去する（数万ノード規模でも読み取りを止めない）。
        // - ManualV1: live_corpus（都度取得・小）を KR/case/related に、manual_corpus
        //   （TTL キャッシュ・ページングで上限なし）を manual 検索に。
        // - LegacySection: 従来どおり graph_snapshot を全消費で共有（sivira-cs-demo 専用・本番外）。
        let (live_snapshot, manual_corpus): (
            crate::proto::graphrag::GetGraphSnapshotResponse,
            Option<Arc<crate::proto::graphrag::GetGraphSnapshotResponse>>,
        ) = match ctx.manual_schema {
            crate::config::ManualSchemaKind::ManualV1 => {
                let corpus = self.corpus()?;
                let (live, manual) = tokio::try_join!(
                    corpus.live_corpus(&ctx.schema),
                    corpus.manual_corpus(&ctx.schema),
                )?;
                (live, Some(manual))
            }
            crate::config::ManualSchemaKind::LegacySection => {
                (knowledge.fetch_snapshot(&ctx.schema).await?, None)
            }
        };
        // manual 検索は accumulated signal 集合（会話層）を使うため、hits の取得は
        // accumulated が確定した後ろに回す（下記 manual 取得ブロック）。
        // [正規化] lexicon ∪ LLM のハイブリッド抽出（S1-11 改訂）。今ターン分。
        // Issue #28 §3.1 二段目: catalog（取扱一覧）を製品参照抽出 LLM 呼び出しに渡すため、
        // 抽出より前に allowlist を取得する（§3.2 の材料選別直前で取得していた従来位置から
        // 前倒し。以降の参照はすべてこの束縛を使い回し、二重取得しない）。
        let allowlist = self.product_allowlist(&ctx.schema).await?;
        let recent_customer_turns =
            classifier_window(already_escalated_for_policy(&policy), history);
        // KR 読み込み（gRPC）・signal 抽出・製品参照抽出（いずれも LLM 有効時は HTTP 往復を
        // 伴う）は互いに依存しないため並列発行し、往復レイテンシを重ねて隠す。signal 抽出と
        // 製品参照抽出は Issue #52 で別々の LLM 呼び出しに分離した独立コンポーネントであり
        // （`extraction::extract_signals_and_product_references`）、一方の失敗がもう一方に
        // 波及することはない。
        let (resolutions, (extraction_outcome, product_references)) = tokio::join!(
            knowledge.load_known_resolutions_with(&ctx.schema, &live_snapshot),
            extraction::resolve_turn_extraction(
                supplied_extraction,
                self.extractor.as_ref(),
                &self.product_reference_extractor,
                question,
                &recent_customer_turns,
                allowlist.display_list(),
                &ctx.request_id,
            ),
        );
        let resolutions = resolutions?;
        let signals = extraction_outcome.signals;
        let extraction_mode = extraction_outcome.mode;
        let llm_product_dependent = extraction_outcome.product_dependent;
        // Issue #52 フォローアップ（Critical 是正）: signals 抽出が lexicon フォールバックへ
        // 落ちたターンは product_references を採用しない
        // （`adopt_product_references_for_extraction_mode` の doc を参照）。
        let (product_references, discarded_product_references) =
            adopt_product_references_for_extraction_mode(extraction_mode, product_references);
        let product_references = match_product_names(
            product_name_matching,
            &allowlist,
            question,
            product_references,
        );
        if discarded_product_references > 0 {
            tracing::warn!(
                request_id = %ctx.request_id,
                discarded_count = discarded_product_references,
                extraction_mode = extraction_mode.as_str(),
                "signals extraction was not ExtractionMode::Hybrid this turn (LLM signal \
                 extraction did not succeed); discarding product references from the \
                 independent product reference extraction call so the question-side gate \
                 stage 2 cannot short-circuit evaluate()'s fail-closed escalation decision \
                 (Issue #52 followup; pre-PR#30 parity)"
            );
        }
        // [会話層] 累積 signal 集合の維持。client 供給の prior signals は受けない（入力不信）。
        // 既存 case_id は存在を確認する。存在すれば復元する。存在しない（未知の id）場合の
        // 扱いは `unknown_case_id_policy` で経路ごとに分ける:
        // - `/api/reply`（`UnknownCaseIdPolicy::StartNew`）: design doc §2「未知の case_id は
        //   エラーにせず新規 case として処理し、warn ログを出す」。クライアント側（LINE
        //   アダプタ等）が保持する case_id をそのまま渡すため、サーバ再起動やクライアント側の
        //   保存漏れで未知 id が届くのは異常系ではなく通常運用として扱う。この fallback は
        //   `/api/reply` の契約としてのみ定義されている（design doc §2）。
        // - MCP `evaluate_answerability`（`UnknownCaseIdPolicy::Reject`）: 従来どおり Err。
        //   CS 担当が case_id を打ち間違えた場合に黙って新規 case へ合流すると、会話層の
        //   累積 signal（エスカレーション判定の根拠）が失われたまま気づけなくなるため、
        //   即エラーで気づける従来の厳格な挙動を維持する。
        // case の全属性を手元に保持し、後段の判定記録は read-merge-write で全属性を再送する
        // （UpsertNodes が全属性置換セマンティクスでも既存属性を失わない）。
        let existing_case = match case_id {
            Some(id) => knowledge.load_case(&ctx.schema, id).await?,
            None => None,
        };
        if let Some(id) = case_id {
            if existing_case.is_none() {
                if matches!(unknown_case_id_policy, UnknownCaseIdPolicy::Reject) {
                    return Err(anyhow!("unknown case_id: {id}"));
                }
                tracing::warn!(
                    request_id = %ctx.request_id,
                    schema = %ctx.schema,
                    requested_case_id = id,
                    "case_id not found; starting a new case under the /api/reply contract (UnknownCaseIdPolicy::StartNew)"
                );
            }
        }
        // existing_case が None かつ case_id が Some だった場合のみ「未知 case_id → 新規 case」の
        // フォールバックが発生している(case_id が最初から None の通常の新規会話とは区別する)。
        let previous_case_id: Option<&str> = if existing_case.is_none() {
            case_id
        } else {
            None
        };
        let (case_id, prior_signals, mut case_attrs) = match existing_case {
            Some(attrs) => {
                // 直前の `match case_id { Some(id) => ... }` で `existing_case` を得ているため、
                // ここに来る時点で `case_id` は必ず `Some`。
                let id = case_id.expect("existing_case is Some only when case_id was Some");
                let raw_signals =
                    knowledge::case_signals_from_snapshot(&ctx.schema, id, &live_snapshot);
                let prior_signals = exclude_recorded_signals(raw_signals, &attrs);
                (id.to_string(), prior_signals, attrs)
            }
            None => {
                let new_id = format!("case-{}", uuid::Uuid::new_v4());
                let mut attrs: std::collections::HashMap<String, String> = [
                    ("case_id".to_string(), new_id.clone()),
                    ("request_id".to_string(), ctx.request_id.clone()),
                    ("actor".to_string(), ctx.actor.sub.clone()),
                    // actor は安定 ID（google-sub:{sub}）で人間には読めないため、
                    // case を追う担当者向けに当時の email も併記する（加算属性）。
                    ("actor_email".to_string(), ctx.actor.email.clone()),
                    ("question".to_string(), question.to_string()),
                    (
                        "product_key".to_string(),
                        product_key.unwrap_or_default().to_string(),
                    ),
                    ("created_at".to_string(), chrono::Utc::now().to_rfc3339()),
                ]
                .into_iter()
                .collect();
                // Issue #31 design doc §2: 「初回提供時に設定」。既存 case への上書きは
                // このアーム（新規作成）にしか到達しないため、自然に「初回のみ」になる。
                if let Some(id) = end_user_id {
                    attrs.insert("end_user_id".to_string(), id.to_string());
                }
                knowledge
                    .record(
                        &ctx.schema,
                        "support_case",
                        &new_id,
                        attrs.clone().into_iter().collect(),
                    )
                    .await?;
                if let Some(prev) = previous_case_id {
                    tracing::warn!(
                        request_id = %ctx.request_id,
                        schema = %ctx.schema,
                        previous_case_id = prev,
                        case_id = %new_id,
                        "unknown case_id folded into new case (UnknownCaseIdPolicy::StartNew)"
                    );
                }
                (new_id, signal::SignalSet::new(), attrs)
            }
        };
        // レビュー修正1: 今ターンに実際に観測された signal を excluded_signals から取り除く
        // （除外の永久化を防ぐ）。`exclude_recorded_signals` だけでは `case_attrs` 自体は
        // 変更されず、末尾の `knowledge.record(...)` でそのまま書き戻されてしまうため、
        // ここで `case_attrs` を直接更新して以降の書き戻しに反映させる。
        prune_excluded_signals(&mut case_attrs, &signals);
        let accumulated: signal::SignalSet = prior_signals.union(&signals).cloned().collect();
        let new_signals: signal::SignalSet = signals.difference(&prior_signals).cloned().collect();
        knowledge
            .append_case_signals(&ctx.schema, &case_id, &new_signals)
            .await?;
        // manual 取得を manual_schema で分岐する。ManualV1 は ManualStore（signal 絞り込み(A) +
        // body 全文(B) の max）、LegacySection は従来の tools.search_manual_with_snapshot。
        // 判定へは共通の best_manual_score / best_manual_sections に落とし、
        // EvaluationOutcome.hits へは SectionHit に揃えて返す（From<ManualHit> で変換）。
        // 回答可能性（coverage / best_manual_score）は product で hard-scope しない。
        // product スコープは「当該 Product を DESCRIBES する節 or 機種非依存の節」だけを
        // 残し、他機種のみを DESCRIBES する節を除外する。ところがパスワードリセットのような
        // 機種横断 how-to は特定機種ページとして DESCRIBES 辺を持つことがあり、resolve 済み
        // product で絞ると本来 answerable なページが候補から消え、best_manual_score が低く
        // 出て false-escalate する（実測: スコープ有 0.561 < 閾値、スコープ無 0.917）。
        // そこで evaluate の内部検索は product_key=None で走らせ、best_manual_score と
        // best_manual_sections（＝ evidence lineage）を同一 hit 列から coherent に導出する
        // （score は横断ページ、evidence は別ページ、という不整合を作らない）。この固定は
        // `manual_search_hits`（ManualV1 分岐）の内部に残る。
        let ((section_hits, retrieved_manual_ids), kr_turn) = self
            .search_manual_and_prepare_kr_turn(
                ctx,
                context_text,
                &accumulated,
                product_key,
                manual_corpus.as_deref(),
                &live_snapshot,
                tools,
                resolutions,
                &policy,
                &signals,
                &domains,
                question,
                extraction_mode,
            )
            .await?;
        // Issue #28 codex レビュー採用1(Critical): カバレッジ判定(decide())より前に、取扱外
        // 型番のみを言及する hit を除外する。`retrieved_manual_ids`（監査 lineage）はこの
        // フィルタの影響を受けない意図的な設計（「何を検索で取得したか」の監査記録は、判定・
        // 下書きに使う材料の選別とは独立に保つ）ため、フィルタ前の `retrieved_manual_ids` は
        // 上のタプル分解のまま変更しない。`allowlist` は本関数冒頭（signal 抽出 LLM 呼び出しへ
        // catalog を同乗させる箇所）で取得済みのものをそのまま使う（二重取得しない）。
        let section_hits = filter_out_of_scope_hits(section_hits, &allowlist);
        let best = section_hits.first();
        let best_manual_score = best.map(|h| h.score);
        let section_keys: Vec<String> =
            section_hits.iter().map(|h| h.section_key.clone()).collect();
        let KrTurn {
            resolutions,
            decide_signals,
            decision_basis,
            stakes_input,
            applicable_known_resolution,
        } = kr_turn;
        let existing_product_models = case_attrs
            .get("product_models")
            .cloned()
            .unwrap_or_default();
        let resolved_matched_models =
            case_switch::resolve_matched_models(&allowlist, &product_references);
        let product_identified =
            is_product_identified(&allowlist, &resolved_matched_models, product_key);
        let product_dependent = llm_product_dependent
            .unwrap_or_else(|| self.lexicon.is_product_dependent_by_lexicon(decide_signals));
        let mut decision_input = decision::DecisionInput {
            question_signals: decide_signals,
            question_raw: question,
            rules: &rules,
            domains: &domains,
            resolutions: &resolutions,
            best_manual_score,
            best_manual_sections: &section_keys,
            stakes_input,
            thresholds: &self.thresholds,
            default_route: &self.default_route,
            known_resolution: applicable_known_resolution.as_ref(),
            product_identified,
            product_dependent,
        };
        let mut decision_result = decision::decide(&decision_input);
        if decision_result.is_product_unidentified() {
            let window = PastTurnsWindow {
                extractor: &self.product_reference_extractor,
                extraction_mode,
                history,
                request_id: &ctx.request_id,
                product_name_matching,
            };
            if identify_product(
                &allowlist,
                &resolved_matched_models,
                product_key,
                Some(&window),
            )
            .await
            {
                decision_input.product_identified = true;
                decision_result = decision::decide(&decision_input);
            }
        }
        let handoff_items = handoff_items::handoff_items_for_decision(
            &decision_result,
            &rules,
            &domains,
            decide_signals,
            question,
            &self.lexicon,
        );
        // design doc `2026-10-07-partial-answer-with-handoff-design.md` §10.2: 部分回答の対象
        // ターン（§3.1 の条件1・2: 第1・2層の Escalate、hearing 宣言なし、取り次ぐ項目が1つ以上。
        // `handoff_items::is_partial_answer_candidate` が `can_draft_partial_answer` と同じ判定を
        // 共有する）でだけ、マッチした signal の lexicon 語彙（description + surface_forms）を
        // 検索語にした補助検索を行い、質問文検索の結果と併合する（検索回数を増やさない）。
        // **判定（上の decide()）と handoff_items の確定には一切影響しない**（両方とも既に確定
        // 済みの入力を使っており、ここでは `section_hits` / `best_manual_score` /
        // `retrieved_manual_ids` の 3 束縛だけを後続処理向けにシャドーイングする）。
        let (section_hits, best_manual_score, retrieved_manual_ids) =
            if should_search_handoff_signals(&decision_result, &handoff_items) {
                let signal_results = self
                    .search_handoff_signals(
                        ctx,
                        &handoff_items,
                        &accumulated,
                        product_key,
                        manual_corpus.as_deref(),
                        &live_snapshot,
                        tools,
                    )
                    .await;
                supplementary_search::fold_signal_search_results(
                    section_hits,
                    best_manual_score,
                    retrieved_manual_ids,
                    signal_results,
                    &allowlist,
                    &ctx.request_id,
                )
            } else {
                (section_hits, best_manual_score, retrieved_manual_ids)
            };
        // [観測] Issue #79: 第1層の取次で、宣言された customer_ack が複数ルールのマッチにより
        // 使われなかったことを観測できるようにする。下書き生成方針（policy）とは独立に出す。
        // 発話本文・signal の値・宣言文の本文は出力しない
        // （design doc `2026-10-05-skip-unused-draft-and-ack-log-design.md` §3.2）。
        if let Some(matched_rule_ids) =
            suppressed_ack_rule_ids(&decision_result, &rules, &decide_signals)
        {
            tracing::info!(
                request_id = %ctx.request_id,
                case_id = %case_id,
                matched_rule_ids = ?matched_rule_ids,
                "a rule-declared customer_ack was not used because multiple layer-1 rules \
                 matched the signals used for the decision (customer_ack applies only when \
                 exactly one layer-1 rule matches); the reply falls back to the path's non-declared acknowledgement \
                 handling. To have the declared text used, review overlapping rule conditions"
            );
        }
        // 聞き返し可否（決定論）: 第1層 binding=advisory かつ情報不足、または第3層グレーのみ
        // true（Issue #54 + reviewer 一次レビュー Critical 1）。判定条件そのものは
        // clarification_allowed()（本ファイル冒頭のモジュールレベル関数）が契約として持つ。
        // ここでは呼ぶだけにする。
        let clarification_allowed = clarification_allowed(&decision_result);
        let immediate_handoff =
            decision::hands_off_immediately(&decision_result, &rules, decide_signals);
        // [記録] 判定結果を case に永続化する（record_answer_attempt の lineage 検証の根拠。
        // client の自己申告でなくサーバ側の記録と突合するため）。KR 由来の回答なら
        // その kr_id もサーバ記録として残す（outcome 記録が client 申告に依存しないため）。
        // last_evidence_keys / last_evidence_kind（S1-2）: record_answer_attempt が emit した
        // 根拠を answer_evidence として書けるよう、判定が使った根拠キーをサーバ記録として残す。
        // Allowed-manual は evidence_section_keys の結合、Allowed-KR は kr_id 単体、
        // Escalate は空（エスカレーション済み case は emit 経路に乗らない）。
        let (case_decision, case_kr_id, last_evidence_keys, last_evidence_kind) =
            match &decision_result {
                decision::AnswerDecision::Allowed {
                    known_resolution_id,
                    evidence_section_keys,
                    source,
                    ..
                } => {
                    let kr_id = known_resolution_id.clone().unwrap_or_default();
                    let (keys, kind) = match source {
                        decision::AnswerSource::KnownResolution => {
                            (kr_id.clone(), "known_resolution")
                        }
                        decision::AnswerSource::Manual => {
                            (evidence_section_keys.join(","), "manual")
                        }
                    };
                    ("allowed", kr_id, keys, kind.to_string())
                }
                decision::AnswerDecision::Escalate { .. } => {
                    ("escalate", String::new(), String::new(), String::new())
                }
            };
        case_attrs.insert("case_id".to_string(), case_id.clone());
        case_attrs.insert("last_request_id".to_string(), ctx.request_id.clone());
        case_attrs.insert("last_decision".to_string(), case_decision.to_string());
        case_attrs.insert("last_kr_id".to_string(), case_kr_id);
        case_attrs.insert("last_evidence_keys".to_string(), last_evidence_keys);
        case_attrs.insert("last_evidence_kind".to_string(), last_evidence_kind);
        // Issue #61 design doc §2.1: ターンごとに、今ターンの product_references のうち
        // resolution == Matched の matched_model を product_models（CSV、辞書順）へ加算する。
        // Foreign / Ambiguous は加えない（design doc §2.1。`product_models` は切り替えの検知
        // 入力にのみ使い、回答可否の判定には使わない — design doc §4 不変条件）。
        // この `evaluate()` の呼び出し元は `api.rs`（/api/reply）、`rmcp_server.rs`
        // （MCP evaluate_answerability）、`advisor/cs_support.rs`（homesec アドバイザーの
        // CS 連携モード。support schema に対して呼ぶ）の 3 つ。どの経路でも `product_models` は
        // 書き戻されるが、切り替えの自動検知は `api.rs::reply_handler` にしか無いため、
        // MCP 経路・アドバイザー経路の入出力・判定は変わらない（design doc §1 末尾）。
        case_attrs.insert(
            "product_models".to_string(),
            case_switch::merge_product_models(&existing_product_models, &resolved_matched_models),
        );
        knowledge
            .record(
                &ctx.schema,
                "support_case",
                &case_id,
                case_attrs.into_iter().collect(),
            )
            .await?;
        // [記録] WORM（S1-8 条件 8）。KR 由来の許可はどの KR に基づいたかを
        // governing_norm_ids / retrieved_node_ids に残す（監査ログ単体で lineage を追跡可能に）。
        let (decision_label, route) = match &decision_result {
            decision::AnswerDecision::Allowed { source, .. } => {
                (format!("allowed:{source:?}"), None)
            }
            decision::AnswerDecision::Escalate {
                reason: decision::EscalateReason::ProductUnidentified,
                layer,
                route_to,
                ..
            } => (
                format!("escalate:layer{layer}:product_unidentified"),
                Some(route_to.clone()),
            ),
            decision::AnswerDecision::Escalate {
                layer, route_to, ..
            } => (format!("escalate:layer{layer}"), Some(route_to.clone())),
        };
        let decision_label = append_turn_only_suffix(decision_label, decision_basis);
        // [取得] S1-1: past_case も取得する（参考情報として返すのみ・decide() には渡さない）。
        // 追加 RPC なしで、evaluate 冒頭で取得済みの snapshot を再利用する。自 case は除外する。
        let related_cases: Vec<RelatedCase> = knowledge::search_cases_from_snapshot(
            &live_snapshot,
            question,
            3,
            Some(case_id.as_str()),
        )
        .into_iter()
        .map(|(case, _score)| RelatedCase {
            case_id: case.case_id,
            question: case.question,
            last_decision: case.last_decision,
        })
        .collect();
        let (governing_norm_ids, retrieved_node_ids) = audit_node_ids(
            &ctx.schema,
            &decision_result,
            retrieved_manual_ids,
            &case_id,
            &related_cases
                .iter()
                .map(|related| related.case_id.as_str())
                .collect::<Vec<_>>(),
        );
        let audit_event_id = self
            .audit_with_nodes(
                ctx,
                decision_label,
                route,
                governing_norm_ids,
                retrieved_node_ids,
                Some(extraction_mode),
            )
            .await?;
        // [デモ] 顧客向け返信文の下書き。**判定が確定した後**に、その判定の制約下でだけ作る。
        // 生成に失敗しても評価そのものは成功させる（下書きはデモ用の付加情報であり、これが
        // 落ちたせいで回答可否判定まで失敗させるのは本末転倒）。失敗理由は必ず warn に残す。
        //
        // Issue #78: `policy` が `SkipWhenUnused` で、判定が取次、または抽出モードが
        // `LexiconFallback` のときは、呼び出し元（`/api/reply` / homesec 経由）がこの下書きを
        // 使わず捨てるため、LLM 呼び出し自体を発行しない（`should_draft_reply` は純関数。design doc
        // `2026-10-05-skip-unused-draft-and-ack-log-design.md` §2.3）。下書きを作らない条件は
        // この 2 つと、次の段落の二段目ゲートの 3 つ（いずれも `SkipWhenUnused` のときだけ）。
        //
        // 二段目ゲートが打ち切るターン（確定した取扱外製品への言及）も同様に、応答側が evaluate()
        // の結果を捨てて定型応答を返すため下書きを作らない。事前判定
        // （`second_stage_short_circuits`）は、応答側と同一の述語を、方針に載せられた
        // `response_allowlist`（応答側が二段目ゲートに渡すのと同じ値）・`product_references`
        // （`EvaluationOutcome` が返す値と同一）・`question` で評価する。evaluate 内で取得した
        // `allowlist` は使わない（キャッシュ更新をまたいで別スナップショットになると、事前判定と
        // 応答側の判定がずれるため）。
        let short_circuits = second_stage_short_circuits(&policy, &product_references, question);
        // design doc `2026-10-07-partial-answer-with-handoff-design.md` §3.1「見送りの記録」:
        // 第1・2層の Escalate で部分回答を見送ったとき、満たさなかった条件を1行記録する
        // （2026-10-09 本番調査で、見送りの理由がどこにも残らず原因の切り分けができなかった
        // ため）。第3層・Allowed は記録対象外（`partial_answer_skip_reason` が `None` を返す）。
        record_partial_answer_skip(
            &ctx.request_id,
            &case_id,
            &decision_result,
            &handoff_items,
            best_manual_score,
            &self.thresholds,
            &policy,
            self.reply_drafter.is_some(),
        );
        // design doc `2026-10-07-partial-answer-with-handoff-design.md` §3.1・§3.6: 取次
        // （Escalate）のターンでも、§3.1 の条件をすべて満たすときは部分回答の下書きを試みる。
        let ReplyDraftPlan {
            generate,
            partial_answer_ok,
        } = plan_reply_draft(
            &policy,
            &decision_result,
            &handoff_items,
            extraction_mode,
            short_circuits,
            best_manual_score,
            &self.thresholds,
            self.reply_drafter.is_some(),
        );
        // `reply::build_reply_system_prompt` / `build_reply_user_message` はラベル文字列の列
        // だけを必要とする（signal は歯止め側（`accept_draft`）でのみ使う）。
        let handoff_item_labels: Vec<String> = handoff_items
            .iter()
            .map(|item| item.label.clone())
            .collect();
        let reply_draft = if generate {
            self.draft_customer_reply(
                question,
                &ctx.request_id,
                &decision_result,
                &section_hits,
                &resolutions,
                history,
                is_continuation,
                &allowlist,
                &handoff_item_labels,
                partial_answer_ok,
            )
            .await
        } else {
            None
        };
        // 採否は `handoff_items::accept_draft`: NO_ANSWER トークンは全下書きで不採用、design doc
        // §3.5(3〜4) の歯止めは部分回答の下書き（`partial_answer_ok`。常に Escalate のときだけ
        // true）にだけ適用する。1番（egress gate / 取扱外型番ゲート）は
        // `draft_customer_reply` 内部（egress_gate）・呼び出し側（`api.rs` /
        // `advisor/cs_support.rs` の `gate_customer_reply_draft`）で既に適用済みなので対象外。
        let reply_draft = match reply_draft {
            Some(draft) => {
                match handoff_items::accept_draft(
                    &draft.text,
                    partial_answer_ok,
                    &handoff_items,
                    &self.lexicon,
                ) {
                    Ok(()) => Some(draft),
                    Err(reason) => {
                        tracing::warn!(
                            request_id = %ctx.request_id,
                            case_id = %case_id,
                            partial_answer = partial_answer_ok,
                            reason = %reason,
                            "draft rejected (NO_ANSWER token, or a partial answer handoff \
                             safeguard); discarding the draft (customer_reply_draft = null). \
                             The customer utterance and draft text are not logged"
                        );
                        None
                    }
                }
            }
            None => None,
        };
        let identification_question = if matches!(policy, ReplyDraftPolicy::Always)
            && decision_result.is_product_unidentified()
        {
            Some(
                clarify::clarify_question_text(
                    self.reply_drafter.as_ref(),
                    &self.ng,
                    self.reply_draft_max_tokens,
                    question,
                    "",
                    "",
                    is_continuation,
                    &allowlist,
                    true,
                )
                .await,
            )
        } else {
            None
        };
        let (customer_reply_draft, customer_reply_draft_truncated) =
            customer_reply_draft_fields(identification_question, reply_draft);
        let partial_answer =
            is_partial_answer_draft(partial_answer_ok, customer_reply_draft.as_deref());

        Ok(EvaluationOutcome {
            decision: decision_result,
            signals,
            accumulated_signals: accumulated,
            case_id,
            clarification_allowed,
            hits: section_hits,
            audit_event_id,
            related_cases,
            extraction_mode,
            customer_reply_draft,
            customer_reply_draft_truncated,
            product_references,
            new_signals,
            handoff_items: handoff_item_labels,
            partial_answer,
            decision_basis,
            applicable_known_resolution,
            immediate_handoff,
        })
    }

    /// 顧客向け返信文の下書きを 1 案作る（デモ用）。無効化時・LLM 未設定時・生成失敗時は
    /// `None` を返し、**評価そのものは成功させる**。
    ///
    /// 材料の選別（Escalate ではマニュアル本文を一切渡さない）は `reply::build_reply_brief`
    /// が担う。取扱外型番のみを言及する材料の除外（Issue #28 §3.2）は、判定確定前の
    /// `evaluate()` 側で `filter_out_of_scope_hits` により既に完了しているため、ここへ渡って
    /// くる `hits` はフィルタ済み。この関数はその結果を送るだけで、安全判断をこの関数に
    /// 持ち込まない。
    ///
    /// `allowlist` は `evaluate()` が判定確定前に取得済みのものをそのまま受け取る（Issue #28
    /// codex レビュー採用1: allowlist の fetch を判定前の 1 箇所へ集約し、ここでの再取得は
    /// しない。以前はここで `self.product_allowlist(schema)` を再度呼んでいたが、二重取得は
    /// TTL キャッシュ経由とはいえ無駄であり、かつ「判定と下書きが異なる瞬間の allowlist を
    /// 見る」余地を生む）。
    ///
    /// `is_continuation` は `evaluate()` から素通しされる会話段階フラグ（判定はサーバ側が
    /// コードで行う。`reply::build_reply_system_prompt` の doc を参照）。
    ///
    /// `handoff_items` は取り次ぐ項目のラベル列（design doc
    /// `2026-10-07-partial-answer-with-handoff-design.md` §2・§3.2）。`decision` が `Allowed`
    /// のときは呼び出し側（`evaluate()`）が常に空配列を渡す。
    ///
    /// `partial_answer_ok` は design doc 同 §3.1 の部分回答の条件
    /// （`handoff_items::can_draft_partial_answer`）の判定結果。`evaluate()` が判定済みの値を
    /// そのまま渡す（ここでは再計算しない）。`decision` が `Allowed` のときは
    /// `reply::build_reply_brief_with_resolution` 側で無視される。
    #[allow(clippy::too_many_arguments)]
    async fn draft_customer_reply(
        &self,
        question: &str,
        request_id: &str,
        decision: &decision::AnswerDecision,
        hits: &[SectionHit],
        resolutions: &[rules::KnownResolution],
        history: &[reply::ReplyHistoryTurn],
        is_continuation: bool,
        allowlist: &product_gate::ProductAllowlist,
        handoff_items: &[String],
        partial_answer_ok: bool,
    ) -> Option<crate::llm::ReplyDraft> {
        let drafter = self.reply_drafter.as_ref()?;
        let kr_answer = match decision.known_resolution_id() {
            None => None,
            Some(id) => match resolutions.iter().find(|kr| kr.id == id) {
                Some(kr) => Some(kr.answer.as_str()),
                None => {
                    tracing::warn!(
                        request_id = %request_id,
                        kr_id = %id,
                        "known_resolution_id of the decision is not in the loaded known resolutions; \
                         no draft is generated. Check that the known resolution still exists and \
                         was not excluded between selection and drafting"
                    );
                    return None;
                }
            },
        };
        let brief =
            reply::build_reply_brief_with_resolution(decision, hits, kr_answer, partial_answer_ok);
        let system = reply::build_reply_system_prompt(&brief, is_continuation, handoff_items);
        let user =
            reply::build_reply_user_message(question, &brief, history, handoff_items, allowlist);
        let draft = match drafter
            .draft_reply(
                &system,
                &user,
                self.reply_draft_max_tokens,
                "customer_reply",
            )
            .await
        {
            Ok(draft) => draft,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    kind = ?brief.kind,
                    "customer reply draft generation failed; returning the evaluation without a \
                     draft (customer_reply_draft = null). The decision itself is unaffected"
                );
                return None;
            }
        };

        // [S1-4] 出口ゲート。spec「egress 位置の固定」は AI 生成 draft も人間製 outbound も
        // 同一の egress_gate を通すと定めている（人間製も信頼しない）。**サーバ生成の下書きは
        // その筆頭**であり、ここを迂回すると新経路だけ NG 表現・暗示効能の統制が外れる。
        // block / abstain は黙って null にせず、必ず理由付きで warn する（規約: 握りつぶし禁止）。
        // チャネルは Step 1 の固定値 operator（S1-4 / 遵守事項 4。rmcp_server の
        // operator_emit_context と同じ）。Step 1 の判定は channel 非依存。
        let ctx = egress::EmitContext {
            channel: egress::EmitChannel::Operator,
        };
        let verdict = egress::egress_gate(&draft.text, &ctx, &self.ng);
        match verdict {
            egress::EgressVerdict::Pass => Some(draft),
            ref blocked => {
                // 一致した NG 語は**サーバ自身の辞書由来**（顧客データではない）ので、ログへ
                // 出して安全であり原因特定が一気に速くなる。下書き本文そのものは出さない
                // （NG 表現をログへ転記しない）。文字数だけ添えて切り分けの材料にする。
                let term = match blocked {
                    egress::EgressVerdict::Block { term }
                    | egress::EgressVerdict::Abstain { term } => term.as_str(),
                    egress::EgressVerdict::Pass => "",
                };
                tracing::warn!(
                    verdict = blocked.label(),
                    term,
                    draft_chars = draft.text.chars().count(),
                    kind = ?brief.kind,
                    "customer reply draft was blocked by the egress gate; returning \
                     customer_reply_draft = null. The decision itself is unaffected. Inspect the \
                     manual excerpts or the known_resolution behind this decision — the draft \
                     contained a term the NG dictionary rejects"
                );
                None
            }
        }
    }

    /// record_answer_attempt の入口強制（S1-1 の短絡順序を emit 側でも閉じる）:
    /// draft は「同一 case の最新 evaluate_answerability が Allowed」の場合のみ emit 候補になる。
    /// 判定はサーバが case に永続化した記録と突合する（client の自己申告を信用しない）。
    /// 通過時は、その判定が KR 由来なら kr_id を返す（attempt へのサーバ側引き継ぎ用）。
    pub async fn verify_answer_lineage(
        &self,
        ctx: &RequestContext,
        case_id: &str,
        evaluation_request_id: &str,
    ) -> Result<Option<String>> {
        let attrs = self
            .knowledge()?
            .load_case(&ctx.schema, case_id)
            .await?
            .ok_or_else(|| anyhow!("unknown case_id: {case_id}"))?;
        let last_request_id = attrs
            .get("last_request_id")
            .map(String::as_str)
            .unwrap_or("");
        if last_request_id != evaluation_request_id {
            return Err(anyhow!(
                "evaluation_request_id does not match the latest evaluation of case {case_id}; \
                 call evaluate_answerability first and use its request_id"
            ));
        }
        match attrs.get("last_decision").map(String::as_str) {
            Some("allowed") => Ok(attrs
                .get("last_kr_id")
                .filter(|kr_id| !kr_id.is_empty())
                .cloned()),
            Some("escalate") => Err(anyhow!(
                "the latest evaluation of case {case_id} was an escalation; \
                 drafts may only be attached as reference, not emitted"
            )),
            _ => Err(anyhow!(
                "case {case_id} has no recorded evaluation; call evaluate_answerability first"
            )),
        }
    }

    /// 訂正時の root_cause 切り分け（S1-5）: 正しい根拠がグラフ内に存在したかを再検索で判定。
    /// manual 取得は ctx.manual_schema で分岐する（evaluate と同じ分岐方針）。
    /// LegacySection は従来どおり tools.search_manual を使う（挙動を変えない）。
    pub async fn root_cause_probe(
        &self,
        ctx: &RequestContext,
        corrected_answer: &str,
        tools: &ToolService,
    ) -> Result<rules::RootCause> {
        let best_score: Option<f32> = match ctx.manual_schema {
            crate::config::ManualSchemaKind::ManualV1 => {
                let store = self
                    .manual
                    .as_ref()
                    .ok_or_else(|| anyhow!("manual store not configured"))?;
                let extraction_outcome = self.extractor.extract(corrected_answer, &[]).await;
                tracing::debug!(
                    mode = extraction_outcome.mode.as_str(),
                    "root_cause_probe signal extraction mode"
                );
                let signals = extraction_outcome.signals;
                // root_cause_probe は訂正文の再検索であり、意味検索の合成対象は
                // evaluate/search_manual のみ（本タスクのスコープ外・&[] で従来挙動を維持）。
                let hits = store
                    .search(&ctx.schema, corrected_answer, &signals, None, 3, &[])
                    .await?;
                hits.first().map(|h| h.score)
            }
            crate::config::ManualSchemaKind::LegacySection => {
                let hits = tools
                    .search_manual(&ctx.schema, corrected_answer, None, 3)
                    .await?;
                hits.first().map(|h| h.score)
            }
        };
        let found = best_score
            .map(|score| score >= self.thresholds.mid)
            .unwrap_or(false);
        Ok(if found {
            rules::RootCause::RetrievalMiss
        } else {
            rules::RootCause::KnowledgeError
        })
    }

    /// 検索改善キューへの追記（retrieval_miss の受け皿。known_resolution を増やさない）。
    /// async ハンドラから呼ばれるため tokio::fs で非同期 I/O にする（ワーカーをブロックしない）。
    pub async fn enqueue_search_improvement(
        &self,
        ctx: &RequestContext,
        corrected_answer: &str,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        if let Some(parent) = self.queue_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.queue_path)
            .await?;
        let entry = serde_json::json!({
            "request_id": ctx.request_id,
            "schema": ctx.schema,
            "actor": ctx.actor.sub,
            // actor は安定 ID（google-sub:{sub}）で人間には読めないため、
            // エスカレーションを処理する担当者向けに当時の email も併記する。
            "actor_email": ctx.actor.email,
            "corrected_answer": corrected_answer,
            "queued_at": chrono::Utc::now().to_rfc3339(),
        });
        let mut line = serde_json::to_string(&entry)?;
        line.push('\n');
        file.write_all(line.as_bytes()).await?;
        file.flush().await?;
        Ok(())
    }

    /// Issue #28 §3.1: 取扱外定型応答も case へ記録し、audit_event_id を発行する
    /// （design doc §3.1「監査: 取扱外応答も case に記録する」）。`req.case_id` が解決できれば
    /// それを使い、できなければ新規採番する（`evaluate()` の新規 case 作成ブロックと同型だが、
    /// signal 累積・decision 属性更新などフル evaluate() の処理は行わない。case ノードの存在確保と
    /// 監査記録だけを行う）。
    ///
    /// **監査記録に失敗しても、この安全ゲートの応答そのものは失敗させない。** 「当社の取扱外
    /// 製品と正直に伝える」という安全性は allowlist 側の決定論ロジックだけで既に成立しており、
    /// それを audit backend（vegapunk）の可用性に依存させると、vegapunk 障害時に**安全な断り
    /// 文言すら返せなくなる**（`draft_customer_reply` が生成失敗を non-fatal に扱っているのと
    /// 同じ設計判断）。ただし監査記録が欠落した事実は運用者が追えなければならないため、
    /// 必ず `tracing::error!` で警告する（握りつぶさない）。
    /// 戻り値は `(case_id, audit_event_id)`。書き込み・監査に失敗した場合、`audit_event_id`
    /// は空文字列になる（Issue #31 design doc §1-c: 監査記録そのものの失敗は既存どおり
    /// `tracing::error!` に残るが、ターン欠落より応答継続を優先するため、この呼び出し元は
    /// 空文字の `audit_event_id` を持つ ConversationTurn が書かれることをブロッカーにしない）。
    pub async fn record_out_of_scope_case(
        &self,
        ctx: &RequestContext,
        question: &str,
        case_id: Option<&str>,
        end_user_id: Option<&str>,
    ) -> (String, String) {
        match self
            .try_record_out_of_scope_case(ctx, question, case_id, None, end_user_id)
            .await
        {
            Ok((id, audit_event_id)) => (id, audit_event_id),
            Err(err) => {
                let fallback_id = case_id
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("case-{}", uuid::Uuid::new_v4()));
                tracing::error!(
                    error = ?err,
                    request_id = %ctx.request_id,
                    schema = %ctx.schema,
                    case_id = %fallback_id,
                    "failed to record an audit trail for an out-of-scope product reply; the \
                     customer still received the correct out-of-scope message (that safety \
                     property does not depend on audit availability), but this conversation has \
                     NO case/audit record — investigate vegapunk/knowledge connectivity. If this \
                     failure originated in the WORM audit write step (see error field), the \
                     in-process WORM audit log is now poisoned and every subsequent audit append \
                     will be refused until the process restarts"
                );
                (fallback_id, String::new())
            }
        }
    }

    /// Issue #28 C1 是正: 二段目(foreign)確定時に、evaluate() が既に書き込んだ case の正本を
    /// 実際に顧客へ返した内容（取扱外定型応答）に一致させる。read-merge-write 1回
    /// （`merge_out_of_scope_demotion_attributes`）+ 監査イベント記録。
    /// 戻り値は `(case_id, audit_event_id)`。`record_out_of_scope_case` と同じ理由
    /// （Issue #31 design doc §1-c）で、失敗時の `audit_event_id` は空文字列になる。
    pub async fn demote_case_to_out_of_scope(
        &self,
        ctx: &RequestContext,
        question: &str,
        case_id: &str,
        discarded_signals: &signal::SignalSet,
    ) -> (String, String) {
        match self
            .try_record_out_of_scope_case(
                ctx,
                question,
                Some(case_id),
                Some(discarded_signals),
                // demote は既存 case の read-merge-write のみで新規 case を作らない
                // （下の match アームが demote.is_some() の場合に新規作成アームへ
                // 到達しないことを保証している）ため、end_user_id は使われない。
                None,
            )
            .await
        {
            Ok((id, audit_event_id)) => (id, audit_event_id),
            Err(err) => {
                tracing::error!(
                    error = ?err,
                    request_id = %ctx.request_id,
                    schema = %ctx.schema,
                    case_id = %case_id,
                    "failed to demote a case to out_of_scope_product after the second-stage \
                     gate fired; the customer still received the correct out-of-scope message, \
                     but the case record still shows the pre-demotion \
                     last_decision/last_kr_id/last_evidence_* (and this turn's signals were not \
                     excluded from future accumulation) — investigate vegapunk/knowledge \
                     connectivity. If this failure originated in the WORM audit write step (see \
                     error field), the in-process WORM audit log is now poisoned and every \
                     subsequent audit append will be refused until the process restarts"
                );
                (case_id.to_string(), String::new())
            }
        }
    }

    /// `record_out_of_scope_case`（一段目、`demote = None`）と `demote_case_to_out_of_scope`
    /// （二段目、`demote = Some`）の共通実装。
    ///
    /// **なぜ `demote.is_some()` かつ既存 case 不在で `Err` にするか（レビュー修正2）**:
    /// このメソッドは gRPC 呼び出しを含むため、`load_case` が実際に `None` を返すケース
    /// （vegapunk との競合状態・case 削除・schema 不一致等）を決定論の単体テストで再現するのが
    /// 難しい。代わりにここへ理由を明記する。降格対象の case が見つからないまま新規 case を
    /// 作って id をすり替えると、`evaluate()` が既に書き込んだ元の case（`last_decision` が
    /// `allowed`/`escalate` のまま、顧客が実際に受け取った取扱外応答と矛盾する）が孤立し、
    /// 会話がサイレントに別 case へ分岐し、しかもログに何も残らない。これは Issue #28 C1 是正が
    /// 解消しようとした状態そのものであるため、フォールバック生成ではなく `Err` で気づけるように
    /// する。呼び出し元 `demote_case_to_out_of_scope` が `Err` を `tracing::error!` で記録し、
    /// 元の `case_id` をそのまま返すため、顧客への応答・会話継続性はこの `Err` の影響を受けない。
    async fn try_record_out_of_scope_case(
        &self,
        ctx: &RequestContext,
        question: &str,
        case_id: Option<&str>,
        demote: Option<&signal::SignalSet>,
        end_user_id: Option<&str>,
    ) -> Result<(String, String)> {
        let knowledge = self.knowledge()?;
        let existing = match case_id {
            Some(id) => knowledge.load_case(&ctx.schema, id).await?,
            None => None,
        };
        let resolved_case_id = match (case_id, existing) {
            (Some(id), Some(attrs)) => {
                if let Some(discarded) = demote {
                    let merged = merge_out_of_scope_demotion_attributes(&attrs, discarded);
                    knowledge
                        .record(
                            &ctx.schema,
                            "support_case",
                            id,
                            merged.into_iter().collect(),
                        )
                        .await?;
                }
                id.to_string()
            }
            // レビュー修正2: 二段目(foreign)確定の降格（demote = Some）で呼ばれたのに、
            // 対象 case が見つからない場合は新規 case を黙って作らず Err にする。
            // `evaluate()` は既にこの case_id へ last_decision（allowed/escalate）・
            // last_kr_id・last_evidence_* を書き込み済みであり、ここで別 case を新規作成すると
            // その id をすり替えて返すことになる。結果として (a) 元の case は顧客が実際に受け
            // 取った取扱外応答と矛盾する内容のまま残り、(b) 会話がサイレントに別 case へ分岐し、
            // (c) それがログにも出ない。これは Issue #28 C1 是正が解消しようとした状態そのもの。
            // 呼び出し元 `demote_case_to_out_of_scope` はこの Err を `tracing::error!` で記録した
            // うえで、元の case_id をそのまま呼び出し元へ返す（会話継続性はそちらで守られる）。
            (Some(id), None) if demote.is_some() => {
                return Err(anyhow!(
                    "demote_case_to_out_of_scope: target case {id} not found in schema {}; \
                     refusing to silently create a replacement case (the caller already \
                     recorded allowed/escalate state under the original case_id)",
                    ctx.schema
                ));
            }
            _ => {
                // 一段目（質問側ゲート、demote = None）の新規 case 作成。上のアームが
                // demote.is_some() を先に捕捉するため、ここに到達するのは常に demote = None。
                let new_id = format!("case-{}", uuid::Uuid::new_v4());
                let mut attrs: std::collections::HashMap<String, String> = [
                    ("case_id".to_string(), new_id.clone()),
                    ("request_id".to_string(), ctx.request_id.clone()),
                    ("actor".to_string(), ctx.actor.sub.clone()),
                    ("actor_email".to_string(), ctx.actor.email.clone()),
                    ("question".to_string(), question.to_string()),
                    ("created_at".to_string(), chrono::Utc::now().to_rfc3339()),
                ]
                .into_iter()
                .collect();
                // Issue #31 design doc §2: 「初回提供時に設定」。新規作成アームなので常に初回。
                if let Some(id) = end_user_id {
                    attrs.insert("end_user_id".to_string(), id.to_string());
                }
                knowledge
                    .record(
                        &ctx.schema,
                        "support_case",
                        &new_id,
                        attrs.into_iter().collect(),
                    )
                    .await?;
                new_id
            }
        };
        let audit_event_id = self
            .audit_with_nodes(
                ctx,
                "out_of_scope_product",
                None,
                Vec::new(),
                vec![knowledge::harness_node_id(
                    &ctx.schema,
                    "support_case",
                    &resolved_case_id,
                )],
                None,
            )
            .await?;
        Ok((resolved_case_id, audit_event_id))
    }

    /// 会話ターン 1 件を書き切る（Issue #31 design doc §2）。`api.rs::ok_reply_response` の
    /// 薄いラッパー入口。書き込み失敗時に応答を止めない判断は呼び出し元の責務
    /// （`KnowledgeStore::record_conversation_turn` の doc コメント参照）。
    #[allow(clippy::too_many_arguments)]
    pub async fn record_conversation_turn(
        &self,
        ctx: &RequestContext,
        case_id: &str,
        end_user_id: Option<&str>,
        question: &str,
        reply_text: &str,
        reply_kind: &str,
        audit_event_id: &str,
    ) -> Result<()> {
        self.knowledge()?
            .record_conversation_turn(
                &ctx.schema,
                case_id,
                end_user_id,
                question,
                reply_text,
                reply_kind,
                audit_event_id,
            )
            .await
    }

    /// 会話層: support_case の累積 signal 集合を読む（管理 API のスレッド詳細向け、Issue #31
    /// design doc §4）。`KnowledgeStore::load_case_signals` は private フィールド経由でしか
    /// 呼べないため、`Harness` から呼べる pub 入口をここに置く。
    pub async fn load_case_signals(
        &self,
        ctx: &RequestContext,
        case_id: &str,
    ) -> Result<signal::SignalSet> {
        self.knowledge()?
            .load_case_signals(&ctx.schema, case_id)
            .await
    }

    /// 検証済みノウハウ（KnownResolution）の登録: admission 検証 → insert → 監査記録の 3 段。
    /// `add_known_resolution`（MCP tool、`rmcp_server.rs`）と `/admin/api/corrections`
    /// （管理画面の訂正登録、Issue #31）の両方がこの入口を共有する（ロジックを2箇所に
    /// 複製しない）。`origin` は呼び出し元ごとに異なる文言を渡す
    /// （`escalation:{id}` / `manual` / `case:{case_id}:turn:{turn_id}`）。
    /// 戻り値は `(kr_id, audit_event_id)`。
    #[allow(clippy::too_many_arguments)]
    pub async fn register_known_resolution(
        &self,
        ctx: &RequestContext,
        signals: &[String],
        answer: &str,
        applicability: &str,
        rationale_text: Option<&str>,
        manual_section_keys: &[String],
        origin: String,
    ) -> std::result::Result<(String, String), RegisterKnownResolutionError> {
        let signal_set = self
            .admit_known_resolution(ctx, signals, answer, rationale_text, manual_section_keys)
            .map_err(RegisterKnownResolutionError::Admission)?;
        let store = self.store().map_err(RegisterKnownResolutionError::Infra)?;
        let new_kr = knowledge::NewKnownResolution {
            signal_set,
            applicability: applicability.to_string(),
            answer: answer.to_string(),
            origin,
            created_by: ctx.actor.sub.clone(),
            created_by_email: ctx.actor.email.clone(),
            rationale_text: rationale_text.map(str::to_string),
            manual_section_keys: manual_section_keys.to_vec(),
        };
        let kr_id = store
            .insert_known_resolution(&ctx.schema, &new_kr, ctx.manual_schema)
            .await
            .map_err(RegisterKnownResolutionError::Infra)?;
        let audit_event_id = self
            .audit(ctx, "kr_insert", None, vec![kr_id.clone()])
            .await
            .map_err(RegisterKnownResolutionError::Infra)?;
        Ok((kr_id, audit_event_id))
    }
}

/// Issue #28 C1 是正: `demote_case_to_out_of_scope` が case 属性を実際に顧客へ返した内容
/// （取扱外定型応答）へ一致させる純関数。`existing`（`question` / `actor` 等を含む
/// 既存属性の全体）を土台に、`last_decision` を `out_of_scope_product` へ上書きし、
/// `last_kr_id` / `last_evidence_keys` / `last_evidence_kind` を消去し、
/// `discarded_signals` を `excluded_signals`（CSV、既存値と union）へ追記する。
/// `question` を含む無関係な既存属性は `existing.clone()` を土台にするため保持される。
fn merge_out_of_scope_demotion_attributes(
    existing: &std::collections::HashMap<String, String>,
    discarded_signals: &signal::SignalSet,
) -> std::collections::HashMap<String, String> {
    let mut merged = existing.clone();
    merged.insert(
        "last_decision".to_string(),
        "out_of_scope_product".to_string(),
    );
    merged.insert("last_kr_id".to_string(), String::new());
    merged.insert("last_evidence_keys".to_string(), String::new());
    merged.insert("last_evidence_kind".to_string(), String::new());
    let mut excluded = knowledge::csv_signals(
        existing
            .get("excluded_signals")
            .map(String::as_str)
            .unwrap_or(""),
    );
    excluded.extend(discarded_signals.iter().cloned());
    merged.insert(
        "excluded_signals".to_string(),
        knowledge::signals_to_csv(&excluded),
    );
    merged
}

/// Issue #61 design doc §2.3 手順1: 新しく作られた case の既存属性（`existing`。`evaluate()`
/// がこの直前に書き込んだ `product_models` / `last_decision` 等を含む）を土台に、
/// `previous_case_id`（旧 case の case_id）だけを重ねる read-merge-write（
/// `merge_conv_state_attributes` / `merge_out_of_scope_demotion_attributes` と同じ形。
/// vegapunk の `UpsertNodes` は全置換のため、部分送信は既存属性を消す）。
fn merge_case_switch_attributes(
    existing: &std::collections::HashMap<String, String>,
    previous_case_id: &str,
) -> std::collections::HashMap<String, String> {
    let mut merged = existing.clone();
    merged.insert("previous_case_id".to_string(), previous_case_id.to_string());
    merged
}

/// case 切り替え監査（Issue #61 design doc §2.3 手順4）に積む内容。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CaseSwitchAuditFields {
    decision: String,
    governing_norm_ids: Vec<String>,
    retrieved_node_ids: Vec<String>,
}

/// 監査内容の組み立て。引数に発話本文（message / question）が存在しないことが「発話を
/// 記録しない」ことの構造的保証になる。
fn case_switch_audit_fields(
    schema: &str,
    previous_case_id: &str,
    new_case_id: &str,
    previous_product_models: &str,
    matched_models: &[String],
) -> CaseSwitchAuditFields {
    CaseSwitchAuditFields {
        decision: "case_switch:product_switch".to_string(),
        governing_norm_ids: vec![
            format!("previous_product_models={previous_product_models}"),
            format!("matched_models={}", matched_models.join(",")),
        ],
        retrieved_node_ids: vec![
            knowledge::harness_node_id(schema, "support_case", previous_case_id),
            knowledge::harness_node_id(schema, "support_case", new_case_id),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn harness_for_test() -> Harness {
        harness_for_test_with_lexicon(r#"{"signals":[]}"#)
    }

    /// [`harness_for_test`] の lexicon だけ差し替えられる版。`register_known_resolution` の
    /// 「admission 成功 → insert/audit へ進む」経路を確認するには、語彙に最低 1 つ signal が
    /// 要る（既定の空語彙では admission が常に「unknown signal」で拒否され、insert/audit へ
    /// 到達できない）。
    fn harness_for_test_with_lexicon(lexicon_json: &str) -> Harness {
        let dir = std::env::temp_dir().join(format!("harness-test-{}", uuid::Uuid::new_v4()));
        // build() と同じく単一の lexicon を normalizer / lexicon / extractor で共有する。
        let lexicon = Arc::new(signal::LexiconNormalizer::from_json(lexicon_json).unwrap());
        Harness {
            // config actor ホワイトリスト廃止（authn.rs 参照）に伴い、Authenticator は
            // project schema 一覧のみを受け取る。email 突合はしない。
            authenticator: authn::Authenticator::new(vec!["sivira-cs-demo".to_string()]),
            normalizer: lexicon.clone(),
            // LLM 未設定（enabled = false 相当）→ lexicon 単独の extractor。
            extractor: Arc::new(extraction::HybridExtractor::new(lexicon.clone(), None)),
            product_reference_extractor: extraction::ProductReferenceExtractor::new(None),
            lexicon,
            ng: egress::NgDictionary::from_json(
                r#"{"block_terms":[],"abstain_terms":[],"customer_leak_terms":[]}"#,
            )
            .unwrap(),
            worm: Arc::new(audit::WormAuditLog::open(&dir.join("audit.jsonl")).unwrap()),
            knowledge: None,
            thresholds: decision::Thresholds {
                low: 0.6,
                mid: 0.8,
                high: 0.95,
            },
            grading: grading::GradingThresholds {
                promote_approvals: 3,
                promote_approvers: 2,
                promote_max_rejection_rate: 0.2,
                demote_rejections: 2,
            },
            queue_path: dir.join("queue.jsonl"),
            grade_lock: tokio::sync::Mutex::new(()),
            manual: None,
            corpus: None,
            default_route: "triage".to_string(),
            vector_route_enabled: false,
            // 返信文下書きはデモ用で既定 off。テストは判定そのものを見るため常に無効。
            reply_drafter: None,
            reply_draft_max_tokens: 700,
            // VegapunkClient の実接続を要求するため、`manual` / `corpus` と同じ理由で
            // 同期テストヘルパでは構築しない（`product_gate.rs` の非同期テストが別途カバーする）。
            product_gate: None,
            // Jev はデモ用で既定 off。判定そのものを見るテストは常に無効（Issue #58 の
            // wiremock 統合テストは `api.rs` 側で専用の Harness を組み立てる）。
            jev_client: None,
            kr_applicability: None,
            excluded_known_resolution_ids: Vec::new(),
            warned_unmatched_excluded_ids: Default::default(),
        }
    }

    fn test_actor() -> authn::Actor {
        authn::Actor {
            sub: "google-sub:101572111487015263315".to_string(),
            role: authn::Role::Supervisor,
            allowed_schemas: vec!["sivira-cs-demo".to_owned()],
            email: "op@sivira.co".to_string(),
        }
    }

    // ---- should_draft_reply（Issue #78） ----
    //
    // `evaluate()` 自体を通すテストの土台（vegapunk クライアントのスタブ等）が既存テストに無い
    // ため（`harness_for_test()` は `knowledge: None` で構築され `evaluate()` は即座に
    // `Err` を返す）、design doc §4 のとおり純関数（`second_stage_short_circuits` /
    // `should_draft_reply`）を直接テストする。`evaluate()` がこの 2 関数を呼ぶだけであることと、
    // 各経路が二段目ゲートと同じ allowlist を方針に載せることはコードレビューで担保する。
    fn response_allowlist_fixture() -> product_gate::ProductAllowlist {
        product_gate::ProductAllowlist::from_models(vec!["ADC-V724".to_string()])
    }

    fn foreign_reference(surface: &str) -> product_gate::ProductReference {
        product_gate::ProductReference {
            surface: surface.to_string(),
            resolution: product_gate::ProductReferenceResolution::Foreign,
            matched_model: None,
        }
    }

    #[test]
    fn second_stage_short_circuits_is_false_for_always() {
        let refs = vec![foreign_reference("ADC-VDB101")];
        assert!(!second_stage_short_circuits(
            &ReplyDraftPolicy::Always,
            &refs,
            "ADC-VDB101について教えてください"
        ));
    }

    #[test]
    fn second_stage_short_circuits_is_true_when_response_allowlist_confirms_a_foreign_reference() {
        let allow = response_allowlist_fixture();
        let refs = vec![foreign_reference("ADC-VDB101")];
        assert!(second_stage_short_circuits(
            &ReplyDraftPolicy::SkipWhenUnused {
                response_allowlist: &allow,
                already_escalated: false,
                partial_answer_enabled: true,
            },
            &refs,
            "ADC-VDB101について教えてください"
        ));
    }

    #[test]
    fn second_stage_short_circuits_uses_the_allowlist_carried_by_the_policy() {
        // 同じ製品参照・同じ質問でも、方針に載せた allowlist がその型番を取扱製品として
        // 含むなら打ち切らない（matched_model なしの surface 自体が allowlist veto を受ける）。
        let allow_with_it = product_gate::ProductAllowlist::from_models(vec![
            "ADC-V724".to_string(),
            "ADC-VDB101".to_string(),
        ]);
        let refs = vec![foreign_reference("ADC-VDB101")];
        assert!(!second_stage_short_circuits(
            &ReplyDraftPolicy::SkipWhenUnused {
                response_allowlist: &allow_with_it,
                already_escalated: false,
                partial_answer_enabled: true,
            },
            &refs,
            "ADC-VDB101について教えてください"
        ));
    }

    #[test]
    fn second_stage_short_circuits_emits_no_warning_even_when_a_veto_occurs() {
        // 取扱内型番を matched_model に持つ自己矛盾出力は veto される。この veto の警告は応答側の
        // 判定で 1 回だけ出すため、事前判定は警告を出さない（Issue #83）。
        let allow = response_allowlist_fixture();
        let refs = vec![product_gate::ProductReference {
            surface: "ADC-VDB101".to_string(),
            resolution: product_gate::ProductReferenceResolution::Foreign,
            matched_model: Some("ADC-V724".to_string()),
        }];
        let (short_circuits, logs) = crate::test_support::capture_logs(|| {
            second_stage_short_circuits(
                &ReplyDraftPolicy::SkipWhenUnused {
                    response_allowlist: &allow,
                    already_escalated: false,
                    partial_answer_enabled: true,
                },
                &refs,
                "ADC-VDB101について教えてください",
            )
        });
        let warnings = crate::test_support::filter_warn_and_error_lines(&logs);
        assert!(!short_circuits, "veto された参照では打ち切らない");
        assert!(
            warnings.is_empty(),
            "事前判定は警告を出してはならない: {warnings}"
        );
    }

    // `ExtractionMode` の全バリアント。バリアント追加時に網羅が漏れないよう、この match は
    // ワイルドカードを使わない（コンパイルエラーで気づく）。
    fn all_extraction_modes() -> [extraction::ExtractionMode; 3] {
        use extraction::ExtractionMode::{Hybrid, LexiconFallback, LexiconOnly};
        let modes = [LexiconOnly, Hybrid, LexiconFallback];
        for m in modes {
            match m {
                LexiconOnly | Hybrid | LexiconFallback => {}
            }
        }
        modes
    }

    fn allowed_decision() -> decision::AnswerDecision {
        decision::AnswerDecision::Allowed {
            source: decision::AnswerSource::Manual,
            evidence_section_keys: vec!["sec-a".to_string()],
            known_resolution_id: None,
            stakes: decision::Stakes::Low,
            threshold: 0.6,
        }
    }

    #[test]
    fn should_draft_reply_is_false_for_skip_when_unused_when_decision_is_escalate_in_any_mode() {
        let allow = response_allowlist_fixture();
        let skip = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: true,
        };
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        for mode in all_extraction_modes() {
            for short_circuits in [false, true] {
                assert!(
                    !should_draft_reply(&skip, &decision, mode, short_circuits, false),
                    "Escalate must not draft under SkipWhenUnused \
                     (mode={mode:?}, second_stage={short_circuits})"
                );
            }
        }
    }

    #[test]
    fn should_draft_reply_is_false_for_skip_when_unused_when_allowed_but_lexicon_fallback() {
        let allow = response_allowlist_fixture();
        let skip = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: true,
        };
        for short_circuits in [false, true] {
            assert!(
                !should_draft_reply(
                    &skip,
                    &allowed_decision(),
                    extraction::ExtractionMode::LexiconFallback,
                    short_circuits,
                    false
                ),
                "second_stage={short_circuits}"
            );
        }
    }

    #[test]
    fn should_draft_reply_is_false_for_skip_when_unused_when_allowed_but_second_stage_short_circuits(
    ) {
        let allow = response_allowlist_fixture();
        let skip = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: true,
        };
        for mode in all_extraction_modes() {
            assert!(
                !should_draft_reply(&skip, &allowed_decision(), mode, true, false),
                "second-stage gate discards the evaluate() outcome, so no draft (mode={mode:?})"
            );
        }
    }

    #[test]
    fn should_draft_reply_is_true_for_skip_when_unused_when_allowed_and_not_lexicon_fallback_and_no_short_circuit(
    ) {
        let allow = response_allowlist_fixture();
        let skip = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: true,
        };
        for mode in all_extraction_modes()
            .into_iter()
            .filter(|m| *m != extraction::ExtractionMode::LexiconFallback)
        {
            assert!(
                should_draft_reply(&skip, &allowed_decision(), mode, false, false),
                "Allowed must draft under SkipWhenUnused (mode={mode:?})"
            );
        }
    }

    #[test]
    fn should_draft_reply_is_true_for_always_regardless_of_decision_mode_and_second_stage() {
        let escalate =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        for mode in all_extraction_modes() {
            for short_circuits in [false, true] {
                assert!(
                    should_draft_reply(
                        &ReplyDraftPolicy::Always,
                        &escalate,
                        mode,
                        short_circuits,
                        false
                    ),
                    "Always must draft on Escalate (mode={mode:?}, second_stage={short_circuits})"
                );
                assert!(
                    should_draft_reply(
                        &ReplyDraftPolicy::Always,
                        &allowed_decision(),
                        mode,
                        short_circuits,
                        false
                    ),
                    "Always must draft on Allowed (mode={mode:?}, second_stage={short_circuits})"
                );
            }
        }
    }

    fn skip_policy_gate(
        decision: &decision::AnswerDecision,
        mode: extraction::ExtractionMode,
        short_circuits: bool,
        partial_answer_ok: bool,
    ) -> bool {
        let allow = response_allowlist_fixture();
        let skip = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: true,
        };
        should_draft_reply(&skip, decision, mode, short_circuits, partial_answer_ok)
    }

    #[test]
    fn should_draft_reply_is_true_for_escalate_with_partial_answer_ok_in_hybrid_mode() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        assert!(skip_policy_gate(
            &decision,
            extraction::ExtractionMode::Hybrid,
            false,
            true
        ));
    }

    #[test]
    fn should_draft_reply_is_false_for_partial_answer_ok_when_lexicon_fallback() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        assert!(!skip_policy_gate(
            &decision,
            extraction::ExtractionMode::LexiconFallback,
            false,
            true
        ));
    }

    #[test]
    fn should_draft_reply_is_false_for_partial_answer_ok_when_second_stage_short_circuits() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        assert!(!skip_policy_gate(
            &decision,
            extraction::ExtractionMode::Hybrid,
            true,
            true
        ));
    }

    #[test]
    fn should_draft_reply_is_false_for_always_when_product_unidentified() {
        let decision = escalate_for_contract_test(
            3,
            decision::EscalateReason::ProductUnidentified,
            Vec::new(),
        );
        for mode in all_extraction_modes() {
            assert!(!should_draft_reply(
                &ReplyDraftPolicy::Always,
                &decision,
                mode,
                false,
                false
            ));
        }
    }

    #[test]
    fn should_draft_reply_is_false_for_escalate_without_partial_answer_ok() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        assert!(!skip_policy_gate(
            &decision,
            extraction::ExtractionMode::Hybrid,
            false,
            false
        ));
    }

    fn turn_only_regression_signals() -> (signal::SignalSet, signal::SignalSet) {
        let signals = signals_from(&["continuous_recording"]);
        let accumulated = signals_from(&["contract_billing_question", "continuous_recording"]);
        (signals, accumulated)
    }

    fn decide_with_bundled_rules_and_high_manual_score(
        question_signals: &signal::SignalSet,
    ) -> decision::AnswerDecision {
        let rules = crate::test_support::load_bundled_escalation_rules();
        let thresholds = decision::Thresholds {
            low: 0.6,
            mid: 0.8,
            high: 0.95,
        };
        decision::decide(&decision::DecisionInput {
            question_signals,
            question_raw: "24時間録画対応されているか",
            rules: &rules,
            domains: &[],
            resolutions: &[],
            best_manual_score: Some(0.9),
            best_manual_sections: &[],
            stakes_input: decision::StakesInput {
                mandatory_domain_near: false,
                ng_near_hit: false,
                hazard_signal_count: 0,
            },
            thresholds: &thresholds,
            default_route: "triage",
            product_identified: true,
            product_dependent: true,
            known_resolution: None,
        })
    }

    #[test]
    fn already_escalated_turn_only_allowed_decision_composes_an_answer_not_the_fixed_reply() {
        let (signals, accumulated) = turn_only_regression_signals();
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &response_allowlist_fixture(),
            already_escalated: true,
            partial_answer_enabled: true,
        };
        let (decide_signals, basis) = decide_signals_for_policy(&policy, &signals, &accumulated);
        assert_eq!(decide_signals, &signals);
        assert_eq!(basis, DecisionBasis::TurnOnly);
        assert!(matches!(
            decide_with_bundled_rules_and_high_manual_score(decide_signals),
            decision::AnswerDecision::Allowed { .. }
        ));

        let mut conv = conv_state_with(false, None);
        conv.escalation_confirmed = true;
        let draft = "24時間録画に対応しています。".to_string();
        let case_id = "case-12345678-abcd";
        let hours_label = "平日 10:00〜18:00";
        let reply = crate::api::compose_answer_reply_text(
            &conv,
            draft.clone(),
            case_id,
            &escalation_reply::SupportHours::registered(hours_label, false),
        );

        assert_eq!(
            reply,
            escalation_reply::build_answer_in_escalated_case(&draft, case_id, hours_label, false)
        );
        assert_ne!(
            reply,
            escalation_reply::build_already_escalated_reply(
                case_id,
                hours_label,
                conv.awaiting_time_pref,
                false
            ),
            "continuous_recording の回帰: 取次済み case でも Allowed なら固定返信ではなく回答になること"
        );
    }

    #[test]
    fn decide_signals_for_policy_uses_accumulated_signals_when_not_already_escalated() {
        let allow = response_allowlist_fixture();
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: true,
        };
        let (signals, accumulated) = turn_only_regression_signals();
        let (decide_signals, basis) = decide_signals_for_policy(&policy, &signals, &accumulated);
        assert_eq!(decide_signals, &accumulated);
        assert_eq!(basis, DecisionBasis::Accumulated);
        assert!(matches!(
            decide_with_bundled_rules_and_high_manual_score(decide_signals),
            decision::AnswerDecision::Escalate { layer: 1, .. }
        ));
    }

    fn symptom_history() -> Vec<reply::ReplyHistoryTurn> {
        vec![
            reply::ReplyHistoryTurn {
                role: reply::ReplyHistoryRole::Customer,
                text: "赤いランプが点滅してる".to_string(),
            },
            reply::ReplyHistoryTurn {
                role: reply::ReplyHistoryRole::Assistant,
                text: "型番を教えてください".to_string(),
            },
        ]
    }

    #[test]
    fn classifier_window_carries_customer_turns_only_for_a_case_that_is_not_escalated() {
        let allowlist = product_gate::ProductAllowlist::from_models(vec!["ADC-V724".to_string()]);
        let customer_turns = vec!["赤いランプが点滅してる".to_string()];
        let cases = [
            (ReplyDraftPolicy::Always, customer_turns.clone()),
            (
                ReplyDraftPolicy::SkipWhenUnused {
                    response_allowlist: &allowlist,
                    already_escalated: false,
                    partial_answer_enabled: true,
                },
                customer_turns,
            ),
            (
                ReplyDraftPolicy::SkipWhenUnused {
                    response_allowlist: &allowlist,
                    already_escalated: true,
                    partial_answer_enabled: true,
                },
                Vec::new(),
            ),
        ];
        for (policy, expected) in cases {
            assert_eq!(
                classifier_window(already_escalated_for_policy(&policy), &symptom_history()),
                expected
            );
        }
    }

    #[test]
    fn decide_signals_for_policy_uses_accumulated_signals_for_always() {
        let (signals, accumulated) = turn_only_regression_signals();
        let (decide_signals, basis) =
            decide_signals_for_policy(&ReplyDraftPolicy::Always, &signals, &accumulated);
        assert_eq!(decide_signals, &accumulated);
        assert_eq!(basis, DecisionBasis::Accumulated);
    }

    #[test]
    fn append_turn_only_suffix_appends_only_for_turn_only() {
        assert_eq!(
            append_turn_only_suffix("allowed:Manual".to_string(), DecisionBasis::TurnOnly),
            "allowed:Manual:turn_only"
        );
        assert_eq!(
            append_turn_only_suffix("escalate:layer1".to_string(), DecisionBasis::TurnOnly),
            "escalate:layer1:turn_only"
        );
    }

    #[test]
    fn append_turn_only_suffix_leaves_accumulated_labels_unchanged() {
        assert_eq!(
            append_turn_only_suffix("allowed:Manual".to_string(), DecisionBasis::Accumulated),
            "allowed:Manual"
        );
    }

    // ---- plan_reply_draft（design doc 2026-10-07-partial-answer-with-handoff §3.1・§3.6） ----

    /// design doc §3.1 の取り次ぐ項目の非空フィクスチャ。`plan_for` を使うテストの大半は
    /// 「取り次ぐ項目が1つ以上ある」以外の条件を見るためのものなので、これを渡して空判定の
    /// 分岐（タスク1で追加）と混同しないようにする。
    fn handoff_items_fixture() -> Vec<handoff_items::HandoffItem> {
        vec![handoff_items::HandoffItem {
            label: "初期費用・設置工事費に関するご質問".to_string(),
            signals: vec![signal::Signal::new("initial_cost_question")],
        }]
    }

    fn plan_for(
        policy: &ReplyDraftPolicy<'_>,
        decision: &decision::AnswerDecision,
        mode: extraction::ExtractionMode,
        best_manual_score: Option<f32>,
        handoff_items: &[handoff_items::HandoffItem],
    ) -> ReplyDraftPlan {
        plan_reply_draft(
            policy,
            decision,
            handoff_items,
            mode,
            false,
            best_manual_score,
            &harness_for_test().thresholds,
            true,
        )
    }

    fn escalate_hearing_none() -> decision::AnswerDecision {
        escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new())
    }

    fn escalate_hearing_declared() -> decision::AnswerDecision {
        decision::AnswerDecision::Escalate {
            reason: decision::EscalateReason::RegulatedOrSafety,
            layer: 1,
            route_to: "triage".to_string(),
            disclosure_scope: decision::DisclosureScope::ConfirmingWithTeam,
            audit_required: true,
            missing: Vec::new(),
            hearing: Some(rules::HearingContract::ProductAndSymptom),
            customer_ack: None,
            known_resolution_id: None,
        }
    }

    #[test]
    fn is_partial_answer_draft_requires_both_partial_answer_ok_and_a_generated_draft() {
        let cases = [
            (true, Some("下書き"), true),
            (true, None, false),
            (false, Some("下書き"), false),
            (false, None, false),
        ];
        for (partial_answer_ok, draft, expected) in cases {
            assert_eq!(
                is_partial_answer_draft(partial_answer_ok, draft),
                expected,
                "partial_answer_ok={partial_answer_ok} draft={draft:?}"
            );
        }
    }

    #[test]
    fn plan_reply_draft_generates_a_partial_answer_for_an_unescalated_eligible_escalate() {
        let allow = response_allowlist_fixture();
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: true,
        };
        let plan = plan_for(
            &policy,
            &escalate_hearing_none(),
            extraction::ExtractionMode::Hybrid,
            Some(0.9),
            &handoff_items_fixture(),
        );
        assert_eq!(
            plan,
            ReplyDraftPlan {
                generate: true,
                partial_answer_ok: true
            }
        );
    }

    #[test]
    fn plan_reply_draft_generates_a_partial_answer_even_when_the_case_is_already_escalated() {
        let allow = response_allowlist_fixture();
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: true,
            partial_answer_enabled: true,
        };
        let plan = plan_for(
            &policy,
            &escalate_hearing_none(),
            extraction::ExtractionMode::Hybrid,
            Some(0.9),
            &handoff_items_fixture(),
        );
        assert_eq!(
            plan,
            ReplyDraftPlan {
                generate: true,
                partial_answer_ok: true
            }
        );
    }

    #[test]
    fn plan_reply_draft_does_not_generate_a_partial_answer_when_partial_answer_is_disabled() {
        let allow = response_allowlist_fixture();
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: false,
        };
        let plan = plan_for(
            &policy,
            &escalate_hearing_none(),
            extraction::ExtractionMode::Hybrid,
            Some(0.9),
            &handoff_items_fixture(),
        );
        assert_eq!(
            plan,
            ReplyDraftPlan {
                generate: false,
                partial_answer_ok: false
            }
        );
    }

    #[test]
    fn plan_reply_draft_always_generates_but_is_not_partial_when_relevance_is_insufficient() {
        let plan = plan_for(
            &ReplyDraftPolicy::Always,
            &escalate_hearing_none(),
            extraction::ExtractionMode::Hybrid,
            Some(0.1),
            &handoff_items_fixture(),
        );
        assert_eq!(
            plan,
            ReplyDraftPlan {
                generate: true,
                partial_answer_ok: false
            }
        );
    }

    #[test]
    fn plan_reply_draft_always_ignores_already_escalated_for_partial_eligibility() {
        let plan = plan_for(
            &ReplyDraftPolicy::Always,
            &escalate_hearing_none(),
            extraction::ExtractionMode::Hybrid,
            Some(0.9),
            &handoff_items_fixture(),
        );
        assert!(plan.generate);
        assert!(plan.partial_answer_ok);
    }

    #[test]
    fn plan_reply_draft_generates_without_partial_for_skip_when_unused_allowed() {
        let allow = response_allowlist_fixture();
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: true,
        };
        // Allowed は handoff_items の値に関わらず partial_answer_ok が false になるので、空で構わない。
        let plan = plan_for(
            &policy,
            &allowed_decision(),
            extraction::ExtractionMode::Hybrid,
            Some(0.9),
            &[],
        );
        assert_eq!(
            plan,
            ReplyDraftPlan {
                generate: true,
                partial_answer_ok: false
            }
        );
    }

    #[test]
    fn plan_reply_draft_does_not_generate_a_partial_answer_under_lexicon_fallback() {
        let allow = response_allowlist_fixture();
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: true,
        };
        let plan = plan_for(
            &policy,
            &escalate_hearing_none(),
            extraction::ExtractionMode::LexiconFallback,
            Some(0.9),
            &handoff_items_fixture(),
        );
        assert!(!plan.generate);
    }

    #[test]
    fn plan_reply_draft_does_not_generate_when_draft_generation_is_disabled() {
        let allow = response_allowlist_fixture();
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled: true,
        };
        let plan = plan_reply_draft(
            &policy,
            &escalate_hearing_none(),
            &handoff_items_fixture(),
            extraction::ExtractionMode::Hybrid,
            false,
            Some(0.9),
            &harness_for_test().thresholds,
            false,
        );
        assert!(!plan.partial_answer_ok);
        assert!(!plan.generate);
    }

    // ---- record_partial_answer_skip（design doc §3.1「見送りの記録」） ----

    /// `record_partial_answer_skip` を呼び、出た INFO 以上のログのうち見送りの記録の行だけを返す。
    fn skip_log_lines(
        decision: &decision::AnswerDecision,
        handoff_items: &[handoff_items::HandoffItem],
        best_manual_score: Option<f32>,
        partial_answer_enabled: bool,
        draft_generation_enabled: bool,
    ) -> Vec<String> {
        let allow = response_allowlist_fixture();
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled,
        };
        let thresholds = harness_for_test().thresholds;
        let ((), logs) = crate::test_support::capture_logs(|| {
            record_partial_answer_skip(
                "req-skip-1",
                "case-skip-1",
                decision,
                handoff_items,
                best_manual_score,
                &thresholds,
                &policy,
                draft_generation_enabled,
            );
        });
        logs.lines()
            .filter(|line| line.contains("partial-answer draft was not attempted"))
            .map(str::to_string)
            .collect()
    }

    fn assert_single_skip_line(lines: &[String], reason: &str) {
        assert_eq!(lines.len(), 1, "expected exactly one skip line: {lines:?}");
        let line = &lines[0];
        assert!(line.contains("INFO"), "{line}");
        assert!(line.contains(reason), "{line}");
        assert!(line.contains("req-skip-1"), "{line}");
        assert!(line.contains("case-skip-1"), "{line}");
    }

    #[test]
    fn record_partial_answer_skip_logs_insufficient_relevance_with_score_and_low_threshold() {
        let low = harness_for_test().thresholds.low;
        let lines = skip_log_lines(
            &escalate_hearing_none(),
            &handoff_items_fixture(),
            Some(low - 0.01),
            true,
            true,
        );
        assert_single_skip_line(&lines, "InsufficientRelevance");
        assert!(lines[0].contains("best_manual_score"), "{}", lines[0]);
        assert!(
            lines[0].contains(&format!("low_threshold={low}")),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains(&format!("{}", low - 0.01)),
            "{}",
            lines[0]
        );
    }

    #[test]
    fn record_partial_answer_skip_logs_insufficient_relevance_when_score_is_unavailable() {
        let lines = skip_log_lines(
            &escalate_hearing_none(),
            &handoff_items_fixture(),
            None,
            true,
            true,
        );
        assert_single_skip_line(&lines, "InsufficientRelevance");
        assert!(lines[0].contains("best_manual_score=None"), "{}", lines[0]);
    }

    #[test]
    fn record_partial_answer_skip_logs_partial_answer_disabled() {
        let lines = skip_log_lines(
            &escalate_hearing_none(),
            &handoff_items_fixture(),
            Some(0.9),
            false,
            true,
        );
        assert_single_skip_line(&lines, "PartialAnswerDisabled");
    }

    #[test]
    fn record_partial_answer_skip_logs_draft_generation_disabled() {
        let lines = skip_log_lines(
            &escalate_hearing_none(),
            &handoff_items_fixture(),
            Some(0.9),
            true,
            false,
        );
        assert_single_skip_line(&lines, "DraftGenerationDisabled");
    }

    #[test]
    fn record_partial_answer_skip_logs_for_a_layer2_escalate_too() {
        let decision =
            escalate_for_contract_test(2, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        let lines = skip_log_lines(&decision, &handoff_items_fixture(), Some(0.9), false, true);
        assert_single_skip_line(&lines, "PartialAnswerDisabled");
    }

    #[test]
    fn record_partial_answer_skip_does_not_log_for_a_layer3_escalate() {
        let decision =
            escalate_for_contract_test(3, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        let lines = skip_log_lines(&decision, &handoff_items_fixture(), None, false, false);
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn record_partial_answer_skip_does_not_log_for_an_allowed_decision() {
        let lines = skip_log_lines(&allowed_decision(), &[], None, false, false);
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn record_partial_answer_skip_does_not_log_when_the_partial_answer_is_eligible() {
        let lines = skip_log_lines(
            &escalate_hearing_none(),
            &handoff_items_fixture(),
            Some(0.9),
            true,
            true,
        );
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn record_partial_answer_skip_logs_hearing_declared_without_claiming_the_acknowledgement_fallback(
    ) {
        let lines = skip_log_lines(
            &escalate_hearing_declared(),
            &handoff_items_fixture(),
            Some(0.9),
            true,
            true,
        );
        assert_single_skip_line(&lines, "HearingDeclared");
        assert!(
            !lines[0].contains("falling back to the acknowledgement-text path"),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains("has_enough_info"),
            "expected the log to name the later Jev has_enough_info judgment: {}",
            lines[0]
        );
    }

    // ---- suppressed_ack_rule_ids（Issue #79） ----

    fn signals_from(values: &[&str]) -> signal::SignalSet {
        values.iter().map(|v| signal::Signal::new(*v)).collect()
    }

    fn rule_for_ack_test(
        id: &str,
        condition: &[&str],
        customer_ack: Option<&str>,
    ) -> rules::EscalationRule {
        rules::EscalationRule {
            id: id.to_string(),
            condition: signals_from(condition),
            route: "support_desk".to_string(),
            owner: None,
            binding: rules::Binding::Mandatory,
            hearing: None,
            customer_ack: customer_ack.map(str::to_string),
        }
    }

    #[test]
    fn suppressed_ack_rule_ids_is_none_when_decision_is_not_escalate() {
        let rules = vec![rule_for_ack_test("a", &["x"], Some("受け止め文"))];
        assert_eq!(
            suppressed_ack_rule_ids(&allowed_decision(), &rules, &signals_from(&["x"])),
            None
        );
    }

    #[test]
    fn suppressed_ack_rule_ids_is_none_when_escalate_layer_is_not_1() {
        let decision =
            escalate_for_contract_test(2, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        let rules = vec![
            rule_for_ack_test("a", &["x"], Some("受け止め文a")),
            rule_for_ack_test("b", &["y"], Some("受け止め文b")),
        ];
        assert_eq!(
            suppressed_ack_rule_ids(&decision, &rules, &signals_from(&["x", "y"])),
            None
        );
    }

    #[test]
    fn suppressed_ack_rule_ids_is_none_when_only_one_rule_matches() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        let rules = vec![
            rule_for_ack_test("a", &["x"], Some("受け止め文")),
            rule_for_ack_test("b", &["y"], Some("別の受け止め文")),
        ];
        // 累積 signal 集合は "x" だけ: ルール a のみマッチする。
        assert_eq!(
            suppressed_ack_rule_ids(&decision, &rules, &signals_from(&["x"])),
            None
        );
    }

    #[test]
    fn suppressed_ack_rule_ids_is_none_when_multiple_match_but_none_declare_an_ack() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        let rules = vec![
            rule_for_ack_test("a", &["x"], None),
            rule_for_ack_test("b", &["y"], None),
        ];
        assert_eq!(
            suppressed_ack_rule_ids(&decision, &rules, &signals_from(&["x", "y"])),
            None
        );
    }

    #[test]
    fn suppressed_ack_rule_ids_returns_sorted_ids_when_multiple_match_and_one_declares_an_ack() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        let rules = vec![
            rule_for_ack_test("zeta-rule", &["x"], None),
            rule_for_ack_test("alpha-rule", &["y"], Some("受け止め文")),
        ];
        assert_eq!(
            suppressed_ack_rule_ids(&decision, &rules, &signals_from(&["x", "y"])),
            Some(vec!["alpha-rule".to_string(), "zeta-rule".to_string()])
        );
    }

    #[test]
    fn begin_produces_request_context_with_enforced_schema() {
        let harness = harness_for_test();
        let ctx = harness
            .begin(
                &test_actor(),
                "sivira-cs-demo",
                crate::config::ManualSchemaKind::LegacySection,
            )
            .expect("begin");
        assert_eq!(ctx.schema, "sivira-cs-demo");
        // F4: actor の主識別子は安定した Google sub 由来（authn.rs 参照）。
        // email は当時の値として別フィールドに載る。
        assert_eq!(ctx.actor.sub, "google-sub:101572111487015263315");
        assert_eq!(ctx.actor.email, "op@sivira.co");
        assert!(!ctx.request_id.is_empty());
    }

    /// Issue #58: `record_jev_hearing_decision` は通常の `audit`/`audit_with_nodes` とは別に、
    /// `jev_has_enough_info` を伴う専用の監査行を書く。ラベルと値が両方 WORM ログへそのまま
    /// 残ることを固定する。
    #[tokio::test]
    async fn record_jev_hearing_decision_appends_jev_has_enough_info_to_worm_log() {
        let dir = std::env::temp_dir().join(format!("harness-jev-audit-{}", uuid::Uuid::new_v4()));
        let worm = Arc::new(audit::WormAuditLog::open(&dir.join("audit.jsonl")).unwrap());
        let harness = Harness {
            worm: worm.clone(),
            ..harness_for_test()
        };
        let ctx = harness
            .begin(
                &test_actor(),
                "sivira-cs-demo",
                crate::config::ManualSchemaKind::LegacySection,
            )
            .expect("begin");

        harness
            .record_jev_hearing_decision(&ctx, "jev_hearing:clarify", 0.14)
            .await;

        let body = std::fs::read_to_string(dir.join("audit.jsonl")).expect("read worm log");
        let line: serde_json::Value = serde_json::from_str(body.lines().next().unwrap()).unwrap();
        assert_eq!(line["decision"], "jev_hearing:clarify");
        assert_eq!(line["jev_has_enough_info"], serde_json::json!(0.14));
        assert_eq!(line["request_id"], ctx.request_id);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// W1 回帰: 起票者（attempt.actor_email）と承認者（outcome_actor_email）が別人のとき、
    /// それぞれの email が別フィールドへ入ること。両者が隣接して載るため、承認者側に email が
    /// 無いと起票者の email が承認者のものと誤読される。
    #[test]
    fn outcome_records_approver_email_separately_from_author_email() {
        let attempt: std::collections::HashMap<String, String> = [
            ("attempt_id", "att-001"),
            ("actor", "google-sub:author-sub"),
            ("actor_email", "author@sivira.co"),
            ("draft", "元の回答案"),
            ("known_resolution_id", "kr-001"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let approver = authn::Actor {
            sub: "google-sub:approver-sub".to_string(),
            email: "approver@sivira.co".to_string(),
            role: authn::Role::Supervisor,
            allowed_schemas: vec![],
        };
        let merged = merge_outcome_attributes(
            &attempt,
            "att-001",
            grading::AnswerOutcome::Resolved,
            &approver,
            Some("確認済み"),
        );
        // 起票者の記録は書き換わらない
        assert_eq!(merged["actor"], "google-sub:author-sub");
        assert_eq!(merged["actor_email"], "author@sivira.co");
        // 承認者は安定 ID と email の両方が承認者側フィールドに載る
        assert_eq!(merged["outcome_actor"], "google-sub:approver-sub");
        assert_eq!(merged["outcome_actor_email"], "approver@sivira.co");
        assert_eq!(merged["outcome"], "resolved");
        assert_eq!(merged["outcome_note"], "確認済み");
        // 既存属性（draft / KR 紐づけ）は read-merge-write で保持される
        assert_eq!(merged["draft"], "元の回答案");
        assert_eq!(merged["known_resolution_id"], "kr-001");
    }

    /// 境界: 起票者と承認者が同一人物でも、両フィールドに同じ値が入るだけで破綻しない。
    #[test]
    fn outcome_by_author_themselves_fills_both_email_fields() {
        let attempt: std::collections::HashMap<String, String> = [
            ("actor", "google-sub:same-sub"),
            ("actor_email", "same@sivira.co"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let actor = authn::Actor {
            sub: "google-sub:same-sub".to_string(),
            email: "same@sivira.co".to_string(),
            role: authn::Role::Supervisor,
            allowed_schemas: vec![],
        };
        let merged = merge_outcome_attributes(
            &attempt,
            "att-002",
            grading::AnswerOutcome::WrongAnswer,
            &actor,
            None,
        );
        assert_eq!(merged["actor_email"], "same@sivira.co");
        assert_eq!(merged["outcome_actor_email"], "same@sivira.co");
        assert_eq!(merged["outcome_note"], "");
        assert_eq!(merged["attempt_id"], "att-002");
    }

    // admission 層（Harness::admit_known_resolution）が legacy schema の rationale_text を
    // 拒否することの直接テスト（codex レビュー Suggestion 対応）。
    // legacy schema には Rationale ノード型が無いため、build 側で無視するのではなく
    // ここで fail closed にする必要がある。
    #[test]
    fn admit_known_resolution_rejects_rationale_text_on_legacy_schema() {
        let harness = harness_for_test();
        let ctx = RequestContext {
            actor: authn::Actor {
                sub: "sup-001".to_string(),
                email: "sup@sivira.co".to_string(),
                role: authn::Role::Supervisor,
                allowed_schemas: vec!["sivira-cs-demo".to_string()],
            },
            scope: scope::AccessScope {
                allowed_schemas: vec!["sivira-cs-demo".to_string()],
                max_sensitivity: None,
                label_allowlist: None,
            },
            schema: "sivira-cs-demo".to_string(),
            request_id: "req-test".to_string(),
            manual_schema: crate::config::ManualSchemaKind::LegacySection,
        };
        let err = harness
            .admit_known_resolution(&ctx, &["mold".to_string()], "answer", Some("because"), &[])
            .expect_err("legacy schema must reject rationale_text");
        assert!(
            err.to_string().contains("rationale_text"),
            "unexpected error: {err}"
        );
        // 根拠アンカーゼロ（section なし・rationale なし）も拒否（監査可能性）
        let err = harness
            .admit_known_resolution(&ctx, &["mold".to_string()], "answer", None, &[])
            .expect_err("KR without any evidence anchor must be rejected");
        assert!(
            err.to_string().contains("evidence anchor"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn admit_known_resolution_rejects_a_blank_answer() {
        let harness = harness_for_test_with_lexicon(
            r#"{ "signals": [
                { "signal": "mold", "class": "hazard", "surface_forms": ["カビ"] }
            ] }"#,
        );
        let ctx = RequestContext {
            actor: authn::Actor {
                sub: "sup-001".to_string(),
                email: "sup@sivira.co".to_string(),
                role: authn::Role::Supervisor,
                allowed_schemas: vec!["sivira-cs-demo".to_string()],
            },
            scope: scope::AccessScope {
                allowed_schemas: vec!["sivira-cs-demo".to_string()],
                max_sensitivity: None,
                label_allowlist: None,
            },
            schema: "sivira-cs-demo".to_string(),
            request_id: "req-test".to_string(),
            manual_schema: crate::config::ManualSchemaKind::LegacySection,
        };
        let anchors = ["sec#a".to_string()];
        for blank in ["", "   ", "\n\t "] {
            let err = harness
                .admit_known_resolution(&ctx, &["mold".to_string()], blank, None, &anchors)
                .expect_err("blank answer must be rejected");
            assert!(
                err.to_string().contains("invalid answer: empty"),
                "unexpected error: {err}"
            );
        }
        harness
            .admit_known_resolution(&ctx, &["mold".to_string()], "answer", None, &anchors)
            .expect("a non-blank answer must be admitted");
    }

    #[test]
    fn admit_known_resolution_rejects_an_answer_over_the_excerpt_limit() {
        let harness = harness_for_test_with_lexicon(
            r#"{ "signals": [
                { "signal": "mold", "class": "hazard", "surface_forms": ["カビ"] }
            ] }"#,
        );
        let ctx = supervisor_ctx(
            "sivira-cs-demo",
            crate::config::ManualSchemaKind::LegacySection,
        );
        let anchors = ["sec#a".to_string()];
        let limit = reply::MAX_EXCERPT_CHARS;
        harness
            .admit_known_resolution(
                &ctx,
                &["mold".to_string()],
                &"あ".repeat(limit),
                None,
                &anchors,
            )
            .expect("an answer exactly at the limit must be admitted");
        let err = harness
            .admit_known_resolution(
                &ctx,
                &["mold".to_string()],
                &"あ".repeat(limit + 1),
                None,
                &anchors,
            )
            .expect_err("an answer over the limit must be rejected")
            .to_string();
        assert!(err.contains(&limit.to_string()), "{err}");
        assert!(err.contains(&(limit + 1).to_string()), "{err}");
    }

    #[test]
    fn begin_rejects_out_of_scope_project() {
        let harness = harness_for_test();
        assert!(harness
            .begin(
                &test_actor(),
                "other-tenant",
                crate::config::ManualSchemaKind::LegacySection,
            )
            .is_err());
    }

    // ---- register_known_resolution（Issue #31: add_known_resolution と管理API訂正登録の
    // 共有 harness 入口）----

    fn supervisor_ctx(
        schema: &str,
        manual_schema: crate::config::ManualSchemaKind,
    ) -> RequestContext {
        RequestContext {
            actor: authn::Actor {
                sub: "google-sub:reg-test".to_string(),
                email: "reg-test@sivira.co".to_string(),
                role: authn::Role::Supervisor,
                allowed_schemas: vec![schema.to_string()],
            },
            scope: scope::AccessScope {
                allowed_schemas: vec![schema.to_string()],
                max_sensitivity: None,
                label_allowlist: None,
            },
            schema: schema.to_string(),
            request_id: "req-register-test".to_string(),
            manual_schema,
        }
    }

    /// admission 検証（`admit_known_resolution`）で拒否される入力は
    /// `RegisterKnownResolutionError::Admission` として返り、insert/audit（vegapunk gRPC、
    /// `knowledge: None` のため必ず失敗する）へは進まない。到達していれば `Infra` になるはず
    /// なので、`Admission` が返ること自体が「admission が insert より先に評価され、
    /// 失敗時はそこで止まる」ことの証拠になる。
    #[tokio::test]
    async fn register_known_resolution_rejects_empty_signals_before_touching_infra() {
        let harness = harness_for_test();
        let ctx = supervisor_ctx("sivira-cs-demo", crate::config::ManualSchemaKind::ManualV1);
        let err = harness
            .register_known_resolution(
                &ctx,
                &[],
                "回答文",
                "全ロット",
                Some("理由"),
                &[],
                "manual".to_string(),
            )
            .await
            .expect_err("empty signals must be rejected at admission");
        match err {
            RegisterKnownResolutionError::Admission(inner) => {
                assert!(
                    inner.to_string().contains("signals"),
                    "unexpected admission error: {inner}"
                );
            }
            RegisterKnownResolutionError::Infra(inner) => {
                panic!("must not reach the infra step on an admission failure: {inner}")
            }
        }
    }

    /// signal が語彙に無い場合も admission 段で拒否される（vocab チェック）。
    #[tokio::test]
    async fn register_known_resolution_rejects_unknown_signal() {
        let harness = harness_for_test(); // 空語彙
        let ctx = supervisor_ctx("sivira-cs-demo", crate::config::ManualSchemaKind::ManualV1);
        let err = harness
            .register_known_resolution(
                &ctx,
                &["mold".to_string()],
                "回答文",
                "全ロット",
                Some("理由"),
                &[],
                "manual".to_string(),
            )
            .await
            .expect_err("unknown signal must be rejected at admission");
        assert!(matches!(err, RegisterKnownResolutionError::Admission(_)));
    }

    /// admission を通過する入力（既知 signal・評価根拠あり・egress 通過）は insert 段へ進む。
    /// `knowledge: None` のテスト harness では insert が必ず失敗するため、`Infra` variant が
    /// 返ることが「admission を実際に通過した」ことの証拠になる（admission が拒否していれば
    /// `Admission` になるはずで、`Infra` はそちらを通過しない限り到達しない）。
    #[tokio::test]
    async fn register_known_resolution_reaches_infra_step_when_admission_passes() {
        let harness = harness_for_test_with_lexicon(
            r#"{ "signals": [
                { "signal": "mold", "class": "hazard", "surface_forms": ["カビ"] }
            ] }"#,
        );
        let ctx = supervisor_ctx("sivira-cs-demo", crate::config::ManualSchemaKind::ManualV1);
        let err = harness
            .register_known_resolution(
                &ctx,
                &["mold".to_string()],
                "回答文",
                "全ロット",
                Some("理由"),
                &[],
                "manual".to_string(),
            )
            .await
            .expect_err("knowledge: None must fail at the insert step");
        assert!(
            matches!(err, RegisterKnownResolutionError::Infra(_)),
            "admission-passing input must reach the infra step, got: {err:?}"
        );
    }

    // ---- 下書き生成と出口ゲートの**配線**（spec S1-4「egress 位置の固定」）----
    //
    // 以下 3 件は `draft_customer_reply` が生成結果を実際に `egress_gate` へ通していることを、
    // stub LLM に下書きを喋らせて検証する。**ゲート単体の判定テストではない**
    // （それは `egress.rs` の tests と `reply.rs` の
    // `egress_gate_blocks_and_abstains_on_ng_terms` が持つ）。
    //
    // ここを間接的な検証（ゲート単体の呼び出し）で済ませると、`draft_customer_reply` から
    // `egress_gate` の呼び出しを外しても**全テストが緑のまま NG 表現の統制だけが外れる**。

    fn operator_emit_context() -> egress::EmitContext {
        egress::EmitContext {
            channel: egress::EmitChannel::Operator,
        }
    }

    async fn stub_reply_harness(
        draft_text: &str,
    ) -> (Harness, crate::llm::test_support::RequestLog) {
        let body = serde_json::json!({
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": draft_text}],
        })
        .to_string();
        let (endpoint, log) = crate::llm::test_support::spawn_messages_stub(body).await;

        let dir = std::env::temp_dir().join(format!("harness-reply-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let key_path = dir.join("llm-api-key");
        std::fs::write(&key_path, "test-key\n").expect("write api key file");
        let drafter = crate::llm::AnthropicClient::from_config(&crate::config::LlmConfig {
            enabled: true,
            endpoint,
            api_key_file: Some(key_path.to_string_lossy().to_string()),
            ..Default::default()
        })
        .expect("llm client must build from the stub config")
        .expect("enabled = true with a readable key file must yield a client");

        let harness = Harness {
            reply_drafter: Some(drafter),
            ng: egress::production_ng_dictionary(),
            ..harness_for_test()
        };
        (harness, log)
    }

    /// stub LLM に `draft_text` をそのまま返させ、`draft_customer_reply` の結果と、stub が
    /// 実際に受け取った生リクエスト（`RequestLog`）を返す。
    ///
    /// `is_continuation` は `draft_customer_reply` へそのまま渡す。呼び出し側が `evaluate()` →
    /// `draft_customer_reply()` → `build_reply_system_prompt()` の素通し配線を検証できるよう、
    /// stub 到達済みの生リクエスト（system prompt を含む）を返す
    /// （`clarify.rs::draft_clarify_question_via_stub` と同じパターン）。
    ///
    /// `AnthropicClient` のフィールドは `llm.rs` で private なので `from_config` 経由で組む。
    /// API キーは env `CS_SUPPORT_LLM_API_KEY` が優先されるが、未設定の環境でも構築できるよう
    /// 一時ファイルを置く（stub は鍵を検証しない。ここで必要なのは「鍵が解決できて client が
    /// 構築されること」だけ）。env を書き換えないのは、並行テストと競合させないため。
    async fn draft_customer_reply_via_stub(
        draft_text: &str,
        is_continuation: bool,
    ) -> (
        Option<crate::llm::ReplyDraft>,
        crate::llm::test_support::RequestLog,
    ) {
        let (harness, log) = stub_reply_harness(draft_text).await;
        let decision = decision::AnswerDecision::Allowed {
            source: decision::AnswerSource::Manual,
            evidence_section_keys: vec!["sec-a".to_string()],
            known_resolution_id: None,
            stakes: decision::Stakes::Low,
            threshold: 0.6,
        };
        let hits = vec![SectionHit {
            section_key: "sec-a".to_string(),
            title_ja: "タイトル".to_string(),
            body_ja: Some("マニュアル本文".to_string()),
            body_en: None,
            translation_status: None,
            breadcrumb: Vec::new(),
            score: 0.9,
            source_url: None,
        }];
        // Issue #28 codex レビュー採用1: allowlist は `evaluate()` が判定前に取得済みのものを
        // 渡す設計になったため、`draft_customer_reply` 自体はもう schema も ProductGate も
        // 必要としない。このテストはその関数を直接呼ぶだけなので、allowlist を直接組み立てて
        // 渡す（実接続は張らない）。
        let allowlist = product_gate::ProductAllowlist::from_models(vec!["ADC-V724".to_string()]);
        let draft = harness
            .draft_customer_reply(
                "カメラが反応しません",
                "test-request-id",
                &decision,
                &hits,
                &[],
                &[],
                is_continuation,
                &allowlist,
                &[],
                false,
            )
            .await;
        (draft, log)
    }

    // ---- design doc 2026-10-07-partial-answer-with-handoff-design.md §3.1/§3.5: evaluate() の
    // 下書き生成ゲート（should_draft_reply(...) || can_draft_partial_answer(...)）----
    //
    // `evaluate()` 自体は vegapunk への実接続を要求するため（`harness_for_test()` は
    // `knowledge: None`）、ここでは `evaluate()` が実際に行う合成判断
    // （`can_draft_partial_answer` の結果を渡した `should_draft_reply`）を同じ純関数で計算した
    // うえで `draft_customer_reply` を直接呼ぶ（`draft_customer_reply_via_stub` と同じパターン）。

    /// `evaluate_style_draft_gate` 用の lexicon。design doc §3.5(3) の例と同じ surface_forms
    /// （「初期費用」「設置費」「工事費」「工事代金」）を持つ、`handoff_items_fixture()` の
    /// signal（`initial_cost_question`）用の最小 lexicon（`handoff_items.rs` の
    /// `lexicon_with_surface_forms` と同じ内容。歯止め（表層形照合）が signal から surface_forms
    /// を引けないと、accept_draft が常に通ってしまい歯止めの検証にならない）。
    const HANDOFF_LEXICON_JSON: &str = r#"{ "signals": [
        { "signal": "initial_cost_question", "class": "context",
          "surface_forms": ["初期費用", "設置費", "工事費", "工事代金"],
          "customer_label": "初期費用・設置工事費に関するご質問" }
    ] }"#;

    async fn evaluate_style_draft_gate(
        draft_text: &str,
        decision: &decision::AnswerDecision,
        best_manual_score: Option<f32>,
        partial_answer_enabled: bool,
        handoff_items: &[handoff_items::HandoffItem],
    ) -> (
        Option<crate::llm::ReplyDraft>,
        crate::llm::test_support::RequestLog,
    ) {
        let body = serde_json::json!({
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": draft_text}],
        })
        .to_string();
        let (endpoint, log) = crate::llm::test_support::spawn_messages_stub(body).await;

        let dir = std::env::temp_dir().join(format!("harness-reply-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let key_path = dir.join("llm-api-key");
        std::fs::write(&key_path, "test-key\n").expect("write api key file");
        let drafter = crate::llm::AnthropicClient::from_config(&crate::config::LlmConfig {
            enabled: true,
            endpoint,
            api_key_file: Some(key_path.to_string_lossy().to_string()),
            ..Default::default()
        })
        .expect("llm client must build from the stub config")
        .expect("enabled = true with a readable key file must yield a client");

        let harness = Harness {
            reply_drafter: Some(drafter),
            ng: egress::production_ng_dictionary(),
            ..harness_for_test_with_lexicon(HANDOFF_LEXICON_JSON)
        };

        let allow = response_allowlist_fixture();
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allow,
            already_escalated: false,
            partial_answer_enabled,
        };
        // `evaluate()` 本体と同じ純関数を呼ぶ（合成をテスト内で再実装しない。本体が退行したら
        // このテストが落ちる）。short_circuits はこの合成テストの対象外なので常に false。
        let plan = plan_reply_draft(
            &policy,
            decision,
            handoff_items,
            extraction::ExtractionMode::Hybrid,
            false,
            best_manual_score,
            &harness.thresholds,
            harness.reply_drafter.is_some(),
        );

        let hits = vec![SectionHit {
            section_key: "sec-a".to_string(),
            title_ja: "料金ページ".to_string(),
            body_ja: Some("月額利用料金は1台1,540円（税込）です。".to_string()),
            body_en: None,
            translation_status: None,
            breadcrumb: Vec::new(),
            score: 0.9,
            source_url: None,
        }];

        // `reply::build_reply_system_prompt` / `build_reply_user_message` 自体はラベル文字列の
        // 列だけを必要とする（`evaluate()` 本体と同じ変換。歯止め側（`accept_draft`）は signal
        // を使うので `handoff_items` をそのまま渡す）。
        let labels: Vec<String> = handoff_items
            .iter()
            .map(|item| item.label.clone())
            .collect();
        let draft = if plan.generate {
            harness
                .draft_customer_reply(
                    "導入にどれくらいの費用がかかるの？",
                    "test-request-id",
                    decision,
                    &hits,
                    &[],
                    &[],
                    false,
                    &allow,
                    &labels,
                    plan.partial_answer_ok,
                )
                .await
        } else {
            None
        };
        // evaluate() と同じく採否ゲートを通す（導出された項目が歯止めまで繋がっていること
        // を固定するため）。
        let draft = draft.filter(|d| {
            handoff_items::accept_draft(
                &d.text,
                plan.partial_answer_ok,
                handoff_items,
                &harness.lexicon,
            )
            .is_ok()
        });
        (draft, log)
    }

    #[test]
    fn handoff_signal_search_is_skipped_when_a_known_resolution_rides_the_escalation() {
        let items = handoff_items_fixture();
        let plain =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        assert!(should_search_handoff_signals(&plain, &items));
        let [_, riding] = kr_decisions("kr1");
        assert!(!should_search_handoff_signals(&riding, &items));
    }

    #[tokio::test]
    async fn evaluate_gate_calls_the_drafter_once_for_escalate_meeting_partial_answer_conditions() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        // §3.1 は「取り次ぐ項目が1つ以上ある」ことを要求するため、空の handoff_items では
        // partial_answer_ok が false になり生成自体が起きない。非空のラベルを渡し、スタブが
        // 返す下書きにそのラベルを含めて歯止め（accept_draft）も通す。
        let items = handoff_items_fixture();
        const CLEAN: &str = "お問い合わせありがとうございます。\
                              初期費用・設置工事費に関するご質問は担当者がご案内します。";
        let partial_answer_enabled = true;
        let (draft, log) =
            evaluate_style_draft_gate(CLEAN, &decision, Some(0.9), partial_answer_enabled, &items)
                .await;
        assert_eq!(
            log.lock().unwrap().len(),
            1,
            "Escalate で §3.1 を満たすときは下書き LLM が1回呼ばれること"
        );
        assert!(draft.is_some(), "NG に触れない下書きは採用されること");
    }

    /// design doc `2026-10-07-partial-answer-with-handoff-design.md` §3.2 配線テスト:
    /// `can_draft_partial_answer` が true の Escalate で、`draft_customer_reply` が実際に
    /// `hits` の本文を stub への生リクエストへ渡すことを確認する。純関数の単体テスト
    /// （`reply.rs` の `escalation_brief_includes_manual_material_when_partial_answer_is_
    /// eligible`）だけでは、`draft_customer_reply` 自体が `partial_answer_ok` を握り潰しても
    /// （例: 固定値 `false` を渡す退行）全テストが緑のままになる。
    #[tokio::test]
    async fn evaluate_gate_passes_manual_material_to_the_drafter_for_an_eligible_partial_answer() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        // §3.1 は「取り次ぐ項目が1つ以上ある」ことを要求するため、空の handoff_items では
        // partial_answer_ok が false になり生成自体が起きない（上記テストと同じ理由）。
        let items = handoff_items_fixture();
        const CLEAN: &str = "お問い合わせありがとうございます。\
                              初期費用・設置工事費に関するご質問は担当者がご案内します。";
        let partial_answer_enabled = true;
        let (draft, log) =
            evaluate_style_draft_gate(CLEAN, &decision, Some(0.9), partial_answer_enabled, &items)
                .await;
        assert!(draft.is_some());
        let requests = log.lock().unwrap();
        assert_eq!(
            requests.len(),
            1,
            "stub に実際にリクエストが届いていること（配線を主張する前提）"
        );
        assert!(
            requests[0].contains("月額利用料金は1台1,540円（税込）です。"),
            "the drafter's request must include the manual material from hits, got: {}",
            requests[0]
        );
    }

    /// 導出された handoff 項目が歯止め（`accept_draft`）まで繋がっていること: ラベルを含む
    /// 正常な下書きは採用される。
    #[tokio::test]
    async fn evaluate_gate_accepts_a_partial_draft_that_mentions_the_derived_handoff_label() {
        let decision = escalate_hearing_none();
        let items = handoff_items_fixture();
        let (draft, log) = evaluate_style_draft_gate(
            "月額利用料金は1台1,540円（税込）です。初期費用・設置工事費に関するご質問は担当者がご案内します。",
            &decision,
            Some(0.9),
            true,
            &items,
        )
        .await;
        assert_eq!(log.lock().unwrap().len(), 1, "stub に到達していること");
        assert!(draft.is_some(), "ラベルを含む下書きは採用されること");
    }

    /// 2026-10-09 改訂（§3.5(2) 廃止）: ラベル文字列を一度も使わない下書きも、表層形を含む文に
    /// 金額断定が無ければ採用される。旧検査（ラベルの完全一致を要求）はこの入力を
    /// `reason=a handoff item label is missing from the draft` で全件不採用にしていた。
    #[tokio::test]
    async fn evaluate_gate_accepts_a_partial_draft_that_never_mentions_the_handoff_label() {
        let decision = escalate_hearing_none();
        let items = handoff_items_fixture();
        let (draft, log) = evaluate_style_draft_gate(
            "月額利用料金は1台1,540円（税込）です。担当部署より改めてご連絡いたします。",
            &decision,
            Some(0.9),
            true,
            &items,
        )
        .await;
        assert_eq!(log.lock().unwrap().len(), 1, "stub に到達していること");
        assert!(
            draft.is_some(),
            "ラベル文字列を含まない下書きも（表層形を含む文に金額断定が無ければ）採用されること"
        );
    }

    /// 2026-10-09 本番回帰そのもの: LLM が「設置工事費は担当者がご案内します」と自然に言い換えた
    /// 下書き（ラベル「初期費用・設置工事費に関するご質問」の文字列は含まないが、表層形
    /// 「工事費」は含む）が採用されることを固定する。表層形を含む文自体には金額が無いので歯止め
    /// には触れない。
    #[tokio::test]
    async fn evaluate_gate_accepts_the_2026_10_09_regression_paraphrase() {
        let decision = escalate_hearing_none();
        let items = handoff_items_fixture();
        let drafted = "月額利用料金は1台1,540円（税込）です。設置工事費は担当者がご案内します。";
        assert!(
            !drafted.contains(&items[0].label),
            "precondition: the draft never contains the literal customer_label"
        );
        let (draft, log) =
            evaluate_style_draft_gate(drafted, &decision, Some(0.9), true, &items).await;
        assert_eq!(log.lock().unwrap().len(), 1, "stub に到達していること");
        assert!(draft.is_some(), "言い換えられた下書きも採用されること");
    }

    #[tokio::test]
    async fn evaluate_gate_calls_the_drafter_even_when_the_case_is_already_escalated() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        let items = handoff_items_fixture();
        const CLEAN: &str = "お問い合わせありがとうございます。\
                              初期費用・設置工事費に関するご質問は担当者がご案内します。";
        let (draft, log) =
            evaluate_style_draft_gate(CLEAN, &decision, Some(0.9), true, &items).await;
        assert_eq!(
            log.lock().unwrap().len(),
            1,
            "取次済みでも partial_answer_enabled が true なら下書き LLM を呼ぶこと"
        );
        assert!(draft.is_some());
    }

    #[tokio::test]
    async fn evaluate_gate_does_not_call_the_drafter_when_partial_answer_is_disabled() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        let items = handoff_items_fixture();
        let partial_answer_enabled = false;
        let (draft, log) = evaluate_style_draft_gate(
            "呼ばれないはずの下書き",
            &decision,
            Some(0.9),
            partial_answer_enabled,
            &items,
        )
        .await;
        assert!(
            log.lock().unwrap().is_empty(),
            "partial_answer_enabled が false の方針では下書き LLM を呼ばないこと"
        );
        assert!(draft.is_none());
    }

    #[tokio::test]
    async fn evaluate_gate_does_not_call_the_drafter_when_relevance_is_insufficient() {
        let decision =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        // handoff_items を非空にして、false になる理由が関連不十分単独であることを保つ
        // （空のままだと「取り次ぐ項目が無い」判定と混同される）。
        let items = handoff_items_fixture();
        let (draft, log) = evaluate_style_draft_gate(
            "呼ばれないはずの下書き",
            &decision,
            Some(0.1), // thresholds().low (0.6) 未満 = 関連不十分
            true,
            &items,
        )
        .await;
        assert!(
            log.lock().unwrap().is_empty(),
            "関連不十分な Escalate では下書き LLM を呼ばないこと"
        );
        assert!(draft.is_none());
    }

    /// 「NG 表現を含まない下書きなら通る」ことは、**下記 2 件の偽陽性を潰すために必須**。
    /// これが無いと、`reply_drafter` を無効化しただけ（＝そもそも生成されない）でも
    /// 「ゲートが効いた」ように見えて 2 件とも緑になる。
    #[tokio::test]
    async fn a_clean_generated_draft_is_returned_as_is() {
        const CLEAN: &str =
            "お問い合わせありがとうございます。担当部署より改めてご連絡いたします。";
        // 前提の明示: この文面は NG 辞書に触れていない（辞書が育って触れた場合は
        // ここが落ち、テスト本体の失敗と区別できる）。
        assert!(
            matches!(
                egress::egress_gate(
                    CLEAN,
                    &operator_emit_context(),
                    &egress::production_ng_dictionary()
                ),
                egress::EgressVerdict::Pass
            ),
            "precondition: pick a draft text that the current NG dictionary passes"
        );
        let (draft, _log) = draft_customer_reply_via_stub(CLEAN, false).await;
        let draft = draft.expect("a draft with no NG term must survive the gate");
        // 生成結果がそのまま返ること。null でないだけでなく**本文が一致する**ことを見るのは、
        // 下書きが実際に stub から流れてきた証拠にするため。
        assert_eq!(draft.text, CLEAN);
        assert!(!draft.truncated);
    }

    #[tokio::test]
    async fn a_generated_draft_with_a_blocked_ng_term_is_dropped() {
        let ng = egress::production_ng_dictionary();
        let term = ng
            .block_terms
            .first()
            .expect("the production NG dictionary must have at least one block term")
            .clone();
        let drafted =
            format!("お問い合わせありがとうございます。本製品は「{term}」とご案内しております。");
        assert!(
            matches!(
                egress::egress_gate(&drafted, &operator_emit_context(), &ng),
                egress::EgressVerdict::Block { .. }
            ),
            "precondition: the term taken from the dictionary must actually block"
        );
        let (draft, _log) = draft_customer_reply_via_stub(&drafted, false).await;
        assert!(
            draft.is_none(),
            "draft_customer_reply must run the generated draft through egress_gate and drop a \
             blocked one (customer_reply_draft = null)"
        );
    }

    #[tokio::test]
    async fn a_generated_draft_with_an_abstain_ng_term_is_dropped() {
        // block だけを特別扱いする実装（abstain を素通し）を許さない。
        let ng = egress::production_ng_dictionary();
        let term = ng
            .abstain_terms
            .first()
            .expect("the production NG dictionary must have at least one abstain term")
            .clone();
        let drafted =
            format!("お問い合わせありがとうございます。本製品は「{term}」とご案内しております。");
        assert!(
            matches!(
                egress::egress_gate(&drafted, &operator_emit_context(), &ng),
                egress::EgressVerdict::Abstain { .. }
            ),
            "precondition: the term taken from the dictionary must actually abstain"
        );
        let (draft, _log) = draft_customer_reply_via_stub(&drafted, false).await;
        assert!(
            draft.is_none(),
            "abstain is 'do not emit' too; the draft must be dropped, not passed through"
        );
    }

    use crate::test_support::kr_fixture;

    fn kr_decisions(kr_id: &str) -> [decision::AnswerDecision; 2] {
        let allowed = decision::AnswerDecision::Allowed {
            source: decision::AnswerSource::KnownResolution,
            evidence_section_keys: Vec::new(),
            known_resolution_id: Some(kr_id.to_string()),
            stakes: decision::Stakes::Low,
            threshold: 0.6,
        };
        let mut riding =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        if let decision::AnswerDecision::Escalate {
            known_resolution_id,
            ..
        } = &mut riding
        {
            *known_resolution_id = Some(kr_id.to_string());
        }
        [allowed, riding]
    }

    async fn draft_with_kr_via_stub(
        draft_text: &str,
        decision: &decision::AnswerDecision,
        resolutions: &[rules::KnownResolution],
    ) -> (
        Option<crate::llm::ReplyDraft>,
        crate::llm::test_support::RequestLog,
    ) {
        let (harness, log) = stub_reply_harness(draft_text).await;
        let hits = vec![SectionHit {
            section_key: "sec-a".to_string(),
            title_ja: "タイトル".to_string(),
            body_ja: Some("マニュアル本文".to_string()),
            body_en: None,
            translation_status: None,
            breadcrumb: Vec::new(),
            score: 0.9,
            source_url: None,
        }];
        let draft = harness
            .draft_customer_reply(
                "カメラが反応しません",
                "test-request-id",
                decision,
                &hits,
                resolutions,
                &[],
                false,
                &response_allowlist_fixture(),
                &["初期費用・設置工事費に関するご質問".to_string()],
                true,
            )
            .await;
        (draft, log)
    }

    #[tokio::test]
    async fn draft_customer_reply_uses_the_kr_answer_for_a_kr_riding_handoff() {
        let [_, riding] = kr_decisions("k");
        let resolutions = [kr_fixture("k", "1. 電源を抜く\n2. 30秒待つ")];
        let (draft, log) = draft_with_kr_via_stub("本文です。", &riding, &resolutions).await;
        assert!(draft.is_some());
        let requests = log.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("1. 電源を抜く"));
        assert!(requests[0].contains(reply::KNOWN_RESOLUTION_SOURCE_LABEL));
        assert!(!requests[0].contains("マニュアル本文"));
    }

    #[tokio::test]
    async fn draft_customer_reply_returns_none_when_the_kr_id_is_missing() {
        for decision in kr_decisions("ghost") {
            let resolutions = [kr_fixture("other", "回答")];
            let (draft, log) = draft_with_kr_via_stub("本文です。", &decision, &resolutions).await;
            assert!(draft.is_none());
            assert!(
                log.lock().unwrap().is_empty(),
                "the drafter must not be called"
            );
        }
    }

    #[tokio::test]
    async fn kr_draft_blocked_by_egress_is_none() {
        let term = egress::production_ng_dictionary()
            .block_terms
            .first()
            .expect("the production NG dictionary must have a block term")
            .clone();
        let drafted = format!("手順です。「{term}」とご案内しております。");
        let [allowed, riding] = kr_decisions("k");
        let resolutions = [kr_fixture("k", "回答")];
        for decision in [allowed, riding] {
            let (draft, _log) = draft_with_kr_via_stub(&drafted, &decision, &resolutions).await;
            assert!(draft.is_none());
        }
    }

    #[tokio::test]
    async fn kr_draft_rejected_by_accept_draft_is_null() {
        let [_, riding] = kr_decisions("k");
        let resolutions = [kr_fixture("k", "回答")];
        let (draft, _log) =
            draft_with_kr_via_stub(reply::NO_ANSWER_TOKEN, &riding, &resolutions).await;
        let draft = draft.expect("the token passes egress; the adoption gate must reject it");
        let items = handoff_items_fixture();
        let lexicon = harness_for_test().lexicon;
        assert!(handoff_items::accept_draft(&draft.text, true, &items, &lexicon).is_err());
    }

    /// design doc §3 配線テスト: `is_continuation` が `evaluate()` → `draft_customer_reply()` →
    /// `build_reply_system_prompt()` まで素通しされていることを確認する。純関数の単体テスト
    /// （`reply.rs` の `system_prompt_adds_continuation_opener_rule_when_a_continuation` 等）
    /// だけでは、呼び出し側（`draft_customer_reply`）がフラグを握り潰しても（例: 固定値
    /// `false` を渡す退行）全テストが緑のままになる。stub に実際に届いた生リクエストを見て
    /// 配線そのものを確認する。
    #[tokio::test]
    async fn draft_customer_reply_forwards_is_continuation_true_to_the_system_prompt() {
        let (_draft, log) = draft_customer_reply_via_stub("本文です。", true).await;
        let requests = log.lock().unwrap();
        assert_eq!(
            requests.len(),
            1,
            "stub に実際にリクエストが届いていること（配線を主張する前提）"
        );
        assert!(
            requests[0].contains("定型オープナー"),
            "is_continuation = true のとき CONTINUATION_OPENER_RULE 由来の制約が \
             system prompt（stub への生リクエスト）に含まれていること"
        );
    }

    /// 対照テスト（false-positive 防止）: `is_continuation = false` のときは含まれないこと。
    /// これが無いと「常に CONTINUATION_OPENER_RULE を含める」実装でも上のテストだけでは緑になる。
    #[tokio::test]
    async fn draft_customer_reply_omits_continuation_rule_when_not_a_continuation() {
        let (_draft, log) = draft_customer_reply_via_stub("本文です。", false).await;
        let requests = log.lock().unwrap();
        assert_eq!(
            requests.len(),
            1,
            "stub に実際にリクエストが届いていること（配線を主張する前提）"
        );
        assert!(!requests[0].contains("定型オープナー"));
    }

    // ---- clarification_allowed 契約テスト（会話フロー v1.1 design doc §2・§8） ----
    //
    // Critical 1 の修正: 以前はここに本体 `matches!` 式の複製ヘルパーがあり、本体を書き換えても
    // テストが追随して緑になり続ける（退行を検出できない）状態だった。いまは本体の
    // `clarification_allowed()`（本ファイル冒頭のモジュールレベル関数）をそのまま呼ぶ。

    /// Issue #54: `missing` を呼び出し側で指定できる（第1層の新契約 `!missing.is_empty()` を
    /// 手組み Escalate でも検証できるようにするための拡張）。既存呼び出しは `Vec::new()` を渡す。
    fn escalate_for_contract_test(
        layer: u8,
        reason: decision::EscalateReason,
        missing: Vec<decision::EvidenceRequirement>,
    ) -> decision::AnswerDecision {
        decision::AnswerDecision::Escalate {
            reason,
            layer,
            route_to: "triage".to_string(),
            disclosure_scope: decision::DisclosureScope::ConfirmingWithTeam,
            audit_required: true,
            missing,
            hearing: None,
            customer_ack: None,
            known_resolution_id: None,
        }
    }

    /// Issue #54 が入る前のダミー `missing` 値（「情報不足」を模すためだけの値。数値自体に
    /// 意味は無い）。
    fn dummy_missing() -> Vec<decision::EvidenceRequirement> {
        vec![decision::EvidenceRequirement::DirectManualCoverage {
            required: 0.8,
            best: 0.1,
        }]
    }

    #[test]
    fn clarification_is_denied_for_layer1_when_evidence_is_sufficient() {
        // 第1層（明示エスカレーションルール）は実際の `decide()` では常に `RegulatedOrSafety`
        // を返す（spec に明記）。missing が空（情報充足）なら従来どおり聞き返し不許可
        // （`decide()` 経由の版は下の `decide_layer1_escalation_denies_clarification_when_
        // evidence_is_sufficient` に別途置く）。
        let layer1 =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        assert!(
            !clarification_allowed(&layer1),
            "layer 1 escalation with sufficient evidence (missing empty) must not allow \
             clarification"
        );
    }

    #[test]
    fn clarification_is_allowed_for_layer1_when_evidence_is_insufficient() {
        // Issue #54: 第1層でも missing が非空（情報不足）なら聞き返しを許可する。
        let layer1 = escalate_for_contract_test(
            1,
            decision::EscalateReason::RegulatedOrSafety,
            dummy_missing(),
        );
        assert!(
            clarification_allowed(&layer1),
            "layer 1 escalation with insufficient evidence (missing non-empty) must allow \
             clarification"
        );
    }

    #[test]
    fn clarification_is_denied_for_layer2_escalation() {
        // 第2層（禁止ドメイン）は fail-closed の核。missing の値に関わらず常に不許可。
        let layer2 =
            escalate_for_contract_test(2, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        assert!(
            !clarification_allowed(&layer2),
            "layer 2 escalation must never allow clarification"
        );

        let layer2_with_missing = escalate_for_contract_test(
            2,
            decision::EscalateReason::RegulatedOrSafety,
            dummy_missing(),
        );
        assert!(
            !clarification_allowed(&layer2_with_missing),
            "layer 2 escalation must never allow clarification even if missing were non-empty \
             (decide() never actually produces this, but the contract must not depend on it)"
        );
    }

    #[test]
    fn clarification_is_allowed_for_layer3_product_unidentified() {
        let d = escalate_for_contract_test(
            3,
            decision::EscalateReason::ProductUnidentified,
            Vec::new(),
        );
        assert!(clarification_allowed(&d));
    }

    fn identified_allowlist() -> product_gate::ProductAllowlist {
        product_gate::ProductAllowlist::from_models(vec!["ABC-100".to_string()])
    }

    #[test]
    fn explicit_product_key_in_allowlist_counts_as_identified() {
        assert!(is_product_identified(
            &identified_allowlist(),
            &[],
            Some("abc-100")
        ));
    }

    #[test]
    fn explicit_product_key_outside_allowlist_does_not_count() {
        assert!(!is_product_identified(
            &identified_allowlist(),
            &[],
            Some("ZZZ-999")
        ));
    }

    #[test]
    fn absent_product_key_without_other_evidence_is_unidentified() {
        assert!(!is_product_identified(&identified_allowlist(), &[], None));
    }

    #[test]
    fn a_matched_model_this_turn_counts_as_identified() {
        assert!(is_product_identified(
            &identified_allowlist(),
            &["ABC-100".to_string()],
            None
        ));
    }

    struct ModelInTextClassifier;

    #[async_trait::async_trait]
    impl extraction::ClassifyProductReferences for ModelInTextClassifier {
        async fn classify(
            &self,
            question: &str,
            _catalog: &str,
        ) -> anyhow::Result<Vec<product_gate::ProductReference>> {
            Ok(if question.contains("ABC-100") {
                vec![product_gate::ProductReference {
                    surface: "ABC-100".to_string(),
                    resolution: product_gate::ProductReferenceResolution::Matched,
                    matched_model: Some("ABC-100".to_string()),
                }]
            } else {
                Vec::new()
            })
        }
    }

    fn customer(text: &str) -> reply::ReplyHistoryTurn {
        reply::ReplyHistoryTurn {
            role: reply::ReplyHistoryRole::Customer,
            text: text.to_string(),
        }
    }

    fn assistant(text: &str) -> reply::ReplyHistoryTurn {
        reply::ReplyHistoryTurn {
            role: reply::ReplyHistoryRole::Assistant,
            text: text.to_string(),
        }
    }

    fn classifier_extractor() -> extraction::ProductReferenceExtractor {
        extraction::ProductReferenceExtractor::new(Some(
            Arc::new(ModelInTextClassifier) as Arc<dyn extraction::ClassifyProductReferences>
        ))
    }

    #[tokio::test]
    async fn multi_turn_symptom_then_model_then_symptom_is_identified_while_the_model_is_in_the_window(
    ) {
        let allowlist = identified_allowlist();
        let extractor = classifier_extractor();
        let hybrid = extraction::ExtractionMode::Hybrid;
        let empty: Vec<reply::ReplyHistoryTurn> = Vec::new();
        let w1 = PastTurnsWindow {
            extractor: &extractor,
            extraction_mode: hybrid,
            history: &empty,
            request_id: "req-test",
            product_name_matching: name_confirmation::ProductNameMatching::LlmReferencesOnly,
        };
        assert!(!identify_product(&allowlist, &[], None, Some(&w1)).await);
        assert!(identify_product(&allowlist, &["ABC-100".to_string()], None, None).await);
        let h3 = vec![
            customer("赤いランプが点滅してる"),
            assistant("製品名か型番を教えてください"),
            customer("ABC-100 です"),
            assistant("確認します"),
        ];
        let w3 = PastTurnsWindow {
            extractor: &extractor,
            extraction_mode: hybrid,
            history: &h3,
            request_id: "req-test",
            product_name_matching: name_confirmation::ProductNameMatching::LlmReferencesOnly,
        };
        assert!(identify_product(&allowlist, &[], None, Some(&w3)).await);
        assert!(!identify_product(&allowlist, &[], None, None).await);
    }

    #[tokio::test]
    async fn a_model_that_dropped_out_of_the_window_no_longer_identifies_the_product() {
        let mut h = vec![customer("ABC-100 です")];
        for i in 0..reply::MAX_HISTORY_TURNS {
            h.push(customer(&format!("症状の続き {i}")));
        }
        let extractor = classifier_extractor();
        let window = PastTurnsWindow {
            extractor: &extractor,
            extraction_mode: extraction::ExtractionMode::Hybrid,
            history: &h,
            request_id: "req-test",
            product_name_matching: name_confirmation::ProductNameMatching::LlmReferencesOnly,
        };
        assert!(!identify_product(&identified_allowlist(), &[], None, Some(&window)).await);
    }

    #[tokio::test]
    async fn case_product_models_without_a_matched_reference_in_the_window_stays_unidentified() {
        let h = vec![customer("赤いランプが点滅してる")];
        let extractor = classifier_extractor();
        let window = PastTurnsWindow {
            extractor: &extractor,
            extraction_mode: extraction::ExtractionMode::Hybrid,
            history: &h,
            request_id: "req-test",
            product_name_matching: name_confirmation::ProductNameMatching::LlmReferencesOnly,
        };
        assert!(!identify_product(&identified_allowlist(), &[], None, Some(&window)).await);
    }

    #[tokio::test]
    async fn window_references_are_not_adopted_when_signal_extraction_fell_back_to_the_lexicon() {
        let h = vec![customer("ABC-100 です")];
        let extractor = classifier_extractor();
        let window = PastTurnsWindow {
            extractor: &extractor,
            extraction_mode: extraction::ExtractionMode::LexiconFallback,
            history: &h,
            request_id: "req-test",
            product_name_matching: name_confirmation::ProductNameMatching::LlmReferencesOnly,
        };
        assert!(!identify_product(&identified_allowlist(), &[], None, Some(&window)).await);
    }

    struct CountingClassifier {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl extraction::ClassifyProductReferences for CountingClassifier {
        async fn classify(
            &self,
            _question: &str,
            _catalog: &str,
        ) -> anyhow::Result<Vec<product_gate::ProductReference>> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn the_past_turns_window_does_not_call_the_extractor_unless_the_current_turn_is_hybrid() {
        let counter = Arc::new(CountingClassifier {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let extractor = extraction::ProductReferenceExtractor::new(Some(
            counter.clone() as Arc<dyn extraction::ClassifyProductReferences>
        ));
        let h = vec![customer("ABC-100 です")];
        for mode in [
            extraction::ExtractionMode::LexiconOnly,
            extraction::ExtractionMode::LexiconFallback,
        ] {
            let window = PastTurnsWindow {
                extractor: &extractor,
                extraction_mode: mode,
                history: &h,
                request_id: "req-test",
                product_name_matching: name_confirmation::ProductNameMatching::LlmReferencesOnly,
            };
            assert!(!identify_product(&identified_allowlist(), &[], None, Some(&window)).await);
        }
        assert_eq!(counter.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        let window = PastTurnsWindow {
            extractor: &extractor,
            extraction_mode: extraction::ExtractionMode::Hybrid,
            history: &h,
            request_id: "req-test",
            product_name_matching: name_confirmation::ProductNameMatching::LlmReferencesOnly,
        };
        identify_product(&identified_allowlist(), &[], None, Some(&window)).await;
        assert_eq!(counter.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn identification_question_replaces_the_generated_draft_and_is_never_truncated() {
        let generated = Some(crate::llm::ReplyDraft {
            text: "生成".to_string(),
            truncated: true,
        });
        let (text, truncated) =
            customer_reply_draft_fields(Some("・どの製品ですか".to_string()), generated);
        assert_eq!(text, Some("・どの製品ですか".to_string()));
        assert!(!truncated);
        assert_eq!(customer_reply_draft_fields(None, None), (None, false));
        assert_eq!(
            customer_reply_draft_fields(
                None,
                Some(crate::llm::ReplyDraft {
                    text: "生成".to_string(),
                    truncated: true,
                })
            ),
            (Some("生成".to_string()), true)
        );
    }

    #[test]
    fn clarification_is_allowed_for_layer3_gray() {
        let insufficient_directness = escalate_for_contract_test(
            3,
            decision::EscalateReason::InsufficientDirectness,
            Vec::new(),
        );
        assert!(
            clarification_allowed(&insufficient_directness),
            "layer 3 InsufficientDirectness must allow clarification"
        );

        let unknown_added_signal =
            escalate_for_contract_test(3, decision::EscalateReason::UnknownAddedSignal, Vec::new());
        assert!(
            clarification_allowed(&unknown_added_signal),
            "layer 3 UnknownAddedSignal must allow clarification"
        );
    }

    // ---- clarification_allowed 契約テスト: decide() の実出力を通す版（Critical 1） ----
    //
    // 上の 2 テストは手組みの `Escalate` に対する reason 網羅であり、`decide()` 自体の配線
    // （第1・2層が本当に layer 1/2 の Escalate を返すか、第3層グレーが本当に
    // InsufficientDirectness/UnknownAddedSignal を返すか）までは見ていない。ここでは
    // `decision::decide()` を実際に通した出力に対して `clarification_allowed()` を検証する
    // （plan Task 3 Step 1 が要求する退行防止テスト）。入力の組み立ては `decision.rs` の
    // `mod tests` にある layer1/layer2/layer3 系テストの入力例を踏襲する。

    pub(super) fn contract_test_signals(values: &[&str]) -> signal::SignalSet {
        values.iter().map(|v| signal::Signal::new(*v)).collect()
    }

    fn contract_test_thresholds() -> decision::Thresholds {
        decision::Thresholds {
            low: 0.6,
            mid: 0.8,
            high: 0.95,
        }
    }

    fn contract_test_calm_stakes() -> decision::StakesInput {
        decision::StakesInput {
            mandatory_domain_near: false,
            ng_near_hit: false,
            hazard_signal_count: 0,
        }
    }

    pub(super) fn contract_test_kr(id: &str, set: &[&str]) -> rules::KnownResolution {
        rules::KnownResolution {
            id: id.to_string(),
            signal_set: contract_test_signals(set),
            applicability: "全ロット".to_string(),
            answer: "answer".to_string(),
            source_authority: rules::SourceAuthority::Authoritative,
            root_cause: rules::RootCause::KnowledgeError,
            grade: rules::Grade::ApprovalRequired,
            approval_count: 0,
            rejection_count: 0,
            approver_set: Vec::new(),
            origin: "test".to_string(),
            verified_at: None,
            binding: rules::Binding::Advisory,
            registration_trigger: "single_ruling".to_string(),
            knowledge_class: "commercial".to_string(),
            outcome_ref: Vec::new(),
        }
    }

    #[test]
    fn decide_layer1_escalation_denies_clarification_when_evidence_is_sufficient() {
        // decision.rs::layer1_short_circuits_everything と同じ入力形
        // （best_manual_score が閾値以上 = 情報充足）。
        let rules = vec![rules::EscalationRule {
            id: "r1".to_string(),
            condition: contract_test_signals(&["post_ingestion_symptom"]),
            route: "safety_team".to_string(),
            owner: None,
            binding: rules::Binding::Mandatory,
            hearing: None,
            customer_ack: None,
        }];
        let resolutions = vec![contract_test_kr("kr1", &["post_ingestion_symptom"])];
        let q = contract_test_signals(&["post_ingestion_symptom"]);
        let d = decision::decide(&decision::DecisionInput {
            question_signals: &q,
            question_raw: "質問",
            rules: &rules,
            domains: &[],
            resolutions: &resolutions,
            best_manual_score: Some(1.0),
            best_manual_sections: &[],
            stakes_input: contract_test_calm_stakes(),
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: false,
            product_dependent: true,
            known_resolution: None,
        });
        assert!(
            matches!(d, decision::AnswerDecision::Escalate { layer: 1, .. }),
            "precondition: decide() must actually take the layer 1 branch, got {d:?}"
        );
        assert!(
            !clarification_allowed(&d),
            "layer 1 escalation from decide() with sufficient evidence must not allow \
             clarification"
        );
    }

    #[test]
    fn decide_layer1_advisory_escalation_allows_clarification_when_evidence_is_insufficient() {
        // Issue #54 + reviewer Critical 1: decision.rs::
        // layer1_advisory_escalation_carries_missing_when_evidence_is_insufficient と同じ入力形
        // （binding=advisory、best_manual_score が閾値未満 = 製品未特定・症状要点不足を模す）。
        let rules = vec![rules::EscalationRule {
            id: "r1".to_string(),
            condition: contract_test_signals(&["post_ingestion_symptom"]),
            route: "safety_team".to_string(),
            owner: None,
            binding: rules::Binding::Advisory,
            hearing: None,
            customer_ack: None,
        }];
        let q = contract_test_signals(&["post_ingestion_symptom"]);
        let d = decision::decide(&decision::DecisionInput {
            question_signals: &q,
            question_raw: "質問",
            rules: &rules,
            domains: &[],
            resolutions: &[],
            best_manual_score: Some(0.1),
            best_manual_sections: &[],
            stakes_input: contract_test_calm_stakes(),
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: false,
            product_dependent: true,
            known_resolution: None,
        });
        assert!(
            matches!(d, decision::AnswerDecision::Escalate { layer: 1, .. }),
            "precondition: decide() must actually take the layer 1 branch, got {d:?}"
        );
        assert!(
            clarification_allowed(&d),
            "layer 1 advisory escalation from decide() with insufficient evidence must allow \
             clarification"
        );
    }

    // reviewer 一次レビュー Critical 1: binding=mandatory は evidence が不足していても
    // `missing` が空のまま(decision.rs 側で保証済み)なので、`clarification_allowed()` も
    // 常に false のままであることをこの契約テスト側でも固定する。この関数の `match` の条件
    // （`missing` の非空性だけを見る）を書き換えても、`decide()` 側で mandatory の `missing` が
    // 空である限りここは検出できないが、`decide()` が誤って mandatory にも missing を積む
    // ように壊れた場合はここで検出できる（二重の安全網）。
    #[test]
    fn decide_layer1_mandatory_escalation_denies_clarification_even_when_evidence_is_insufficient()
    {
        let rules = vec![rules::EscalationRule {
            id: "r1".to_string(),
            condition: contract_test_signals(&["post_ingestion_symptom"]),
            route: "safety_team".to_string(),
            owner: None,
            binding: rules::Binding::Mandatory,
            hearing: None,
            customer_ack: None,
        }];
        let q = contract_test_signals(&["post_ingestion_symptom"]);
        let d = decision::decide(&decision::DecisionInput {
            question_signals: &q,
            question_raw: "質問",
            rules: &rules,
            domains: &[],
            resolutions: &[],
            best_manual_score: Some(0.1),
            best_manual_sections: &[],
            stakes_input: contract_test_calm_stakes(),
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: false,
            product_dependent: true,
            known_resolution: None,
        });
        assert!(
            matches!(d, decision::AnswerDecision::Escalate { layer: 1, .. }),
            "precondition: decide() must actually take the layer 1 branch, got {d:?}"
        );
        assert!(
            !clarification_allowed(&d),
            "layer 1 mandatory escalation from decide() must deny clarification even when \
             evidence is insufficient"
        );
    }

    #[test]
    fn decide_layer2_escalation_denies_clarification() {
        // decision.rs::layer2_blocks_before_layer3 と同じ入力形。
        let domains = vec![rules::ProhibitedDomain {
            id: "d1".to_string(),
            domain_signals: contract_test_signals(&["skin_irritation"]),
            text_patterns: Vec::new(),
            route: "derm_liaison".to_string(),
            binding: rules::Binding::Mandatory,
        }];
        let resolutions = vec![contract_test_kr("kr1", &["skin_irritation"])];
        let q = contract_test_signals(&["skin_irritation"]);
        let d = decision::decide(&decision::DecisionInput {
            question_signals: &q,
            question_raw: "質問",
            rules: &[],
            domains: &domains,
            resolutions: &resolutions,
            best_manual_score: Some(1.0),
            best_manual_sections: &[],
            stakes_input: contract_test_calm_stakes(),
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: false,
            product_dependent: true,
            known_resolution: None,
        });
        assert!(
            matches!(d, decision::AnswerDecision::Escalate { layer: 2, .. }),
            "precondition: decide() must actually take the layer 2 branch, got {d:?}"
        );
        assert!(
            !clarification_allowed(&d),
            "layer 2 escalation from decide() must never allow clarification"
        );
    }

    #[test]
    fn decide_layer2_escalation_denies_clarification_even_when_evidence_is_insufficient() {
        // Issue #54: 第2層は fail-closed の核。best_manual_score を低くして情報不足を模しても、
        // decide() は layer 2 では常に missing: Vec::new() を返し、聞き返しは許可されない。
        let domains = vec![rules::ProhibitedDomain {
            id: "d1".to_string(),
            domain_signals: contract_test_signals(&["skin_irritation"]),
            text_patterns: Vec::new(),
            route: "derm_liaison".to_string(),
            binding: rules::Binding::Mandatory,
        }];
        let q = contract_test_signals(&["skin_irritation"]);
        let d = decision::decide(&decision::DecisionInput {
            question_signals: &q,
            question_raw: "質問",
            rules: &[],
            domains: &domains,
            resolutions: &[],
            best_manual_score: Some(0.1),
            best_manual_sections: &[],
            stakes_input: contract_test_calm_stakes(),
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: false,
            product_dependent: true,
            known_resolution: None,
        });
        assert!(
            matches!(d, decision::AnswerDecision::Escalate { layer: 2, .. }),
            "precondition: decide() must actually take the layer 2 branch, got {d:?}"
        );
        assert!(
            !clarification_allowed(&d),
            "layer 2 escalation from decide() must never allow clarification, even with \
             insufficient evidence"
        );
    }

    #[test]
    fn decide_layer3_insufficient_directness_allows_clarification() {
        // decision.rs::high_stakes_raises_threshold_and_escalates と同系の入力
        // （signal 無し・best_manual_score がしきい値未満）。
        let q = signal::SignalSet::new();
        let d = decision::decide(&decision::DecisionInput {
            question_signals: &q,
            question_raw: "質問",
            rules: &[],
            domains: &[],
            resolutions: &[],
            best_manual_score: Some(0.1),
            best_manual_sections: &[],
            stakes_input: contract_test_calm_stakes(),
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: false,
            product_dependent: false,
            known_resolution: None,
        });
        assert!(
            matches!(
                d,
                decision::AnswerDecision::Escalate {
                    layer: 3,
                    reason: decision::EscalateReason::InsufficientDirectness,
                    ..
                }
            ),
            "precondition: decide() must actually return layer 3 InsufficientDirectness, got {d:?}"
        );
        assert!(
            clarification_allowed(&d),
            "layer 3 InsufficientDirectness from decide() must allow clarification"
        );
    }

    #[test]
    fn decide_layer3_unknown_added_signal_allows_clarification() {
        // decision.rs::layer3_added_signal_escalates_with_unknown_added_signal と同じ入力形
        // （KR の signal_set の部分集合に一致するが、未知の追加 signal が残る）。
        let resolutions = vec![contract_test_kr("kr1", &["discoloration"])];
        let q = contract_test_signals(&["discoloration", "mold"]);
        let d = decision::decide(&decision::DecisionInput {
            question_signals: &q,
            question_raw: "質問",
            rules: &[],
            domains: &[],
            resolutions: &resolutions,
            best_manual_score: Some(0.1),
            best_manual_sections: &[],
            stakes_input: contract_test_calm_stakes(),
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: true,
            product_dependent: true,
            known_resolution: None,
        });
        assert!(
            matches!(
                d,
                decision::AnswerDecision::Escalate {
                    layer: 3,
                    reason: decision::EscalateReason::UnknownAddedSignal,
                    ..
                }
            ),
            "precondition: decide() must actually return layer 3 UnknownAddedSignal, got {d:?}"
        );
        assert!(
            clarification_allowed(&d),
            "layer 3 UnknownAddedSignal from decide() must allow clarification"
        );
    }

    // ---- filter_out_of_scope_hits（Issue #28 codex レビュー採用1・採用4） ----

    fn scoped_hit(section_key: &str, title_ja: &str, body: &str) -> SectionHit {
        scoped_hit_with_bodies(section_key, title_ja, Some(body), None)
    }

    /// `body_ja` / `body_en` を個別に指定できる版（修正1の回帰テスト用: 翻訳が `missing` /
    /// `stale` の section を模して `body_ja = Some("")` かつ `body_en` にだけ本文がある hit を
    /// 再現するために使う）。
    fn scoped_hit_with_bodies(
        section_key: &str,
        title_ja: &str,
        body_ja: Option<&str>,
        body_en: Option<&str>,
    ) -> SectionHit {
        SectionHit {
            section_key: section_key.to_string(),
            title_ja: title_ja.to_string(),
            body_ja: body_ja.map(str::to_string),
            body_en: body_en.map(str::to_string),
            translation_status: None,
            breadcrumb: Vec::new(),
            score: 0.9,
            source_url: None,
        }
    }

    fn scoped_allowlist() -> product_gate::ProductAllowlist {
        product_gate::ProductAllowlist::from_models(vec!["ADC-V724".to_string()])
    }

    #[test]
    fn filter_out_of_scope_hits_excludes_a_hit_that_mentions_only_out_of_scope_models() {
        let allow = scoped_allowlist();
        let hits = vec![scoped_hit(
            "sec-a",
            "タイトル",
            "ADC-VDB101の初期設定手順です",
        )];
        assert!(filter_out_of_scope_hits(hits, &allow).is_empty());
    }

    #[test]
    fn filter_out_of_scope_hits_keeps_a_hit_that_also_mentions_an_in_scope_model() {
        let allow = scoped_allowlist();
        let hits = vec![scoped_hit(
            "sec-a",
            "タイトル",
            "ADC-V724とADC-VDB101は共通の手順です",
        )];
        let filtered = filter_out_of_scope_hits(hits, &allow);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].section_key, "sec-a");
    }

    #[test]
    fn filter_out_of_scope_hits_keeps_a_hit_with_no_model_mention() {
        // 型番言及の無い汎用材料（Wi-Fi 再接続等）は通す（design doc §3.2）。
        let allow = scoped_allowlist();
        let hits = vec![scoped_hit("sec-a", "タイトル", "Wi-Fiの再接続手順です")];
        assert_eq!(filter_out_of_scope_hits(hits, &allow).len(), 1);
    }

    #[test]
    fn filter_out_of_scope_hits_excludes_when_the_out_of_scope_model_is_only_in_the_title() {
        // codex レビュー採用4: 検査対象に title_ja も含める。body には型番言及が無く
        // title_ja にのみ取扱外型番がある節も除外されること。
        let allow = scoped_allowlist();
        let hits = vec![scoped_hit(
            "sec-a",
            "ADC-VDB101の初期設定",
            "この手順は共通の内容です",
        )];
        assert!(filter_out_of_scope_hits(hits, &allow).is_empty());
    }

    #[test]
    fn filter_out_of_scope_hits_returns_empty_when_every_candidate_is_out_of_scope_only() {
        let allow = scoped_allowlist();
        let hits = vec![
            scoped_hit("sec-a", "タイトル", "ADC-VDB101の設定"),
            scoped_hit("sec-b", "タイトル", "ADC-VDB201の設定"),
        ];
        assert!(filter_out_of_scope_hits(hits, &allow).is_empty());
    }

    #[test]
    fn filter_out_of_scope_hits_detects_a_mention_far_into_a_long_body() {
        // `filter_out_of_scope_hits` は `evaluate()` の中で、`reply::build_reply_brief_with_
        // resolution`（本文を `MAX_EXCERPT_CHARS` で truncate する箇所）より前の生本文に対して
        // 動く。ここで見る本文がどれだけ長くても、切り捨てとは無関係に全文を検査できることを
        // 固定する（切り捨て位置に依存する実装への回帰を防ぐ）。
        let filler = "あ".repeat(3_000);
        let body = format!("{filler}ADC-VDB101の設定です");
        let allow = scoped_allowlist();
        let hits = vec![scoped_hit("sec-a", "タイトル", &body)];
        assert!(
            filter_out_of_scope_hits(hits, &allow).is_empty(),
            "an out-of-scope mention far into a long body must still trigger exclusion"
        );
    }

    #[test]
    fn filter_out_of_scope_hits_excludes_when_japanese_body_is_empty_and_english_body_has_only_out_of_scope_model(
    ) {
        // 修正1の回帰テスト（Critical、2026-08-14）。翻訳が `missing` / `stale` の section は
        // `body_ja` 属性が空文字のまま `body_en` にだけ本文を持つ（design doc の「言語と翻訳
        // 方針」参照）。`body_ja.as_deref().or(body_en.as_deref())` のように一方だけを選ぶ実装は
        // `body_ja = Some("")` を有効値として選んでしまい、`body_en` を一切検査しない fail-open
        // になっていた。修正前のコードではこのテストは失敗する（ADC-VDB101 が検査対象に入らず
        // 除外されない）。
        let allow = scoped_allowlist();
        let hits = vec![scoped_hit_with_bodies(
            "sec-a",
            "初期設定",
            Some(""),
            Some("Setup instructions for ADC-VDB101"),
        )];
        assert!(filter_out_of_scope_hits(hits, &allow).is_empty());
    }

    #[test]
    fn filter_out_of_scope_hits_keeps_when_japanese_body_is_empty_and_english_body_mentions_an_in_scope_model(
    ) {
        let allow = scoped_allowlist();
        let hits = vec![scoped_hit_with_bodies(
            "sec-a",
            "初期設定",
            Some(""),
            Some("Setup instructions for ADC-V724"),
        )];
        let filtered = filter_out_of_scope_hits(hits, &allow);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].section_key, "sec-a");
    }

    /// **Critical 1 の回帰防止（判定レベルの検証）。**
    ///
    /// 修正前は、材料の取扱外除外が `decision::decide()` の**後**（`reply::
    /// build_reply_brief_with_resolution`）でしか効かず、hits 全件が取扱外型番のみを言及して
    /// いても、フィルタ前の `best_manual_score` / `best_manual_sections` がそのまま
    /// `decide()` へ渡っていた。高スコアの取扱外記事が検索に掛かると、判定は `Allowed` の
    /// まま確定し、その後ろで下書きの材料だけが 0 件になるという矛盾が起きていた。
    ///
    /// ここでは `evaluate()` が実際に行う計算手順（`section_hits.first()` →
    /// `best_manual_score` / `best_manual_sections` → `decision::decide()`）を、
    /// フィルタ適用の有無それぞれについて再現する。フィルタ無し（対照・修正前の挙動）では
    /// `Allowed` になること、フィルタ有り（修正後の実装）では `Allowed` にならないことの
    /// 両方を確認することで、「フィルタを判定より前に置いたこと自体が結果を変える」ことを
    /// 直接証明する。
    #[test]
    fn all_hits_out_of_scope_only_prevents_a_manual_allowed_decision() {
        let allow = scoped_allowlist();
        let hits = vec![scoped_hit(
            "sec-a",
            "ADC-VDB101の初期設定",
            "ADC-VDB101の初期設定手順です",
        )];

        // 対照（フィルタ無し）: 修正前の実装はこの経路を通っていたため、高スコアの hit が
        // 1 件でもあれば Allowed になっていたことをまず確認する。
        let unfiltered_best_score = hits.first().map(|h| h.score);
        let unfiltered_sections: Vec<String> = hits.iter().map(|h| h.section_key.clone()).collect();
        let d_unfiltered = decision::decide(&decision::DecisionInput {
            question_signals: &contract_test_signals(&[]),
            question_raw: "ADC-VDB101の設定を教えてください",
            rules: &[],
            domains: &[],
            resolutions: &[],
            best_manual_score: unfiltered_best_score,
            best_manual_sections: &unfiltered_sections,
            stakes_input: contract_test_calm_stakes(),
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: false,
            product_dependent: false,
            known_resolution: None,
        });
        assert!(
            matches!(d_unfiltered, decision::AnswerDecision::Allowed { .. }),
            "precondition: without the Issue #28 fix, a single high-scoring out-of-scope-only \
             hit alone would already be Allowed, got {d_unfiltered:?}"
        );

        // 修正後（フィルタ有り）: `evaluate()` と同じ順序で filter_out_of_scope_hits を先に
        // 通すと、全除外により hits が空になり、Allowed にならない。
        let filtered = filter_out_of_scope_hits(hits, &allow);
        assert!(
            filtered.is_empty(),
            "precondition: all hits must be excluded"
        );
        let best_manual_score = filtered.first().map(|h| h.score);
        let best_manual_sections: Vec<String> =
            filtered.iter().map(|h| h.section_key.clone()).collect();
        let d = decision::decide(&decision::DecisionInput {
            question_signals: &contract_test_signals(&[]),
            question_raw: "ADC-VDB101の設定を教えてください",
            rules: &[],
            domains: &[],
            resolutions: &[],
            best_manual_score,
            best_manual_sections: &best_manual_sections,
            stakes_input: contract_test_calm_stakes(),
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: false,
            product_dependent: false,
            known_resolution: None,
        });
        assert!(
            !matches!(d, decision::AnswerDecision::Allowed { .. }),
            "hits that mention only out-of-scope models must not survive into an Allowed \
             decision once the Issue #28 fix filters them out before decide(): {d:?}"
        );
    }

    #[test]
    fn unscoped_symptom_with_third_party_material_is_not_answered() {
        let lexicon = signal::LexiconNormalizer::from_json(include_str!(
            "../../data/urtect/signal-lexicon.json"
        ))
        .expect("bundled lexicon must parse");
        let question = "赤いランプが点滅してる";
        let signals = signal::SignalNormalizer::normalize(&lexicon, question);
        assert!(
            signals.iter().any(|s| s.as_str() == "led_red_blinking"),
            "precondition: the utterance must hit led_red_blinking, got {signals:?}"
        );

        let allow = product_gate::ProductAllowlist::from_models(vec![
            "ADC-V724".to_string(),
            "ADC-V523".to_string(),
            "ADC-VC727P".to_string(),
        ]);
        let hits = vec![scoped_hit(
            "alarmcom#aeotec-led-bulb-red-blinking",
            "Aeotec LED電球の赤色点滅",
            "Aeotec LED電球が赤く点滅している場合は、Z-Wave ネットワークからの除外と再ペアリングを行ってください。",
        )];
        let filtered = filter_out_of_scope_hits(hits, &allow);
        let best_manual_score = filtered.first().map(|h| h.score);
        let sections: Vec<String> = filtered.iter().map(|h| h.section_key.clone()).collect();
        let rules = crate::test_support::load_bundled_escalation_rules();
        let domains = crate::test_support::load_bundled_prohibited_domains();
        let d = decision::decide(&decision::DecisionInput {
            question_signals: &signals,
            question_raw: question,
            rules: &rules,
            domains: &domains,
            resolutions: &[],
            best_manual_score,
            best_manual_sections: &sections,
            stakes_input: contract_test_calm_stakes(),
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: false,
            product_dependent: true,
            known_resolution: None,
        });
        assert!(
            !matches!(d, decision::AnswerDecision::Allowed { .. }),
            "a product-less symptom must not be answered from a third-party (no ADC- token) \
             material; expected Escalate (hearing/clarify), got {d:?}"
        );
    }
    // ---- adopt_product_references_for_extraction_mode（Issue #52 フォローアップ、Critical 是正）----
    //
    // PR #30 以前と同じ end-to-end 挙動（signals 抽出失敗時は product_references が必ず空だった）
    // への回帰テスト。signals/product_references を別々のLLM呼び出しへ分離した結果、
    // 「signals だけ失敗し product_references だけ成功する」組み合わせが新たに起こりうるように
    // なった。この関数を経由しないと、質問側ゲート二段目が signals 劣化時にも
    // evaluate() の fail-closed 判定（全件エスカレーション）を破棄してしまう。

    fn sample_product_reference() -> product_gate::ProductReference {
        product_gate::ProductReference {
            surface: "ADC-VDB101".to_string(),
            resolution: product_gate::ProductReferenceResolution::Foreign,
            matched_model: None,
        }
    }

    #[test]
    fn adopt_product_references_drops_them_when_signals_degraded_to_lexicon_fallback() {
        let (adopted, discarded) = adopt_product_references_for_extraction_mode(
            extraction::ExtractionMode::LexiconFallback,
            vec![sample_product_reference()],
        );
        assert!(
            adopted.is_empty(),
            "a LexiconFallback turn must never surface product references to the caller, or \
             the question-side gate stage 2 would short-circuit evaluate()'s fail-closed \
             escalation decision using foreign-product judgment from an independent llm call \
             that has no bearing on the failed signals extraction"
        );
        assert_eq!(discarded, 1);
    }

    #[test]
    fn adopt_product_references_keeps_them_when_signals_extraction_succeeded() {
        let refs = vec![sample_product_reference()];
        let (adopted, discarded) = adopt_product_references_for_extraction_mode(
            extraction::ExtractionMode::Hybrid,
            refs.clone(),
        );
        assert_eq!(
            adopted, refs,
            "a successful (Hybrid) signals extraction must not affect the independently \
             extracted product references"
        );
        assert_eq!(discarded, 0);
    }

    #[test]
    fn adopt_product_references_is_a_no_op_when_there_is_nothing_to_discard() {
        // LexiconOnly（LLM未設定）時、ProductReferenceExtractor は既に空配列を返す
        // （llm: None の分岐）。この関数がそれを再確認しても壊さないことを確認する。
        let (adopted, discarded) = adopt_product_references_for_extraction_mode(
            extraction::ExtractionMode::LexiconOnly,
            Vec::new(),
        );
        assert!(adopted.is_empty());
        assert_eq!(discarded, 0);
    }

    /// `ProductReferenceExtractor::extract` は `llm: None`（`LexiconOnly`）のとき既に空配列を
    /// 返すため、通常この組み合わせ（`LexiconOnly` + 非空 `product_references`）は実運用では
    /// 起こらない。しかしそれは呼び出し元コンポーネントの実装詳細であり、`Harness` は
    /// `extractor` / `product_reference_extractor` の両方を `pub` フィールドとして持つため、
    /// 将来「`extractor` が LLM 無しで `LexiconOnly` を返す一方、`product_reference_extractor`
    /// は LLM 有りで非空を返す」という組み合わせで `Harness` が構築される可能性を排除できない。
    /// `ProductReferenceExtractor` 側の実装保証に依存せず、`adopt_product_references_for_extraction_mode`
    /// 自身が allow-list として安全境界を閉じていることをこのテストで固定する。
    #[test]
    fn adopt_product_references_drops_them_for_lexicon_only_even_if_not_actually_empty() {
        let (adopted, discarded) = adopt_product_references_for_extraction_mode(
            extraction::ExtractionMode::LexiconOnly,
            vec![sample_product_reference()],
        );
        assert!(
            adopted.is_empty(),
            "LexiconOnly must discard product references regardless of whether the caller \
             actually supplied any, because this function is an allow-list keyed on \
             ExtractionMode::Hybrid alone, not a check for what ProductReferenceExtractor \
             happens to return today"
        );
        assert_eq!(discarded, 1);
    }

    #[test]
    fn adopt_product_references_warns_only_when_something_was_actually_discarded() {
        // `evaluate()` はこの関数の戻り値 discarded_count > 0 のときだけ tracing::warn! を
        // 出す。LexiconFallback かつ product_references が最初から空なら、捨てるものが無い
        // ので warn 条件（discarded > 0）を満たさないことを固定する。
        let (adopted, discarded) = adopt_product_references_for_extraction_mode(
            extraction::ExtractionMode::LexiconFallback,
            Vec::new(),
        );
        assert!(adopted.is_empty());
        assert_eq!(
            discarded, 0,
            "nothing was discarded, so evaluate() must not emit the discard warning"
        );
    }

    // ---- CaseConvState（会話フロー v1.1 design doc §6） ----

    #[test]
    fn conv_state_from_attrs_defaults_when_attributes_are_missing() {
        // 古い case（この 4 属性を持たない）を読んでもエラーにせず既定値に倒す（後方互換）。
        let attrs = std::collections::HashMap::new();
        let state = conv_state_from_attrs(&attrs);
        assert_eq!(
            state,
            CaseConvState {
                clarify_turns: 0,
                awaiting_time_pref: false,
                time_pref_false_count: 0,
                preferred_contact_time: None,
                time_pref_extraction_error_count: 0,
                escalation_confirmed: false,
            }
        );
    }

    #[test]
    fn conv_state_from_attrs_parses_present_values() {
        let attrs: std::collections::HashMap<String, String> = [
            ("clarify_turns".to_string(), "2".to_string()),
            ("awaiting_time_pref".to_string(), "true".to_string()),
            ("time_pref_false_count".to_string(), "1".to_string()),
            (
                "preferred_contact_time".to_string(),
                "平日午後（対応時間外の希望）".to_string(),
            ),
            (
                "time_pref_extraction_error_count".to_string(),
                "2".to_string(),
            ),
            ("escalation_confirmed".to_string(), "true".to_string()),
        ]
        .into_iter()
        .collect();
        let state = conv_state_from_attrs(&attrs);
        assert_eq!(state.clarify_turns, 2);
        assert!(state.awaiting_time_pref);
        assert_eq!(state.time_pref_false_count, 1);
        assert_eq!(
            state.preferred_contact_time.as_deref(),
            Some("平日午後（対応時間外の希望）")
        );
        assert_eq!(state.time_pref_extraction_error_count, 2);
        assert!(state.escalation_confirmed);
    }

    #[test]
    fn conv_state_from_attrs_defaults_escalation_confirmed_when_missing() {
        // escalation_confirmed 追加前の既存 case はこのキーを持たない。欠落は false
        // （他の属性と同じ後方互換の規律）。
        let attrs: std::collections::HashMap<String, String> =
            [("clarify_turns".to_string(), "1".to_string())]
                .into_iter()
                .collect();
        let state = conv_state_from_attrs(&attrs);
        assert!(!state.escalation_confirmed);
    }

    #[test]
    fn conv_state_from_attrs_defaults_time_pref_extraction_error_count_when_missing() {
        // 古い case・time_pref_extraction_error_count 追加前の case のどちらもこのキーを
        // 持たない。欠落は 0 に倒す（他の 3 属性と同じ後方互換の規律）。
        let attrs: std::collections::HashMap<String, String> =
            [("clarify_turns".to_string(), "1".to_string())]
                .into_iter()
                .collect();
        let state = conv_state_from_attrs(&attrs);
        assert_eq!(state.time_pref_extraction_error_count, 0);
    }

    #[test]
    fn conv_state_from_attrs_treats_empty_preferred_contact_time_as_none() {
        let attrs: std::collections::HashMap<String, String> =
            [("preferred_contact_time".to_string(), "".to_string())]
                .into_iter()
                .collect();
        let state = conv_state_from_attrs(&attrs);
        assert_eq!(state.preferred_contact_time, None);
    }

    // ---- CaseConvState::is_already_escalated（Issue #54、reviewer 一次レビュー Critical 2） ----

    fn conv_state_with(
        awaiting_time_pref: bool,
        preferred_contact_time: Option<&str>,
    ) -> CaseConvState {
        CaseConvState {
            clarify_turns: 0,
            awaiting_time_pref,
            time_pref_false_count: 0,
            preferred_contact_time: preferred_contact_time.map(str::to_string),
            time_pref_extraction_error_count: 0,
            escalation_confirmed: false,
        }
    }

    #[test]
    fn is_already_escalated_is_false_when_neither_field_is_set() {
        assert!(!conv_state_with(false, None).is_already_escalated());
    }

    #[test]
    fn is_already_escalated_is_true_while_awaiting_time_pref() {
        assert!(conv_state_with(true, None).is_already_escalated());
    }

    #[test]
    fn is_already_escalated_is_true_once_a_contact_time_is_recorded() {
        // awaiting_time_pref は解決済み（false に戻った後）でも、preferred_contact_time が
        // 残っていれば「エスカレーション確定済み」と判定できる。
        assert!(conv_state_with(false, Some("平日午後")).is_already_escalated());
    }

    // reviewer 一次レビュー Critical 2 の核: `escalation_confirmed` だけが true で、
    // `awaiting_time_pref` / `preferred_contact_time` がどちらも未設定の状態
    // （= `awaiting_time_pref` が false 分類 2 連続・抽出インフラ失敗 3 連続のいずれかで
    // 自動解除された後、`preferred_contact_time` はまだ確定していない状態を模す）でも
    // 確定済みと判定できること。これが無いと、2 ターンごとにフルブロックが再掲される
    // （失敗シナリオの回帰、`is_already_escalated_regression_*` 参照）。
    #[test]
    fn is_already_escalated_is_true_when_only_escalation_confirmed_is_set() {
        let state = CaseConvState {
            clarify_turns: 0,
            awaiting_time_pref: false,
            time_pref_false_count: 0,
            preferred_contact_time: None,
            time_pref_extraction_error_count: 0,
            escalation_confirmed: true,
        };
        assert!(state.is_already_escalated());
    }

    #[test]
    fn merge_conv_state_attributes_preserves_unrelated_existing_keys() {
        // read-merge-write: 会話状態と無関係な既存属性（question / last_decision 等）は消えない。
        let existing: std::collections::HashMap<String, String> = [
            ("question".to_string(), "元の質問".to_string()),
            ("last_decision".to_string(), "escalate".to_string()),
        ]
        .into_iter()
        .collect();
        let state = CaseConvState {
            clarify_turns: 1,
            awaiting_time_pref: true,
            time_pref_false_count: 0,
            preferred_contact_time: None,
            time_pref_extraction_error_count: 2,
            escalation_confirmed: true,
        };
        let merged = merge_conv_state_attributes(&existing, &state);
        assert_eq!(merged.get("question").map(String::as_str), Some("元の質問"));
        assert_eq!(
            merged.get("last_decision").map(String::as_str),
            Some("escalate")
        );
        assert_eq!(merged.get("clarify_turns").map(String::as_str), Some("1"));
        assert_eq!(
            merged.get("awaiting_time_pref").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            merged.get("time_pref_false_count").map(String::as_str),
            Some("0")
        );
        assert_eq!(
            merged.get("preferred_contact_time").map(String::as_str),
            Some("")
        );
        assert_eq!(
            merged
                .get("time_pref_extraction_error_count")
                .map(String::as_str),
            Some("2")
        );
        assert_eq!(
            merged.get("escalation_confirmed").map(String::as_str),
            Some("true")
        );
    }

    #[test]
    fn merge_conv_state_attributes_overwrites_previous_conv_state_values() {
        let existing: std::collections::HashMap<String, String> = [
            ("clarify_turns".to_string(), "3".to_string()),
            ("awaiting_time_pref".to_string(), "true".to_string()),
            ("time_pref_false_count".to_string(), "1".to_string()),
            ("preferred_contact_time".to_string(), "旧い希望".to_string()),
        ]
        .into_iter()
        .collect();
        // エスカレーション応答送信時のリセット相当（design doc §3）。
        let state = CaseConvState {
            clarify_turns: 0,
            awaiting_time_pref: true,
            time_pref_false_count: 0,
            preferred_contact_time: None,
            time_pref_extraction_error_count: 0,
            escalation_confirmed: true,
        };
        let merged = merge_conv_state_attributes(&existing, &state);
        assert_eq!(merged.get("clarify_turns").map(String::as_str), Some("0"));
        assert_eq!(
            merged.get("preferred_contact_time").map(String::as_str),
            Some("")
        );
        assert_eq!(
            merged
                .get("time_pref_extraction_error_count")
                .map(String::as_str),
            Some("0"),
            "自動解除時は time_pref_false_count と同じく 0 へリセットされる"
        );
    }

    #[test]
    fn conv_state_round_trips_through_merge_and_parse() {
        for state in [
            CaseConvState {
                clarify_turns: 0,
                awaiting_time_pref: false,
                time_pref_false_count: 0,
                preferred_contact_time: None,
                time_pref_extraction_error_count: 0,
                escalation_confirmed: false,
            },
            CaseConvState {
                clarify_turns: 3,
                awaiting_time_pref: true,
                time_pref_false_count: 2,
                preferred_contact_time: Some("平日夕方（対応時間外の希望）".to_string()),
                time_pref_extraction_error_count: 1,
                escalation_confirmed: true,
            },
        ] {
            let merged = merge_conv_state_attributes(&std::collections::HashMap::new(), &state);
            let round_tripped = conv_state_from_attrs(&merged);
            assert_eq!(round_tripped, state);
        }
    }

    // ---- exclude_recorded_signals（Issue #28 C1 是正） ----

    #[test]
    fn exclude_recorded_signals_removes_signals_listed_in_the_excluded_signals_attribute() {
        let signals = contract_test_signals(&["mold", "hazard_x"]);
        let attrs: std::collections::HashMap<String, String> =
            [("excluded_signals".to_string(), "hazard_x".to_string())]
                .into_iter()
                .collect();
        let result = exclude_recorded_signals(signals, &attrs);
        assert_eq!(result, contract_test_signals(&["mold"]));
    }

    #[test]
    fn exclude_recorded_signals_is_a_no_op_when_the_attribute_is_absent() {
        let signals = contract_test_signals(&["mold", "hazard_x"]);
        let attrs: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let result = exclude_recorded_signals(signals.clone(), &attrs);
        assert_eq!(result, signals);
    }

    // ---- prune_excluded_signals（レビュー修正1: 除外の永久化を防ぐ） ----

    #[test]
    fn prune_excluded_signals_removes_only_the_reobserved_signal_from_the_excluded_set() {
        let mut attrs: std::collections::HashMap<String, String> =
            [("excluded_signals".to_string(), "hazard_x,mold".to_string())]
                .into_iter()
                .collect();
        let observed = contract_test_signals(&["hazard_x"]);
        prune_excluded_signals(&mut attrs, &observed);
        assert_eq!(
            attrs.get("excluded_signals").map(String::as_str),
            Some("mold"),
            "再観測された hazard_x だけが除外集合から取り除かれ、mold は維持される"
        );
    }

    #[test]
    fn prune_excluded_signals_does_not_add_a_new_key_when_the_attribute_is_absent() {
        let mut attrs: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let observed = contract_test_signals(&["hazard_x"]);
        prune_excluded_signals(&mut attrs, &observed);
        assert!(
            !attrs.contains_key("excluded_signals"),
            "excluded_signals が最初から無い case に空文字属性を生やしてはいけない"
        );
    }

    #[test]
    fn prune_excluded_signals_leaves_attrs_unchanged_when_observed_does_not_intersect() {
        let mut attrs: std::collections::HashMap<String, String> =
            [("excluded_signals".to_string(), "mold".to_string())]
                .into_iter()
                .collect();
        let observed = contract_test_signals(&["hazard_x"]);
        prune_excluded_signals(&mut attrs, &observed);
        assert_eq!(
            attrs.get("excluded_signals").map(String::as_str),
            Some("mold"),
            "今ターンの signal と除外集合が交差しない場合は書き換えない"
        );
    }

    #[test]
    fn prune_excluded_signals_clears_the_value_but_keeps_the_key_when_everything_is_reobserved() {
        let mut attrs: std::collections::HashMap<String, String> =
            [("excluded_signals".to_string(), "hazard_x".to_string())]
                .into_iter()
                .collect();
        let observed = contract_test_signals(&["hazard_x"]);
        prune_excluded_signals(&mut attrs, &observed);
        assert_eq!(
            attrs.get("excluded_signals").map(String::as_str),
            Some(""),
            "全要素が再観測されたら空文字にする（キー自体は残す）"
        );
    }

    // ---- merge_out_of_scope_demotion_attributes（Issue #28 C1 是正） ----

    #[test]
    fn merge_out_of_scope_demotion_attributes_overwrites_last_decision_and_clears_evidence_fields()
    {
        let existing: std::collections::HashMap<String, String> = [
            ("last_decision".to_string(), "allowed".to_string()),
            ("last_kr_id".to_string(), "kr-1".to_string()),
            ("last_evidence_keys".to_string(), "sec-1,sec-2".to_string()),
            (
                "last_evidence_kind".to_string(),
                "known_resolution".to_string(),
            ),
        ]
        .into_iter()
        .collect();
        let discarded: signal::SignalSet = signal::SignalSet::new();
        let merged = merge_out_of_scope_demotion_attributes(&existing, &discarded);
        assert_eq!(
            merged.get("last_decision").map(String::as_str),
            Some("out_of_scope_product")
        );
        assert_eq!(merged.get("last_kr_id").map(String::as_str), Some(""));
        assert_eq!(
            merged.get("last_evidence_keys").map(String::as_str),
            Some("")
        );
        assert_eq!(
            merged.get("last_evidence_kind").map(String::as_str),
            Some("")
        );
    }

    #[test]
    fn merge_out_of_scope_demotion_attributes_preserves_unrelated_existing_attributes() {
        // W3 是正の回帰テスト: read-merge-write なので question / actor 等は消えない。
        let existing: std::collections::HashMap<String, String> = [
            ("question".to_string(), "元の質問".to_string()),
            ("actor".to_string(), "google-sub:123".to_string()),
        ]
        .into_iter()
        .collect();
        let discarded: signal::SignalSet = signal::SignalSet::new();
        let merged = merge_out_of_scope_demotion_attributes(&existing, &discarded);
        assert_eq!(merged.get("question").map(String::as_str), Some("元の質問"));
        assert_eq!(
            merged.get("actor").map(String::as_str),
            Some("google-sub:123")
        );
    }

    #[test]
    fn merge_out_of_scope_demotion_attributes_unions_excluded_signals_with_any_existing_value() {
        let existing: std::collections::HashMap<String, String> =
            [("excluded_signals".to_string(), "mold".to_string())]
                .into_iter()
                .collect();
        let discarded = contract_test_signals(&["hazard_x"]);
        let merged = merge_out_of_scope_demotion_attributes(&existing, &discarded);
        assert_eq!(
            merged.get("excluded_signals").map(String::as_str),
            Some("hazard_x,mold")
        );
    }

    #[test]
    fn merge_out_of_scope_demotion_attributes_dedupes_when_a_signal_is_already_excluded() {
        let existing: std::collections::HashMap<String, String> =
            [("excluded_signals".to_string(), "mold".to_string())]
                .into_iter()
                .collect();
        let discarded = contract_test_signals(&["mold"]);
        let merged = merge_out_of_scope_demotion_attributes(&existing, &discarded);
        assert_eq!(
            merged.get("excluded_signals").map(String::as_str),
            Some("mold")
        );
    }

    // ---- merge_case_switch_attributes（Issue #61 design doc §2.3 手順1） ----

    #[test]
    fn merge_case_switch_attributes_preserves_unrelated_existing_attributes() {
        let existing: std::collections::HashMap<String, String> = [
            ("case_id".to_string(), "case-new".to_string()),
            ("product_models".to_string(), "ADC-V523".to_string()),
            ("question".to_string(), "エアコンの調子が悪い".to_string()),
        ]
        .into_iter()
        .collect();
        let merged = merge_case_switch_attributes(&existing, "case-old");
        assert_eq!(
            merged.get("previous_case_id").map(String::as_str),
            Some("case-old")
        );
        assert_eq!(
            merged.get("product_models").map(String::as_str),
            Some("ADC-V523")
        );
        assert_eq!(merged.get("case_id").map(String::as_str), Some("case-new"));
        assert_eq!(
            merged.get("question").map(String::as_str),
            Some("エアコンの調子が悪い")
        );
    }

    #[test]
    fn merge_case_switch_attributes_overwrites_an_existing_previous_case_id() {
        // previous_case_id は「直前の旧 case」を指す加算属性。複数回切り替わった場合は
        // 最新の切り替え元で上書きする(連鎖を1段だけ保つ設計。design doc は多段の連鎖を
        // 要求していない)。
        let existing: std::collections::HashMap<String, String> =
            [("previous_case_id".to_string(), "case-older".to_string())]
                .into_iter()
                .collect();
        let merged = merge_case_switch_attributes(&existing, "case-old");
        assert_eq!(
            merged.get("previous_case_id").map(String::as_str),
            Some("case-old")
        );
    }

    // ---- case_switch_audit_fields / record_case_switch（Issue #61 design doc §2.3 手順4） ----

    const SWITCH_UTTERANCE: &str = "ADC-V523の電源が入りません";

    fn switch_fields() -> CaseSwitchAuditFields {
        case_switch_audit_fields(
            "urtect",
            "case-old",
            "case-new",
            "ADC-V724",
            &["ADC-V523".to_string(), "ADC-V525".to_string()],
        )
    }

    #[test]
    fn case_switch_audit_fields_label_carries_the_product_switch_reason() {
        assert_eq!(switch_fields().decision, "case_switch:product_switch");
    }

    #[test]
    fn case_switch_audit_fields_reference_both_old_and_new_case_nodes() {
        let fields = switch_fields();
        assert_eq!(
            fields.retrieved_node_ids,
            vec![
                knowledge::harness_node_id("urtect", "support_case", "case-old"),
                knowledge::harness_node_id("urtect", "support_case", "case-new"),
            ]
        );
    }

    #[test]
    fn case_switch_audit_fields_record_previous_and_matched_models() {
        let fields = switch_fields();
        assert!(fields
            .governing_norm_ids
            .contains(&"previous_product_models=ADC-V724".to_string()));
        assert!(fields
            .governing_norm_ids
            .contains(&"matched_models=ADC-V523,ADC-V525".to_string()));
    }

    #[test]
    fn case_switch_audit_fields_never_contain_the_customer_utterance() {
        // 発話は関数の引数に存在しない（構造的保証）。出力のどこにも現れないことの回帰。
        let fields = switch_fields();
        let all = format!(
            "{} {:?} {:?}",
            fields.decision, fields.governing_norm_ids, fields.retrieved_node_ids
        );
        assert!(!all.contains(SWITCH_UTTERANCE));
        assert!(!all.contains("電源"));
    }

    /// knowledge が None（vegapunk 無し）で `previous_case_id` 書き込みが失敗しても、
    /// 監査は独立に 1 件だけ追記され、発話本文は含まれない。
    #[tokio::test]
    async fn record_case_switch_appends_exactly_one_audit_even_when_attribute_write_fails() {
        let dir =
            std::env::temp_dir().join(format!("harness-switch-audit-{}", uuid::Uuid::new_v4()));
        let harness = Harness {
            worm: Arc::new(audit::WormAuditLog::open(&dir.join("audit.jsonl")).unwrap()),
            ..harness_for_test()
        };
        assert!(harness.knowledge.is_none());
        let ctx = harness
            .begin(
                &test_actor(),
                "sivira-cs-demo",
                crate::config::ManualSchemaKind::LegacySection,
            )
            .expect("begin");

        harness
            .record_case_switch(
                &ctx,
                "case-old",
                "case-new",
                "ADC-V724",
                &["ADC-V523".to_string()],
            )
            .await;

        let body = std::fs::read_to_string(dir.join("audit.jsonl")).expect("read worm log");
        assert_eq!(body.lines().count(), 1);
        let line: serde_json::Value = serde_json::from_str(body.lines().next().unwrap()).unwrap();
        assert_eq!(line["decision"], "case_switch:product_switch");
        assert!(!body.contains(SWITCH_UTTERANCE));
        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- require_existing_case_attrs（Warning 2 の回帰防止） ----

    #[test]
    fn require_existing_case_attrs_passes_through_when_case_exists() {
        let attrs: std::collections::HashMap<String, String> =
            [("question".to_string(), "元の質問".to_string())]
                .into_iter()
                .collect();
        let result = require_existing_case_attrs(Some(attrs.clone()), "case-1", "urtect");
        assert_eq!(result.unwrap(), attrs);
    }

    #[test]
    fn require_existing_case_attrs_errors_instead_of_defaulting_when_case_is_missing() {
        // 修正前は `unwrap_or_default()` で空の HashMap に倒し、`case_id` 属性なしの
        // support_case ノードを書いていた（Warning 2）。そのノードは `load_case` /
        // `load_cases` のどちらからも二度と見えなくなる。いまは黙って倒さず Err にする。
        let result = require_existing_case_attrs(None, "case-missing", "urtect");
        let err = result.expect_err("missing case must be an error, not a silent default");
        let message = err.to_string();
        // 運用者が次に何を見ればよいか分かる情報: どの case か・どの schema か。
        assert!(message.contains("case-missing"), "{message}");
        assert!(message.contains("urtect"), "{message}");
    }

    pub(super) struct KrStubJudge {
        reply: std::result::Result<String, String>,
        calls: std::sync::atomic::AtomicUsize,
        pub(super) offered: std::sync::Mutex<Vec<String>>,
    }

    impl KrStubJudge {
        pub(super) fn new(reply: std::result::Result<&str, &str>) -> Arc<Self> {
            Arc::new(Self {
                reply: reply.map(str::to_string).map_err(str::to_string),
                calls: std::sync::atomic::AtomicUsize::new(0),
                offered: std::sync::Mutex::new(Vec::new()),
            })
        }

        pub(super) fn selecting(ids: &[&str]) -> Arc<Self> {
            let json = serde_json::json!({ "applicable_ids": ids }).to_string();
            Self::new(Ok(&json))
        }

        pub(super) fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }

        pub(super) fn offered_to(&self, id: &str) -> bool {
            self.offered
                .lock()
                .expect("offered lock")
                .iter()
                .any(|message| message.contains(&format!("### id: {id}\n")))
        }
    }

    #[async_trait::async_trait]
    impl kr_applicability::JudgeKrApplicability for KrStubJudge {
        async fn judge(&self, _system_prompt: &str, user_message: &str) -> anyhow::Result<String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.offered
                .lock()
                .expect("offered lock")
                .push(user_message.to_string());
            match &self.reply {
                Ok(text) => Ok(text.clone()),
                Err(message) => Err(anyhow!(message.clone())),
            }
        }
    }

    pub(super) fn kr_selection_harness(
        judge: Option<Arc<KrStubJudge>>,
        excluded: &[&str],
    ) -> Harness {
        Harness {
            kr_applicability: judge.map(|j| j as Arc<dyn kr_applicability::JudgeKrApplicability>),
            excluded_known_resolution_ids: excluded.iter().map(|s| s.to_string()).collect(),
            ..harness_for_test_with_lexicon(
                r#"{"signals":[
                    {"signal":"a","class":"context","surface_forms":["エー"],"description":"signal a"},
                    {"signal":"b","class":"context","surface_forms":["ビー"],"description":"signal b"},
                    {"signal":"adv","class":"context","surface_forms":["アドバイザリ"],"description":"advisory trigger"},
                    {"signal":"hz","class":"hazard","surface_forms":["危険"],"description":"hazard"}
                ]}"#,
            )
        }
    }

    pub(super) const CUSTOMER_TEXT: &str = "カメラが反応しません";
    pub(super) const HYBRID: extraction::ExtractionMode = extraction::ExtractionMode::Hybrid;

    pub(super) fn kr_ctx() -> RequestContext {
        supervisor_ctx("urtect", crate::config::ManualSchemaKind::ManualV1)
    }

    fn advisory_rule(signal: &str) -> rules::EscalationRule {
        rules::EscalationRule {
            id: "r-adv".to_string(),
            condition: contract_test_signals(&[signal]),
            route: "triage".to_string(),
            owner: None,
            binding: rules::Binding::Advisory,
            hearing: None,
            customer_ack: None,
        }
    }

    pub(super) struct KrTurnCase<'a> {
        pub(super) signals: &'a [&'a str],
        pub(super) accumulated: &'a [&'a str],
        pub(super) escalated: bool,
        pub(super) mode: extraction::ExtractionMode,
        pub(super) context_text: &'a str,
        pub(super) question: &'a str,
    }

    impl<'a> KrTurnCase<'a> {
        pub(super) fn new(signals: &'a [&'a str], accumulated: &'a [&'a str]) -> Self {
            Self {
                signals,
                accumulated,
                escalated: false,
                mode: HYBRID,
                context_text: CUSTOMER_TEXT,
                question: CUSTOMER_TEXT,
            }
        }
    }

    pub(super) async fn run_kr_turn(
        harness: &Harness,
        case: &KrTurnCase<'_>,
        resolutions: &[rules::KnownResolution],
    ) -> (Option<String>, Vec<String>) {
        let allowlist = product_gate::ProductAllowlist::from_models(Vec::new());
        let policy = if case.escalated {
            ReplyDraftPolicy::SkipWhenUnused {
                response_allowlist: &allowlist,
                already_escalated: true,
                partial_answer_enabled: false,
            }
        } else {
            ReplyDraftPolicy::Always
        };
        let signals = contract_test_signals(case.signals);
        let accumulated = contract_test_signals(case.accumulated);
        let turn = harness
            .prepare_kr_turn(
                &kr_ctx(),
                resolutions.to_vec(),
                &policy,
                &signals,
                &accumulated,
                &[],
                case.question,
                case.context_text,
                case.mode,
            )
            .await;
        (
            turn.applicable_known_resolution.map(|kr| kr.id),
            turn.resolutions.into_iter().map(|kr| kr.id).collect(),
        )
    }

    #[tokio::test]
    async fn decide_turn_applies_kr_in_an_escalated_case_with_a_previous_advisory_signal() {
        let harness = kr_selection_harness(Some(KrStubJudge::selecting(&["kr_a"])), &[]);
        let allowlist = product_gate::ProductAllowlist::from_models(Vec::new());
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allowlist,
            already_escalated: true,
            partial_answer_enabled: false,
        };
        let krs = [contract_test_kr("kr_a", &["a"])];
        let signals = contract_test_signals(&["a"]);
        let accumulated = contract_test_signals(&["adv", "a"]);
        let turn = harness
            .prepare_kr_turn(
                &kr_ctx(),
                krs.to_vec(),
                &policy,
                &signals,
                &accumulated,
                &[],
                CUSTOMER_TEXT,
                CUSTOMER_TEXT,
                HYBRID,
            )
            .await;
        let decision = decision::decide(&decision::DecisionInput {
            question_signals: turn.decide_signals,
            question_raw: CUSTOMER_TEXT,
            rules: &[advisory_rule("adv")],
            domains: &[],
            resolutions: &turn.resolutions,
            best_manual_score: Some(1.0),
            best_manual_sections: &[],
            stakes_input: turn.stakes_input,
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: true,
            product_dependent: true,
            known_resolution: turn.applicable_known_resolution.as_ref(),
        });
        assert!(matches!(
            decision,
            decision::AnswerDecision::Allowed {
                source: decision::AnswerSource::KnownResolution,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn decide_turn_escalates_product_unidentified_on_a_signal_only_from_a_previous_turn() {
        let harness = kr_selection_harness(Some(KrStubJudge::selecting(&["kr_a"])), &[]);
        let allowlist = product_gate::ProductAllowlist::from_models(Vec::new());
        let policy = ReplyDraftPolicy::SkipWhenUnused {
            response_allowlist: &allowlist,
            already_escalated: false,
            partial_answer_enabled: false,
        };
        let krs = [contract_test_kr("kr_a", &["a"])];
        let signals = contract_test_signals(&[]);
        let accumulated = contract_test_signals(&["a"]);
        let turn = harness
            .prepare_kr_turn(
                &kr_ctx(),
                krs.to_vec(),
                &policy,
                &signals,
                &accumulated,
                &[],
                CUSTOMER_TEXT,
                CUSTOMER_TEXT,
                HYBRID,
            )
            .await;
        let decision = decision::decide(&decision::DecisionInput {
            question_signals: turn.decide_signals,
            question_raw: CUSTOMER_TEXT,
            rules: &[],
            domains: &[],
            resolutions: &turn.resolutions,
            best_manual_score: Some(1.0),
            best_manual_sections: &[],
            stakes_input: turn.stakes_input,
            thresholds: &contract_test_thresholds(),
            default_route: "triage",
            product_identified: false,
            product_dependent: true,
            known_resolution: turn.applicable_known_resolution.as_ref(),
        });
        assert!(
            matches!(
                decision,
                decision::AnswerDecision::Escalate {
                    reason: decision::EscalateReason::ProductUnidentified,
                    ..
                }
            ),
            "product_dependent かつ製品未特定なら、今ターンに signal が無くても ProductUnidentified になる: {decision:?}"
        );
    }

    #[tokio::test]
    async fn decide_turn_ignores_an_excluded_kr() {
        let judge = KrStubJudge::selecting(&["kr1", "kr2"]);
        let harness = kr_selection_harness(Some(judge.clone()), &["kr1"]);
        let krs = [
            contract_test_kr("kr1", &["a"]),
            contract_test_kr("kr2", &["a"]),
        ];
        let case = KrTurnCase::new(&["a"], &["a"]);
        let (selected, kept) = run_kr_turn(&harness, &case, &krs).await;
        assert_eq!(selected.as_deref(), Some("kr2"));
        assert_eq!(kept, vec!["kr2".to_string()]);
        assert!(!judge.offered_to("kr1"));
    }

    #[test]
    fn escalate_with_a_kr_audits_the_kr_node_and_id() {
        let mut riding =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        if let decision::AnswerDecision::Escalate {
            known_resolution_id,
            ..
        } = &mut riding
        {
            *known_resolution_id = Some("k".to_string());
        }
        let plain =
            escalate_for_contract_test(1, decision::EscalateReason::RegulatedOrSafety, Vec::new());
        let kr_node = knowledge::harness_node_id("s", "KnownResolution", "k");
        let case_node = knowledge::harness_node_id("s", "support_case", "c");
        let (governing, retrieved) = audit_node_ids("s", &riding, vec!["m".to_string()], "c", &[]);
        assert_eq!(governing, vec!["k".to_string()]);
        assert_eq!(retrieved, vec!["m".to_string(), case_node.clone(), kr_node]);
        let (governing, retrieved) = audit_node_ids("s", &plain, vec!["m".to_string()], "c", &[]);
        assert!(governing.is_empty());
        assert_eq!(retrieved, vec!["m".to_string(), case_node]);
    }
}
