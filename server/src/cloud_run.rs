use std::time::Duration;

use anyhow::{ensure, Context, Result};
use reqwest::{header::HeaderValue, redirect, Client, RequestBuilder, Response, StatusCode};
use url::Url;

pub(crate) const METADATA: &str =
    "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/";
const METADATA_HEADER: &str = "metadata-flavor";
const TOKEN_LIMIT: usize = 16 * 1024;
const DEPENDENCY_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn http_client() -> Result<Client> {
    Client::builder()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(DEPENDENCY_TIMEOUT)
        .timeout(DEPENDENCY_TIMEOUT)
        .build()
        .context("failed to configure HTTP client")
}

pub(crate) fn is_cloud_run_https_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url
            .host_str()
            .is_some_and(|host| host.ends_with(".run.app"))
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

pub(crate) async fn read_bounded(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        response
            .content_length()
            .is_none_or(|bytes| bytes <= limit as u64),
        "invalid response: size limit exceeded"
    );
    let mut result = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= limit - result.len(),
            "invalid response: size limit exceeded"
        );
        result.extend_from_slice(&chunk);
    }
    Ok(result)
}

pub(crate) async fn metadata_bytes(request: RequestBuilder) -> Result<Vec<u8>> {
    let response = request.header(METADATA_HEADER, "Google").send().await?;
    ensure!(
        response.status() == StatusCode::OK
            && response
                .headers()
                .get(METADATA_HEADER)
                .and_then(|v| v.to_str().ok())
                == Some("Google"),
        "invalid metadata response: expected Google metadata"
    );
    read_bounded(response, TOKEN_LIMIT).await
}

pub(crate) async fn authenticated_post(
    client: &Client,
    metadata: &Url,
    target: Url,
) -> Result<RequestBuilder> {
    let url = metadata.join("identity")?;
    let audience = target.origin().ascii_serialization();
    let bytes = metadata_bytes(client.get(url).query(&[("audience", &audience)])).await?;
    let id = std::str::from_utf8(&bytes)?;
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_graphic()),
        "invalid metadata response: invalid identity token"
    );
    let mut authorization = HeaderValue::from_str(&format!("Bearer {id}"))?;
    authorization.set_sensitive(true);
    Ok(client
        .post(target)
        .header("X-Serverless-Authorization", authorization))
}

/// Sends authenticated requests to a configured Cloud Run reply endpoint.
pub struct CloudRunReply {
    client: Client,
    metadata: Url,
    target: Url,
}

impl CloudRunReply {
    /// Configures a private Cloud Run reply endpoint.
    ///
    /// # Errors
    /// Returns an error if the target is not a Cloud Run HTTPS reply URL or the client cannot start.
    pub fn new(target: &str) -> Result<Self> {
        let url = Url::parse(target).context("invalid Cloud Run reply URL")?;
        let project = url
            .path()
            .strip_prefix('/')
            .and_then(|path| path.strip_suffix("/api/reply"));
        ensure!(
            is_cloud_run_https_url(&url)
                && target == format!("{}{}", url.origin().ascii_serialization(), url.path())
                && project.is_some_and(|id| !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')),
            "invalid Cloud Run reply URL: expected an HTTPS project reply endpoint"
        );
        Ok(Self {
            client: http_client()?,
            metadata: Url::parse(METADATA)?,
            target: url,
        })
    }

    /// Creates a POST request carrying a Google identity token for this endpoint.
    ///
    /// # Errors
    /// Returns an error if the metadata service cannot provide an identity token.
    pub async fn post(&self) -> Result<RequestBuilder> {
        authenticated_post(&self.client, &self.metadata, self.target.clone()).await
    }
}

#[cfg(test)]
mod tests;
