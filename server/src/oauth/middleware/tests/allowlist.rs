use axum::http::Method;

use super::*;
use crate::admin::{admin_router, mount_admin_api, AdminState};
use crate::harness::knowledge::{harness_node_id, ACTOR_SCHEMA};
use crate::reply_test_harness::{Fixture, ReplyHarness};

const SUBJECT: &str = "1122334455";
const SCHEMA: &str = "urtect";
const TOKEN: &str = "test-access-token";

pub(super) fn seed_grant(
    store: &GraphStore,
    key: &str,
    subject: &str,
    schema: &str,
    role: Option<&str>,
) -> String {
    let id = harness_node_id(ACTOR_SCHEMA, "GoogleActor", key);
    let mut attributes = vec![
        ("actor_id".into(), format!("google-sub:{subject}")),
        ("project_schema".into(), schema.into()),
    ];
    if let Some(role) = role {
        attributes.push(("role".into(), role.into()));
    }
    store.upsert_node(&id, "GoogleActor", attributes);
    id
}

#[tokio::test]
async fn unregistered_google_accounts_are_forbidden_even_with_a_valid_token() {
    let fake = FakeVegapunk::start(GraphStore::default()).await;
    let app = app_with_store(spawn_tokeninfo(VALID_TOKENINFO).await, &fake.endpoint);
    seed_grant(&fake.store, "other-user", "99887766", SCHEMA, Some("admin"));
    seed_grant(
        &fake.store,
        "other-project",
        SUBJECT,
        "another",
        Some("admin"),
    );
    fake.store.upsert_node(
        &harness_node_id(SCHEMA, "GoogleActor", "wrong-store"),
        "GoogleActor",
        [
            ("actor_id".into(), format!("google-sub:{SUBJECT}")),
            ("project_schema".into(), SCHEMA.into()),
            ("role".into(), "admin".into()),
        ],
    );
    assert_eq!(
        get_with_bearer(app, TOKEN).await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn invalid_ambiguous_or_unavailable_grants_deny_access() {
    let fake = FakeVegapunk::start(GraphStore::default()).await;
    let app = app_with_store(spawn_tokeninfo(VALID_TOKENINFO).await, &fake.endpoint);
    for role in [None, Some("unknown")] {
        seed_grant(&fake.store, "member", SUBJECT, SCHEMA, role);
        assert_eq!(
            get_with_bearer(app.clone(), TOKEN).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    seed_grant(&fake.store, "member", SUBJECT, SCHEMA, Some("operator"));
    let duplicate = seed_grant(&fake.store, "duplicate", SUBJECT, SCHEMA, Some("admin"));
    assert_eq!(
        get_with_bearer(app.clone(), TOKEN).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(fake.store.remove_node(&duplicate).is_some());
    fake.store.make_queries_unavailable_for("GoogleActor");
    assert_eq!(
        get_with_bearer(app, TOKEN).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

async fn admin_status(app: &Router, method: Method, uri: &str, body: &str) -> StatusCode {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn both_admin_paths_enforce_grants_role_changes_and_revocation_on_the_next_request() {
    let harness = ReplyHarness::start(Fixture::new().bundled_rules()).await;
    let api = harness.api_state();
    let state = test_auth_state(
        spawn_tokeninfo(VALID_TOKENINFO).await,
        api.harness.store().unwrap().clone(),
    );
    let admin = admin_router(AdminState {
        schema: SCHEMA.into(),
        manual_schema: api.config.projects[0].manual_schema,
        harness: api.harness,
    })
    .layer(axum::middleware::from_fn_with_state(
        state,
        require_google_auth,
    ));
    let app = mount_admin_api(Router::new(), "urtect", 1, admin);
    let paths = ["/admin/api/threads", "/urtect/admin/api/threads"];
    for path in paths {
        assert_eq!(
            admin_status(&app, Method::GET, path, "").await,
            StatusCode::FORBIDDEN
        );
    }
    let id = seed_grant(harness.store(), "member", SUBJECT, SCHEMA, Some("operator"));
    for path in paths {
        assert_eq!(
            admin_status(&app, Method::GET, path, "").await,
            StatusCode::OK
        );
    }
    let body = r#"{"case_id":"absent","turn_id":"absent","signals":[],"applicability":"test","answer":"test"}"#;
    let corrections = ["/admin/api/corrections", "/urtect/admin/api/corrections"];
    for path in corrections {
        assert_eq!(
            admin_status(&app, Method::POST, path, body).await,
            StatusCode::FORBIDDEN
        );
    }
    for role in ["supervisor", "admin"] {
        seed_grant(harness.store(), "member", SUBJECT, SCHEMA, Some(role));
        assert_eq!(
            admin_status(&app, Method::POST, corrections[0], body).await,
            StatusCode::BAD_REQUEST
        );
    }
    assert!(harness.store().remove_node(&id).is_some());
    for path in paths {
        assert_eq!(
            admin_status(&app, Method::GET, path, "").await,
            StatusCode::FORBIDDEN
        );
    }
}

#[tokio::test]
async fn removing_a_grant_denies_the_next_request_in_an_open_mcp_session() {
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService,
    };

    use crate::rmcp_server::CsSupportRmcpServer;

    let harness = ReplyHarness::start(Fixture::new()).await;
    let api = harness.api_state();
    let state = test_auth_state(
        spawn_tokeninfo(VALID_TOKENINFO).await,
        api.harness.store().unwrap().clone(),
    );
    let service = StreamableHttpService::new(
        move || {
            Ok(CsSupportRmcpServer::new(
                SCHEMA.into(),
                api.tools.clone(),
                api.harness.clone(),
                api.config.projects[0].manual_schema,
            ))
        },
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );
    let app = Router::new().nest_service("/urtect/mcp", service).layer(
        axum::middleware::from_fn_with_state(state, require_google_auth),
    );
    let request = |body: &'static str| {
        Request::post("/urtect/mcp")
            .header(header::HOST, "localhost")
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap()
    };
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#;
    assert_eq!(
        app.clone().oneshot(request(init)).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let id = seed_grant(harness.store(), "member", SUBJECT, SCHEMA, Some("operator"));
    let response = app.clone().oneshot(request(init)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let session = response.headers().get("mcp-session-id").unwrap().clone();
    let mut initialized = request(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    initialized
        .headers_mut()
        .insert("mcp-session-id", session.clone());
    assert_eq!(
        app.clone().oneshot(initialized).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert!(harness.store().remove_node(&id).is_some());
    let mut tools = request(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
    tools.headers_mut().insert("mcp-session-id", session);
    assert_eq!(
        app.oneshot(tools).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn project_configuration_cannot_expose_the_grant_schema() {
    use crate::harness::Harness;
    use std::path::Path;

    let harness = ReplyHarness::start(Fixture::new()).await;
    let mut config = harness.api_state().config.as_ref().clone();
    config.projects[0].schema = ACTOR_SCHEMA.into();
    let error = Harness::build(&config, Arc::new(harness.vegapunk_client()), Path::new("."))
        .err()
        .unwrap();
    assert!(error
        .to_string()
        .contains("reserved for the Google actor allowlist"));
}
