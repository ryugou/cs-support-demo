use super::*;

#[test]
fn only_plain_branding_values_are_accepted() {
    for color in ["red", "#abc", "#000000;display:none", "#zzzzzz"] {
        assert!(ChatTheme::new("Marty".into(), color.into(), None).is_err());
    }
    for logo in [
        "javascript:void(0)",
        "http://example.org/a.png",
        "https://u:p@example.org/a",
        "data:text/html,hello",
    ] {
        assert!(ChatTheme::new("Marty".into(), "#214637".into(), Some(logo.into())).is_err());
    }
    assert!(ChatTheme::new(
        "Marty".into(),
        "#214637".into(),
        Some("https://example.org/logo.png".into())
    )
    .is_ok());
}

#[tokio::test]
async fn registry_changes_only_the_selected_agents_branding_and_can_clear_its_logo() {
    use crate::reply_test_harness::{Fixture, ReplyHarness};

    let harness = ReplyHarness::start_with_other_projects(
        Fixture::new().bundled_rules(),
        vec![Fixture::for_schema("homesec").bundled_rules()],
    )
    .await;
    let registry = AgentRegistry::new(harness.vegapunk_client());
    let before = registry.chat_theme("homesec", "別窓口").await.unwrap();
    let with_logo = ChatTheme::new(
        "紹介窓口".into(),
        "#102030".into(),
        Some("https://example.org/brand.png".into()),
    )
    .unwrap();
    registry.set_chat_theme("urtect", &with_logo).await.unwrap();
    assert_eq!(
        registry.chat_theme("urtect", "元の名称").await.unwrap(),
        with_logo
    );
    let without_logo = ChatTheme::new("新しい表示名".into(), "#206050".into(), None).unwrap();
    registry
        .set_chat_theme("urtect", &without_logo)
        .await
        .unwrap();
    assert_eq!(
        registry.chat_theme("urtect", "元の名称").await.unwrap(),
        without_logo
    );
    assert_eq!(
        registry.chat_theme("homesec", "別窓口").await.unwrap(),
        before
    );
    assert!(registry
        .set_chat_theme("missing", &without_logo)
        .await
        .is_err());
    assert!(AgentRegistry::read_only(harness.vegapunk_client())
        .set_chat_theme("urtect", &with_logo)
        .await
        .is_err());
}
