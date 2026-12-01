use super::*;

fn non_whitespace(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

#[test]
fn short_text_is_one_trimmed_chunk() {
    assert_eq!(split_text("  本文です。 \n", 100), vec!["本文です。"]);
}

#[test]
fn long_text_is_split_at_sentence_ends_without_losing_text() {
    let text = "電源を入れてください。".repeat(300);
    let chunks = split_text(&text, MAX_CHUNK_CHARS);
    assert!(chunks.len() > 1);
    assert!(chunks.iter().all(|c| c.chars().count() <= MAX_CHUNK_CHARS));
    assert!(chunks.iter().all(|c| c.ends_with('。')));
    assert_eq!(non_whitespace(&chunks.concat()), non_whitespace(&text));
}

#[test]
fn text_without_breaks_is_cut_hard_and_keeps_the_remainder() {
    let text = "あ".repeat(25);
    let chunks = split_text(&text, 10);
    assert_eq!(
        chunks.iter().map(|c| c.chars().count()).collect::<Vec<_>>(),
        vec![10, 10, 5]
    );
    assert_eq!(chunks.concat(), text);
}

#[test]
fn exact_multiple_of_the_limit_has_no_empty_tail() {
    let chunks = split_text(&"x".repeat(20), 10);
    assert_eq!(chunks.len(), 2);
}

#[test]
fn paragraph_breaks_are_preferred_and_whitespace_only_is_dropped() {
    let text = format!(
        "{}\n\n{}",
        "a b c ".repeat(5).trim(),
        "d e f ".repeat(5).trim()
    );
    let chunks = split_text(&text, 40);
    assert_eq!(chunks.len(), 2);
    assert!(chunks[0].starts_with('a') && chunks[0].ends_with('c'));
    assert!(chunks[1].starts_with('d'));
    assert_eq!(non_whitespace(&chunks.concat()), non_whitespace(&text));
    assert!(split_text(" \n\t ", 10).is_empty());
}
