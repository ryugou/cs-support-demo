use super::*;

fn line(url: &str, extra: &str) -> String {
    format!(
        r#"{{"url":"{url}","title":"設定ガイド","language":"ja","fetched_at":"2026-11-30T10:00:00+09:00","sections":[{{"heading":"概要","text":"本文"}}]{extra}}}"#
    )
}

#[test]
fn parses_a_valid_corpus_and_canonicalizes_urls() {
    let jsonl = format!(
        "{}\n\n{}\n",
        line("https://Example.com/ja/guide", ""),
        line(
            "https://example.com/ja/日本語",
            r#","product_models":["ADC-V724"]"#
        )
    );
    let pages = parse_pages(&jsonl).expect("valid corpus");
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].url, "https://example.com/ja/guide");
    assert!(pages[0].product_models.is_empty());
    assert_eq!(
        pages[1].url,
        "https://example.com/ja/%E6%97%A5%E6%9C%AC%E8%AA%9E"
    );
    assert_eq!(pages[1].product_models, vec!["ADC-V724".to_string()]);
    assert_eq!(pages[1].sections[0].heading, "概要");
}

#[test]
fn reports_every_invalid_line_with_its_number() {
    let jsonl = [
        line("http://example.com/a", ""),
        line("https://example.com/b#top", ""),
        line("https://example.com/c", "").replace("\"ja\"", "\"日本語\""),
        line("https://example.com/d", "").replace("2026-11-30T10:00:00+09:00", "2026/11/30"),
        line("https://example.com/e", "").replace("\"text\":\"本文\"", "\"text\":\"  \""),
        line("https://example.com/f", r#","extra":1"#),
        line("https://example.com/g", r#","product_models":["A","A"]"#),
        line("https://example.com/h", r#","product_models":[" A"]"#),
        line("https://example.com/i", "").replace(r#"[{"heading":"概要","text":"本文"}]"#, "[]"),
        line("https://example.com/j", "").replace("\"設定ガイド\"", "\" \""),
        "not json".to_string(),
        line("https://example.com/k", ""),
        line("https://example.com/k", ""),
    ]
    .join("\n");
    let err = format!("{:#}", parse_pages(&jsonl).expect_err("invalid corpus"));
    assert!(err.contains("12 invalid line(s)"), "{err}");
    for expected in [
        "line 1: url",
        "line 2: url",
        "line 3: language",
        "line 4: fetched_at",
        "line 5: sections[0].text is blank",
        "line 6: unknown field `extra`",
        "line 7: product_models lists \"A\" twice",
        "line 8: product_models entry",
        "line 9: sections is empty",
        "line 10: title is blank",
        "line 11:",
        "line 13: duplicate url https://example.com/k",
    ] {
        assert!(err.contains(expected), "missing {expected:?} in {err}");
    }
    assert!(!err.contains("line 12"), "{err}");
}

#[test]
fn rejects_an_empty_corpus() {
    let err = format!("{:#}", parse_pages("\n  \n").expect_err("empty"));
    assert!(err.contains("no page"), "{err}");
}

#[test]
fn rejects_invalid_section_product_models() {
    for models in [r#"[" A"]"#, r#"["A","A"]"#, "null"] {
        let jsonl = line("https://example.com/list", "").replace(
            r#""text":"本文""#,
            &format!(r#""text":"本文","product_models":{models}"#),
        );
        assert!(parse_pages(&jsonl).is_err(), "{jsonl}");
    }
}

#[test]
fn accepts_an_empty_heading_and_region_tags() {
    let jsonl = line("https://example.com/a", "")
        .replace("\"概要\"", "\"\"")
        .replace("\"ja\"", "\"zh-Hant-TW\"");
    let pages = parse_pages(&jsonl).expect("valid");
    assert_eq!(pages[0].language, "zh-Hant-TW");
    assert_eq!(pages[0].sections[0].heading, "");
}
