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

#[test]
fn bootstrap_existing_agents_reads_the_keys_only_from_the_environment() {
    let parsed = parse(&["bootstrap-existing-agents"]).expect("no argument is required");
    let Command::BootstrapExistingAgents { schema_file } = parsed.command else {
        panic!("unexpected command: {:?}", parsed.command);
    };
    assert_eq!(schema_file, PathBuf::from(DEFAULT_SCHEMA_FILE));
    for flag in ["--urtect-key", "--homesec-key", "--token", "--value"] {
        let err = parse(&["bootstrap-existing-agents", flag, "x"])
            .expect_err("a key value must not be accepted as an argument");
        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
    }
}

#[test]
fn register_customer_takes_an_id_and_a_name_and_never_a_google_subject() {
    let base = [
        "register-customer",
        "--user-id",
        "2",
        "--display-name",
        "golf hub",
    ];
    assert!(parse(&base).is_ok());
    for flag in ["--google-sub", "--role"] {
        let with_flag: Vec<&str> = base.iter().copied().chain([flag, "1"]).collect();
        let err = parse(&with_flag).expect_err("a customer is registered without a login");
        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
    }
    for missing in [
        &base[..3],
        &["register-customer", "--display-name", "golf hub"][..],
    ] {
        let err = parse(missing).expect_err("both the id and the name are required");
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }
}

#[test]
fn bind_google_login_requires_the_user_id_and_the_subject() {
    assert!(parse(&["bind-google-login", "--user-id", "2", "--google-sub", "1"]).is_ok());
    for args in [
        &["bind-google-login", "--user-id", "2"][..],
        &["bind-google-login", "--google-sub", "1"][..],
    ] {
        let err = parse(args).expect_err("both arguments are required");
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }
}
