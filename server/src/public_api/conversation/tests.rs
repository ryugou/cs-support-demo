use serde_json::json;
use uuid::Uuid;

use super::*;

fn input(user: &str, token: Option<&str>) -> Input {
    Input {
        message: "次の質問です".into(),
        end_user_id: user.into(),
        conversation_token: token.map(str::to_owned),
    }
}

fn response() -> UpstreamReply {
    serde_json::from_value(json!({"case_id":"case-internal","reply_text":"お返事です"})).unwrap()
}

#[test]
fn public_cards_expose_only_https_links_and_omit_private_images() {
    let key = SigningKey::generate();
    let user = Uuid::new_v4().to_string();
    for (url, allowed) in [
        ("https://example.com/product", true),
        ("http://example.com/product", false),
    ] {
        let mut reply = response();
        reply.product_cards = Some(vec![ProductCard {
            material_key: "material".into(),
            title: "商品".into(),
            description: "説明".into(),
            image_url: Some("/static/products/material.webp".into()),
            buttons: vec![CardButton::Uri {
                label: "商品を見る".into(),
                url: url.into(),
            }],
        }]);
        let (request, _) = input(&user, None).prepare("a", "1", &key, 100).unwrap();
        let result = finish(request, reply, "a", &key, 100);
        if allowed {
            let cards = result.unwrap().product_cards.unwrap();
            assert!(cards[0].image_url.is_none());
            assert!(
                matches!(&cards[0].buttons[..], [CardButton::Uri { url: target, .. }] if target == url)
            );
        } else {
            assert_eq!(result.err().unwrap().0, StatusCode::BAD_GATEWAY);
        }
    }
}

#[test]
fn continuation_is_encrypted_and_bound_to_the_user_agent_and_expiry() {
    let key = SigningKey::generate();
    let user = Uuid::new_v4().to_string();
    let other = Uuid::new_v4().to_string();
    let (first, _) = input(&user, None).prepare("a", "1", &key, 100).unwrap();
    assert_ne!(first.end_user_id.as_deref(), Some(user.as_str()));
    let issued = finish(first, response(), "a", &key, 100).unwrap();
    let token = issued.conversation_token;
    assert!(!token.contains("case-internal"));
    let damaged = format!("x{token}");
    for (project, customer, now, presented) in [
        ("b", &user, 101, &token),
        ("a", &other, 101, &token),
        ("a", &user, 100 + CONTINUATION_LIFETIME, &token),
        ("a", &user, 101, &damaged),
    ] {
        let err = input(customer, Some(presented))
            .prepare(project, "2", &key, now)
            .err()
            .unwrap();
        assert_eq!(err.0, StatusCode::FORBIDDEN);
    }
    let (second, turn) = input(&user, Some(&token))
        .prepare("a", "2", &key, 101)
        .unwrap();
    assert!(turn.previous.is_some());
    assert_eq!(second.case_id.as_deref(), Some("case-internal"));
    let history = second.history.as_ref().unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].role, HistoryRole::Assistant);
    let reset = UpstreamReply {
        case_reset: true,
        case_id: "case-next".into(),
        ..response()
    };
    let out = finish(second, reset, "a", &key, 101).unwrap();
    let (next, _) = input(&user, Some(&out.conversation_token))
        .prepare("a", "3", &key, 102)
        .unwrap();
    assert_eq!(next.case_id.as_deref(), Some("case-next"));
    assert_eq!(next.history.unwrap().len(), 2);
}

#[test]
fn input_accepts_only_a_message_pseudonymous_user_and_optional_continuation() {
    let user = Uuid::new_v4().to_string();
    for field in ["history", "case_id", "schema", "project_id", "url"] {
        let mut value = json!({"message":"質問","end_user_id":user});
        value[field] = json!("unexpected");
        assert!(serde_json::from_value::<Input>(value).is_err());
    }
    assert!(serde_json::from_value::<Input>(
        json!({"message":"質問","end_user_id":user,"conversation_token":null})
    )
    .is_err());
    let key = SigningKey::generate();
    assert!(input("not-a-customer-id", None)
        .prepare("a", "1", &key, 100)
        .is_err());
    let mut empty = input(&user, None);
    empty.message = "  ".into();
    assert!(empty.prepare("a", "1", &key, 100).is_err());
}
