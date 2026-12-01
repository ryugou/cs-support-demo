use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;

use super::input::parse_pages;
use super::sync::{import_site_pages, ImportOptions, ImportReport, RetryPolicy};
use crate::vegapunk::{read_cli_bearer_token, VegapunkClient};

/// Environment variable read for the bearer token when no token file is given or readable.
pub const TOKEN_ENV: &str = "VEGAPUNK_BEARER_TOKEN";

const AGENT_SCHEMA_PREFIX: &str = "agent-";

/// Command-line arguments of `ingest_site_pages`.
#[derive(Debug, Parser)]
#[command(
    name = "ingest_site_pages",
    about = "Import public site pages (JSONL) into an existing agent-<project_id> schema"
)]
pub struct CliArgs {
    /// UUID v4 project id of the agent; the target schema is `agent-<project_id>`.
    #[arg(long)]
    pub project_id: String,
    /// UTF-8 JSONL file with one page object per line.
    #[arg(long)]
    pub pages_file: PathBuf,
    /// Validate, read the schema, and report the plan without writing.
    #[arg(long)]
    pub dry_run: bool,
    /// vegapunk gRPC endpoint.
    #[arg(long, env = "VEGAPUNK_ENDPOINT")]
    pub endpoint: String,
    /// File holding the bearer token; `VEGAPUNK_BEARER_TOKEN` is read when it is absent.
    #[arg(long, env = "VEGAPUNK_BEARER_TOKEN_FILE")]
    pub token_file: Option<PathBuf>,
    /// Largest number of chunks embedded and committed together.
    #[arg(long, default_value_t = 32, value_parser = clap::value_parser!(u16).range(1..=256))]
    pub batch_size: u16,
    /// Attempts per vegapunk call on a transient error.
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u32).range(1..=10))]
    pub retry_attempts: u32,
    /// Delay in milliseconds before the first retry; later delays double.
    #[arg(long, default_value_t = 2000)]
    pub retry_delay_ms: u64,
}

/// Returns the agent schema name `agent-<uuid>` for a UUID v4 project id.
///
/// # Errors
///
/// Returns an error when `project_id` is not a UUID v4.
pub fn agent_schema(project_id: &str) -> Result<String> {
    let id = uuid::Uuid::parse_str(project_id.trim())
        .ok()
        .filter(|id| id.get_version_num() == 4)
        .with_context(|| format!("--project-id {project_id:?} is not a UUID v4"))?;
    Ok(format!("{AGENT_SCHEMA_PREFIX}{id}"))
}

/// Validates the whole pages file, connects to vegapunk, and runs the import.
///
/// Input errors are reported before the token is read or a connection is made.
///
/// # Errors
///
/// Returns an error when the project id or pages file is invalid, when no token is available,
/// when the connection fails, or when [`import_site_pages`] fails.
pub async fn run(args: &CliArgs) -> Result<ImportReport> {
    let schema = agent_schema(&args.project_id)?;
    let body = std::fs::read_to_string(&args.pages_file)
        .with_context(|| format!("failed to read {}", args.pages_file.display()))?;
    let pages =
        parse_pages(&body).with_context(|| format!("invalid {}", args.pages_file.display()))?;
    let token = read_cli_bearer_token(args.token_file.as_deref(), TOKEN_ENV)?;
    let client = VegapunkClient::connect(&args.endpoint, &token).await?;
    let options = ImportOptions {
        schema,
        dry_run: args.dry_run,
        batch_size: usize::from(args.batch_size),
        retry: RetryPolicy {
            attempts: args.retry_attempts,
            base_delay: Duration::from_millis(args.retry_delay_ms),
        },
    };
    import_site_pages(&client, &options, &pages).await
}

#[cfg(test)]
mod tests;
