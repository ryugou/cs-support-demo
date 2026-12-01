use super::{keep_hearing_in_chat, ASK_IN_CHAT};

#[test]
fn a_hearing_does_not_redirect_contact_or_promise_an_unregistered_handoff() {
    for draft in [
        "営業担当者または法務部門へ直接お問い合わせいただくことをお勧めします。",
        "ご連絡先をお知らせいただければ、改めてご説明します。",
        "調査して折り返しご連絡します。",
        "担当者におつなぎしました。",
    ] {
        assert_eq!(keep_hearing_in_chat(draft.to_owned()), ASK_IN_CHAT);
    }
    for draft in [
        "特注の刺繍はご購入時のものですか、それともご購入後に追加されましたか。",
        "購入されたのは店頭の窓口とオンラインストアのどちらですか。",
        "担当者からこれまでにどのような説明を受けましたか。",
    ] {
        assert_eq!(keep_hearing_in_chat(draft.to_owned()), draft);
    }
}
