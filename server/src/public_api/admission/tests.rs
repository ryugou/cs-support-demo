use super::*;

#[test]
fn unknown_credentials_cannot_spend_a_known_clients_or_another_projects_lookup_capacity() {
    let first = Admission::new();
    let other = Admission::new();
    first.verified("verified").unwrap();
    for _ in 0..LOOKUPS_PER_MINUTE {
        drop(first.lookup("unknown").unwrap());
    }
    assert!(first.lookup("unknown").is_err());
    assert!(first.lookup("verified").is_ok());
    assert!(other.lookup("unknown").is_ok());
}
