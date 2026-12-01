use axum::http::StatusCode;
use serde_json::json;

use super::fake_vegapunk::GraphStore;
use super::llm_stub::LlmKind;
use super::temp_dir::TempDir;
use super::{Fixture, ReplyHarness, PROJECT_ID};
use crate::agent::AGENT_SCHEMA;

const OTHER_PROJECT: &str = "tenant-b";

fn fixture() -> Fixture {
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

fn case_id_of(body: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(body).expect("a JSON reply");
    value["case_id"].as_str().expect("a case id").to_owned()
}

fn queries_since(store: &GraphStore, start: usize) -> Vec<String> {
    store.queried_node_types().split_off(start)
}

#[tokio::test]
async fn a_reissued_token_continues_the_same_project_and_case_and_the_old_token_is_rejected() {
    let mut h = ReplyHarness::start(fixture()).await;
    h.llm().respond_classify(&["sd_not_recognized"], true);
    h.llm()
        .respond_text(LlmKind::Reply, "SDカードを抜き差ししてください。");
    let old = format!("Bearer {}", h.token(PROJECT_ID));
    let first = json!({"message": "ADC-V724でSDカードが認識されません"});
    let (status, body) = h.post_reply_with(PROJECT_ID, &old, first).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let case_id = case_id_of(&body);

    h.reissue_token(PROJECT_ID).await;
    let new = format!("Bearer {}", h.token(PROJECT_ID));
    let next = json!({"message": "まだ認識されません", "case_id": case_id});
    let before = h.store().queried_node_types().len();
    let (status, _) = h.post_reply_with(PROJECT_ID, &old, next.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(queries_since(h.store(), before), vec!["Agent".to_owned()]);

    let (status, body) = h.post_reply_with(PROJECT_ID, &new, next).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(case_id_of(&body), case_id);
    let agent = h.api_state().agents.load_agent(PROJECT_ID).await.unwrap();
    assert_eq!(
        agent.expect("the agent stays registered").schema,
        PROJECT_ID
    );
}

#[tokio::test]
async fn another_agents_token_is_rejected_before_any_case_is_read_or_written() {
    let other = Fixture::for_schema(OTHER_PROJECT).bundled_rules();
    let h = ReplyHarness::start_with_other_projects(fixture(), vec![other]).await;
    for (path, token_of) in [(PROJECT_ID, OTHER_PROJECT), (OTHER_PROJECT, PROJECT_ID)] {
        let before = h.store().queried_node_types().len();
        let auth = format!("Bearer {}", h.token(token_of));
        let message = json!({"message": "ADC-V724でSDカードが認識されません"});
        let (status, body) = h.post_reply_with(path, &auth, message).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(queries_since(h.store(), before), vec!["Agent".to_owned()]);
        for schema in [PROJECT_ID, OTHER_PROJECT] {
            assert!(h.store().nodes_of_type(schema, "support_case").is_empty());
        }
    }
}

fn credentials_since(store: &GraphStore, start: usize) -> Vec<(String, String)> {
    store.query_credentials().split_off(start)
}

#[tokio::test]
async fn a_new_agents_service_checks_reply_tokens_only_with_the_access_credential() {
    let other = Fixture::for_schema(OTHER_PROJECT).bundled_rules();
    let mut h = ReplyHarness::start_with_other_projects(fixture(), vec![other]).await;
    for (access_token, expected) in [
        (None, crate::agent::ACCESS_TOKEN_ENV),
        (Some(""), "business credential of a new agent"),
    ] {
        let err = h
            .serve_with_runtime_clients(access_token)
            .expect_err("a new agent's service never shares the business credential");
        assert!(format!("{err:#}").contains(expected), "{err:#}");
    }
    h.serve_with_runtime_clients(Some("access-credential"))
        .expect("a separate access credential is accepted");
    h.llm().respond_classify(&["sd_not_recognized"], true);
    h.llm()
        .respond_text(LlmKind::Reply, "SDカードを抜き差ししてください。");

    let before = h.store().query_credentials().len();
    let auth = format!("Bearer {}", h.token(PROJECT_ID));
    let message = json!({"message": "ADC-V724でSDカードが認識されません"});
    let (status, body) = h.post_reply_with(PROJECT_ID, &auth, message).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let used = credentials_since(h.store(), before);
    assert!(used.iter().any(|(schema, _)| schema == AGENT_SCHEMA));
    for (schema, credential) in &used {
        let expected = if schema == AGENT_SCHEMA {
            "Bearer access-credential"
        } else {
            "Bearer "
        };
        assert_eq!(credential, expected, "{schema}");
    }

    let auth = format!("Bearer {}", h.token(OTHER_PROJECT));
    let message = json!({"message": "ADC-V724でSDカードが認識されません"});
    let (status, body) = h.post_reply_with(PROJECT_ID, &auth, message).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let dir = TempDir::new();
    let err = h
        .api_state()
        .agents
        .issue_token_to_file(PROJECT_ID, &dir.path().join("token"))
        .await
        .expect_err("the running service never writes the agent registry");
    assert!(format!("{err:#}").contains("read-only"), "{err:#}");
}
