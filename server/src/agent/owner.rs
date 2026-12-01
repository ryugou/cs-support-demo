use anyhow::{ensure, Context, Result};

use super::bootstrap::INITIAL_OPERATOR_USER_ID;
use super::registration::{validate_display_name, validate_google_sub};
use super::{AgentRegistry, BootstrapChange, OwnerRole, OwnerUser};
use crate::harness::authn::google_actor_id;

const MAX_USER_ID_LEN: usize = 64;

fn validate_user_id(user_id: &str) -> Result<()> {
    ensure!(
        !user_id.is_empty()
            && user_id.len() <= MAX_USER_ID_LEN
            && user_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid user id: expected 1 to {MAX_USER_ID_LEN} ASCII letters, digits or hyphens"
    );
    Ok(())
}

pub(super) fn validate_owner_display_name(display_name: &str) -> Result<()> {
    ensure!(
        !display_name.is_empty() && display_name.trim() == display_name,
        "invalid display name: empty or surrounded by whitespace"
    );
    validate_display_name(display_name)
}

impl AgentRegistry {
    /// Registers a customer with an operator-chosen user id and no Google login yet.
    ///
    /// A customer already registered with the same user id and display name is left as it is,
    /// including a Google login bound later, so the request can be repeated.
    ///
    /// # Errors
    /// Returns an error when the user id or display name is malformed, the user id is reserved
    /// for the operator or registered with another role or display name, the display name is
    /// registered to another owner, or the registry cannot be read or written.
    pub async fn register_customer(
        &self,
        user_id: &str,
        display_name: &str,
    ) -> Result<(OwnerUser, BootstrapChange)> {
        validate_user_id(user_id)?;
        validate_owner_display_name(display_name)?;
        if let Some(owner) = self.find_owner_by("user_id", user_id).await? {
            ensure!(
                owner.role == OwnerRole::Customer
                    && owner.display_name.as_deref() == Some(display_name),
                "invalid user id: already registered with another role or display name"
            );
            return Ok((owner, BootstrapChange::Unchanged));
        }
        ensure!(
            user_id != INITIAL_OPERATOR_USER_ID,
            "invalid user id: reserved for the operator"
        );
        ensure!(
            self.find_owner_by("display_name", display_name)
                .await?
                .is_none(),
            "invalid display name: already registered to another owner"
        );
        let owner = OwnerUser {
            user_id: user_id.to_owned(),
            google_actor_id: None,
            role: OwnerRole::Customer,
            display_name: Some(display_name.to_owned()),
        };
        self.write_node(owner.to_node()).await?;
        Ok((owner, BootstrapChange::Created))
    }

    /// Binds the verified Google subject `google_sub` to the registered owner `user_id`.
    ///
    /// Binding the subject that the owner already has is left as it is, so the request can be
    /// repeated.
    ///
    /// # Errors
    /// Returns an error when the subject is malformed or bound to another owner, the owner is
    /// not registered or already bound to another subject, or the registry cannot be read or
    /// written.
    pub async fn bind_google_login(
        &self,
        user_id: &str,
        google_sub: &str,
    ) -> Result<(OwnerUser, BootstrapChange)> {
        validate_user_id(user_id)?;
        validate_google_sub(google_sub)?;
        let actor_id = google_actor_id(google_sub);
        let mut owner = self
            .find_owner_by("user_id", user_id)
            .await?
            .context("invalid owner user id: not registered")?;
        if let Some(holder) = self.find_owner_by("google_actor_id", &actor_id).await? {
            ensure!(
                holder.user_id == owner.user_id,
                "invalid google sub: already registered to another owner"
            );
            return Ok((owner, BootstrapChange::Unchanged));
        }
        ensure!(
            owner.google_actor_id.is_none(),
            "invalid owner user id: already bound to another Google login"
        );
        owner.google_actor_id = Some(actor_id);
        self.write_node(owner.to_node()).await?;
        Ok((owner, BootstrapChange::LoginBound))
    }
}

#[cfg(test)]
mod tests;
