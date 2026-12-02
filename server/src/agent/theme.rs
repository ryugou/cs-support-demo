use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use url::Url;

use super::{required_attribute, AgentRegistry, AGENT_SCHEMA};
use crate::harness::knowledge::harness_node_id;
use crate::model::GraphNode;

const THEME_TYPE: &str = "ChatTheme";
const DEFAULT_ACCENT: &str = "#315C54";

/// Appearance of the shared chat interface for one agent.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(try_from = "RawTheme")]
pub struct ChatTheme {
    title: String,
    accent_color: String,
    logo_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTheme {
    title: String,
    accent_color: String,
    logo_url: Option<String>,
}

impl TryFrom<RawTheme> for ChatTheme {
    type Error = anyhow::Error;
    fn try_from(value: RawTheme) -> Result<Self> {
        Self::new(value.title, value.accent_color, value.logo_url)
    }
}

impl ChatTheme {
    /// Validates the public title, six-digit CSS color and optional HTTPS image URL.
    ///
    /// # Errors
    /// Returns an error when a supplied field is invalid.
    pub fn new(title: String, accent_color: String, logo_url: Option<String>) -> Result<Self> {
        ensure!(
            title.trim() == title
                && (1..=80).contains(&title.chars().count())
                && !title.chars().any(char::is_control),
            "invalid chat title"
        );
        ensure!(
            accent_color.len() == 7
                && accent_color.starts_with('#')
                && accent_color.as_bytes()[1..]
                    .iter()
                    .all(u8::is_ascii_hexdigit),
            "invalid accent color: expected #RRGGBB"
        );
        if let Some(raw) = &logo_url {
            let url = Url::parse(raw).context("invalid logo URL")?;
            ensure!(
                raw.len() <= 2048
                    && raw.trim() == raw
                    && url.scheme() == "https"
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none(),
                "invalid logo URL: expected a public HTTPS URL"
            );
        }
        Ok(Self {
            title,
            accent_color,
            logo_url,
        })
    }
}

impl AgentRegistry {
    pub(crate) async fn chat_theme(&self, project: &str, display_name: &str) -> Result<ChatTheme> {
        let Some(node) = self.find_unique(THEME_TYPE, "project_id", project).await? else {
            return ChatTheme::new(display_name.to_owned(), DEFAULT_ACCENT.to_owned(), None);
        };
        ensure!(
            node.node_type == THEME_TYPE
                && node.node_id == harness_node_id(AGENT_SCHEMA, THEME_TYPE, project),
            "invalid chat theme record"
        );
        ChatTheme::new(
            required_attribute(&node.attributes, "title")?.to_owned(),
            required_attribute(&node.attributes, "accent_color")?.to_owned(),
            node.attributes
                .get("logo_url")
                .filter(|url| !url.is_empty())
                .cloned(),
        )
    }

    /// Replaces this agent's appearance independently of its owner and API credentials.
    ///
    /// # Errors
    /// Returns an error if the agent is unregistered or the registry cannot write the theme.
    pub async fn set_chat_theme(&self, project: &str, theme: &ChatTheme) -> Result<()> {
        ensure!(
            self.load_agent(project).await?.is_some(),
            "invalid project id: no agent is registered"
        );
        let attributes = vec![
            ("project_id".into(), project.to_owned()),
            ("title".into(), theme.title.clone()),
            ("accent_color".into(), theme.accent_color.clone()),
            (
                "logo_url".into(),
                theme.logo_url.clone().unwrap_or_default(),
            ),
        ];
        self.write_node(GraphNode {
            id: harness_node_id(AGENT_SCHEMA, THEME_TYPE, project),
            node_type: THEME_TYPE.into(),
            attributes,
        })
        .await
    }
}

#[cfg(test)]
mod tests;
