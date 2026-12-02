use super::*;

#[test]
fn only_explicit_iam_uses_the_cloud_run_endpoint() {
    let url = "https://example.run.app/agent/api/reply";
    assert!(matches!(
        AnswerApi::new(url.into(), Ok("true".into())).unwrap(),
        AnswerApi::CloudRun(_)
    ));
    for setting in [Err(VarError::NotPresent), Ok("false".into())] {
        assert!(matches!(
            AnswerApi::new(url.into(), setting).unwrap(),
            AnswerApi::Agent(_)
        ));
    }
    for value in ["", "1", "TRUE"] {
        assert!(AnswerApi::new(url.into(), Ok(value.into())).is_err());
    }
    assert!(AnswerApi::new("http://localhost/reply".into(), Ok("true".into())).is_err());
    assert!(AnswerApi::new("http://example.org/reply".into(), Err(VarError::NotPresent)).is_err());
}
