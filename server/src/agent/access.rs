use std::path::Path;
use std::sync::Arc;

use anyhow::{ensure, Context, Result};

use super::registration::LEGACY_AGENTS;
use super::AgentRegistry;
use crate::config::AppConfig;
use crate::harness::knowledge::KnowledgeStore;
use crate::vegapunk::VegapunkClient;

/// Environment variable holding the read-only vegapunk credential for access checks.
pub const ACCESS_TOKEN_ENV: &str = "CS_SUPPORT_ACCESS_VEGAPUNK_BEARER_TOKEN";
/// Environment variable naming the file that holds the credential of [`ACCESS_TOKEN_ENV`].
pub const ACCESS_TOKEN_FILE_ENV: &str = "CS_SUPPORT_ACCESS_VEGAPUNK_BEARER_TOKEN_FILE";

/// Vegapunk clients of a running service, one for business data and one for access checks.
///
/// Access checks read the agent registry (`cs-support-agents`) and the Google actor grants
/// (`cs-support-access`) only through the access client, which is opened read-only.
pub struct RuntimeClients {
    /// Client for the business data in the configured project schemas.
    pub business: VegapunkClient,
    access: VegapunkClient,
}

impl RuntimeClients {
    /// Opens the business client with `business_token` and the access client with
    /// `access_token`.
    ///
    /// Without `access_token`, access checks share the business client only when every
    /// configured project is one of the existing agents (`urtect`, `homesec`).
    ///
    /// # Errors
    /// Returns an error when `access_token` is absent for a service of another agent, when it
    /// is the business credential of such a service, or when a client cannot be configured.
    pub fn connect(
        config: &AppConfig,
        business_token: &str,
        access_token: Option<&str>,
    ) -> Result<Self> {
        let business =
            connect_client(config, business_token).context("configure vegapunk client")?;
        let shared_allowed = serves_only_existing_agents(config);
        let access = match access_token {
            Some(token) => {
                ensure!(
                    shared_allowed || token != business_token,
                    "invalid {ACCESS_TOKEN_ENV}: the business credential of a new agent must \
                     not be used for access checks"
                );
                connect_client(config, token).context("configure vegapunk access client")?
            }
            None => {
                ensure!(
                    shared_allowed,
                    "invalid access credential: set {ACCESS_TOKEN_ENV} or {ACCESS_TOKEN_FILE_ENV} \
                     to a read-only credential for the agent registry and the Google actor \
                     grants; only urtect and homesec may share the business credential"
                );
                business.clone()
            }
        };
        Ok(Self { business, access })
    }

    /// Returns the read-only agent registry used to authorize reply API requests.
    pub fn agent_registry(&self) -> AgentRegistry {
        AgentRegistry::read_only(self.access.clone())
    }

    /// Returns the store used to look up the Google actor grants of protected routes.
    pub fn actor_grants(&self) -> KnowledgeStore {
        KnowledgeStore::new(Arc::new(self.access.clone()))
    }
}

/// Reads the access credential from `direct` or, when it is absent, from `file`.
///
/// # Errors
/// Returns an error when the given value or file content is blank or the file cannot be read.
pub fn read_access_token(direct: Option<&str>, file: Option<&Path>) -> Result<Option<String>> {
    let token = match (direct, file) {
        (Some(token), _) => token.to_owned(),
        (None, Some(path)) => std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {ACCESS_TOKEN_FILE_ENV}"))?,
        (None, None) => return Ok(None),
    };
    let token = token.trim();
    ensure!(
        !token.is_empty(),
        "invalid access credential: blank {ACCESS_TOKEN_ENV} or {ACCESS_TOKEN_FILE_ENV}"
    );
    Ok(Some(token.to_owned()))
}

fn connect_client(config: &AppConfig, token: &str) -> Result<VegapunkClient> {
    VegapunkClient::connect_lazy_with_limits(&config.vegapunk_endpoint, token, config.grpc_limits())
}

fn is_existing_schema(project_id: &str, schema: &str) -> bool {
    LEGACY_AGENTS
        .iter()
        .any(|legacy| legacy.project_id == project_id && legacy.schema == schema)
}

fn serves_only_existing_agents(config: &AppConfig) -> bool {
    config
        .projects
        .iter()
        .all(|project| is_existing_schema(&project.project_id, &project.schema))
        && config.advisor.as_ref().is_none_or(|advisor| {
            LEGACY_AGENTS
                .iter()
                .any(|legacy| legacy.schema == advisor.support_schema)
        })
}

#[cfg(test)]
mod tests;
