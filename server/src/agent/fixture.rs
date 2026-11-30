use super::token::AgentToken;
use super::{Agent, AgentKind, AgentRegistry};
use crate::reply_test_harness::fake_vegapunk::GraphStore;
use crate::reply_test_harness::temp_dir::TempDir;
use crate::vegapunk::{GrpcLimits, VegapunkClient};

pub(crate) const OPERATOR_SUB: &str = "100000000000000000001";

pub(crate) fn registry_at(endpoint: &str) -> AgentRegistry {
    AgentRegistry::new(
        VegapunkClient::connect_lazy_with_limits(endpoint, "", GrpcLimits::default())
            .expect("lazy connect never touches the network"),
    )
}

pub(crate) async fn issue_token(registry: &AgentRegistry, project_id: &str) -> String {
    let dir = TempDir::new();
    let path = dir.path().join("token");
    registry
        .issue_token_to_file(project_id, &path)
        .await
        .expect("issue a token");
    std::fs::read_to_string(&path).expect("read the issued token")
}

pub(crate) fn seed_agent(
    store: &GraphStore,
    project_id: &str,
    schema: &str,
    kind: AgentKind,
    support_project_id: Option<&str>,
) -> String {
    let token = AgentToken::generate().expect("generate a token");
    let node = Agent {
        project_id: project_id.to_owned(),
        owner_user_id: "seeded-owner".to_owned(),
        schema: schema.to_owned(),
        kind,
        support_project_id: support_project_id.map(str::to_owned),
        display_name: format!("seeded {project_id}"),
        token_hash: Some(token.hash()),
    }
    .to_node();
    store.upsert_node(&node.id, &node.node_type, node.attributes);
    token.expose_for_test().to_owned()
}
