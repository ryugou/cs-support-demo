use super::fixture::{issue_token, registry_at, OPERATOR_SUB};
use super::*;
use crate::reply_test_harness::fake_vegapunk::{FakeVegapunk, GraphStore, WriteFailure};
use crate::reply_test_harness::temp_dir::TempDir;

struct Setup {
    fake: FakeVegapunk,
    registry: AgentRegistry,
    operator: OwnerUser,
}

async fn setup() -> Setup {
    let fake = FakeVegapunk::start(GraphStore::default()).await;
    let registry = registry_at(&fake.endpoint);
    let operator = registry
        .register_owner(OPERATOR_SUB, OwnerRole::Operator)
        .await
        .expect("register the operator");
    Setup {
        fake,
        registry,
        operator,
    }
}

async fn setup_with_legacy() -> Setup {
    let s = setup().await;
    for project_id in ["urtect", "homesec"] {
        s.registry
            .import_legacy_agent(project_id)
            .await
            .expect("import a legacy agent");
    }
    s
}

fn new_agent(owner: &OwnerUser, kind: AgentKind, name: &str, support: Option<&str>) -> NewAgent {
    NewAgent {
        owner_user_id: owner.user_id.clone(),
        kind,
        display_name: name.to_owned(),
        support_project_id: support.map(str::to_owned),
    }
}

fn error_text<T: std::fmt::Debug>(result: Result<T>) -> String {
    format!("{:#}", result.expect_err("the request must be rejected"))
}

#[tokio::test]
async fn create_agent_issues_a_uuid_v4_project_id_owned_by_the_requester() {
    let s = setup().await;
    let created = s
        .registry
        .create_agent(new_agent(&s.operator, AgentKind::CsSupport, "shop-a", None))
        .await
        .expect("create an agent");
    let parsed = uuid::Uuid::parse_str(&created.project_id).expect("a UUID project id");
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(created.owner_user_id, s.operator.user_id);
    let second = s
        .registry
        .create_agent(new_agent(&s.operator, AgentKind::CsSupport, "shop-b", None))
        .await
        .expect("one owner may own several agents");
    assert_ne!(created.project_id, second.project_id);
    assert_eq!(
        s.registry.load_agent(&created.project_id).await.unwrap(),
        Some(created)
    );
}

#[tokio::test]
async fn concurrent_agents_with_the_same_name_get_separate_schemas() {
    let s = setup().await;
    let customer = s
        .registry
        .register_owner("200000000000000000002", OwnerRole::Customer)
        .await
        .unwrap();
    let (one, two) = tokio::join!(
        s.registry
            .create_agent(new_agent(&s.operator, AgentKind::CsSupport, "shop", None)),
        s.registry
            .create_agent(new_agent(&customer, AgentKind::CsSupport, "shop", None))
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_ne!(one.schema, two.schema);
    for agent in [one, two] {
        assert_eq!(agent.schema, format!("agent-{}", agent.project_id));
        assert_eq!(
            s.registry.load_agent(&agent.project_id).await.unwrap(),
            Some(agent)
        );
    }
}

#[tokio::test]
async fn create_agent_returns_the_owners_agent_of_the_same_name_instead_of_a_second_one() {
    let s = setup().await;
    let (customer, _) = s.registry.register_customer("2", "golf hub").await.unwrap();
    let marty = s
        .registry
        .create_agent(new_agent(&customer, AgentKind::CsSupport, "marty", None))
        .await
        .expect("create marty");
    assert_eq!(marty.owner_user_id, "2");
    assert_eq!(marty.schema, format!("agent-{}", marty.project_id));
    for name in ["marty", " marty "] {
        let again = s
            .registry
            .create_agent(new_agent(&customer, AgentKind::CsSupport, name, None))
            .await
            .expect("repeat the creation");
        assert_eq!(again, marty);
    }
    let text = error_text(
        s.registry
            .create_agent(new_agent(
                &customer,
                AgentKind::Advisor,
                "marty",
                Some(&marty.project_id),
            ))
            .await,
    );
    assert!(text.contains("already used"), "{text}");
    let operators = s
        .registry
        .create_agent(new_agent(&s.operator, AgentKind::CsSupport, "marty", None))
        .await
        .expect("another owner may use the same name");
    assert_ne!(operators.project_id, marty.project_id);
    assert_eq!(
        s.fake.store.nodes_of_type(AGENT_SCHEMA, AGENT_TYPE).len(),
        2
    );
}

#[tokio::test]
async fn create_agent_requires_a_registered_owner_and_a_well_formed_link() {
    let s = setup_with_legacy().await;
    let customer = s
        .registry
        .register_owner("200000000000000000002", OwnerRole::Customer)
        .await
        .expect("register a customer");
    let customer_cs = s
        .registry
        .create_agent(new_agent(&customer, AgentKind::CsSupport, "cust-cs", None))
        .await
        .expect("create a customer agent");
    let mut unknown_owner = new_agent(&s.operator, AgentKind::CsSupport, "orphan", None);
    unknown_owner.owner_user_id = uuid::Uuid::new_v4().to_string();
    let mut blank_name = new_agent(&s.operator, AgentKind::CsSupport, "blank", None);
    blank_name.display_name = "  ".to_owned();
    let cases = [
        (unknown_owner, "not registered"),
        (blank_name, "invalid display name"),
        (
            new_agent(&s.operator, AgentKind::Advisor, "adv-a", None),
            "invalid support project",
        ),
        (
            new_agent(&s.operator, AgentKind::CsSupport, "cs-a", Some("urtect")),
            "invalid support project",
        ),
        (
            new_agent(&s.operator, AgentKind::Advisor, "adv-b", Some("homesec")),
            "same owner",
        ),
        (
            new_agent(
                &s.operator,
                AgentKind::Advisor,
                "adv-c",
                Some(&customer_cs.project_id),
            ),
            "same owner",
        ),
        (
            new_agent(&s.operator, AgentKind::Advisor, "adv-d", Some("missing")),
            "not registered",
        ),
    ];
    for (request, expected) in cases {
        let name = request.display_name.clone();
        let text = error_text(s.registry.create_agent(request).await);
        assert!(text.contains(expected), "{name}: {text}");
    }
    let linked = s
        .registry
        .create_agent(new_agent(
            &customer,
            AgentKind::Advisor,
            "cust-adv",
            Some(&customer_cs.project_id),
        ))
        .await
        .expect("an advisor may link to a CS Support agent of the same owner");
    assert_eq!(linked.support_project_id, Some(customer_cs.project_id));
}

#[tokio::test]
async fn legacy_agents_keep_their_ids_and_belong_to_the_operator() {
    let s = setup().await;
    let text = error_text(s.registry.import_legacy_agent("homesec").await);
    assert!(text.contains("support project"), "{text}");
    let urtect = s.registry.import_legacy_agent("urtect").await.unwrap();
    let homesec = s.registry.import_legacy_agent("homesec").await.unwrap();
    assert_eq!(
        (urtect.project_id.as_str(), urtect.schema.as_str()),
        ("urtect", "urtect")
    );
    assert_eq!(
        (homesec.project_id.as_str(), homesec.schema.as_str()),
        ("homesec", "homesec")
    );
    assert_eq!(homesec.support_project_id.as_deref(), Some("urtect"));
    for agent in [&urtect, &homesec] {
        assert_eq!(agent.owner_user_id, s.operator.user_id);
    }
    for (project_id, expected) in [
        ("urtect", "already registered"),
        ("sivira-cs-demo", "unsupported legacy project id"),
    ] {
        let text = error_text(s.registry.import_legacy_agent(project_id).await);
        assert!(text.contains(expected), "{project_id}: {text}");
    }
}

#[tokio::test]
async fn legacy_import_requires_a_registered_operator() {
    let fake = FakeVegapunk::start(GraphStore::default()).await;
    let registry = registry_at(&fake.endpoint);
    registry
        .register_owner("200000000000000000002", OwnerRole::Customer)
        .await
        .unwrap();
    let text = error_text(registry.import_legacy_agent("urtect").await);
    assert!(text.contains("no operator"), "{text}");
}

#[tokio::test]
async fn owners_are_unique_by_google_subject_and_operator_role() {
    let s = setup().await;
    for (sub, role, expected) in [
        (OPERATOR_SUB, OwnerRole::Customer, "already registered"),
        (
            "300000000000000000003",
            OwnerRole::Operator,
            "operator is already registered",
        ),
        ("not-a-sub", OwnerRole::Customer, "invalid google sub"),
        ("", OwnerRole::Customer, "invalid google sub"),
    ] {
        let text = error_text(s.registry.register_owner(sub, role).await);
        assert!(text.contains(expected), "{sub}: {text}");
    }
}

#[tokio::test]
async fn reply_tokens_are_bound_to_one_agent_even_for_the_same_owner() {
    let s = setup_with_legacy().await;
    assert!(matches!(
        s.registry.authorize_reply(None, "urtect").await,
        Err(ReplyAuthError::Unauthorized)
    ));
    let cs = issue_token(&s.registry, "urtect").await;
    let advisor = issue_token(&s.registry, "homesec").await;
    assert_ne!(cs, advisor);
    for (token, project_id) in [(&cs, "urtect"), (&advisor, "homesec")] {
        let agent = s
            .registry
            .authorize_reply(Some(token), project_id)
            .await
            .expect("the agent's own token is accepted");
        assert_eq!(agent.project_id, project_id);
    }
    for (token, project_id) in [(&cs, "homesec"), (&advisor, "urtect")] {
        assert!(matches!(
            s.registry.authorize_reply(Some(token), project_id).await,
            Err(ReplyAuthError::Forbidden)
        ));
    }
}

#[tokio::test]
async fn reissuing_a_token_revokes_only_the_previous_token_of_that_agent() {
    let s = setup_with_legacy().await;
    let old = issue_token(&s.registry, "urtect").await;
    let advisor = issue_token(&s.registry, "homesec").await;
    let new = issue_token(&s.registry, "urtect").await;
    assert!(matches!(
        s.registry.authorize_reply(Some(&old), "urtect").await,
        Err(ReplyAuthError::Unauthorized)
    ));
    let agent = s.registry.authorize_reply(Some(&new), "urtect").await;
    assert_eq!(agent.expect("the new token works").project_id, "urtect");
    assert!(s
        .registry
        .authorize_reply(Some(&advisor), "homesec")
        .await
        .is_ok());
}

#[tokio::test]
async fn the_registry_stores_only_the_token_hash() {
    let s = setup_with_legacy().await;
    let token = issue_token(&s.registry, "urtect").await;
    let node = s
        .fake
        .store
        .node(&agent_node_id("urtect"))
        .expect("agent node");
    assert!(node
        .attributes
        .values()
        .all(|value| !value.contains(&token)));
    assert_eq!(
        node.attr("token_hash"),
        token::hash_presented_token(&token).as_deref()
    );
}

#[tokio::test]
async fn token_issuance_fails_without_an_agent_or_with_an_existing_file() {
    let s = setup_with_legacy().await;
    let dir = TempDir::new();
    let path = dir.path().join("token");
    let text = error_text(s.registry.issue_token_to_file("missing", &path).await);
    assert!(text.contains("no agent"), "{text}");
    assert!(!path.exists());
    std::fs::write(&path, "keep").unwrap();
    let previous = s.fake.store.node(&agent_node_id("urtect"));
    assert!(s
        .registry
        .issue_token_to_file("urtect", &path)
        .await
        .is_err());
    assert_eq!(s.fake.store.node(&agent_node_id("urtect")), previous);
}

#[tokio::test]
async fn token_file_is_kept_when_the_registry_write_cannot_be_confirmed() {
    let s = setup_with_legacy().await;
    let old = issue_token(&s.registry, "urtect").await;
    for failure in [WriteFailure::BeforeCommit, WriteFailure::AfterCommit] {
        s.fake.store.fail_write(AGENT_TYPE, failure);
        let dir = TempDir::new();
        let path = dir.path().join("token");
        assert!(s
            .registry
            .issue_token_to_file("urtect", &path)
            .await
            .is_err());
        let candidate =
            std::fs::read_to_string(&path).expect("the unconfirmed token stays recoverable");
        let committed = failure == WriteFailure::AfterCommit;
        assert_eq!(
            s.registry
                .authorize_reply(Some(&candidate), "urtect")
                .await
                .is_ok(),
            committed
        );
        assert_eq!(
            s.registry
                .authorize_reply(Some(&old), "urtect")
                .await
                .is_ok(),
            !committed
        );
    }
}

#[tokio::test]
async fn invalid_or_unavailable_records_make_authorization_unavailable() {
    let s = setup_with_legacy().await;
    let token = issue_token(&s.registry, "urtect").await;
    let mut node = s.fake.store.node(&agent_node_id("urtect")).unwrap();
    node.attributes.insert("kind".into(), "unknown".into());
    s.fake
        .store
        .upsert_node(&node.node_id, &node.node_type, node.attributes.clone());
    assert!(matches!(
        s.registry.authorize_reply(Some(&token), "urtect").await,
        Err(ReplyAuthError::Unavailable(_))
    ));
    s.fake.store.make_queries_unavailable_for(AGENT_TYPE);
    assert!(matches!(
        s.registry.authorize_reply(Some(&token), "urtect").await,
        Err(ReplyAuthError::Unavailable(_))
    ));
}

#[tokio::test]
async fn support_links_require_the_same_owner_and_the_served_schema() {
    let s = setup_with_legacy().await;
    let homesec = s.registry.load_agent("homesec").await.unwrap().unwrap();
    let support = s
        .registry
        .authorize_support_link(&homesec, "urtect")
        .await
        .expect("the legacy link is allowed");
    assert_eq!(support.project_id, "urtect");
    assert!(matches!(
        s.registry.authorize_support_link(&homesec, "other").await,
        Err(ReplyAuthError::Forbidden)
    ));
    let customer = s
        .registry
        .register_owner("200000000000000000002", OwnerRole::Customer)
        .await
        .unwrap();
    let mut urtect = s.registry.load_agent("urtect").await.unwrap().unwrap();
    urtect.owner_user_id = customer.user_id;
    s.registry.write_node(urtect.to_node()).await.unwrap();
    assert!(matches!(
        s.registry.authorize_support_link(&homesec, "urtect").await,
        Err(ReplyAuthError::Forbidden)
    ));
}

#[test]
fn the_schema_file_declares_every_attribute_the_registry_writes() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../schema/cs-support-agents.yml"
    )))
    .expect("parse the agent schema");
    assert_eq!(yaml["name"].as_str(), Some(AGENT_SCHEMA));
    let agent = Agent {
        project_id: "p".into(),
        owner_user_id: "o".into(),
        schema: "s".into(),
        kind: AgentKind::Advisor,
        support_project_id: Some("c".into()),
        display_name: "d".into(),
        token_hash: Some("h".into()),
    };
    let owner = OwnerUser {
        user_id: "u".into(),
        google_actor_id: Some("g".into()),
        role: OwnerRole::Operator,
        display_name: Some("n".into()),
    };
    for node in [agent.to_node(), owner.to_node()] {
        let declared = &yaml["nodes"][node.node_type.as_str()]["attributes"];
        for (key, _) in &node.attributes {
            assert!(
                declared.get(key.as_str()).is_some(),
                "{} must declare {key}",
                node.node_type
            );
        }
    }
}
