use super::*;

#[test]
fn accepted_turns_have_three_trusted_channels_and_stable_nonidentifying_receipts() {
    let turn = uuid::Uuid::new_v4().to_string();
    let mut receipts = std::collections::HashSet::new();
    for (channel, name) in [
        (ReplyChannel::Ui, "ui"),
        (ReplyChannel::Line, "line"),
        (ReplyChannel::Api, "api"),
    ] {
        let value = accepted_event("agent", channel, &turn);
        assert_eq!(value["event"], "reply_accepted");
        assert_eq!(value["channel"], name);
        assert_eq!(value["project_id"], "agent");
        assert!(!value.to_string().contains(&turn));
        assert!(receipts.insert(value["receipt"].as_str().unwrap().to_owned()));
        assert_eq!(value["receipt"], value["logging.googleapis.com/insertId"]);
        assert_eq!(value, accepted_event("agent", channel, &turn));
        assert_ne!(
            value["receipt"],
            accepted_event("another-agent", channel, &turn)["receipt"]
        );
    }
}
