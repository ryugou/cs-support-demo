use std::time::Duration;

use anyhow::{ensure, Context, Result};
use axum::http::{HeaderValue, StatusCode};
use reqwest::{redirect, Client, RequestBuilder, Response};
use serde::Deserialize;
use url::Url;

use super::{conversation::UpstreamReply, Problem};
use crate::api::ReplyRequest;

const METADATA: &str =
    "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/";
const METADATA_HEADER: &str = "metadata-flavor";
const TOKEN_LIMIT: usize = 16 * 1024;
const REPLY_LIMIT: usize = 128 * 1024;
const DEPENDENCY_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(90);

pub(super) struct Cloud {
    pub(super) client: Client,
    metadata: Url,
    pub(super) storage: Url,
}

#[derive(Deserialize)]
struct AccessToken {
    access_token: String,
    token_type: String,
}

pub(super) async fn bounded(
    mut response: Response,
    limit: usize,
    operation: &'static str,
) -> Result<Vec<u8>, Problem> {
    if response
        .content_length()
        .is_some_and(|bytes| bytes > limit as u64)
    {
        return Err(Problem::unavailable(operation));
    }
    let mut result = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Problem::unavailable(operation))?
    {
        if chunk.len() > limit - result.len() {
            return Err(Problem::unavailable(operation));
        }
        result.extend_from_slice(&chunk);
    }
    Ok(result)
}

impl Cloud {
    pub(super) fn new(bucket: &str) -> Result<Self> {
        ensure!(
            (3..=63).contains(&bucket.len())
                && bucket
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "invalid public API quota bucket"
        );
        let client = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(DEPENDENCY_TIMEOUT)
            .timeout(DEPENDENCY_TIMEOUT)
            .build()
            .context("failed to configure HTTP client")?;
        Ok(Self {
            client,
            metadata: Url::parse(METADATA)?,
            storage: Url::parse(&format!("https://storage.googleapis.com/{bucket}/"))?,
        })
    }

    async fn metadata(&self, request: RequestBuilder) -> Result<Vec<u8>, Problem> {
        let response = request
            .header(METADATA_HEADER, "Google")
            .send()
            .await
            .map_err(|_| Problem::unavailable("metadata"))?;
        if response.status() != StatusCode::OK
            || response
                .headers()
                .get(METADATA_HEADER)
                .and_then(|v| v.to_str().ok())
                != Some("Google")
        {
            return Err(Problem::unavailable("metadata"));
        }
        bounded(response, TOKEN_LIMIT, "metadata").await
    }

    pub(super) async fn access(&self) -> Result<String, Problem> {
        let url = self
            .metadata
            .join("token")
            .map_err(|_| Problem::unavailable("metadata"))?;
        let bytes = self.metadata(self.client.get(url)).await?;
        let token: AccessToken =
            serde_json::from_slice(&bytes).map_err(|_| Problem::unavailable("metadata"))?;
        if !token.token_type.eq_ignore_ascii_case("Bearer") || token.access_token.is_empty() {
            return Err(Problem::unavailable("metadata"));
        }
        Ok(token.access_token)
    }

    pub(super) async fn reply(
        &self,
        origin: &Url,
        project: &str,
        token: &str,
        request: &ReplyRequest,
    ) -> Result<UpstreamReply, Problem> {
        let url = self
            .metadata
            .join("identity")
            .map_err(|_| Problem::unavailable("metadata"))?;
        let audience = origin.origin().ascii_serialization();
        let id = self
            .metadata(self.client.get(url).query(&[("audience", &audience)]))
            .await?;
        let id = std::str::from_utf8(&id).map_err(|_| Problem::unavailable("metadata"))?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Problem::unavailable("metadata"));
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {id}"))
            .map_err(|_| Problem::unavailable("metadata"))?;
        authorization.set_sensitive(true);
        let url = origin
            .join(&format!("{project}/api/reply"))
            .map_err(|_| Problem::unavailable("route"))?;
        let response = self
            .client
            .post(url)
            .bearer_auth(token)
            .header("X-Serverless-Authorization", authorization)
            .json(request)
            .timeout(REPLY_TIMEOUT)
            .send()
            .await
            .map_err(|err| {
                if err.is_timeout() {
                    Problem(StatusCode::GATEWAY_TIMEOUT, "upstream_timeout", None)
                } else {
                    Problem::unavailable("reply")
                }
            })?;
        match response.status() {
            StatusCode::OK => {
                let bytes = bounded(response, REPLY_LIMIT, "reply").await?;
                serde_json::from_slice(&bytes)
                    .map_err(|_| Problem(StatusCode::BAD_GATEWAY, "upstream_error", None))
            }
            StatusCode::UNAUTHORIZED => {
                Err(Problem(StatusCode::UNAUTHORIZED, "unauthorized", None))
            }
            StatusCode::FORBIDDEN => Err(Problem(StatusCode::FORBIDDEN, "forbidden", None)),
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => {
                Err(Problem::unavailable("reply"))
            }
            _ => Err(Problem(StatusCode::BAD_GATEWAY, "upstream_error", None)),
        }
    }

    #[cfg(test)]
    pub(super) fn test_client(base: &str) -> Self {
        let mut cloud = Self::new("quota-test").unwrap();
        let base = Url::parse(base).unwrap();
        cloud.metadata = base.join("metadata/").unwrap();
        cloud.storage = base.join("quota/").unwrap();
        cloud
    }
}
