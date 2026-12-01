mod agent_tokens;
mod conversation;
mod existing_agents;
pub(crate) mod fake_vegapunk;
mod fixture;
pub(crate) mod llm_stub;
mod name_confirmation;
mod reply_harness;
pub(crate) mod temp_dir;
mod tests;
mod window_settings;

pub(crate) use conversation::Turn;
pub(crate) use fixture::Fixture;
pub(crate) use reply_harness::{LlmBackend, ReplyHarness};

pub(crate) const PROJECT_ID: &str = "urtect";

/// Returns the out-of-scope referral that `config.cloudrun.toml` declares for the URTECT window.
pub(crate) fn urtect_out_of_scope_referral() -> Option<String> {
    let config: crate::config::AppConfig = toml::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/config.cloudrun.toml"
    )))
    .expect("parse config.cloudrun.toml");
    config.harness.out_of_scope_referral_text
}
