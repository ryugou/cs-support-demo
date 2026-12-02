use uuid::Uuid;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

#[test]
fn private_reply_targets_require_a_canonical_cloud_run_url_for_one_project() {
    assert!(CloudRunReply::new("https://marty-reply-test.a.run.app/agent/api/reply").is_ok());
    for url in [
        "http://other.run.app/agent/api/reply",
        "https://example.org/agent/api/reply",
        "https://user@other.run.app/agent/api/reply",
        "https://other.run.app:8443/agent/api/reply",
        "https://other.run.app/a/b/api/reply",
        "https://other.run.app/agent/api/reply?debug=1",
        "https://other.run.app/agent/api/reply#other",
        "https://other.run.app/admin",
    ] {
        assert!(CloudRunReply::new(url).is_err(), "{url}");
    }
}

#[tokio::test]
async fn private_reply_uses_the_endpoint_audience_and_preserves_the_agent_credential() {
    let metadata = MockServer::start().await;
    let backend = MockServer::start().await;
    let identity = Uuid::new_v4().to_string();
    let agent = Uuid::new_v4().to_string();
    Mock::given(method("GET"))
        .and(path("/identity"))
        .and(header("metadata-flavor", "Google"))
        .and(query_param("audience", backend.uri()))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("metadata-flavor", "Google")
                .set_body_string(&identity),
        )
        .expect(1)
        .mount(&metadata)
        .await;
    Mock::given(method("POST"))
        .and(path("/agent/api/reply"))
        .and(header(
            "x-serverless-authorization",
            format!("Bearer {identity}"),
        ))
        .and(header("authorization", format!("Bearer {agent}")))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&backend)
        .await;
    let reply = CloudRunReply {
        client: http_client().unwrap(),
        metadata: Url::parse(&metadata.uri()).unwrap(),
        target: Url::parse(&format!("{}/agent/api/reply", backend.uri())).unwrap(),
    };
    let status = reply
        .post()
        .await
        .unwrap()
        .bearer_auth(&agent)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::OK);
    let lookup = metadata.received_requests().await.unwrap();
    assert!(!lookup[0].headers.contains_key("authorization"));
}

#[tokio::test]
async fn unavailable_or_unverified_metadata_cannot_send_a_reply() {
    let backend = MockServer::start().await;
    for response in [
        ResponseTemplate::new(403),
        ResponseTemplate::new(200).set_body_string(Uuid::new_v4().to_string()),
        ResponseTemplate::new(200)
            .insert_header("metadata-flavor", "Google")
            .set_body_string(""),
        ResponseTemplate::new(200)
            .insert_header("metadata-flavor", "Google")
            .set_body_bytes(vec![b'a'; TOKEN_LIMIT + 1]),
        ResponseTemplate::new(307).insert_header("location", backend.uri()),
    ] {
        let metadata = MockServer::start().await;
        Mock::given(path("/identity"))
            .respond_with(response)
            .expect(1)
            .mount(&metadata)
            .await;
        let reply = CloudRunReply {
            client: http_client().unwrap(),
            metadata: Url::parse(&metadata.uri()).unwrap(),
            target: Url::parse(&format!("{}/agent/api/reply", backend.uri())).unwrap(),
        };
        assert!(reply.post().await.is_err());
    }
    assert!(backend.received_requests().await.unwrap().is_empty());
}
