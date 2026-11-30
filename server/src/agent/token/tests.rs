use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::reply_test_harness::temp_dir::TempDir;

#[test]
fn generated_tokens_are_independent_and_well_formed() {
    let first = AgentToken::generate().expect("generate a token");
    let second = AgentToken::generate().expect("generate a token");
    assert_ne!(first.expose_for_test(), second.expose_for_test());
    for token in [&first, &second] {
        assert_eq!(
            hash_presented_token(token.expose_for_test()).as_deref(),
            Some(token.hash().as_str())
        );
        assert!(is_token_hash(&token.hash()));
        assert!(!token.hash().contains(token.expose_for_test()));
    }
}

#[test]
fn malformed_presented_tokens_are_not_hashed() {
    let valid = AgentToken::generate().expect("generate a token");
    let encoded = valid.expose_for_test().trim_start_matches(TOKEN_PREFIX);
    let too_short = valid.expose_for_test()[..valid.expose_for_test().len() - 1].to_owned();
    for presented in [
        "",
        "legacy-shared-answer-api-key",
        encoded,
        too_short.as_str(),
        &format!("{TOKEN_PREFIX}{}", "!".repeat(TOKEN_ENCODED_LEN)),
        &format!("{}A", valid.expose_for_test()),
    ] {
        assert_eq!(hash_presented_token(presented), None, "{presented:?}");
    }
}

#[test]
fn debug_output_redacts_the_token() {
    let token = AgentToken::generate().expect("generate a token");
    let debug = format!("{token:?}");
    assert!(!debug.contains(token.expose_for_test()), "{debug}");
    assert!(debug.contains("redacted"));
}

#[test]
fn token_file_is_created_owner_only() {
    let dir = TempDir::new();
    let path = dir.path().join("token");
    let token = AgentToken::generate().expect("generate a token");
    token
        .write_to_new_file(&path)
        .expect("write the token file");
    let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "the token file must be readable by its owner only"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        token.expose_for_test()
    );
}

#[test]
fn rejects_existing_or_symlinked_token_file() {
    let dir = TempDir::new();
    let existing = dir.path().join("existing");
    std::fs::write(&existing, "keep").expect("seed");
    let target = dir.path().join("target");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    let token = AgentToken::generate().expect("generate a token");
    for path in [&existing, &link] {
        assert!(token.write_to_new_file(path).is_err(), "{}", path.display());
    }
    assert_eq!(std::fs::read_to_string(&existing).expect("read"), "keep");
    assert!(!target.exists(), "the symlink target must not be created");
}
