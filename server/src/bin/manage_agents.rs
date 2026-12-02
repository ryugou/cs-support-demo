use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use cs_support_mcp::agent::{
    Agent, AgentKind, AgentRegistry, BootstrapChange, ChatTheme, ExistingAgentsBootstrap,
    ExistingReplyKey, NewAgent, OwnerRole, OwnerUser, AGENT_SCHEMA,
};
use cs_support_mcp::vegapunk::{read_cli_bearer_token, VegapunkClient};
use serde_json::json;

const DEFAULT_SCHEMA_FILE: &str = "../schema/cs-support-agents.yml";
const URTECT_REPLY_KEY_ENV: &str = "URTECT_REPLY_API_KEY";
const HOMESEC_REPLY_KEY_ENV: &str = "HOMESEC_REPLY_API_KEY";

/// 所有ユーザ・エージェントの登録と応答 API トークンの発行を行う運用者向け CLI。
#[derive(Debug, Parser)]
struct Args {
    #[arg(long, env = "VEGAPUNK_ENDPOINT")]
    endpoint: String,
    #[arg(long, default_value = "VEGAPUNK_BEARER_TOKEN")]
    token_env: String,
    #[arg(long, env = "VEGAPUNK_BEARER_TOKEN_FILE")]
    token_file: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    SetChatTheme {
        #[arg(long)]
        project_id: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        accent_color: String,
        #[arg(long)]
        logo_url: Option<String>,
    },
    RegisterSchema {
        #[arg(long, default_value = DEFAULT_SCHEMA_FILE)]
        schema_file: PathBuf,
    },
    BootstrapExistingAgents {
        #[arg(long, default_value = DEFAULT_SCHEMA_FILE)]
        schema_file: PathBuf,
    },
    RegisterOwner {
        #[arg(long)]
        google_sub: String,
        #[arg(long)]
        role: OwnerRole,
    },
    RegisterCustomer {
        #[arg(long)]
        user_id: String,
        #[arg(long)]
        display_name: String,
    },
    BindGoogleLogin {
        #[arg(long)]
        user_id: String,
        #[arg(long)]
        google_sub: String,
    },
    ImportLegacyAgent {
        #[arg(long)]
        project_id: String,
    },
    CreateAgent {
        #[arg(long)]
        owner_user_id: String,
        #[arg(long)]
        kind: AgentKind,
        #[arg(long)]
        display_name: String,
        #[arg(long)]
        support_project_id: Option<String>,
    },
    IssueToken {
        #[arg(long)]
        project_id: String,
        #[arg(long)]
        output_file: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();
    let token = read_cli_bearer_token(args.token_file.as_deref(), &args.token_env)?;
    let client = VegapunkClient::connect(&args.endpoint, &token).await?;
    let output = run(client, args.command).await?;
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

async fn run(client: VegapunkClient, command: Command) -> Result<serde_json::Value> {
    let registry = AgentRegistry::new(client.clone());
    match command {
        Command::SetChatTheme {
            project_id,
            title,
            accent_color,
            logo_url,
        } => {
            let theme = ChatTheme::new(title, accent_color, logo_url)?;
            registry.set_chat_theme(&project_id, &theme).await?;
            Ok(json!({"project_id":project_id,"theme":theme}))
        }
        Command::RegisterSchema { schema_file } => {
            register_schema(&client, &schema_file).await?;
            Ok(json!({ "schema": AGENT_SCHEMA }))
        }
        Command::BootstrapExistingAgents { schema_file } => {
            let urtect_key = read_existing_key(URTECT_REPLY_KEY_ENV)?;
            let homesec_key = read_existing_key(HOMESEC_REPLY_KEY_ENV)?;
            register_schema(&client, &schema_file).await?;
            let bootstrap = registry
                .bootstrap_existing_agents(&urtect_key, &homesec_key)
                .await?;
            Ok(bootstrap_summary(&bootstrap))
        }
        Command::RegisterOwner { google_sub, role } => {
            let owner = registry.register_owner(&google_sub, role).await?;
            Ok(json!({ "user_id": owner.user_id, "role": owner.role.as_str() }))
        }
        Command::RegisterCustomer {
            user_id,
            display_name,
        } => {
            let (owner, change) = registry.register_customer(&user_id, &display_name).await?;
            Ok(owner_summary(&owner, change))
        }
        Command::BindGoogleLogin {
            user_id,
            google_sub,
        } => {
            let (owner, change) = registry.bind_google_login(&user_id, &google_sub).await?;
            Ok(owner_summary(&owner, change))
        }
        Command::ImportLegacyAgent { project_id } => Ok(agent_summary(
            &registry.import_legacy_agent(&project_id).await?,
        )),
        Command::CreateAgent {
            owner_user_id,
            kind,
            display_name,
            support_project_id,
        } => {
            let new = NewAgent {
                owner_user_id,
                kind,
                display_name,
                support_project_id,
            };
            Ok(agent_summary(&registry.create_agent(new).await?))
        }
        Command::IssueToken {
            project_id,
            output_file,
        } => {
            let agent = registry
                .issue_token_to_file(&project_id, &output_file)
                .await?;
            Ok(json!({
                "project_id": agent.project_id,
                "token_file": output_file.display().to_string(),
            }))
        }
    }
}

async fn register_schema(client: &VegapunkClient, schema_file: &Path) -> Result<()> {
    let schema_yaml = fs::read_to_string(schema_file)
        .with_context(|| format!("read schema file {}", schema_file.display()))?;
    client
        .create_or_update_schema(AGENT_SCHEMA, schema_yaml)
        .await
}

fn read_existing_key(env_name: &str) -> Result<ExistingReplyKey> {
    let value = std::env::var(env_name)
        .ok()
        .with_context(|| format!("{env_name} is not set or not valid Unicode"))?;
    ExistingReplyKey::from_secret(&value).with_context(|| format!("invalid {env_name}"))
}

fn bootstrap_summary(bootstrap: &ExistingAgentsBootstrap) -> serde_json::Value {
    let agents: Vec<_> = bootstrap
        .agents
        .iter()
        .map(|bootstrapped| {
            let mut summary = agent_summary(&bootstrapped.agent);
            summary["change"] = json!(bootstrapped.change.as_str());
            summary
        })
        .collect();
    json!({
        "schema": AGENT_SCHEMA,
        "operator": {
            "user_id": bootstrap.operator.user_id,
            "google_login_bound": bootstrap.operator.google_actor_id.is_some(),
            "change": bootstrap.operator_change.as_str(),
        },
        "agents": agents,
    })
}

fn owner_summary(owner: &OwnerUser, change: BootstrapChange) -> serde_json::Value {
    json!({
        "user_id": owner.user_id,
        "role": owner.role.as_str(),
        "display_name": owner.display_name,
        "google_login_bound": owner.google_actor_id.is_some(),
        "change": change.as_str(),
    })
}

fn agent_summary(agent: &Agent) -> serde_json::Value {
    json!({
        "project_id": agent.project_id,
        "owner_user_id": agent.owner_user_id,
        "schema": agent.schema,
        "kind": agent.kind.as_str(),
        "support_project_id": agent.support_project_id,
        "display_name": agent.display_name,
    })
}

#[cfg(test)]
#[path = "manage_agents/tests.rs"]
mod tests;
