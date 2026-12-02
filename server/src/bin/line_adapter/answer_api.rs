use std::env::VarError;
use std::time::Duration;

use anyhow::{bail, Result};
use cs_support_mcp::cloud_run::CloudRunReply;
use reqwest::{Client, RequestBuilder};

pub(super) const ANSWER_API_TIMEOUT: Duration = Duration::from_secs(50);

pub(super) fn project_id(target: &str) -> Option<String> {
    let url = url::Url::parse(target).ok()?;
    let id = url.path().strip_prefix('/')?.strip_suffix("/api/reply")?;
    (!id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| id.to_owned())
}

pub(super) enum AnswerApi {
    Agent(String),
    CloudRun(CloudRunReply),
}

impl AnswerApi {
    pub(super) fn new(target: String, iam: Result<String, VarError>) -> Result<Self> {
        match iam.as_deref() {
            Ok("true") => Ok(Self::CloudRun(CloudRunReply::new(&target)?)),
            Ok("false") | Err(VarError::NotPresent) => {
                super::validate_answer_api_url(&target)?;
                Ok(Self::Agent(target))
            }
            _ => bail!("invalid CS_ANSWER_API_CLOUD_RUN_IAM: expected true or false"),
        }
    }

    pub(super) async fn post(&self, client: &Client) -> Result<RequestBuilder> {
        match self {
            Self::Agent(target) => Ok(client.post(target)),
            Self::CloudRun(target) => Ok(target.post().await?.timeout(ANSWER_API_TIMEOUT)),
        }
    }
}

#[cfg(test)]
#[path = "answer_api/tests.rs"]
mod tests;
