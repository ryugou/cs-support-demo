use super::*;

const BASE: [&str; 3] = ["manage_agents", "--endpoint", "http://127.0.0.1:1"];

fn parse(rest: &[&str]) -> Result<Args, clap::Error> {
    Args::try_parse_from(BASE.iter().chain(rest))
}

#[test]
fn create_agent_rejects_a_user_supplied_project_id() {
    let base = [
        "create-agent",
        "--owner-user-id",
        "00000000-0000-4000-8000-000000000000",
        "--kind",
        "cs_support",
        "--display-name",
        "Shop A",
    ];
    assert!(parse(&base).is_ok());
    for flag in ["--project-id", "--schema"] {
        let with_id: Vec<&str> = base.iter().copied().chain([flag, "urtect"]).collect();
        let err = parse(&with_id).expect_err("the storage identifiers are server-assigned");
        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
    }
}

#[test]
fn issue_token_takes_an_output_file_and_never_a_token_value() {
    assert!(parse(&[
        "issue-token",
        "--project-id",
        "urtect",
        "--output-file",
        "/tmp/x"
    ])
    .is_ok());
    for flag in ["--token", "--value"] {
        let err = parse(&["issue-token", "--project-id", "urtect", flag, "x"])
            .expect_err("a token value must not be accepted");
        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
    }
}

#[test]
fn unknown_kinds_and_roles_are_rejected() {
    assert!(parse(&["register-owner", "--google-sub", "1", "--role", "admin"]).is_err());
    assert!(parse(&[
        "create-agent",
        "--owner-user-id",
        "x",
        "--kind",
        "chat",
        "--display-name",
        "d"
    ])
    .is_err());
}
