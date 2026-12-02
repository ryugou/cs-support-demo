use super::*;

fn turn(key: usize) -> Turn {
    Turn {
        request: key.to_string(),
        previous: None,
    }
}

#[test]
fn usage_enforces_both_windows_and_preserves_daily_usage_at_minute_rollover() {
    let mut usage = Usage::default();
    let mut id = 0;
    for minute in 0..(PER_DAY / PER_MINUTE) {
        let now = i64::from(minute) * SECONDS_PER_MINUTE;
        for _ in 0..PER_MINUTE {
            usage.reserve(&turn(id), now, None).unwrap();
            id += 1;
        }
        let err = usage.reserve(&turn(id), now, None).unwrap_err();
        assert_eq!(err.0, StatusCode::TOO_MANY_REQUESTS);
    }
    let err = usage
        .reserve(&turn(id), SECONDS_PER_DAY - 10, None)
        .unwrap_err();
    assert_eq!(err.2, Some(10));
    usage.reserve(&turn(id), SECONDS_PER_DAY, None).unwrap();
    assert_eq!(usage.day_count, 1);
}

#[test]
fn a_request_and_its_parent_can_each_be_dispatched_once_within_the_replay_window() {
    let mut usage = Usage::default();
    let first = Turn {
        request: "first".into(),
        previous: Some("parent".into()),
    };
    usage.reserve(&first, 100, None).unwrap();
    for duplicate in [
        Turn {
            request: "first".into(),
            previous: None,
        },
        Turn {
            request: "other".into(),
            previous: Some("parent".into()),
        },
    ] {
        assert_eq!(
            usage.reserve(&duplicate, 101, None).unwrap_err().0,
            StatusCode::CONFLICT
        );
    }
    assert_eq!(usage.day_count, 1);
    assert!(usage.reserve(&turn(4), 59, None).is_err());
    usage
        .reserve(&first, 100 + CONTINUATION_LIFETIME, None)
        .unwrap();
}

#[test]
fn a_visitors_limit_does_not_consume_another_visitors_capacity_and_resets_each_minute() {
    let mut usage = Usage::default();
    for n in 0..PER_VISITOR_MINUTE as usize {
        usage.reserve(&turn(n), 1, Some("first")).unwrap();
    }
    let extra = turn(PER_VISITOR_MINUTE as usize);
    assert_eq!(
        usage.reserve(&extra, 1, Some("first")).unwrap_err().0,
        StatusCode::TOO_MANY_REQUESTS
    );
    usage.reserve(&extra, 1, Some("second")).unwrap();
    assert_eq!(usage.day_count, PER_VISITOR_MINUTE + 1);
    usage
        .reserve(&turn(99), SECONDS_PER_MINUTE, Some("first"))
        .unwrap();
}
