use std::collections::HashMap;
use std::str::FromStr;

use anyhow::{bail, ensure, Context, Result};

use crate::harness::knowledge::harness_node_id;
use crate::model::GraphNode;
use crate::proto::graphrag::NodeResult;
use crate::vegapunk::VegapunkClient;

mod access;
mod bootstrap;
#[cfg(test)]
pub(crate) mod fixture;
mod owner;
mod registration;
#[cfg(test)]
mod tests;
mod theme;
mod token;

pub use access::{read_access_token, RuntimeClients, ACCESS_TOKEN_ENV, ACCESS_TOKEN_FILE_ENV};
pub use bootstrap::{BootstrapChange, BootstrappedAgent, ExistingAgentsBootstrap};
pub use registration::NewAgent;
pub use theme::ChatTheme;
pub use token::ExistingReplyKey;

/// Name of the vegapunk schema that stores owner users and agents.
pub const AGENT_SCHEMA: &str = "cs-support-agents";
const AGENT_TYPE: &str = "Agent";
const OWNER_TYPE: &str = "OwnerUser";
const DUPLICATE_CHECK_LIMIT: i32 = 2;

/// Kind of consultation window that an agent provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    /// Window served by the CS Support reply API.
    CsSupport,
    /// Window served by the advisor reply API, which delegates product support to a CS Support agent.
    Advisor,
}

impl AgentKind {
    /// Returns the name stored in the registry.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CsSupport => "cs_support",
            Self::Advisor => "advisor",
        }
    }
}

impl FromStr for AgentKind {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "cs_support" => Ok(Self::CsSupport),
            "advisor" => Ok(Self::Advisor),
            _ => bail!("unsupported agent kind: {value}"),
        }
    }
}

/// Role of an owner user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerRole {
    /// The service operator, who owns the legacy agents.
    Operator,
    /// A customer who owns agents handed over or created later.
    Customer,
}

impl OwnerRole {
    /// Returns the name stored in the registry.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Customer => "customer",
        }
    }
}

impl FromStr for OwnerRole {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "operator" => Ok(Self::Operator),
            "customer" => Ok(Self::Customer),
            _ => bail!("unsupported owner role: {value}"),
        }
    }
}

/// User who owns agents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerUser {
    /// Stable identifier of the owner.
    pub user_id: String,
    /// Google actor id (`google-sub:<sub>`) that identifies the owner, absent for an owner
    /// registered without a Google login until one is bound.
    pub google_actor_id: Option<String>,
    /// Role of the owner.
    pub role: OwnerRole,
    /// Display name given when the operator registered the owner in advance.
    pub display_name: Option<String>,
}

/// Registered agent and the project it serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    /// Project id used in the reply API path.
    pub project_id: String,
    /// User id of the owner.
    pub owner_user_id: String,
    /// Primary vegapunk schema of the agent.
    pub schema: String,
    /// Kind of the window.
    pub kind: AgentKind,
    /// Project id of the CS Support agent that an advisor delegates to.
    pub support_project_id: Option<String>,
    /// Display name of the window.
    pub display_name: String,
    token_hash: Option<String>,
}

/// Reason why a reply API request was not authorized.
#[derive(Debug)]
pub enum ReplyAuthError {
    /// The token is missing, malformed, unknown or revoked.
    Unauthorized,
    /// The token is valid but belongs to a different agent or link.
    Forbidden,
    /// The registry could not be read or holds an invalid record.
    Unavailable(anyhow::Error),
}

/// Registry of owner users and agents stored in vegapunk.
#[derive(Clone)]
pub struct AgentRegistry {
    client: VegapunkClient,
    writable: bool,
}

fn agent_node_id(project_id: &str) -> String {
    harness_node_id(AGENT_SCHEMA, AGENT_TYPE, project_id)
}

fn owner_node_id(user_id: &str) -> String {
    harness_node_id(AGENT_SCHEMA, OWNER_TYPE, user_id)
}

fn required_attribute<'a>(attributes: &'a HashMap<String, String>, key: &str) -> Result<&'a str> {
    attributes
        .get(key)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .with_context(|| format!("invalid registry attribute \"{key}\": missing"))
}

impl Agent {
    fn from_node(node: &NodeResult) -> Result<Self> {
        let attributes = &node.attributes;
        let project_id = required_attribute(attributes, "project_id")?;
        ensure!(
            node.node_type == AGENT_TYPE && node.node_id == agent_node_id(project_id),
            "invalid agent record: unexpected node id or type"
        );
        let token_hash = attributes.get("token_hash").cloned();
        ensure!(
            token_hash.as_deref().is_none_or(token::is_token_hash),
            "invalid agent record: malformed token hash"
        );
        let agent = Self {
            project_id: project_id.to_owned(),
            owner_user_id: required_attribute(attributes, "owner_user_id")?.to_owned(),
            schema: required_attribute(attributes, "schema")?.to_owned(),
            kind: required_attribute(attributes, "kind")?.parse()?,
            support_project_id: attributes.get("support_project_id").cloned(),
            display_name: required_attribute(attributes, "display_name")?.to_owned(),
            token_hash,
        };
        agent.ensure_well_formed()?;
        Ok(agent)
    }

    fn ensure_well_formed(&self) -> Result<()> {
        ensure!(
            !self.display_name.trim().is_empty(),
            "invalid display name: empty"
        );
        ensure!(
            (self.kind == AgentKind::Advisor) == self.support_project_id.is_some(),
            "invalid support project: an advisor needs exactly one and a CS Support agent none"
        );
        Ok(())
    }

    fn may_delegate_to(&self, support: &Self) -> bool {
        self.kind == AgentKind::Advisor
            && support.kind == AgentKind::CsSupport
            && self.owner_user_id == support.owner_user_id
            && self.support_project_id.as_deref() == Some(support.project_id.as_str())
    }

    fn to_node(&self) -> GraphNode {
        let mut attributes = vec![
            ("project_id".to_owned(), self.project_id.clone()),
            ("owner_user_id".to_owned(), self.owner_user_id.clone()),
            ("schema".to_owned(), self.schema.clone()),
            ("kind".to_owned(), self.kind.as_str().to_owned()),
            ("display_name".to_owned(), self.display_name.clone()),
        ];
        if let Some(support) = &self.support_project_id {
            attributes.push(("support_project_id".to_owned(), support.clone()));
        }
        if let Some(hash) = &self.token_hash {
            attributes.push(("token_hash".to_owned(), hash.clone()));
        }
        GraphNode {
            id: agent_node_id(&self.project_id),
            node_type: AGENT_TYPE.to_owned(),
            attributes,
        }
    }
}

impl OwnerUser {
    fn from_node(node: &NodeResult) -> Result<Self> {
        let attributes = &node.attributes;
        let user_id = required_attribute(attributes, "user_id")?;
        ensure!(
            node.node_type == OWNER_TYPE && node.node_id == owner_node_id(user_id),
            "invalid owner record: unexpected node id or type"
        );
        let google_actor_id = attributes.get("google_actor_id").cloned();
        ensure!(
            google_actor_id.as_deref().is_none_or(|id| !id.is_empty()),
            "invalid owner record: empty Google actor id"
        );
        let display_name = attributes.get("display_name").cloned();
        if let Some(name) = display_name.as_deref() {
            owner::validate_owner_display_name(name)
                .context("invalid owner record: malformed display name")?;
        }
        Ok(Self {
            user_id: user_id.to_owned(),
            google_actor_id,
            role: required_attribute(attributes, "role")?.parse()?,
            display_name,
        })
    }

    fn to_node(&self) -> GraphNode {
        let mut attributes = vec![
            ("user_id".to_owned(), self.user_id.clone()),
            ("role".to_owned(), self.role.as_str().to_owned()),
        ];
        if let Some(google_actor_id) = &self.google_actor_id {
            attributes.push(("google_actor_id".to_owned(), google_actor_id.clone()));
        }
        if let Some(display_name) = &self.display_name {
            attributes.push(("display_name".to_owned(), display_name.clone()));
        }
        GraphNode {
            id: owner_node_id(&self.user_id),
            node_type: OWNER_TYPE.to_owned(),
            attributes,
        }
    }
}

impl AgentRegistry {
    /// Creates a registry that reads and writes the agent schema through `client`.
    pub fn new(client: VegapunkClient) -> Self {
        Self {
            client,
            writable: true,
        }
    }

    /// Creates a registry that only reads the agent schema through `client`, for a running
    /// service that authorizes requests and never registers owners, agents or tokens.
    pub fn read_only(client: VegapunkClient) -> Self {
        Self {
            client,
            writable: false,
        }
    }

    /// Authorizes a reply API request for `project_id` with the presented bearer token.
    ///
    /// # Errors
    /// Returns [`ReplyAuthError::Unauthorized`] for a missing, malformed, unknown or revoked
    /// token, [`ReplyAuthError::Forbidden`] for a token of another agent, and
    /// [`ReplyAuthError::Unavailable`] when the registry cannot be read or is invalid.
    pub async fn authorize_reply(
        &self,
        presented: Option<&str>,
        project_id: &str,
    ) -> Result<Agent, ReplyAuthError> {
        let Some(hash) = presented.and_then(token::hash_presented_token) else {
            return Err(ReplyAuthError::Unauthorized);
        };
        self.authorize_reply_hash(&hash, project_id).await
    }

    pub(crate) async fn authorize_reply_hash(
        &self,
        hash: &str,
        project_id: &str,
    ) -> Result<Agent, ReplyAuthError> {
        let agent = self
            .find_agent_by("token_hash", hash)
            .await
            .map_err(ReplyAuthError::Unavailable)?
            .ok_or(ReplyAuthError::Unauthorized)?;
        if agent.project_id != project_id {
            return Err(ReplyAuthError::Forbidden);
        }
        Ok(agent)
    }

    /// Returns the CS Support agent that `advisor` may delegate to in `support_schema`.
    ///
    /// # Errors
    /// Returns [`ReplyAuthError::Forbidden`] when the advisor has no explicit link to a CS
    /// Support agent of the same owner in `support_schema`, and
    /// [`ReplyAuthError::Unavailable`] when the registry cannot be read or is invalid.
    pub async fn authorize_support_link(
        &self,
        advisor: &Agent,
        support_schema: &str,
    ) -> Result<Agent, ReplyAuthError> {
        let Some(support_project_id) = advisor.support_project_id.as_deref() else {
            return Err(ReplyAuthError::Forbidden);
        };
        let support = self
            .load_agent(support_project_id)
            .await
            .map_err(ReplyAuthError::Unavailable)?
            .ok_or(ReplyAuthError::Forbidden)?;
        if !advisor.may_delegate_to(&support) || support.schema != support_schema {
            return Err(ReplyAuthError::Forbidden);
        }
        Ok(support)
    }

    /// Loads the agent registered for `project_id`.
    ///
    /// # Errors
    /// Returns an error when the registry cannot be read or holds an invalid record.
    pub async fn load_agent(&self, project_id: &str) -> Result<Option<Agent>> {
        self.find_agent_by("project_id", project_id).await
    }

    async fn find_agent_by(&self, key: &str, value: &str) -> Result<Option<Agent>> {
        self.find_unique(AGENT_TYPE, key, value)
            .await?
            .as_ref()
            .map(Agent::from_node)
            .transpose()
    }

    async fn find_owner_by(&self, key: &str, value: &str) -> Result<Option<OwnerUser>> {
        self.find_unique(OWNER_TYPE, key, value)
            .await?
            .as_ref()
            .map(OwnerUser::from_node)
            .transpose()
    }

    async fn find_unique(
        &self,
        node_type: &str,
        key: &str,
        value: &str,
    ) -> Result<Option<NodeResult>> {
        self.find_unique_where(node_type, &[(key, value)]).await
    }

    async fn find_unique_where(
        &self,
        node_type: &str,
        conditions: &[(&str, &str)],
    ) -> Result<Option<NodeResult>> {
        let (sort_key, _) = conditions[0];
        let filters = conditions
            .iter()
            .map(|&(key, value)| (key, "eq", value))
            .collect();
        let page = self
            .client
            .query_nodes_sorted(
                AGENT_SCHEMA,
                node_type,
                filters,
                sort_key,
                "asc",
                0,
                DUPLICATE_CHECK_LIMIT,
            )
            .await
            .context("failed to read the agent registry")?;
        let mut nodes = page.nodes.into_iter();
        match (page.total_count, nodes.next(), nodes.next()) {
            (0, None, None) => Ok(None),
            (1, Some(node), None)
                if conditions.iter().all(|&(key, value)| {
                    node.attributes.get(key).map(String::as_str) == Some(value)
                }) =>
            {
                Ok(Some(node))
            }
            _ => bail!(
                "invalid {node_type} record: ambiguous or unexpected result for \"{sort_key}\""
            ),
        }
    }

    async fn write_node(&self, node: GraphNode) -> Result<()> {
        ensure!(
            self.writable,
            "invalid agent registry: opened read-only for a running service"
        );
        let written = self
            .client
            .upsert_nodes(vec![node])
            .await
            .context("failed to write the agent registry")?;
        ensure!(
            written == 1,
            "failed to write the agent registry: upserted {written} nodes"
        );
        Ok(())
    }
}
