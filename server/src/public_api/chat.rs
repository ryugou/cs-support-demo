use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Semaphore};
use tower_http::set_header::SetResponseHeaderLayer;
use url::Url;
use uuid::Uuid;

use super::cloud::Cloud;
use super::conversation::{continuation, Input, Output, CONTINUATION_LIFETIME};
use super::{
    canonical_uuid, json_input, listen, request_id, setting, Delivery, Problem, BODY_LIMIT,
    REPLY_CONCURRENCY,
};
use crate::agent::{ChatTheme, ExistingReplyKey};
use crate::cloud_run::{is_cloud_run_https_url, read_bounded};
use crate::oauth::signing::SigningKey;
use crate::usage::ReplyChannel;

const COOKIE: &str = "__Host-chat";
const THEME_TTL: Duration = Duration::from_secs(60);
const THEME_BYTES: usize = 8 * 1024;
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' https:; connect-src 'self'; frame-ancestors 'none'; frame-src 'none'; form-action 'none'; base-uri 'none'";

struct Chat {
    project: String,
    origin: String,
    backend: Url,
    theme_url: Url,
    theme: Mutex<Option<(Instant, ChatTheme)>>,
    token: String,
    key: SigningKey,
    cloud: Cloud,
    slots: Semaphore,
}

#[derive(Serialize, Deserialize)]
struct Session {
    project: String,
    visitor: String,
    expires_at: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    message: String,
    #[serde(default, deserialize_with = "continuation")]
    conversation_token: Option<String>,
}

fn origin(value: &str) -> Result<Url> {
    let url = Url::parse(value).context("invalid chat origin")?;
    ensure!(
        is_cloud_run_https_url(&url) && url.origin().ascii_serialization() == value,
        "invalid chat origin: expected a Cloud Run HTTPS origin"
    );
    Ok(url)
}

impl Chat {
    fn load() -> Result<Self> {
        let project = setting("CS_SUPPORT_PROJECT_ID")?;
        ensure!(
            matches!(project.as_str(), "urtect" | "homesec") || canonical_uuid(&project),
            "invalid chat project"
        );
        let token = setting("CS_ANSWER_API_KEY")?;
        ExistingReplyKey::from_secret(&token)?;
        let theme_url = origin(&setting("PUBLIC_API_ORIGIN")?)?
            .join(&format!("v1/projects/{project}/chat-theme"))?;
        Ok(Self {
            project,
            origin: origin(&setting("CHAT_ORIGIN")?)?
                .origin()
                .ascii_serialization(),
            backend: origin(&setting("CHAT_REPLY_ORIGIN")?)?,
            theme_url,
            theme: Mutex::new(None),
            token: token.trim().to_owned(),
            key: SigningKey::from_secret(&setting("CHAT_SESSION_KEY")?)
                .map_err(|_| anyhow::anyhow!("invalid chat session key"))?,
            cloud: Cloud::new(&setting("PUBLIC_API_QUOTA_BUCKET")?)?,
            slots: Semaphore::new(REPLY_CONCURRENCY),
        })
    }

    fn session(&self, headers: &HeaderMap, now: i64) -> Option<Session> {
        let mut cookies = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|p| p.trim().split_once('='))
            .filter(|(name, _)| *name == COOKIE);
        let (_, value) = cookies.next()?;
        if cookies.next().is_some() || value.len() > 1024 {
            return None;
        }
        let session: Session = self.key.open(value).ok()?;
        (self.project == session.project
            && session.expires_at > now
            && canonical_uuid(&session.visitor))
        .then_some(session)
    }

    async fn appearance(&self) -> Result<ChatTheme, Problem> {
        let mut cached = self.theme.lock().await;
        if let Some((at, theme)) = cached.as_ref() {
            if at.elapsed() < THEME_TTL {
                return Ok(theme.clone());
            }
        }
        let res = self
            .cloud
            .client
            .get(self.theme_url.clone())
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|_| Problem::unavailable("theme"))?;
        if res.status() != StatusCode::OK {
            return Err(Problem::unavailable("theme"));
        }
        let data = read_bounded(res, THEME_BYTES)
            .await
            .map_err(|_| Problem::unavailable("theme"))?;
        let theme: ChatTheme =
            serde_json::from_slice(&data).map_err(|_| Problem::unavailable("theme"))?;
        *cached = Some((Instant::now(), theme.clone()));
        Ok(theme)
    }
}

async fn session(State(chat): State<Arc<Chat>>, headers: HeaderMap) -> Result<Response, Problem> {
    let now = chrono::Utc::now().timestamp();
    let mut response = Json(chat.appearance().await?).into_response();
    if chat.session(&headers, now).is_none() {
        let session = Session {
            project: chat.project.clone(),
            visitor: Uuid::new_v4().to_string(),
            expires_at: now
                .checked_add(CONTINUATION_LIFETIME)
                .ok_or_else(|| Problem::unavailable("clock"))?,
        };
        let sealed = chat
            .key
            .seal(&session)
            .map_err(|_| Problem::unavailable("session"))?;
        let cookie = format!("{COOKIE}={sealed}; Max-Age={CONTINUATION_LIFETIME}; Path=/; HttpOnly; Secure; SameSite=Strict");
        response.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).map_err(|_| Problem::unavailable("session"))?,
        );
    }
    Ok(response)
}

async fn message(State(chat): State<Arc<Chat>>, req: Request) -> Result<Json<Output>, Problem> {
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    if req.uri().query().is_some()
        || origins.next().and_then(|v| v.to_str().ok()) != Some(chat.origin.as_str())
        || origins.next().is_some()
    {
        return Err(Problem(StatusCode::FORBIDDEN, "forbidden_origin", None));
    }
    let id = request_id(req.headers())?.to_owned();
    let session = chat
        .session(req.headers(), chrono::Utc::now().timestamp())
        .ok_or(Problem(StatusCode::UNAUTHORIZED, "invalid_session", None))?;
    let msg: Message = json_input(req).await?;
    let input = Input {
        message: msg.message,
        end_user_id: session.visitor,
        conversation_token: msg.conversation_token,
    };
    let delivery = Delivery {
        project: &chat.project,
        origin: &chat.backend,
        token: &chat.token,
        key: &chat.key,
        cloud: &chat.cloud,
        slots: &chat.slots,
    };
    delivery.send(input, &id, ReplyChannel::Ui).await
}

async fn home(State(chat): State<Arc<Chat>>, headers: HeaderMap) -> Response {
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        if host.ends_with(".run.app") && Some(host) != chat.origin.strip_prefix("https://") {
            return Redirect::temporary(&chat.origin).into_response();
        }
    }
    Html(include_str!("chat/assets/index.html")).into_response()
}

fn router(chat: Chat) -> Router {
    Router::new()
        .route("/", get(home))
        .route(
            "/chat.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("chat/assets/chat.css"),
                )
            }),
        )
        .route(
            "/chat.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("chat/assets/chat.js"),
                )
            }),
        )
        .route("/session", get(session))
        .route("/messages", post(message))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .with_state(Arc::new(chat))
}

/// Serves one agent's public chat using its isolated service identity and credentials.
///
/// # Errors
/// Returns an error when configuration is invalid or the service cannot start.
pub async fn serve_chat() -> Result<()> {
    tracing_subscriber::fmt().with_target(false).init();
    listen(router(Chat::load()?)).await
}

#[cfg(test)]
mod tests;
