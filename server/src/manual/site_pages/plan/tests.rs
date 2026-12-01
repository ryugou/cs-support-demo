use super::*;
use crate::manual::site_pages::input::PageSection;

const SCHEMA: &str = "agent-7c1e9a52-3d4b-4f6a-8e2c-5b9d0a1f3e47";

fn page() -> SitePage {
    SitePage {
        url: "https://example.com/ja/guide".into(),
        title: "設定ガイド".into(),
        language: "ja".into(),
        fetched_at: "2026-11-30T10:00:00+09:00".into(),
        sections: vec![
            PageSection {
                heading: String::new(),
                text: "はじめに。".into(),
                product_models: vec![],
            },
            PageSection {
                heading: "手順".into(),
                text: "操作してください。".repeat(200),
                product_models: vec![],
            },
        ],
        product_models: vec!["ADC-V724".into()],
    }
}

fn attr<'a>(node: &'a GraphNode, key: &str) -> Option<&'a str> {
    node.attributes
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

#[test]
fn plans_document_chunks_attributes_and_edges() {
    let plan = plan_pages(SCHEMA, &[page()]).expect("plan");
    let page = &plan[0];
    let doc_key = doc_key("https://example.com/ja/guide");
    assert_eq!(
        page.doc_node.id,
        format!("{SCHEMA}:gen1:ManualDocument:{doc_key}")
    );
    assert_eq!(
        attr(&page.doc_node, "source_url"),
        Some("https://example.com/ja/guide")
    );
    assert!(page.sections.len() >= 3);
    let first = &page.sections[0];
    assert_eq!(
        first.id(),
        format!("{SCHEMA}:gen1:ManualSection:{doc_key}-s0-c0")
    );
    assert_eq!(attr(&first.node, "title"), Some("設定ガイド"));
    assert_eq!(attr(&first.node, "source_lang"), Some("ja"));
    assert_eq!(
        attr(&first.node, "fetched_at"),
        Some("2026-11-30T10:00:00+09:00")
    );
    assert_eq!(
        attr(&first.node, "content_hash"),
        Some(first.content_hash.as_str())
    );
    let edge_types: Vec<(&str, &str)> = first
        .edges
        .iter()
        .map(|e| (e.edge_type.as_str(), e.to_id.as_str()))
        .collect();
    let product = format!("{SCHEMA}:gen1:Product:ADC-V724");
    assert_eq!(
        edge_types,
        vec![("HAS_SECTION", first.id()), ("DESCRIBES", product.as_str())]
    );
    let orders: Vec<&str> = page
        .sections
        .iter()
        .filter_map(|s| attr(&s.node, "order"))
        .collect();
    let expected: Vec<String> = (0..page.sections.len()).map(|i| i.to_string()).collect();
    assert_eq!(orders, expected);
    assert!(attr(&page.sections[1].node, "breadcrumb")
        .is_some_and(|b| b.starts_with("設定ガイド > 手順 (1/")));
    let stored: String = page.sections[1..]
        .iter()
        .filter_map(|s| attr(&s.node, "body"))
        .collect();
    assert_eq!(stored, "操作してください。".repeat(200));
}

#[test]
fn hash_ignores_fetched_at_but_tracks_content_and_products() {
    let base = plan_pages(SCHEMA, &[page()]).expect("plan");
    let hash = |p: &[PlannedPage]| p[0].sections[0].content_hash.clone();
    let mut refetched = page();
    refetched.fetched_at = "2026-12-01T10:00:00+09:00".into();
    assert_eq!(
        hash(&base),
        hash(&plan_pages(SCHEMA, &[refetched]).expect("plan"))
    );
    let mut other_products = page();
    other_products.product_models = vec!["ADC-V723".into()];
    assert_ne!(
        hash(&base),
        hash(&plan_pages(SCHEMA, &[other_products]).expect("plan"))
    );
    let mut other_text = page();
    other_text.sections[0].text = "はじめに!".into();
    assert_ne!(
        hash(&base),
        hash(&plan_pages(SCHEMA, &[other_text]).expect("plan"))
    );
    assert_eq!(
        hash(&base),
        hash(&plan_pages(SCHEMA, &[page()]).expect("plan"))
    );
}

#[test]
fn section_models_add_to_the_page_models_without_duplicate_edges() {
    let mut input = page();
    input.sections[0].product_models = vec!["ADC-V724".into(), "ADC-V723".into()];
    let plan = plan_pages(SCHEMA, &[input]).expect("plan");
    let sections = &plan[0].sections;
    let edge_targets = |s: &PlannedSection| {
        s.edges
            .iter()
            .filter(|e| e.edge_type == "DESCRIBES")
            .map(|e| e.to_id.clone())
            .collect::<Vec<_>>()
    };
    let common = manual_node_id(SCHEMA, KIND_PRODUCT, "ADC-V724");
    let additional = manual_node_id(SCHEMA, KIND_PRODUCT, "ADC-V723");
    assert_eq!(edge_targets(&sections[0]), vec![additional, common.clone()]);
    assert_eq!(edge_targets(&sections[1]), vec![common]);
}

#[test]
fn pending_node_differs_only_in_content_hash() {
    let plan = plan_pages(SCHEMA, &[page()]).expect("plan");
    let section = &plan[0].sections[0];
    let pending = section.pending_node();
    assert_eq!(
        attr(&pending, "content_hash"),
        Some(format!("pending:{}", section.content_hash).as_str())
    );
    assert_eq!(pending.attributes.len(), section.node.attributes.len());
}
