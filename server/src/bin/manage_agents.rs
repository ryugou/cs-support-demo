use std::{fs, path::PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use cs_support_mcp::agent::{Agent, AgentKind, AgentRegistry, NewAgent, OwnerRole, AGENT_SCHEMA};
use cs_support_mcp::vegapunk::{read_cli_bearer_token, VegapunkClient};
use serde_json::json;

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
    RegisterSchema {
        #[arg(long, default_value = "../schema/cs-support-agents.yml")]
        schema_file: PathBuf,
    },
    RegisterOwner {
        #[arg(long)]
        google_sub: String,
        #[arg(long)]
        role: OwnerRole,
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
        Command::RegisterSchema { schema_file } => {
            let schema_yaml = fs::read_to_string(&schema_file)
                .with_context(|| format!("read schema file {}", schema_file.display()))?;
            client
                .create_or_update_schema(AGENT_SCHEMA, schema_yaml)
                .await?;
            Ok(json!({ "schema": AGENT_SCHEMA }))
        }
        Command::RegisterOwner { google_sub, role } => {
            let owner = registry.register_owner(&google_sub, role).await?;
            Ok(json!({ "user_id": owner.user_id, "role": owner.role.as_str() }))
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
