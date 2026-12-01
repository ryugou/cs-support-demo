use super::*;
use crate::agent::fixture::{registry_at, OPERATOR_SUB};
use crate::agent::{owner_node_id, ExistingReplyKey, AGENT_SCHEMA, OWNER_TYPE};
use crate::reply_test_harness::fake_vegapunk::{FakeVegapunk, GraphStore, NodeRecord};

const CUSTOMER_ID: &str = "2";
const CUSTOMER_NAME: &str = "golf hub";
const CUSTOMER_SUB: &str = "200000000000000000002";

struct Setup {
    fake: FakeVegapunk,
    registry: AgentRegistry,
}

async fn setup() -> Setup {
    let fake = FakeVegapunk::start(GraphStore::default()).await;
    let registry = registry_at(&fake.endpoint);
    Setup { fake, registry }
}

impl Setup {
    fn owners(&self) -> Vec<NodeRecord> {
        self.fake.store.nodes_of_type(AGENT_SCHEMA, OWNER_TYPE)
    }

    async fn register_golf_hub(&self) -> (OwnerUser, BootstrapChange) {
        self.registry
            .register_customer(CUSTOMER_ID, CUSTOMER_NAME)
            .await
            .expect("register the customer")
    }
}

fn error_text<T: std::fmt::Debug>(result: Result<T>) -> String {
    format!("{:#}", result.expect_err("the request must be rejected"))
}

fn key(value: &str) -> ExistingReplyKey {
    ExistingReplyKey::from_secret(value).expect("a well-formed existing key")
}

#[tokio::test]
async fn a_customer_is_registered_without_a_google_login_and_can_be_registered_again() {
    let s = setup().await;
    let (owner, change) = s.register_golf_hub().await;
    assert_eq!(change, BootstrapChange::Created);
    assert_eq!(
        owner,
        OwnerUser {
            user_id: CUSTOMER_ID.into(),
            google_actor_id: None,
            role: OwnerRole::Customer,
            display_name: Some(CUSTOMER_NAME.into()),
        }
    );
    let node = s.fake.store.node(&owner_node_id(CUSTOMER_ID)).unwrap();
    assert_eq!(node.attr("google_actor_id"), None);
    let (again, change) = s.register_golf_hub().await;
    assert_eq!((again, change), (owner, BootstrapChange::Unchanged));
    assert_eq!(s.owners(), vec![node]);
}

#[tokio::test]
async fn conflicting_customer_registrations_change_nothing() {
    let s = setup().await;
    s.register_golf_hub().await;
    let long_id = "9".repeat(65);
    let long_name = "n".repeat(101);
    let cases = [
        (
            CUSTOMER_ID,
            "golf hub 2",
            "already registered with another role",
        ),
        ("3", CUSTOMER_NAME, "already registered to another owner"),
        ("1", "operator twin", "reserved for the operator"),
        ("", "x", "invalid user id"),
        ("a b", "x", "invalid user id"),
        ("../2", "x", "invalid user id"),
        (long_id.as_str(), "x", "invalid user id"),
        ("3", "", "invalid display name"),
        ("3", " golf hub", "invalid display name"),
        ("3", long_name.as_str(), "invalid display name"),
    ];
    let before = s.owners();
    for (user_id, name, expected) in cases {
        let text = error_text(s.registry.register_customer(user_id, name).await);
        assert!(text.contains(expected), "{user_id}/{name}: {text}");
    }
    assert_eq!(s.owners(), before);
}

#[tokio::test]
async fn the_existing_operator_and_agents_are_kept_around_a_customer_registration() {
    let s = setup().await;
    s.register_golf_hub().await;
    let urtect = key("existing-urtect-line-key-0123456789abcdef");
    let homesec = key("existing-homesec-line-key+/=0123456789abc");
    let first = s
        .registry
        .bootstrap_existing_agents(&urtect, &homesec)
        .await
        .expect("bootstrap after the customer registration");
    assert_eq!(first.operator.user_id, INITIAL_OPERATOR_USER_ID);
    assert!(first.agents.iter().all(|b| b.agent.owner_user_id == "1"));
    let text = error_text(s.registry.register_customer("1", "operator twin").await);
    assert!(text.contains("another role"), "{text}");
    let before = s.owners();
    s.register_golf_hub().await;
    let second = s
        .registry
        .bootstrap_existing_agents(&urtect, &homesec)
        .await
        .expect("repeat the bootstrap");
    assert_eq!(second.operator_change, BootstrapChange::Unchanged);
    assert!(second
        .agents
        .iter()
        .all(|b| b.change == BootstrapChange::Unchanged));
    assert_eq!(s.owners(), before);
}

#[tokio::test]
async fn a_google_login_is_bound_once_to_the_pre_registered_customer() {
    let s = setup().await;
    s.register_golf_hub().await;
    let (bound, change) = s
        .registry
        .bind_google_login(CUSTOMER_ID, CUSTOMER_SUB)
        .await
        .expect("bind the customer's login");
    assert_eq!(change, BootstrapChange::LoginBound);
    assert_eq!(bound.user_id, CUSTOMER_ID);
    assert_eq!(bound.role, OwnerRole::Customer);
    assert_eq!(
        bound.google_actor_id.as_deref(),
        Some("google-sub:200000000000000000002")
    );
    let (again, change) = s
        .registry
        .bind_google_login(CUSTOMER_ID, CUSTOMER_SUB)
        .await
        .unwrap();
    assert_eq!((&again, change), (&bound, BootstrapChange::Unchanged));
    let (registered, change) = s.register_golf_hub().await;
    assert_eq!((registered, change), (bound, BootstrapChange::Unchanged));
}

#[tokio::test]
async fn a_google_login_never_moves_between_owners() {
    let s = setup().await;
    s.register_golf_hub().await;
    let operator = s
        .registry
        .register_owner(OPERATOR_SUB, OwnerRole::Operator)
        .await
        .unwrap();
    s.registry
        .register_customer("3", "other shop")
        .await
        .unwrap();
    s.registry
        .bind_google_login(CUSTOMER_ID, CUSTOMER_SUB)
        .await
        .unwrap();
    let before = s.owners();
    let cases = [
        (CUSTOMER_ID, "300000000000000000003", "already bound"),
        (
            CUSTOMER_ID,
            OPERATOR_SUB,
            "already registered to another owner",
        ),
        ("3", CUSTOMER_SUB, "already registered to another owner"),
        (
            operator.user_id.as_str(),
            CUSTOMER_SUB,
            "already registered",
        ),
        ("9", "900000000000000000009", "not registered"),
        (CUSTOMER_ID, "not-a-sub", "invalid google sub"),
        ("a b", CUSTOMER_SUB, "invalid user id"),
    ];
    for (user_id, sub, expected) in cases {
        let text = error_text(s.registry.bind_google_login(user_id, sub).await);
        assert!(text.contains(expected), "{user_id}/{sub}: {text}");
    }
    let text = error_text(
        s.registry
            .register_owner(CUSTOMER_SUB, OwnerRole::Customer)
            .await,
    );
    assert!(text.contains("already registered"), "{text}");
    assert_eq!(s.owners(), before);
}
