use axum::body::{to_bytes, Body};
use serde_json::{json, Value};
use tower::ServiceExt;
use wiremock::matchers::{header as matches_header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::public_api::tests::Counter;

const ORIGIN: &str = "https://urtect-chat.example.run.app";

struct Visitor {
    app: Router,
    server: MockServer,
    token: String,
}

impl Visitor {
    async fn new() -> Self {
        let server = MockServer::start().await;
        let token = Uuid::new_v4().to_string();
        let base = Url::parse(&server.uri()).unwrap();
        let app = router(Chat {
            project: "urtect".into(),
            origin: ORIGIN.into(),
            backend: base.clone(),
            theme_url: base.join("theme").unwrap(),
            theme: Mutex::new(None),
            token: token.clone(),
            key: SigningKey::generate(),
            cloud: Cloud::test_client(&server.uri()),
            slots: Semaphore::new(REPLY_CONCURRENCY),
        });
        Self { app, server, token }
    }

    async fn session(&self) -> String {
        Mock::given(method("GET"))
            .and(path("/theme"))
            .and(matches_header(
                "authorization",
                format!("Bearer {}", self.token),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"title":"窓口","accent_color":"#102030","logo_url":null}),
                ),
            )
            .expect(1)
            .mount(&self.server)
            .await;
        let response = self
            .app
            .clone()
            .oneshot(Request::get("/session").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
        assert!(response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_owned();
        for flag in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/"] {
            assert!(cookie.contains(flag));
        }
        let body = to_bytes(response.into_body(), THEME_BYTES).await.unwrap();
        let theme: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(theme["accent_color"], "#102030");
        assert_eq!(theme.as_object().unwrap().len(), 3);
        cookie.split(';').next().unwrap().to_owned()
    }

    async fn post(
        &self,
        cookie: &str,
        origin: &str,
        key: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let req = Request::post("/messages")
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, origin)
            .header("idempotency-key", key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(req).await.unwrap();
        let code = response.status();
        let bytes = to_bytes(response.into_body(), BODY_LIMIT).await.unwrap();
        (code, serde_json::from_slice(&bytes).unwrap())
    }
}

#[tokio::test]
async fn only_same_origin_messages_from_the_issued_session_reach_this_agents_backend() {
    let visitor = Visitor::new().await;
    let cookie = visitor.session().await;
    let key = Uuid::new_v4().to_string();
    let text = json!({"message":"質問です"});
    for (cookie, origin, body, code) in [
        (cookie.as_str(), "https://example.org", text.clone(), 403),
        ("", ORIGIN, text.clone(), 401),
        ("__Host-chat=fake", ORIGIN, text.clone(), 401),
        (
            &cookie,
            ORIGIN,
            json!({"message":"質問","channel":"line"}),
            400,
        ),
        (
            &cookie,
            ORIGIN,
            json!({"message":"質問","project_id":"homesec"}),
            400,
        ),
        (
            &cookie,
            ORIGIN,
            json!({"message":"質問","end_user_id":key}),
            400,
        ),
        (
            &cookie,
            ORIGIN,
            json!({"message":"質問","conversation_token":"foreign"}),
            403,
        ),
    ] {
        assert_eq!(
            visitor.post(cookie, origin, &key, body).await.0.as_u16(),
            code
        );
    }
    assert_eq!(visitor.server.received_requests().await.unwrap().len(), 1);
    for (name, body) in [
        (
            "token",
            json!({"access_token":"test","token_type":"Bearer"}).to_string(),
        ),
        ("identity", "test-identity".into()),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/metadata/{name}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Metadata-Flavor", "Google")
                    .set_body_string(body),
            )
            .mount(&visitor.server)
            .await;
    }
    Mock::given(path("/quota/ui/urtect.json"))
        .respond_with(Counter::default())
        .mount(&visitor.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/urtect/api/reply"))
        .and(matches_header(
            "authorization",
            format!("Bearer {}", visitor.token),
        ))
        .and(matches_header(
            "x-serverless-authorization",
            "Bearer test-identity",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"reply_text":"回答します","case_id":"test-1"})),
        )
        .expect(2)
        .mount(&visitor.server)
        .await;
    let (status, reply) = visitor.post(&cookie, ORIGIN, &key, text.clone()).await;
    assert_eq!(status, 200);
    assert_eq!(reply["reply_text"], "回答します");
    assert!(reply.get("case_id").is_none());
    assert_eq!(visitor.post(&cookie, ORIGIN, &key, text).await.0, 409);
    let followup = json!({"message":"続きです","conversation_token":reply["conversation_token"]});
    assert_eq!(
        visitor
            .post(&cookie, ORIGIN, &Uuid::new_v4().to_string(), followup)
            .await
            .0,
        200
    );
}

#[tokio::test]
async fn shared_html_redirects_service_aliases_to_its_own_origin() {
    let visitor = Visitor::new().await;
    for (host, status) in [
        ("urtect-chat.example.run.app", 200),
        ("old-alias.run.app", 307),
    ] {
        let response = visitor
            .app
            .clone()
            .oneshot(
                Request::get("/")
                    .header(header::HOST, host)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if status == 307 {
            assert_eq!(response.headers()[header::LOCATION], ORIGIN);
        }
        assert!(response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("script-src 'self'"));
    }
}
