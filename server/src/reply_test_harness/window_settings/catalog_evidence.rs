use super::{urtect_fixture, WindowConversation, WindowOptions, WindowService};
use crate::harness::prompt_input::CATALOG_DATA_RULE;
use crate::reply_test_harness::llm_stub::{LlmKind, LlmRequest};
use crate::reply_test_harness::{Fixture, ReplyHarness};

const POCO: &str = "poco-headcover";
const POCO_NAME: &str = "Pocoくんドライバーヘッドカバー";
const POCO_PRICE: &str = "3,300円（税込）";
const MOMO: &str = "momo-headcover";
const MOMO_NAME: &str = "Momoくんドライバーヘッドカバー";
const MOMO_PRICE: &str = "2,750円（税込）";
const PRICE_ANSWER: &str = "（スタブ）価格の回答です。";

fn product_page(name: &str, price: &str, material: &str) -> String {
    format!(
        "{name}\n日本国内向けオンラインストア\n価格: {price}\n素材: {material}\n\
         ドライバー用のヘッドカバーです。"
    )
}

fn with_product_pages(fixture: Fixture) -> Fixture {
    fixture
        .product(POCO, POCO_NAME, &[])
        .product(MOMO, MOMO_NAME, &[])
        .manual_section(
            "sec-poco",
            POCO_NAME,
            &product_page(POCO_NAME, POCO_PRICE, "ポリエステル"),
            &[POCO],
            &[],
        )
        .manual_section(
            "sec-momo",
            MOMO_NAME,
            &product_page(MOMO_NAME, MOMO_PRICE, "ナイロン"),
            &[MOMO],
            &[],
        )
}

async fn start_with_pages(extend: fn(Fixture) -> Fixture) -> (ReplyHarness, WindowService) {
    let h = ReplyHarness::start(urtect_fixture()).await;
    let window = WindowService::start_with(
        &h,
        WindowOptions {
            extend_fixture: Some(extend),
            ..WindowOptions::default()
        },
    )
    .await;
    h.llm().respond_classify(&["price_question"], true);
    h.llm().respond_text(LlmKind::Reply, PRICE_ANSWER);
    (h, window)
}

#[tokio::test]
async fn a_product_page_answers_the_price_of_the_named_product_without_a_hearing() {
    let (h, window) = start_with_pages(with_product_pages).await;

    let turn = WindowConversation::new(&h, &window)
        .say(&format!(
            "{POCO_NAME}の日本国内向けオンラインストアでの税込価格を教えてください。"
        ))
        .await;

    assert_eq!(turn.reply_kind.as_deref(), Some("answer"), "{turn:?}");
    assert_eq!(turn.decision.as_deref(), Some("allowed:Manual"), "{turn:?}");
    assert_eq!(turn.reply_text, PRICE_ANSWER);
    assert!(turn.requests_of(LlmKind::Clarify).is_empty(), "{turn:?}");
    let draft = turn.requests_of(LlmKind::Reply);
    assert_eq!(draft.len(), 1, "{turn:?}");
    assert!(draft[0].user.contains(POCO_PRICE), "{}", draft[0].user);
    let models = h
        .case_attributes_in(&window.schema, &turn.case_id)
        .and_then(|case| case.attr("product_models").map(ToString::to_string));
    assert_eq!(models.as_deref(), Some(POCO), "{turn:?}");
}

#[tokio::test]
async fn a_product_page_does_not_answer_a_topic_it_does_not_state() {
    let (h, window) = start_with_pages(with_product_pages).await;

    let turn = WindowConversation::new(&h, &window)
        .say(&format!(
            "{POCO_NAME}の保証期間と修理の費用を教えてください。"
        ))
        .await;

    assert_ne!(turn.reply_kind.as_deref(), Some("answer"), "{turn:?}");
    assert!(turn.requests_of(LlmKind::Reply).is_empty(), "{turn:?}");
}

const POUCH: &str = "pocoくん-ミニサイズぬいぐるみ";
const POUCH_NAME: &str = "Pocoくんゴルフボールポーチ";
const POUCH_PRICE: &str = "通常価格 ¥4,400 JPY";

fn with_handle_page(fixture: Fixture) -> Fixture {
    fixture.product(POUCH, POUCH_NAME, &[]).manual_section(
        "sec-pouch",
        POUCH_NAME,
        &format!("{POUCH_NAME}\n{POUCH_PRICE}"),
        &[POUCH],
        &[],
    )
}

fn assert_names_products_by_their_registered_name(request: &LlmRequest) {
    assert!(
        request.system.contains(CATALOG_DATA_RULE),
        "{}",
        request.system
    );
    assert!(!request.system.contains(POUCH), "{}", request.system);
    assert!(
        request
            .user
            .split("</取扱製品一覧>")
            .next()
            .is_some_and(|block| block.contains(&format!("{POUCH}（{POUCH_NAME}）"))),
        "{}",
        request.user
    );
}

#[tokio::test]
async fn a_product_whose_model_is_a_readable_handle_is_heard_by_its_registered_name() {
    let (h, window) = start_with_pages(with_handle_page).await;

    let turn = WindowConversation::new(&h, &window)
        .say(&format!(
            "{POUCH_NAME}の日本の公式オンラインストアの表示価格を教えてください。"
        ))
        .await;

    let models = h
        .case_attributes_in(&window.schema, &turn.case_id)
        .and_then(|case| case.attr("product_models").map(ToString::to_string));
    assert_eq!(models.as_deref(), Some(POUCH), "{turn:?}");
    let hearing = turn.requests_of(LlmKind::Clarify);
    assert_eq!(hearing.len(), 1, "{turn:?}");
    assert_names_products_by_their_registered_name(hearing[0]);
}

#[tokio::test]
async fn a_product_whose_model_is_a_readable_handle_is_answered_by_its_registered_name() {
    let (h, window) = start_with_pages(with_handle_page).await;

    let turn = WindowConversation::new(&h, &window)
        .say(&format!("{POUCH_NAME}の通常価格はいくらですか"))
        .await;

    assert_eq!(turn.reply_kind.as_deref(), Some("answer"), "{turn:?}");
    let draft = turn.requests_of(LlmKind::Reply);
    assert_eq!(draft.len(), 1, "{turn:?}");
    assert_names_products_by_their_registered_name(draft[0]);
    assert!(draft[0].user.contains(POUCH_PRICE), "{}", draft[0].user);
}

#[tokio::test]
async fn an_unpublished_warranty_stays_in_the_current_case_until_a_handoff_is_accepted() {
    let (h, window) = start_with_pages(with_handle_page).await;
    h.llm().respond_text(
        LlmKind::Clarify,
        "営業担当者または法務部門へ直接お問い合わせいただくことをお勧めします。",
    );
    let turn = WindowConversation::new(&h, &window)
        .say(&format!(
            "{POUCH_NAME}を加工した場合の保証期間と破損時の補償条件を教えてください。"
        ))
        .await;
    assert_eq!(turn.reply_kind.as_deref(), Some("clarify"), "{turn:?}");
    let draft = turn.requests_of(LlmKind::Clarify);
    assert_eq!(draft.len(), 1);
    assert!(draft[0].system.contains("顧客が答えられる事実"));
    assert!(turn.reply_text.contains("この会話"), "{}", turn.reply_text);
    assert!(!turn.reply_text.contains("法務部門"));
    assert!(!turn.reply_text.contains("受付番号"));
}
