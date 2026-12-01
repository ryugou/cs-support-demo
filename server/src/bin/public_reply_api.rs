#![doc = "Serves the system-wide public reply API."]

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    cs_support_mcp::public_api::serve().await
}
