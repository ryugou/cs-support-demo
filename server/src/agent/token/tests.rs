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
fn opaque_existing_keys_are_hashed_like_issued_tokens() {
    let existing = "Zm9vYmFyLWV4aXN0aW5nLWxpbmUta2V5LTAxMjM0NTY3OA==";
    let hashed = hash_presented_token(existing).expect("an opaque key is accepted");
    assert_eq!(hashed, hash_token_value(existing));
    assert!(is_token_hash(&hashed));
    let parsed = ExistingReplyKey::from_secret(&format!("{existing}\n")).expect("parse a key");
    assert_eq!(
        parsed.hash(),
        hashed,
        "surrounding whitespace is trimmed like the old key"
    );
}

#[test]
fn existing_http_keys_keep_the_previously_accepted_lengths_and_whitespace() {
    let long_key = "a".repeat(1024);
    for presented in ["a", "internal space", "internal\ttab", long_key.as_str()] {
        let imported = ExistingReplyKey::from_secret(&format!("{presented}\n")).unwrap();
        assert_eq!(
            hash_presented_token(presented).as_deref(),
            Some(imported.hash())
        );
    }
}

#[test]
fn malformed_presented_tokens_are_not_hashed() {
    for presented in [
        "",
        " \t ",
        "line\nbreak",
        "ctrl\x7f",
        "non-ascii-キー-0123456789",
    ] {
        assert_eq!(hash_presented_token(presented), None, "{presented:?}");
        let text = format!(
            "{:#}",
            ExistingReplyKey::from_secret(presented).expect_err("reject")
        );
        assert!(text.contains("invalid reply API key"), "{text}");
        assert!(presented.is_empty() || !text.contains(presented), "{text}");
    }
}

#[test]
fn debug_output_redacts_the_token() {
    let token = AgentToken::generate().expect("generate a token");
    let debug = format!("{token:?}");
    assert!(!debug.contains(token.expose_for_test()), "{debug}");
    assert!(debug.contains("redacted"));
    let key = ExistingReplyKey::from_secret(token.expose_for_test()).expect("parse a key");
    let debug = format!("{key:?}");
    assert!(
        !debug.contains(token.expose_for_test()) && !debug.contains(key.hash()),
        "{debug}"
    );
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
