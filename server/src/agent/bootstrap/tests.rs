use super::*;
use crate::agent::fixture::{issue_token, registry_at, OPERATOR_SUB};
use crate::agent::{agent_node_id, ReplyAuthError, AGENT_SCHEMA, AGENT_TYPE, OWNER_TYPE};
use crate::reply_test_harness::fake_vegapunk::{FakeVegapunk, GraphStore, WriteFailure};

const URTECT_KEY: &str = "existing-urtect-line-key-0123456789abcdef";
const HOMESEC_KEY: &str = "existing-homesec-line-key+/=0123456789abc";

struct Setup {
    fake: FakeVegapunk,
    registry: AgentRegistry,
}

async fn setup() -> Setup {
    let fake = FakeVegapunk::start(GraphStore::default()).await;
    let registry = registry_at(&fake.endpoint);
    Setup { fake, registry }
}

fn key(value: &str) -> ExistingReplyKey {
    ExistingReplyKey::from_secret(value).expect("a well-formed existing key")
}

impl Setup {
    async fn bootstrap(&self, urtect: &str, homesec: &str) -> Result<ExistingAgentsBootstrap> {
        self.registry
            .bootstrap_existing_agents(&key(urtect), &key(homesec))
            .await
    }

    async fn bootstrap_existing(&self) -> ExistingAgentsBootstrap {
        self.bootstrap(URTECT_KEY, HOMESEC_KEY)
            .await
            .expect("bootstrap the existing agents")
    }

    fn owner_count(&self) -> usize {
        self.fake
            .store
            .nodes_of_type(AGENT_SCHEMA, OWNER_TYPE)
            .len()
    }

    async fn authorized(&self, token: &str, project_id: &str) -> Result<Agent, ReplyAuthError> {
        self.registry.authorize_reply(Some(token), project_id).await
    }
}

fn changes(bootstrap: &ExistingAgentsBootstrap) -> Vec<(&str, BootstrapChange)> {
    bootstrap
        .agents
        .iter()
        .map(|b| (b.agent.project_id.as_str(), b.change))
        .collect()
}

fn error_text<T: std::fmt::Debug>(result: Result<T>) -> String {
    format!("{:#}", result.expect_err("the bootstrap must be rejected"))
}

#[tokio::test]
async fn bootstrap_registers_an_operator_and_both_agents_with_their_existing_keys() {
    let s = setup().await;
    let done = s.bootstrap_existing().await;
    assert_eq!(done.operator_change, BootstrapChange::Created);
    assert_eq!(done.operator.user_id, "1");
    assert_eq!(done.operator.role, OwnerRole::Operator);
    assert_eq!(done.operator.google_actor_id, None);
    assert_eq!(
        changes(&done),
        vec![
            ("urtect", BootstrapChange::Created),
            ("homesec", BootstrapChange::Created)
        ]
    );
    for b in &done.agents {
        assert_eq!(b.agent.owner_user_id, done.operator.user_id);
        assert_eq!(b.agent.schema, b.agent.project_id);
    }
    assert_eq!(
        done.agents[1].agent.support_project_id.as_deref(),
        Some("urtect")
    );
    for (token, own, other) in [
        (URTECT_KEY, "urtect", "homesec"),
        (HOMESEC_KEY, "homesec", "urtect"),
    ] {
        assert_eq!(s.authorized(token, own).await.unwrap().project_id, own);
        assert!(matches!(
            s.authorized(token, other).await,
            Err(ReplyAuthError::Forbidden)
        ));
        let node = s.fake.store.node(&agent_node_id(own)).expect("agent node");
        assert!(node.attributes.values().all(|value| !value.contains(token)));
    }
    let homesec = s.registry.load_agent("homesec").await.unwrap().unwrap();
    let support = s.registry.authorize_support_link(&homesec, "urtect").await;
    assert_eq!(support.expect("the explicit link").project_id, "urtect");
}

#[tokio::test]
async fn a_repeated_bootstrap_changes_nothing() {
    let s = setup().await;
    let first = s.bootstrap_existing().await;
    let snapshot = s.fake.store.nodes_of_type(AGENT_SCHEMA, AGENT_TYPE);
    let again = s.bootstrap_existing().await;
    assert_eq!(again.operator_change, BootstrapChange::Unchanged);
    assert_eq!(again.operator.user_id, first.operator.user_id);
    assert!(changes(&again)
        .iter()
        .all(|(_, change)| *change == BootstrapChange::Unchanged));
    assert_eq!(s.owner_count(), 1);
    assert_eq!(
        s.fake.store.nodes_of_type(AGENT_SCHEMA, AGENT_TYPE),
        snapshot
    );
}

#[tokio::test]
async fn an_operator_registered_later_keeps_the_bootstrap_user_id() {
    let s = setup().await;
    let done = s.bootstrap_existing().await;
    let bound = s
        .registry
        .register_owner(OPERATOR_SUB, OwnerRole::Operator)
        .await
        .expect("bind the operator's Google login");
    assert_eq!(bound.user_id, done.operator.user_id);
    assert!(bound.google_actor_id.is_some());
    let text = error_text(
        s.registry
            .register_owner("300000000000000000003", OwnerRole::Operator)
            .await,
    );
    assert!(text.contains("operator is already registered"), "{text}");
    let again = s.bootstrap_existing().await;
    assert_eq!(again.operator, bound);
    assert_eq!(s.owner_count(), 1);
}

#[tokio::test]
async fn an_existing_operator_and_imported_agents_are_kept() {
    let s = setup().await;
    let operator = s
        .registry
        .register_owner(OPERATOR_SUB, OwnerRole::Operator)
        .await
        .unwrap();
    s.registry.import_legacy_agent("urtect").await.unwrap();
    let done = s.bootstrap_existing().await;
    assert_eq!(done.operator_change, BootstrapChange::Unchanged);
    assert_eq!(done.operator, operator);
    assert_eq!(
        changes(&done),
        vec![
            ("urtect", BootstrapChange::KeyBound),
            ("homesec", BootstrapChange::Created)
        ]
    );
    assert!(s.authorized(URTECT_KEY, "urtect").await.is_ok());
}

#[tokio::test]
async fn a_bootstrap_that_stopped_part_way_can_be_repeated() {
    let s = setup().await;
    s.fake
        .store
        .fail_write(AGENT_TYPE, WriteFailure::AfterCommit);
    assert!(s.bootstrap(URTECT_KEY, HOMESEC_KEY).await.is_err());
    assert!(s.registry.load_agent("homesec").await.unwrap().is_none());
    s.fake.store.clear_write_failures();
    let done = s.bootstrap_existing().await;
    assert_eq!(done.operator_change, BootstrapChange::Unchanged);
    assert_eq!(
        changes(&done),
        vec![
            ("urtect", BootstrapChange::Unchanged),
            ("homesec", BootstrapChange::Created)
        ]
    );
    assert_eq!(s.owner_count(), 1);
}

#[tokio::test]
async fn a_reissued_key_is_neither_overwritten_nor_revived() {
    let s = setup().await;
    s.bootstrap_existing().await;
    let reissued = issue_token(&s.registry, "urtect").await;
    assert!(matches!(
        s.authorized(URTECT_KEY, "urtect").await,
        Err(ReplyAuthError::Unauthorized)
    ));
    let text = error_text(s.bootstrap(URTECT_KEY, HOMESEC_KEY).await);
    assert!(text.contains("differs from the registered key"), "{text}");
    assert!(matches!(
        s.authorized(URTECT_KEY, "urtect").await,
        Err(ReplyAuthError::Unauthorized)
    ));
    assert!(s.authorized(&reissued, "urtect").await.is_ok());
    let done = s.bootstrap(&reissued, HOMESEC_KEY).await.unwrap();
    assert!(changes(&done)
        .iter()
        .all(|(_, change)| *change == BootstrapChange::Unchanged));
}

#[tokio::test]
async fn a_transferred_owner_is_kept() {
    let s = setup().await;
    s.bootstrap_existing().await;
    let customer = s
        .registry
        .register_owner("200000000000000000002", OwnerRole::Customer)
        .await
        .unwrap();
    for project_id in ["urtect", "homesec"] {
        let mut agent = s.registry.load_agent(project_id).await.unwrap().unwrap();
        agent.owner_user_id = customer.user_id.clone();
        s.registry.write_node(agent.to_node()).await.unwrap();
    }
    let done = s.bootstrap_existing().await;
    for b in &done.agents {
        assert_eq!(b.change, BootstrapChange::Unchanged);
        assert_eq!(b.agent.owner_user_id, customer.user_id);
    }
}

#[tokio::test]
async fn shared_or_colliding_keys_are_rejected_before_the_agent_is_written() {
    let s = setup().await;
    let text = error_text(s.bootstrap(URTECT_KEY, URTECT_KEY).await);
    assert!(text.contains("must not share a key"), "{text}");
    assert_eq!(s.owner_count(), 0);

    let operator = s.bootstrap_existing().await.operator;
    let other = s
        .registry
        .create_agent(crate::agent::NewAgent {
            owner_user_id: operator.user_id,
            kind: crate::agent::AgentKind::CsSupport,
            display_name: "shop".to_owned(),
            support_project_id: None,
        })
        .await
        .unwrap();
    let other_token = issue_token(&s.registry, &other.project_id).await;
    let before = s.fake.store.nodes_of_type(AGENT_SCHEMA, AGENT_TYPE);
    for (urtect, homesec) in [(&*other_token, HOMESEC_KEY), (HOMESEC_KEY, URTECT_KEY)] {
        let text = error_text(s.bootstrap(urtect, homesec).await);
        assert!(
            text.contains("already registered to another agent"),
            "{text}"
        );
        assert!(!text.contains(urtect) && !text.contains(homesec), "{text}");
    }
    assert_eq!(s.fake.store.nodes_of_type(AGENT_SCHEMA, AGENT_TYPE), before);
}

#[tokio::test]
async fn contradicting_records_are_rejected_without_a_write() {
    let s = setup().await;
    s.bootstrap_existing().await;
    let customer = s
        .registry
        .register_owner("200000000000000000002", OwnerRole::Customer)
        .await
        .unwrap();
    let cases: [(&str, &str, &str, &str); 3] = [
        ("urtect", "schema", "homesec-copy", "does not match"),
        ("homesec", "owner_user_id", &customer.user_id, "same owner"),
        (
            "urtect",
            "owner_user_id",
            "unknown-owner",
            "owner not registered",
        ),
    ];
    for (project_id, attribute, value, expected) in cases {
        let original = s.fake.store.node(&agent_node_id(project_id)).unwrap();
        let mut changed = original.clone();
        changed.attributes.insert(attribute.into(), value.into());
        s.fake.store.upsert_node(
            &changed.node_id,
            &changed.node_type,
            changed.attributes.clone(),
        );
        let text = error_text(s.bootstrap(URTECT_KEY, HOMESEC_KEY).await);
        assert!(text.contains(expected), "{attribute}: {text}");
        assert_eq!(s.fake.store.node(&changed.node_id), Some(changed));
        s.fake
            .store
            .upsert_node(&original.node_id, &original.node_type, original.attributes);
    }
}

#[tokio::test]
async fn the_bundled_schema_is_created_once_and_realigned_when_it_differs() {
    let s = setup().await;
    let bundled = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../schema/cs-support-agents.yml"
    ));
    let client = crate::vegapunk::VegapunkClient::connect_lazy_with_limits(
        &s.fake.endpoint,
        "",
        crate::vegapunk::GrpcLimits::default(),
    )
    .expect("lazy connect never touches the network");
    for _ in 0..2 {
        client
            .create_or_update_schema(AGENT_SCHEMA, bundled.to_owned())
            .await
            .expect("register the bundled schema");
        assert_eq!(
            s.fake.store.schema_yaml(AGENT_SCHEMA).as_deref(),
            Some(bundled)
        );
    }
    s.fake.store.put_schema(AGENT_SCHEMA, "name: stale");
    client
        .create_or_update_schema(AGENT_SCHEMA, bundled.to_owned())
        .await
        .expect("realign the schema");
    assert_eq!(
        s.fake.store.schema_yaml(AGENT_SCHEMA).as_deref(),
        Some(bundled)
    );
}
