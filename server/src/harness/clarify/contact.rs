pub(super) const HEARING_SCOPE: &str = "- 今はこの会話で状況を確認する段階です。顧客が答えられる事実のうち、相談に必要な点を尋ねてください。部署・外部窓口への連絡を案内したり、連絡先を尋ねたり、折り返しや取次を約束したりしないでください。担当者への取次は実際に受付が成立したときにシステムが案内します。\n";

const ASK_IN_CHAT: &str = "今回のご相談の経緯を、この会話でもう少し教えていただけますか。";

pub(super) fn keep_hearing_in_chat(text: String) -> String {
    let refers_to_staff = ["担当", "部署", "部門", "窓口", "営業部", "法務部"]
        .iter()
        .any(|term| text.contains(term));
    let directs_to_staff = refers_to_staff
        && [
            "直接お問い合わせ",
            "へお問い合わせ",
            "にお問い合わせくださ",
            "までお問い合わせ",
            "までご連絡",
            "へご連絡",
            "へご相談ください",
        ]
        .iter()
        .any(|term| text.contains(term));
    let requests_contact = [
        "連絡先をお知らせ",
        "連絡先を教え",
        "電話番号をお知らせ",
        "電話番号を教え",
        "メールアドレスをお知らせ",
        "メールアドレスを教え",
    ]
    .iter()
    .any(|term| text.contains(term));
    let promises_contact = [
        "折り返しご連絡",
        "折り返し連絡",
        "担当者からご連絡",
        "取り次ぎました",
        "おつなぎしました",
    ]
    .iter()
    .any(|term| text.contains(term));
    if directs_to_staff || requests_contact || promises_contact {
        return ASK_IN_CHAT.to_owned();
    }
    text
}

#[cfg(test)]
mod tests;
