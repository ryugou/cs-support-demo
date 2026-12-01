use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chacha20poly1305::aead::rand_core::RngCore;
use chacha20poly1305::aead::OsRng;
use sha2::{Digest, Sha256};

const TOKEN_PREFIX: &str = "csat_";
const TOKEN_RANDOM_BYTES: usize = 32;
const TOKEN_HASH_PREFIX: &str = "sha256:";
const TOKEN_HASH_HEX_LEN: usize = 64;
const TOKEN_FILE_MODE: u32 = 0o600;

pub(crate) struct AgentToken {
    value: String,
}

impl fmt::Debug for AgentToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AgentToken(<redacted>)")
    }
}

impl AgentToken {
    pub(crate) fn generate() -> Result<Self> {
        let mut bytes = [0u8; TOKEN_RANDOM_BYTES];
        OsRng
            .try_fill_bytes(&mut bytes)
            .context("failed to generate agent token: the OS CSPRNG is unavailable")?;
        Ok(Self {
            value: format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes)),
        })
    }

    pub(crate) fn hash(&self) -> String {
        hash_token_value(&self.value)
    }

    pub(crate) fn write_to_new_file(&self, path: &Path) -> Result<()> {
        let mut file = create_token_file_without_following_symlinks(path)?;
        file.write_all(self.value.as_bytes())
            .and_then(|()| file.sync_all())
            .with_context(|| format!("failed to write token file: {}", path.display()))
    }

    #[cfg(test)]
    pub(crate) fn expose_for_test(&self) -> &str {
        &self.value
    }
}

/// Hash of a reply API key that a caller already holds, such as an existing LINE adapter key.
pub struct ExistingReplyKey {
    hash: String,
}

impl fmt::Debug for ExistingReplyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExistingReplyKey(<redacted>)")
    }
}

impl ExistingReplyKey {
    /// Hashes `value` after trimming the surrounding whitespace, keeping only the hash.
    ///
    /// # Errors
    /// Returns an error if the key is empty or cannot be read as an HTTP header string.
    pub fn from_secret(value: &str) -> Result<Self> {
        let hash = hash_presented_token(value.trim())
            .context("invalid reply API key: expected a nonempty HTTP header value")?;
        Ok(Self { hash })
    }

    pub(crate) fn hash(&self) -> &str {
        &self.hash
    }
}

fn create_token_file_without_following_symlinks(path: &Path) -> Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(TOKEN_FILE_MODE)
        .open(path)
        .with_context(|| {
            format!(
                "failed to create token file: {} (the path must not exist yet)",
                path.display()
            )
        })
}

fn hash_token_value(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{TOKEN_HASH_PREFIX}{hex}")
}

pub(crate) fn hash_presented_token(presented: &str) -> Option<String> {
    is_well_formed_reply_key(presented).then(|| hash_token_value(presented))
}

fn is_well_formed_reply_key(value: &str) -> bool {
    !value.trim().is_empty() && value.bytes().all(|b| matches!(b, b'\t' | b' '..=b'~'))
}

pub(crate) fn is_token_hash(value: &str) -> bool {
    value.strip_prefix(TOKEN_HASH_PREFIX).is_some_and(|hex| {
        hex.len() == TOKEN_HASH_HEX_LEN
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

#[cfg(test)]
mod tests;
