use std::sync::Mutex;

use axum::body::{to_bytes, Body};
use axum::http::Method;
use serde_json::Value;
use tower::ServiceExt;
use wiremock::matchers::{header as matches_header, method, path};
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

use super::*;
use crate::reply_test_harness::{Fixture, ReplyHarness};

const REPLY_PATH: &str = "/v1/projects/urtect/reply";

struct TestApi {
    app: Router,
    harness: ReplyHarness,
    server: MockServer,
    google_access: String,
    google_identity: String,
}

impl TestApi {
    async fn new() -> Self {
        let harness = ReplyHarness::start_with_other_projects(
            Fixture::new().bundled_rules(),
            vec![Fixture::for_schema("homesec").bundled_rules()],
        )
        .await;
        let server = MockServer::start().await;
        let origins = ["urtect", "homesec"]
            .into_iter()
            .map(|p| {
                (
                    p.into(),
                    Route {
                        origin: Url::parse(&server.uri()).unwrap(),
                        admission: Admission::new(),
                        slots: Semaphore::new(REPLY_CONCURRENCY),
                    },
                )
            })
            .collect();
        let app = router(Gateway {
            registry: AgentRegistry::read_only(harness.vegapunk_client()),
            key: SigningKey::generate(),
            cloud: Cloud::test_client(&server.uri()),
            routes: origins,
        });
        Self {
            app,
            harness,
            server,
            google_access: Uuid::new_v4().to_string(),
            google_identity: Uuid::new_v4().to_string(),
        }
    }

    async fn call(
        &self,
        uri: &str,
        token: Option<&str>,
        key: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .header("idempotency-key", key)
            .header("x-serverless-authorization", "untrusted")
            .header("cookie", "untrusted");
        if let Some(token) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let res = self
            .app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        assert!(res
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
        let code = res.status();
        if code == StatusCode::TOO_MANY_REQUESTS {
            assert!(
                res.headers()[header::RETRY_AFTER]
                    .to_str()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap()
                    > 0
            );
        }
        let bytes = to_bytes(res.into_body(), BODY_LIMIT).await.unwrap();
        (code, serde_json::from_slice(&bytes).unwrap())
    }

    async fn metadata(&self) {
        for (endpoint, payload) in [
            (
                "/metadata/token",
                json!({"access_token":self.google_access,"token_type":"Bearer"}).to_string(),
            ),
            ("/metadata/identity", self.google_identity.clone()),
        ] {
            Mock::given(method("GET"))
                .and(path(endpoint))
                .and(matches_header("metadata-flavor", "Google"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("metadata-flavor", "Google")
                        .set_body_string(payload),
                )
                .mount(&self.server)
                .await;
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Counter(Arc<Mutex<(u64, Vec<u8>)>>);

impl Respond for Counter {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let mut entry = self.0.lock().unwrap();
        match request.method.as_str() {
            "GET" if entry.0 == 0 => ResponseTemplate::new(404),
            "GET" => ResponseTemplate::new(200)
                .insert_header("x-goog-generation", entry.0.to_string())
                .set_body_bytes(entry.1.as_slice()),
            "PUT" => {
                let generation = request
                    .headers
                    .get("x-goog-if-generation-match")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse().ok());
                if generation != Some(entry.0) {
                    return ResponseTemplate::new(412);
                }
                entry.0 += 1;
                entry.1 = request.body.clone();
                ResponseTemplate::new(200)
            }
            _ => ResponseTemplate::new(405),
        }
    }
}

#[tokio::test]
async fn unauthorized_foreign_revoked_and_invalid_requests_never_reach_cloud_or_a_business_schema()
{
    let mut api = TestApi::new().await;
    let old = api.harness.token("urtect").to_owned();
    let other = api.harness.token("homesec").to_owned();
    let key = Uuid::new_v4().to_string();
    for (uri, token, status) in [
        (REPLY_PATH, None, 401),
        (REPLY_PATH, Some(other.as_str()), 403),
        ("/admin", Some(old.as_str()), 404),
        ("/urtect/mcp", Some(old.as_str()), 404),
        (
            "/v1/projects/urtect/reply?token=invalid",
            Some(old.as_str()),
            400,
        ),
    ] {
        assert_eq!(
            api.call(uri, token, &key, json!({})).await.0.as_u16(),
            status
        );
    }
    assert_eq!(
        api.call(REPLY_PATH, Some(&old), &key, json!({})).await.0,
        400
    );
    api.harness.reissue_token("urtect").await;
    assert_eq!(
        api.call(REPLY_PATH, Some(&old), &key, json!({})).await.0,
        401
    );
    let token = api.harness.token("urtect");
    let oversized = "a".repeat(BODY_LIMIT);
    assert_eq!(
        api.call(REPLY_PATH, Some(token), &key, json!({"message":oversized}))
            .await
            .0,
        413
    );
    assert_eq!(
        api.call(
            REPLY_PATH,
            Some(token),
            &key,
            json!({"case_id":"case-other"})
        )
        .await
        .0,
        400
    );
    assert_eq!(
        api.call(REPLY_PATH, Some(token), "invalid", json!({}))
            .await
            .0,
        400
    );
    assert!(api.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn atomic_admission_sends_one_authenticated_reply_and_allows_only_its_owner_to_continue() {
    let api = TestApi::new().await;
    api.metadata().await;
    Mock::given(path("/quota/urtect.json"))
        .and(matches_header(
            "authorization",
            format!("Bearer {}", api.google_access),
        ))
        .respond_with(Counter::default())
        .mount(&api.server)
        .await;
    let token = api.harness.token("urtect");
    Mock::given(method("POST"))
        .and(path("/urtect/api/reply"))
        .and(matches_header("authorization", format!("Bearer {token}")))
        .and(matches_header(
            "x-serverless-authorization",
            format!("Bearer {}", api.google_identity),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"case_id":"case-private","reply_text":"回答です","internal":"private"}),
        ))
        .expect(2)
        .mount(&api.server)
        .await;
    let key = Uuid::new_v4().to_string();
    let next = Uuid::new_v4().to_string();
    let user = Uuid::new_v4().to_string();
    let input = json!({"message":"質問です","end_user_id":user});
    let (a, b) = tokio::join!(
        api.call(REPLY_PATH, Some(token), &key, input.clone()),
        api.call(REPLY_PATH, Some(token), &key, input)
    );
    let (ok, duplicate) = if a.0 == 200 { (a, b) } else { (b, a) };
    assert_eq!(ok.0, 200);
    assert_eq!(duplicate.0, 409);
    assert!(ok.1.get("case_id").is_none() && ok.1.get("internal").is_none());
    let mut follow = json!({"message":"続きです","end_user_id":Uuid::new_v4().to_string(),"conversation_token":ok.1["conversation_token"]});
    assert_eq!(
        api.call(REPLY_PATH, Some(token), &next, follow.clone())
            .await
            .0,
        403
    );
    follow["end_user_id"] = json!(user);
    assert_eq!(
        api.call(REPLY_PATH, Some(token), &next, follow.clone())
            .await
            .0,
        200
    );
    assert_eq!(
        api.call(REPLY_PATH, Some(token), &Uuid::new_v4().to_string(), follow)
            .await
            .0,
        409
    );
    let requests = api.server.received_requests().await.unwrap();
    let second = requests
        .iter()
        .rfind(|r| r.url.path() == "/urtect/api/reply")
        .unwrap();
    assert!(second.headers["x-serverless-authorization"]
        .to_str()
        .unwrap()
        .starts_with("Bearer "));
    assert!(second.headers.get("cookie").is_none());
    let body: Value = second.body_json().unwrap();
    assert_eq!(body["case_id"], "case-private");
    assert_eq!(body["history"][1]["text"], "回答です");
}

#[tokio::test]
async fn quota_storage_failure_stops_the_request_before_generation() {
    let api = TestApi::new().await;
    api.metadata().await;
    Mock::given(path("/quota/urtect.json"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&api.server)
        .await;
    let status = api
        .call(
            REPLY_PATH,
            Some(api.harness.token("urtect")),
            &Uuid::new_v4().to_string(),
            json!({"message":"質問","end_user_id":Uuid::new_v4().to_string()}),
        )
        .await
        .0;
    assert_eq!(status, 503);
    assert!(api
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.url.path() != "/urtect/api/reply"));
}

#[test]
fn routing_requires_unique_deployment_origins_and_canonical_project_ids() {
    let valid = json!({"project_id":"urtect","url":"https://service.example.run.app"});
    assert!(routes(&json!([valid]).to_string()).is_ok());
    for url in [
        "http://service.run.app",
        "https://other.example",
        "https://a.run.app/path",
        "https://a.run.app:3333",
        "https://x@a.run.app",
        "https://a.run.app?x=1",
        "https://127.0.0.1",
    ] {
        assert!(routes(&json!([{"project_id":"urtect","url":url}]).to_string()).is_err());
    }
    assert!(routes(&json!([valid, valid]).to_string()).is_err());
    assert!(
        routes(&json!([{"project_id":"../homesec","url":"https://a.run.app"}]).to_string())
            .is_err()
    );
}

#[tokio::test]
async fn exhausted_quota_returns_retry_after_before_any_private_agent_call() {
    let api = TestApi::new().await;
    api.metadata().await;
    let now = chrono::Utc::now().timestamp();
    let counter =
        json!({"minute":now/60,"day":now/86400,"minute_count":0,"day_count":300,"accepted":{}});
    Mock::given(method("GET"))
        .and(path("/quota/urtect.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-goog-generation", "8")
                .set_body_json(counter),
        )
        .mount(&api.server)
        .await;
    assert_eq!(
        api.call(
            REPLY_PATH,
            Some(api.harness.token("urtect")),
            &Uuid::new_v4().to_string(),
            json!({"message":"確認","end_user_id":Uuid::new_v4().to_string()})
        )
        .await
        .0,
        429
    );
    assert!(api
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|r| r.url.path() != "/urtect/api/reply"));
}

#[tokio::test]
async fn a_redirect_does_not_forward_any_credentials_or_customer_data_to_another_origin() {
    let api = TestApi::new().await;
    let foreign = MockServer::start().await;
    api.metadata().await;
    Mock::given(path("/quota/urtect.json"))
        .respond_with(Counter::default())
        .mount(&api.server)
        .await;
    Mock::given(path("/urtect/api/reply"))
        .respond_with(ResponseTemplate::new(307).insert_header("Location", foreign.uri()))
        .mount(&api.server)
        .await;
    let (status, body) = api
        .call(
            REPLY_PATH,
            Some(api.harness.token("urtect")),
            &Uuid::new_v4().to_string(),
            json!({"message":"確認","end_user_id":Uuid::new_v4().to_string()}),
        )
        .await;
    assert_eq!(status, 502);
    assert_eq!(body, json!({"error":"upstream_error"}));
    assert!(foreign.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn browser_origins_and_duplicate_credentials_are_rejected_before_registry_io() {
    let api = TestApi::new().await;
    for origin in [true, false] {
        let mut request = Request::builder().method("POST").uri(REPLY_PATH).header(
            header::AUTHORIZATION,
            format!("Bearer {}", api.harness.token("urtect")),
        );
        request = if origin {
            request.header(header::ORIGIN, "https://example.com")
        } else {
            request.header(
                header::AUTHORIZATION,
                format!("Bearer {}", api.harness.token("homesec")),
            )
        };
        let before = api.harness.store().query_credentials().len();
        let res = api
            .app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            if origin {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::UNAUTHORIZED
            }
        );
        assert_eq!(before, api.harness.store().query_credentials().len());
    }
}

#[tokio::test]
async fn chat_theme_is_scoped_by_the_same_agent_token_as_replies() {
    let api = TestApi::new().await;
    for (agent, token, status) in [
        ("urtect", Some(api.harness.token("urtect")), 200),
        ("homesec", Some(api.harness.token("urtect")), 403),
        ("urtect", None, 401),
    ] {
        let mut request = Request::get(format!("/v1/projects/{agent}/chat-theme"));
        if let Some(key) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
        }
        let response = api
            .app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if status == 200 {
            let bytes = to_bytes(response.into_body(), BODY_LIMIT).await.unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value.as_object().unwrap().len(), 3);
            assert!(value["title"].is_string());
            assert!(value.get("token_hash").is_none());
        }
    }
}
