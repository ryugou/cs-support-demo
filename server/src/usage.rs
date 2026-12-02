use std::io::{self, Write};

use serde_json::json;
use sha2::{Digest, Sha256};

/// Identifies the trusted entry point that accepted a customer message.
#[derive(Clone, Copy)]
pub enum ReplyChannel {
    /// The agent's hosted chat.
    Ui,
    /// The agent's signed LINE webhook.
    Line,
    /// A server using the public reply API.
    Api,
}

/// Writes an accepted message as a structured usage event without its contents or credentials.
///
/// # Errors
/// Returns an error if the process cannot write its usage event.
pub fn record(project: &str, channel: ReplyChannel, turn: &str) -> io::Result<()> {
    writeln!(
        io::stdout().lock(),
        "{}",
        accepted_event(project, channel, turn)
    )
}

fn accepted_event(project: &str, channel: ReplyChannel, turn: &str) -> serde_json::Value {
    let channel = match channel {
        ReplyChannel::Ui => "ui",
        ReplyChannel::Line => "line",
        ReplyChannel::Api => "api",
    };
    let digest = Sha256::digest(format!("{channel}/{project}/{turn}"));
    let receipt = format!("{digest:x}");
    json!({"severity":"INFO","event":"reply_accepted","project_id":project,"channel":channel,"receipt":receipt,"logging.googleapis.com/insertId":receipt})
}

#[cfg(test)]
mod tests;
