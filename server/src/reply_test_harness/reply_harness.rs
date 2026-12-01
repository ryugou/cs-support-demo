use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use super::conversation::Conversation;
use super::fake_vegapunk::{FakeVegapunk, GraphStore, NodeRecord};
use super::fixture::Fixture;
use super::llm_stub::LlmStub;
use super::temp_dir::TempDir;
use super::PROJECT_ID;
use crate::agent::fixture::{issue_token, seed_agent, OPERATOR_SUB};
use crate::agent::{AgentKind, AgentRegistry, ExistingReplyKey, OwnerRole, RuntimeClients};
use crate::api::{api_router, ApiState};
use crate::config::{AppConfig, ProjectConfig};
use crate::harness::audit::WormAuditLog;
use crate::harness::authn::ServicePrincipal;
use crate::harness::knowledge::{csv_list, harness_node_id};
use crate::harness::{CaseConvState, Harness};
use crate::mcp::ToolService;
use crate::vegapunk::{GrpcLimits, VegapunkClient};

const REPLY_BODY_LIMIT_BYTES: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LlmBackend {
    Stub,
    Anthropic,
}

pub(crate) struct ReplyHarness {
    fake: FakeVegapunk,
    llm: LlmStub,
    state: ApiState,
    audit_log_path: PathBuf,
    tokens: HashMap<String, String>,
    _dir: TempDir,
}

impl ReplyHarness {
    pub(crate) async fn start(fixture: Fixture) -> Self {
        Self::start_with(fixture, LlmBackend::Stub).await
    }

    pub(crate) async fn start_with(fixture: Fixture, backend: LlmBackend) -> Self {
        Self::start_projects(fixture, Vec::new(), backend, None).await
    }

    pub(crate) async fn start_with_other_projects(fixture: Fixture, others: Vec<Fixture>) -> Self {
        Self::start_projects(fixture, others, LlmBackend::Stub, None).await
    }

    pub(crate) async fn start_with_existing_keys(fixture: Fixture, keys: [&str; 2]) -> Self {
        Self::start_projects(fixture, Vec::new(), LlmBackend::Stub, Some(keys)).await
    }

    async fn start_projects(
        fixture: Fixture,
        others: Vec<Fixture>,
        backend: LlmBackend,
        existing_keys: Option<[&str; 2]>,
    ) -> Self {
        let store = GraphStore::default();
        fixture.seed(&store);
        for other in &others {
            other.seed(&store);
        }
        let fake = FakeVegapunk::start(store).await;
        let llm = LlmStub::start().await;
        let dir = TempDir::new();
        let audit_log_path = dir.path().join("audit.jsonl");
        let mut config = harness_config(&fake, &llm, &dir, &audit_log_path, backend);
        add_other_projects(&mut config, &others);
        let client = VegapunkClient::connect_lazy_with_limits(
            &config.vegapunk_endpoint,
            "",
            GrpcLimits::default(),
        )
        .expect("lazy connect never touches the network");
        let harness = Harness::build(
            &config,
            Arc::new(client.clone()),
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
        )
        .expect("build the production harness against the test doubles");
        let agents = AgentRegistry::new(client.clone());
        let tokens = match existing_keys {
            Some(keys) => bootstrap_existing_agents(&agents, keys).await,
            None => register_agents(&agents, &fake.store, &others).await,
        };
        let state = ApiState {
            config: Arc::new(config),
            harness: Arc::new(harness),
            tools: ToolService::new(client),
            agents,
        };
        Self {
            fake,
            llm,
            state,
            tokens,
            audit_log_path,
            _dir: dir,
        }
    }

    pub(crate) fn llm(&self) -> &LlmStub {
        &self.llm
    }

    pub(crate) fn store(&self) -> &GraphStore {
        &self.fake.store
    }

    pub(crate) fn api_state(&self) -> ApiState {
        self.state.clone()
    }

    /// Authorizes later reply API requests as a running service does, with the business
    /// credential of the harness and `access_token` for access checks.
    pub(crate) fn serve_with_runtime_clients(
        &mut self,
        access_token: Option<&str>,
    ) -> anyhow::Result<()> {
        let clients = RuntimeClients::connect(&self.state.config, "", access_token)?;
        self.state.agents = clients.agent_registry();
        Ok(())
    }

    pub(crate) fn harness(&self) -> &Harness {
        &self.state.harness
    }

    pub(crate) fn audit_log(&self) -> Arc<WormAuditLog> {
        self.state.harness.worm.clone()
    }

    pub(crate) fn vegapunk_client(&self) -> VegapunkClient {
        VegapunkClient::connect_lazy_with_limits(&self.fake.endpoint, "", GrpcLimits::default())
            .expect("lazy connect never touches the network")
    }

    pub(crate) fn conversation(&self) -> Conversation<'_> {
        self.conversation_in(PROJECT_ID)
    }

    pub(crate) fn conversation_in(&self, project_id: &str) -> Conversation<'_> {
        Conversation::new(self, project_id)
    }

    pub(crate) async fn post_reply(&self, body: serde_json::Value) -> (StatusCode, String) {
        self.post_reply_to(PROJECT_ID, body).await
    }

    pub(crate) async fn post_reply_to(
        &self,
        project_id: &str,
        body: serde_json::Value,
    ) -> (StatusCode, String) {
        let token = format!("Bearer {}", self.token(project_id));
        self.post_reply_with(project_id, &token, body).await
    }

    pub(crate) fn token(&self, project_id: &str) -> &str {
        &self.tokens[project_id]
    }

    pub(crate) async fn reissue_token(&mut self, project_id: &str) -> String {
        let token = issue_token(&self.state.agents, project_id).await;
        self.tokens.insert(project_id.to_owned(), token.clone());
        token
    }

    pub(crate) async fn post_reply_with(
        &self,
        project_id: &str,
        authorization: &str,
        body: serde_json::Value,
    ) -> (StatusCode, String) {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/{project_id}/api/reply"))
            .header("authorization", authorization)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("build the reply request");
        let response = api_router(self.state.clone())
            .oneshot(request)
            .await
            .expect("the router never fails");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), REPLY_BODY_LIMIT_BYTES)
            .await
            .expect("read the reply body");
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    pub(crate) fn case_attributes(&self, case_id: &str) -> Option<NodeRecord> {
        self.case_attributes_in(PROJECT_ID, case_id)
    }

    pub(crate) fn case_attributes_in(&self, schema: &str, case_id: &str) -> Option<NodeRecord> {
        self.fake
            .store
            .node(&harness_node_id(schema, "support_case", case_id))
    }

    pub(crate) fn product_models(&self, case_id: &str) -> Vec<String> {
        self.product_models_in(PROJECT_ID, case_id)
    }

    pub(crate) fn product_models_in(&self, schema: &str, case_id: &str) -> Vec<String> {
        self.case_attributes_in(schema, case_id)
            .and_then(|case| case.attr("product_models").map(csv_list))
            .unwrap_or_default()
    }

    pub(crate) async fn conv_state(&self, case_id: &str) -> CaseConvState {
        let ctx = self
            .state
            .harness
            .begin_service(
                ServicePrincipal::AnswerApi,
                &self.state.config.projects[0].schema,
                self.state.config.projects[0].manual_schema,
            )
            .expect("begin a request context for reading the conversation state");
        self.state
            .harness
            .load_conv_state(&ctx, case_id)
            .await
            .expect("load the conversation state from the fake vegapunk")
    }

    pub(crate) fn conversation_turns(&self, case_id: &str) -> Vec<NodeRecord> {
        self.conversation_turns_in(PROJECT_ID, case_id)
    }

    pub(crate) fn conversation_turns_in(&self, schema: &str, case_id: &str) -> Vec<NodeRecord> {
        let mut turns: Vec<NodeRecord> = self
            .fake
            .store
            .nodes_of_type(schema, "ConversationTurn")
            .into_iter()
            .filter(|turn| turn.attr("case_id") == Some(case_id))
            .collect();
        turns.sort_by_key(|turn| {
            turn.attr("seq")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0)
        });
        turns
    }

    pub(crate) fn audit_events(&self) -> Vec<serde_json::Value> {
        let Ok(body) = std::fs::read_to_string(&self.audit_log_path) else {
            return Vec::new();
        };
        body.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("parse an audit log line"))
            .collect()
    }

    pub(crate) fn audit_decision(&self, audit_event_id: &str) -> Option<String> {
        self.audit_events()
            .into_iter()
            .find(|event| event["event_id"] == audit_event_id)
            .and_then(|event| event["decision"].as_str().map(ToString::to_string))
    }
}

fn harness_config(
    fake: &FakeVegapunk,
    llm: &LlmStub,
    dir: &TempDir,
    audit_log_path: &std::path::Path,
    backend: LlmBackend,
) -> AppConfig {
    let mut config: AppConfig = toml::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/config.cloudrun.toml"
    )))
    .expect("parse config.cloudrun.toml");
    config.vegapunk_endpoint = fake.endpoint.clone();
    match backend {
        LlmBackend::Stub => {
            let api_key_file = dir.path().join("llm-api-key");
            std::fs::write(&api_key_file, "stub-key\n").expect("write the stub LLM key file");
            config.llm.endpoint = llm.endpoint.clone();
            config.llm.api_key_file = Some(api_key_file.to_string_lossy().to_string());
        }
        LlmBackend::Anthropic => config.llm.api_key_file = None,
    }
    config.harness.audit_log_path = audit_log_path.to_string_lossy().to_string();
    config.harness.search_improvement_queue_path =
        dir.path().join("queue.jsonl").to_string_lossy().to_string();
    config.harness.vector_route_enabled = false;
    config.jev.enabled = false;
    assert_eq!(
        config.projects.len(),
        1,
        "config.cloudrun.toml must keep exactly one project"
    );
    assert_eq!(config.projects[0].project_id, PROJECT_ID);
    config
}

async fn bootstrap_existing_agents(
    agents: &AgentRegistry,
    [urtect, homesec]: [&str; 2],
) -> HashMap<String, String> {
    let key = |value| ExistingReplyKey::from_secret(value).expect("a well-formed existing key");
    agents
        .bootstrap_existing_agents(&key(urtect), &key(homesec))
        .await
        .expect("bootstrap the existing agents");
    HashMap::from([
        (PROJECT_ID.to_owned(), urtect.to_owned()),
        ("homesec".to_owned(), homesec.to_owned()),
    ])
}

async fn register_agents(
    agents: &AgentRegistry,
    store: &GraphStore,
    others: &[Fixture],
) -> HashMap<String, String> {
    agents
        .register_owner(OPERATOR_SUB, OwnerRole::Operator)
        .await
        .expect("register the operator");
    agents
        .import_legacy_agent(PROJECT_ID)
        .await
        .expect("import the legacy CS Support agent");
    let mut tokens =
        HashMap::from([(PROJECT_ID.to_owned(), issue_token(agents, PROJECT_ID).await)]);
    for other in others {
        let token = seed_agent(
            store,
            other.schema(),
            other.schema(),
            AgentKind::CsSupport,
            None,
        );
        tokens.insert(other.schema().to_owned(), token);
    }
    tokens
}

fn add_other_projects(config: &mut AppConfig, others: &[Fixture]) {
    let manual_schema = config.projects[0].manual_schema;
    for other in others {
        assert_ne!(
            other.schema(),
            PROJECT_ID,
            "another project needs its own schema"
        );
        config.projects.push(ProjectConfig {
            project_id: other.schema().to_string(),
            schema: other.schema().to_string(),
            bearer_token: None,
            manual_schema,
            project_id_env: None,
        });
    }
}
