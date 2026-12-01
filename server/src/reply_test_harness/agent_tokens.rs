use axum::http::StatusCode;
use serde_json::json;

use super::fake_vegapunk::GraphStore;
use super::llm_stub::LlmKind;
use super::{Fixture, ReplyHarness, PROJECT_ID};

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
