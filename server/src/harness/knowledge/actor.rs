use anyhow::{ensure, Context, Result};

use super::KnowledgeStore;
use crate::harness::authn::{Actor, Role};
use crate::oauth::VerifiedIdentity;

pub(crate) const ACTOR_SCHEMA: &str = "cs-support-access";
const ACTOR_TYPE: &str = "GoogleActor";
const DUPLICATE_CHECK_LIMIT: i32 = 2;

impl KnowledgeStore {
    pub(crate) async fn lookup_google_actor(
        &self,
        schema: &str,
        identity: VerifiedIdentity,
    ) -> Result<Option<Actor>> {
        let actor_id = identity.actor_id();
        let page = self
            .client
            .query_nodes_sorted(
                ACTOR_SCHEMA,
                ACTOR_TYPE,
                vec![
                    ("actor_id", "eq", actor_id.as_str()),
                    ("project_schema", "eq", schema),
                ],
                "actor_id",
                "asc",
                0,
                DUPLICATE_CHECK_LIMIT,
            )
            .await
            .context("failed to read Google actor allowlist")?;
        let node = match (page.total_count, page.nodes.as_slice()) {
            (0, []) => return Ok(None),
            (1, [node]) => node,
            _ => anyhow::bail!("invalid Google actor grant: ambiguous or incomplete result"),
        };
        ensure!(
            node.node_id.split_once(':').map(|(schema, _)| schema) == Some(ACTOR_SCHEMA)
                && node.node_type == ACTOR_TYPE
                && node.attributes.get("actor_id") == Some(&actor_id)
                && node.attributes.get("project_schema").map(String::as_str) == Some(schema),
            "invalid Google actor grant: unexpected node, subject or project"
        );
        let role: Role = node
            .attributes
            .get("role")
            .context("invalid Google actor grant: missing role")?
            .parse()?;
        Ok(Some(Actor::from_google(identity, role, schema)))
    }
}
