use anyhow::{bail, ensure, Context, Result};

use super::registration::{LegacyAgent, LEGACY_AGENTS};
use super::token::ExistingReplyKey;
use super::{Agent, AgentRegistry, OwnerRole, OwnerUser};

pub(super) const INITIAL_OPERATOR_USER_ID: &str = "1";

/// Change that a bootstrap run or an owner registration made to one registry record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapChange {
    /// The record was created.
    Created,
    /// The existing agent had no reply API key and the given key was bound to it.
    KeyBound,
    /// The existing owner had no Google login and the given subject was bound to it.
    LoginBound,
    /// The record was already registered as requested and was left as it is.
    Unchanged,
}

impl BootstrapChange {
    /// Returns the name printed in the registration report.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::KeyBound => "key_bound",
            Self::LoginBound => "login_bound",
            Self::Unchanged => "unchanged",
        }
    }
}

/// Existing agent after a bootstrap run.
#[derive(Debug)]
pub struct BootstrappedAgent {
    /// The registered agent.
    pub agent: Agent,
    /// Change made to the agent.
    pub change: BootstrapChange,
}

/// Result of registering the operator and the existing agents.
#[derive(Debug)]
pub struct ExistingAgentsBootstrap {
    /// The operator who owns the agents created by the run.
    pub operator: OwnerUser,
    /// Change made to the operator.
    pub operator_change: BootstrapChange,
    /// The existing agents, `urtect` first and then `homesec`.
    pub agents: Vec<BootstrappedAgent>,
}

impl AgentRegistry {
    /// Registers the operator and the existing `urtect` and `homesec` agents with their
    /// current reply API keys.
    ///
    /// An existing operator, owner, agent and registered key are kept as they are, so a run
    /// that stopped part way can be repeated. A new operator is created without a Google actor
    /// id, and [`AgentRegistry::register_owner`] binds one later.
    ///
    /// # Errors
    /// Returns an error before writing anything for the failing agent when both keys are the
    /// same, a key is registered to another agent, an agent already holds a different key, an
    /// existing record contradicts the agent definition or its owner and support link, or the
    /// registry cannot be read or written.
    pub async fn bootstrap_existing_agents(
        &self,
        urtect_key: &ExistingReplyKey,
        homesec_key: &ExistingReplyKey,
    ) -> Result<ExistingAgentsBootstrap> {
        ensure!(
            urtect_key.hash() != homesec_key.hash(),
            "invalid reply API keys: urtect and homesec must not share a key"
        );
        let (operator, operator_change) = self.bootstrap_operator().await?;
        let mut agents = Vec::with_capacity(LEGACY_AGENTS.len());
        for (legacy, key) in LEGACY_AGENTS.iter().zip([urtect_key, homesec_key]) {
            agents.push(self.bootstrap_legacy_agent(legacy, &operator, key).await?);
        }
        Ok(ExistingAgentsBootstrap {
            operator,
            operator_change,
            agents,
        })
    }

    async fn bootstrap_operator(&self) -> Result<(OwnerUser, BootstrapChange)> {
        if let Some(operator) = self.find_operator().await? {
            return Ok((operator, BootstrapChange::Unchanged));
        }
        if let Some(owner) = self
            .find_owner_by("user_id", INITIAL_OPERATOR_USER_ID)
            .await?
        {
            ensure!(
                owner.role == OwnerRole::Operator,
                "invalid initial user id: already assigned"
            );
            return Ok((owner, BootstrapChange::Unchanged));
        }
        let operator = OwnerUser {
            user_id: INITIAL_OPERATOR_USER_ID.to_owned(),
            google_actor_id: None,
            role: OwnerRole::Operator,
            display_name: None,
        };
        self.write_node(operator.to_node()).await?;
        Ok((operator, BootstrapChange::Created))
    }

    async fn bootstrap_legacy_agent(
        &self,
        legacy: &LegacyAgent,
        operator: &OwnerUser,
        key: &ExistingReplyKey,
    ) -> Result<BootstrappedAgent> {
        let project_id = legacy.project_id;
        if let Some(holder) = self.find_agent_by("token_hash", key.hash()).await? {
            ensure!(
                holder.project_id == project_id,
                "invalid reply API key for {project_id}: already registered to another agent"
            );
        }
        let Some(mut agent) = self.load_agent(project_id).await? else {
            let new = legacy.to_agent(operator.user_id.clone(), Some(key.hash().to_owned()));
            return Ok(BootstrappedAgent {
                agent: self.register_agent(new).await?,
                change: BootstrapChange::Created,
            });
        };
        self.ensure_consistent_legacy_agent(legacy, &agent).await?;
        let change = match agent.token_hash.as_deref() {
            Some(hash) if hash == key.hash() => BootstrapChange::Unchanged,
            Some(_) => bail!(
                "invalid reply API key for {project_id}: differs from the registered key, which \
                 may have been reissued; the registry is left unchanged"
            ),
            None => {
                agent.token_hash = Some(key.hash().to_owned());
                self.write_node(agent.to_node()).await?;
                BootstrapChange::KeyBound
            }
        };
        Ok(BootstrappedAgent { agent, change })
    }

    async fn ensure_consistent_legacy_agent(
        &self,
        legacy: &LegacyAgent,
        agent: &Agent,
    ) -> Result<()> {
        let project_id = legacy.project_id;
        ensure!(
            legacy.is_defined_as(agent),
            "invalid agent record for {project_id}: does not match the existing agent definition"
        );
        self.find_owner_by("user_id", &agent.owner_user_id)
            .await?
            .with_context(|| {
                format!("invalid agent record for {project_id}: owner not registered")
            })?;
        if let Some(support_project_id) = agent.support_project_id.as_deref() {
            let support = self
                .load_agent(support_project_id)
                .await?
                .with_context(|| {
                    format!("invalid agent record for {project_id}: support agent not registered")
                })?;
            ensure!(
                agent.may_delegate_to(&support),
                "invalid agent record for {project_id}: support link is not to a CS Support \
                 agent of the same owner"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
