use std::process::ExitCode;

use clap::Parser;
use cs_support_mcp::manual::site_pages::cli::{run, CliArgs};

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let args = CliArgs::parse();
    let report = match run(&args).await {
        Ok(report) => report,
        Err(err) => {
            eprintln!("ingest_site_pages: {err:#}");
            return ExitCode::FAILURE;
        }
    };
    match serde_json::to_string_pretty(&report) {
        Ok(json) => println!("{json}"),
        Err(err) => {
            eprintln!("ingest_site_pages: failed to serialize the report: {err}");
            return ExitCode::FAILURE;
        }
    }
    match report.ensure_no_stale() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ingest_site_pages: {err:#}");
            ExitCode::from(3)
        }
    }
}
