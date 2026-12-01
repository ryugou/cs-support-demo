use super::*;

fn granted(sub: &str, email: &str) -> Actor {
    Actor::from_google(
        VerifiedIdentity {
            sub: sub.into(),
            email: email.into(),
        },
        Role::Operator,
        "urtect",
    )
}

#[test]
fn google_audit_subject_stays_stable_across_email_changes_and_reassignments() {
    let before = granted("123", "first@example.com");
    let renamed = granted("123", "renamed@example.com");
    let reassigned = granted("456", "first@example.com");
    assert_eq!(before.sub, "google-sub:123");
    assert_eq!(before.sub, renamed.sub);
    assert_ne!(before.email, renamed.email);
    assert_ne!(before.sub, reassigned.sub);
    assert_eq!(before.email, reassigned.email);
    assert_eq!(before.allowed_schemas, ["urtect"]);
    assert_eq!(before.role, Role::Operator);
}

#[test]
fn service_principals_preserve_audit_subjects_and_configured_scopes() {
    let auth = Authenticator::new(vec!["urtect".into()]);
    for (principal, name) in [
        (ServicePrincipal::AnswerApi, "answer-api"),
        (ServicePrincipal::HomesecAnswerApi, "homesec-answer-api"),
    ] {
        let actor = auth.service_actor(principal);
        assert_eq!(actor.sub, format!("google-sub:service:{name}"));
        assert_eq!(actor.email, format!("{name}@cs-support.internal"));
        assert_eq!(actor.role, Role::Supervisor);
        assert_eq!(actor.allowed_schemas, ["urtect"]);
    }
}
