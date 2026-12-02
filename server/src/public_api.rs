mod admission;
mod chat;
mod cloud;
mod conversation;
mod quota;

use std::collections::HashMap;
use std::env;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::json;
use tokio::sync::Semaphore;
use url::Url;
use uuid::Uuid;

use self::admission::Admission;
use self::cloud::Cloud;
use self::conversation::Input;
use crate::agent::{Agent, AgentRegistry, ChatTheme, ExistingReplyKey, ReplyAuthError};
use crate::api::extract_bearer_token;
use crate::cloud_run::is_cloud_run_https_url;
use crate::oauth::signing::SigningKey;
use crate::usage::{self, ReplyChannel};
use crate::vegapunk::{GrpcLimits, VegapunkClient};

const BODY_LIMIT: usize = 128 * 1024;
const BODY_TIMEOUT: Duration = Duration::from_secs(8);
const REPLY_CONCURRENCY: usize = 4;

struct Gateway {
    registry: AgentRegistry,
    key: SigningKey,
    cloud: Cloud,
    routes: HashMap<String, Route>,
}

struct Route {
    origin: Url,
    admission: Admission,
    slots: Semaphore,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Destination {
    project_id: String,
    url: String,
}

#[derive(Debug)]
struct Problem(StatusCode, &'static str, Option<u64>);

impl Problem {
    fn invalid() -> Self {
        Self(StatusCode::BAD_REQUEST, "invalid_request", None)
    }

    fn unavailable(operation: &'static str) -> Self {
        tracing::error!(operation, "public_api ERROR: failed to reach dependency");
        Self(StatusCode::SERVICE_UNAVAILABLE, "unavailable", None)
    }

    fn limited(seconds: u64) -> Self {
        Self(StatusCode::TOO_MANY_REQUESTS, "rate_limited", Some(seconds))
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let mut response = (self.0, Json(json!({"error": self.1}))).into_response();
        if self.0 == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        if let Some(seconds) = self.2 {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        response
    }
}

fn canonical_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| {
        id.get_version_num() == 4
            && id.get_variant() == uuid::Variant::RFC4122
            && id.to_string() == value
    })
}

fn routes(input: &str) -> Result<HashMap<String, Route>> {
    let entries: Vec<Destination> =
        serde_json::from_str(input).context("invalid public API routes")?;
    ensure!(!entries.is_empty(), "invalid public API routes: empty");
    let mut routes = HashMap::new();
    let mut origins = std::collections::HashSet::new();
    for entry in entries {
        ensure!(
            matches!(entry.project_id.as_str(), "urtect" | "homesec")
                || canonical_uuid(&entry.project_id),
            "invalid public API project id"
        );
        let url = Url::parse(&entry.url).context("invalid public API upstream")?;
        ensure!(
            is_cloud_run_https_url(&url)
                && url.origin().ascii_serialization() == entry.url
                && origins.insert(entry.url),
            "invalid public API upstream: expected a unique Cloud Run HTTPS origin"
        );
        ensure!(
            routes
                .insert(
                    entry.project_id,
                    Route {
                        origin: url,
                        admission: Admission::new(),
                        slots: Semaphore::new(REPLY_CONCURRENCY)
                    }
                )
                .is_none(),
            "invalid public API routes: duplicate project"
        );
    }
    Ok(routes)
}

fn presented(headers: &HeaderMap) -> Result<&str, Problem> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    values
        .next()
        .filter(|_| values.next().is_none())
        .and_then(|value| value.to_str().ok())
        .and_then(extract_bearer_token)
        .filter(|value| !value.is_empty() && value.len() <= 4096)
        .ok_or(Problem(StatusCode::UNAUTHORIZED, "unauthorized", None))
}

impl Gateway {
    async fn authorize(&self, token: &str, project: &str) -> Result<(&Route, Agent), Problem> {
        let route =
            self.routes
                .get(project)
                .ok_or(Problem(StatusCode::NOT_FOUND, "not_found", None))?;
        let key = ExistingReplyKey::from_secret(token)
            .map_err(|_| Problem(StatusCode::UNAUTHORIZED, "unauthorized", None))?;
        let _permit = route.admission.lookup(key.hash())?;
        let agent = self
            .registry
            .authorize_reply_hash(key.hash(), project)
            .await
            .map_err(|err| match err {
                ReplyAuthError::Unauthorized => {
                    Problem(StatusCode::UNAUTHORIZED, "unauthorized", None)
                }
                ReplyAuthError::Forbidden => Problem(StatusCode::FORBIDDEN, "forbidden", None),
                ReplyAuthError::Unavailable(_) => Problem::unavailable("registry"),
            })?;
        route.admission.verified(key.hash())?;
        Ok((route, agent))
    }
}

async fn theme(
    State(gateway): State<Arc<Gateway>>,
    Path(project): Path<String>,
    req: Request,
) -> Result<Json<ChatTheme>, Problem> {
    if req.uri().query().is_some() || req.headers().contains_key(header::ORIGIN) {
        return Err(Problem::invalid());
    }
    let (_, agent) = gateway
        .authorize(presented(req.headers())?, &project)
        .await?;
    gateway
        .registry
        .chat_theme(&project, &agent.display_name)
        .await
        .map(Json)
        .map_err(|_| Problem::unavailable("theme"))
}

async fn reply(
    State(gateway): State<Arc<Gateway>>,
    Path(project): Path<String>,
    req: Request,
) -> Result<Json<conversation::Output>, Problem> {
    if req.uri().query().is_some() || req.headers().contains_key(header::ORIGIN) {
        return Err(Problem::invalid());
    }
    let token = presented(req.headers())?.to_owned();
    let (route, _) = gateway.authorize(&token, &project).await?;
    let id = request_id(req.headers())?.to_owned();
    let delivery = Delivery {
        project: &project,
        origin: &route.origin,
        slots: &route.slots,
        token: &token,
        cloud: &gateway.cloud,
        key: &gateway.key,
    };
    delivery
        .send(json_input(req).await?, &id, ReplyChannel::Api)
        .await
}

fn request_id(headers: &HeaderMap) -> Result<&str, Problem> {
    let mut keys = headers.get_all("idempotency-key").iter();
    keys.next()
        .filter(|_| keys.next().is_none())
        .and_then(|v| v.to_str().ok())
        .filter(|v| canonical_uuid(v))
        .ok_or(Problem::invalid())
}

async fn json_input<T: DeserializeOwned>(req: Request) -> Result<T, Problem> {
    let Json(input) = tokio::time::timeout(BODY_TIMEOUT, Json::<T>::from_request(req, &()))
        .await
        .map_err(|_| Problem(StatusCode::REQUEST_TIMEOUT, "request_timeout", None))?
        .map_err(|err| match err.status() {
            StatusCode::PAYLOAD_TOO_LARGE => {
                Problem(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", None)
            }
            StatusCode::UNSUPPORTED_MEDIA_TYPE => Problem(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                None,
            ),
            _ => Problem::invalid(),
        })?;
    Ok(input)
}

struct Delivery<'a> {
    project: &'a str,
    origin: &'a Url,
    token: &'a str,
    key: &'a SigningKey,
    cloud: &'a Cloud,
    slots: &'a Semaphore,
}

impl Delivery<'_> {
    async fn send(
        &self,
        input: Input,
        id: &str,
        channel: ReplyChannel,
    ) -> Result<Json<conversation::Output>, Problem> {
        let now = chrono::Utc::now().timestamp();
        let (request, turn) = input.prepare(self.project, id, self.key, now)?;
        let _slot = self.slots.try_acquire().map_err(|_| Problem::limited(1))?;
        let visitor = if matches!(channel, ReplyChannel::Ui) {
            request.end_user_id.as_deref()
        } else {
            None
        };
        self.cloud
            .reserve(self.project, &turn, now, visitor)
            .await?;
        usage::record(self.project, channel, &turn.request)
            .map_err(|_| Problem::unavailable("usage"))?;
        let result = self
            .cloud
            .reply(self.origin, self.project, self.token, &request)
            .await?;
        conversation::finish(request, result, self.project, self.key, now).map(Json)
    }
}

fn router(gateway: Gateway) -> Router {
    use tower_http::set_header::SetResponseHeaderLayer;
    Router::new()
        .route("/v1/projects/{project_id}/reply", post(reply))
        .route("/v1/projects/{project_id}/chat-theme", get(theme))
        .fallback(|| async { Problem(StatusCode::NOT_FOUND, "not_found", None) })
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .with_state(Arc::new(gateway))
}

/// Serves the public reply API using the configured Cloud Run routes and registry credential.
///
/// # Errors
/// Returns an error if configuration, listener startup or serving fails.
pub async fn serve() -> Result<()> {
    tracing_subscriber::fmt().with_target(false).init();
    let routes = routes(&setting("PUBLIC_API_ROUTES")?)?;
    let key = SigningKey::from_secret(&setting("PUBLIC_API_CONVERSATION_KEY")?)
        .map_err(|_| anyhow::anyhow!("invalid conversation key: insufficient key material"))?;
    let registry_token = setting("PUBLIC_API_REGISTRY_TOKEN")?;
    ensure!(
        !registry_token.trim().is_empty(),
        "invalid registry credential: empty"
    );
    let registry = AgentRegistry::read_only(VegapunkClient::connect_lazy_with_limits(
        &setting("VEGAPUNK_ENDPOINT")?,
        &registry_token,
        GrpcLimits {
            timeout_secs: 4,
            ..Default::default()
        },
    )?);
    let cloud = Cloud::new(&setting("PUBLIC_API_QUOTA_BUCKET")?)?;
    let app = router(Gateway {
        registry,
        key,
        routes,
        cloud,
    });
    listen(app).await
}

fn setting(name: &str) -> Result<String> {
    env::var(name).with_context(|| format!("invalid setting \"{name}\": missing"))
}

async fn listen(app: Router) -> Result<()> {
    let port: u16 = setting("PORT")?.parse().context("invalid port")?;
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    axum::serve(listener, app)
        .await
        .context("failed to serve public reply API")
}

pub use chat::serve_chat;

#[cfg(test)]
mod tests;
