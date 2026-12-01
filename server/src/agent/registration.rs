use std::path::Path;

use anyhow::{bail, ensure, Context, Result};

use super::token::AgentToken;
use super::{Agent, AgentKind, AgentRegistry, OwnerRole, OwnerUser, AGENT_TYPE};
use crate::harness::authn::google_actor_id;

const MAX_GOOGLE_SUB_LEN: usize = 255;
const MAX_DISPLAY_NAME_CHARS: usize = 100;

pub(super) struct LegacyAgent {
    pub(super) project_id: &'static str,
    pub(super) schema: &'static str,
    kind: AgentKind,
    support_project_id: Option<&'static str>,
    display_name: &'static str,
}

impl LegacyAgent {
    pub(super) fn to_agent(&self, owner_user_id: String, token_hash: Option<String>) -> Agent {
        Agent {
            project_id: self.project_id.to_owned(),
            owner_user_id,
            schema: self.schema.to_owned(),
            kind: self.kind,
            support_project_id: self.support_project_id.map(str::to_owned),
            display_name: self.display_name.to_owned(),
            token_hash,
        }
    }

    pub(super) fn is_defined_as(&self, agent: &Agent) -> bool {
        agent.project_id == self.project_id
            && agent.schema == self.schema
            && agent.kind == self.kind
            && agent.support_project_id.as_deref() == self.support_project_id
    }
}

pub(super) const LEGACY_AGENTS: [LegacyAgent; 2] = [
    LegacyAgent {
        project_id: "urtect",
        schema: "urtect",
        kind: AgentKind::CsSupport,
        support_project_id: None,
        display_name: "CS Support",
    },
    LegacyAgent {
        project_id: "homesec",
        schema: "homesec",
        kind: AgentKind::Advisor,
        support_project_id: Some("urtect"),
        display_name: "Homesec Advisor",
    },
];

/// Request to create a new agent; the server issues its project id.
#[derive(Debug, Clone)]
pub struct NewAgent {
    /// User id of an existing owner.
    pub owner_user_id: String,
    /// Kind of the window.
    pub kind: AgentKind,
    /// Display name of the window.
    pub display_name: String,
    /// Project id of a CS Support agent of the same owner, required for an advisor.
    pub support_project_id: Option<String>,
}

pub(super) fn validate_google_sub(google_sub: &str) -> Result<()> {
    ensure!(
        !google_sub.is_empty()
            && google_sub.len() <= MAX_GOOGLE_SUB_LEN
            && google_sub.bytes().all(|b| b.is_ascii_digit()),
        "invalid google sub: expected the numeric subject of a verified Google account"
    );
    Ok(())
}

pub(super) fn validate_display_name(display_name: &str) -> Result<()> {
    ensure!(
        display_name.chars().count() <= MAX_DISPLAY_NAME_CHARS,
        "invalid display name: longer than {MAX_DISPLAY_NAME_CHARS} characters"
    );
    Ok(())
}

impl AgentRegistry {
    /// Registers an owner user identified by a verified Google subject.
    ///
    /// For an operator registration, an operator registered without a Google actor id keeps its
    /// user id and is bound to the subject instead of a new owner being created.
    ///
    /// # Errors
    /// Returns an error when the subject is malformed or already registered, when an operator
    /// with a Google actor id already exists for an operator registration, or when the registry
    /// cannot be written.
    pub async fn register_owner(&self, google_sub: &str, role: OwnerRole) -> Result<OwnerUser> {
        validate_google_sub(google_sub)?;
        let actor_id = google_actor_id(google_sub);
        ensure!(
            self.find_owner_by("google_actor_id", &actor_id)
                .await?
                .is_none(),
            "invalid google sub: already registered as an owner"
        );
        if role == OwnerRole::Operator {
            if let Some(mut operator) = self.find_operator().await? {
                ensure!(
                    operator.google_actor_id.is_none(),
                    "invalid owner role: an operator is already registered"
                );
                operator.google_actor_id = Some(actor_id);
                self.write_node(operator.to_node()).await?;
                return Ok(operator);
            }
        }
        let owner = OwnerUser {
            user_id: uuid::Uuid::new_v4().to_string(),
            google_actor_id: Some(actor_id),
            role,
            display_name: None,
        };
        ensure!(
            self.find_owner_by("user_id", &owner.user_id)
                .await?
                .is_none(),
            "invalid user id: already issued"
        );
        self.write_node(owner.to_node()).await?;
        Ok(owner)
    }

    /// Creates an agent with a server-issued UUID v4 project id.
    ///
    /// When the owner already has an agent with the same display name, kind and support link,
    /// that agent is returned unchanged, so a repeated request creates no second agent.
    ///
    /// # Errors
    /// Returns an error when the owner is unknown, the display name is invalid or already used
    /// by another kind of agent of the owner, the advisor link is not to a CS Support agent of
    /// the same owner, or the registry cannot be read or written.
    pub async fn create_agent(&self, new: NewAgent) -> Result<Agent> {
        let display_name = new.display_name.trim().to_owned();
        if let Some(existing) = self
            .find_unique_where(
                AGENT_TYPE,
                &[
                    ("owner_user_id", &new.owner_user_id),
                    ("display_name", &display_name),
                ],
            )
            .await?
        {
            let existing = Agent::from_node(&existing)?;
            ensure!(
                existing.kind == new.kind && existing.support_project_id == new.support_project_id,
                "invalid display name: already used by another agent of the owner"
            );
            return Ok(existing);
        }
        let project_id = uuid::Uuid::new_v4();
        let agent = Agent {
            project_id: project_id.to_string(),
            owner_user_id: new.owner_user_id,
            schema: format!("agent-{project_id}"),
            kind: new.kind,
            support_project_id: new.support_project_id,
            display_name,
            token_hash: None,
        };
        self.register_agent(agent).await
    }

    /// Imports one of the legacy agents (`urtect` or `homesec`) as owned by the operator.
    ///
    /// # Errors
    /// Returns an error when the project id is not a legacy agent, no operator is registered,
    /// the agent or its schema is already registered, the advisor's CS Support agent has not
    /// been imported, or the registry cannot be read or written.
    pub async fn import_legacy_agent(&self, project_id: &str) -> Result<Agent> {
        let Some(legacy) = LEGACY_AGENTS.iter().find(|l| l.project_id == project_id) else {
            bail!("unsupported legacy project id: {project_id}");
        };
        let operator = self
            .find_operator()
            .await?
            .context("invalid owner role: no operator is registered")?;
        self.register_agent(legacy.to_agent(operator.user_id, None))
            .await
    }

    /// Issues a new reply API token for `project_id`, revoking the previous one.
    ///
    /// The token stays in the new owner-only file if the registry write is not acknowledged.
    ///
    /// # Errors
    /// Returns an error when no agent is registered for `project_id`, the file already exists
    /// or cannot be written, or the registry cannot be read or written.
    pub async fn issue_token_to_file(&self, project_id: &str, token_file: &Path) -> Result<Agent> {
        let mut agent = self
            .load_agent(project_id)
            .await?
            .context("invalid project id: no agent is registered")?;
        let token = AgentToken::generate()?;
        token.write_to_new_file(token_file)?;
        agent.token_hash = Some(token.hash());
        self.write_node(agent.to_node()).await.with_context(|| {
            format!(
                "failed to confirm token registration: keep {} and check the token before retrying",
                token_file.display()
            )
        })?;
        Ok(agent)
    }

    pub(super) async fn find_operator(&self) -> Result<Option<OwnerUser>> {
        self.find_owner_by("role", OwnerRole::Operator.as_str())
            .await
    }

    pub(super) async fn register_agent(&self, agent: Agent) -> Result<Agent> {
        agent.ensure_well_formed()?;
        validate_display_name(&agent.display_name)?;
        self.find_owner_by("user_id", &agent.owner_user_id)
            .await?
            .context("invalid owner user id: not registered")?;
        ensure!(
            self.load_agent(&agent.project_id).await?.is_none(),
            "invalid project id: already registered"
        );
        ensure!(
            self.find_agent_by("schema", &agent.schema).await?.is_none(),
            "invalid schema: already assigned to another agent"
        );
        if let Some(support_project_id) = agent.support_project_id.as_deref() {
            let support = self
                .load_agent(support_project_id)
                .await?
                .context("invalid support project id: not registered")?;
            ensure!(
                agent.may_delegate_to(&support),
                "invalid support project id: not a CS Support agent of the same owner"
            );
        }
        self.write_node(agent.to_node()).await?;
        Ok(agent)
    }
}
