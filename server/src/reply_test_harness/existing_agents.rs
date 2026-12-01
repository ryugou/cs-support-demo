use axum::http::StatusCode;
use serde_json::json;

use super::fake_vegapunk::GraphStore;
use super::llm_stub::LlmKind;
use super::{Fixture, ReplyHarness, PROJECT_ID};
use crate::agent::ExistingReplyKey;

const URTECT_KEY: &str = "existing-urtect-line-key-0123456789abcdef";
const HOMESEC_KEY: &str = "existing-homesec-line-key+/=0123456789abc";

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

async fn bootstrap_again(h: &ReplyHarness, urtect: &str) -> anyhow::Result<()> {
    let key = |value| ExistingReplyKey::from_secret(value).expect("a well-formed existing key");
    h.api_state()
        .agents
        .bootstrap_existing_agents(&key(urtect), &key(HOMESEC_KEY))
        .await
        .map(drop)
}

#[tokio::test]
async fn the_existing_line_key_keeps_serving_the_same_project_and_case_after_bootstrap() {
    let mut h = ReplyHarness::start_with_existing_keys(fixture(), [URTECT_KEY, HOMESEC_KEY]).await;
    h.llm().respond_classify(&["sd_not_recognized"], true);
    h.llm()
        .respond_text(LlmKind::Reply, "SDカードを抜き差ししてください。");
    let existing = format!("Bearer {URTECT_KEY}");
    let first = json!({"message": "ADC-V724でSDカードが認識されません"});
    let (status, body) = h.post_reply_with(PROJECT_ID, &existing, first).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let case_id = case_id_of(&body);
    let next = json!({"message": "まだ認識されません", "case_id": case_id});
    let (status, body) = h.post_reply_with(PROJECT_ID, &existing, next.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(case_id_of(&body), case_id);

    let before = h.store().queried_node_types().len();
    let homesec = format!("Bearer {HOMESEC_KEY}");
    let (status, body) = h.post_reply_with(PROJECT_ID, &homesec, next.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(queries_since(h.store(), before), vec!["Agent".to_owned()]);

    let reissued = format!("Bearer {}", h.reissue_token(PROJECT_ID).await);
    let (status, _) = h.post_reply_with(PROJECT_ID, &existing, next.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(bootstrap_again(&h, URTECT_KEY).await.is_err());
    let (status, _) = h.post_reply_with(PROJECT_ID, &existing, next.clone()).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the old key must not be revived"
    );
    let (status, body) = h.post_reply_with(PROJECT_ID, &reissued, next).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(case_id_of(&body), case_id);
}
