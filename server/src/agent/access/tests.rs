use super::*;
use crate::agent::AGENT_SCHEMA;
use crate::harness::knowledge::{harness_node_id, ACTOR_SCHEMA};
use crate::oauth::VerifiedIdentity;
use crate::reply_test_harness::fake_vegapunk::{FakeVegapunk, GraphStore};
use crate::reply_test_harness::temp_dir::TempDir;

const NEW_PROJECT: &str = "3f0c2a4e-6b1d-4c8e-9a7f-1d2e3f4a5b6c";
const NEW_SCHEMA: &str = "agent-3f0c2a4e-6b1d-4c8e-9a7f-1d2e3f4a5b6c";

fn config_for(endpoint: &str, projects: &[(&str, &str)]) -> AppConfig {
    let mut body = format!("bind_addr = \"127.0.0.1:0\"\nvegapunk_endpoint = \"{endpoint}\"\n");
    for (project_id, schema) in projects {
        body.push_str(&format!(
            "[[projects]]\nproject_id = \"{project_id}\"\nschema = \"{schema}\"\n"
        ));
    }
    toml::from_str(&body).expect("parse the test config")
}

fn bundled_config(body: &str) -> AppConfig {
    toml::from_str(body).expect("parse a bundled config")
}

fn error_text(result: Result<RuntimeClients>) -> String {
    match result {
        Ok(_) => panic!("the clients must be rejected"),
        Err(err) => format!("{err:#}"),
    }
}

#[tokio::test]
async fn the_existing_services_may_share_the_business_credential() {
    for config in [
        bundled_config(include_str!("../../../config.cloudrun.toml")),
        bundled_config(include_str!("../../../config.homesec.toml")),
    ] {
        for access_token in [None, Some("business"), Some("access")] {
            assert!(RuntimeClients::connect(&config, "business", access_token).is_ok());
        }
    }
}

#[tokio::test]
async fn a_new_agents_service_needs_its_own_access_credential() {
    let cases = [
        vec![(NEW_PROJECT, NEW_SCHEMA)],
        vec![("urtect", "urtect"), (NEW_PROJECT, NEW_SCHEMA)],
        vec![("urtect", NEW_SCHEMA)],
        vec![(NEW_PROJECT, "urtect")],
    ];
    for projects in cases {
        let config = config_for("http://127.0.0.1:1", &projects);
        let text = error_text(RuntimeClients::connect(&config, "business", None));
        assert!(text.contains(ACCESS_TOKEN_ENV), "{projects:?}: {text}");
        let text = error_text(RuntimeClients::connect(
            &config,
            "business",
            Some("business"),
        ));
        assert!(text.contains("business credential"), "{projects:?}: {text}");
        assert!(RuntimeClients::connect(&config, "business", Some("access")).is_ok());
    }
    let mut advisor = bundled_config(include_str!("../../../config.homesec.toml"));
    advisor
        .advisor
        .as_mut()
        .expect("advisor section")
        .support_schema = NEW_SCHEMA.into();
    let text = error_text(RuntimeClients::connect(&advisor, "business", None));
    assert!(text.contains(ACCESS_TOKEN_ENV), "{text}");
}

#[tokio::test]
async fn access_checks_use_only_the_access_credential() {
    let fake = FakeVegapunk::start(GraphStore::default()).await;
    let config = config_for(&fake.endpoint, &[(NEW_PROJECT, NEW_SCHEMA)]);
    fake.store.upsert_node(
        &harness_node_id(ACTOR_SCHEMA, "GoogleActor", "owner"),
        "GoogleActor",
        vec![
            ("actor_id".into(), "google-sub:42".into()),
            ("project_schema".into(), NEW_SCHEMA.into()),
            ("role".into(), "admin".into()),
        ],
    );
    let clients = RuntimeClients::connect(&config, "business", Some("access")).unwrap();
    let identity = VerifiedIdentity {
        sub: "42".into(),
        email: "owner@example.com".into(),
    };
    let actor = clients
        .actor_grants()
        .lookup_google_actor(NEW_SCHEMA, identity)
        .await
        .expect("read the grant");
    assert!(actor.is_some());
    assert!(clients
        .agent_registry()
        .load_agent(NEW_PROJECT)
        .await
        .unwrap()
        .is_none());
    let used = fake.store.query_credentials();
    assert_eq!(
        used,
        vec![
            (ACTOR_SCHEMA.to_owned(), "Bearer access".to_owned()),
            (AGENT_SCHEMA.to_owned(), "Bearer access".to_owned()),
        ]
    );
}

#[test]
fn the_access_credential_is_read_from_the_value_or_the_file() {
    let dir = TempDir::new();
    let file = dir.path().join("access");
    std::fs::write(&file, " from-file\n").unwrap();
    let blank = dir.path().join("blank");
    std::fs::write(&blank, "\n").unwrap();
    let missing = dir.path().join("missing");
    assert_eq!(read_access_token(None, None).unwrap(), None);
    assert_eq!(
        read_access_token(Some("direct"), Some(&file)).unwrap(),
        Some("direct".to_owned())
    );
    assert_eq!(
        read_access_token(None, Some(&file)).unwrap(),
        Some("from-file".to_owned())
    );
    for (direct, path) in [
        (Some(" "), None),
        (None, Some(blank.as_path())),
        (None, Some(missing.as_path())),
    ] {
        let err = read_access_token(direct, path).expect_err("a blank or unreadable credential");
        assert!(
            format!("{err:#}").contains(ACCESS_TOKEN_FILE_ENV),
            "{err:#}"
        );
    }
}
