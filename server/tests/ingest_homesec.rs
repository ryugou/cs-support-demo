use std::process::Command;

#[test]
fn only_the_legacy_advisor_uses_the_bundled_materials_by_default() {
    for (args, success) in [
        (vec!["--validate-only"], true),
        (
            vec!["--validate-only", "--project-id", "another-advisor"],
            false,
        ),
        (
            vec![
                "--validate-only",
                "--project-id",
                "another-advisor",
                "--materials-file",
                "data/homesec/materials.json",
            ],
            true,
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_ingest_homesec"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(args)
            .output()
            .expect("run the advisor materials validator");
        assert_eq!(output.status.success(), success);
        if !success {
            assert!(String::from_utf8_lossy(&output.stderr)
                .contains("invalid materials file: required for a new advisor"));
        }
    }
}
