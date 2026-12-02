use std::time::Duration;

use anyhow::{ensure, Result};
use axum::http::StatusCode;
use reqwest::Client;
use serde::Deserialize;
use url::Url;

use super::{conversation::UpstreamReply, Problem};
use crate::api::ReplyRequest;
use crate::cloud_run::{authenticated_post, http_client, metadata_bytes, read_bounded, METADATA};

const REPLY_LIMIT: usize = 128 * 1024;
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

impl Cloud {
    pub(super) fn new(bucket: &str) -> Result<Self> {
        ensure!(
            (3..=63).contains(&bucket.len())
                && bucket
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "invalid public API quota bucket"
        );
        Ok(Self {
            client: http_client()?,
            metadata: Url::parse(METADATA)?,
            storage: Url::parse(&format!("https://storage.googleapis.com/{bucket}/"))?,
        })
    }

    pub(super) async fn access(&self) -> Result<String, Problem> {
        let url = self
            .metadata
            .join("token")
            .map_err(|_| Problem::unavailable("metadata"))?;
        let bytes = metadata_bytes(self.client.get(url))
            .await
            .map_err(|_| Problem::unavailable("metadata"))?;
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
        let url = origin
            .join(&format!("{project}/api/reply"))
            .map_err(|_| Problem::unavailable("route"))?;
        let response = authenticated_post(&self.client, &self.metadata, url)
            .await
            .map_err(|_| Problem::unavailable("metadata"))?
            .bearer_auth(token)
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
                let bytes = read_bounded(response, REPLY_LIMIT)
                    .await
                    .map_err(|_| Problem::unavailable("reply"))?;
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
