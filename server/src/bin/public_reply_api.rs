#![doc = "Serves the system-wide public reply API."]

use clap::Parser;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    chat: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if Args::parse().chat {
        cs_support_mcp::public_api::serve_chat().await
    } else {
        cs_support_mcp::public_api::serve().await
    }
}
