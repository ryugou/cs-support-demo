use std::collections::HashMap;
use std::sync::Arc;

use super::*;
use crate::corpus::CorpusLoader;
use crate::harness::signal::SignalSet;
use crate::manual::retrieval::ManualStore;
use crate::manual::schema_ids::KIND_SECTION;
use crate::proto::graphrag::GraphEdge;
use crate::vegapunk::VegapunkClient;

const NAME: &str = "Pocoドライバーヘッドカバー";
const OTHER_NAME: &str = "Momoドライバーヘッドカバー";
const CATALOG_DOC: &str = "site-catalog";
const QUESTION: &str = "Pocoドライバーヘッドカバーの表示価格を教えてください";

fn product(id: &str, name: &str, model: &str) -> GraphNode {
    GraphNode {
        node_id: id.into(),
        node_type: KIND_PRODUCT.into(),
        attributes: HashMap::from([("model".into(), model.into()), ("name".into(), name.into())]),
        ..GraphNode::default()
    }
}

fn section(id: &str, name: &str, doc: &str) -> GraphNode {
    GraphNode {
        node_id: id.into(),
        node_type: KIND_SECTION.into(),
        attributes: HashMap::from([
            ("section_key".into(), id.into()),
            ("title".into(), name.into()),
            ("doc_key".into(), doc.into()),
            ("body".into(), format!("{name}\n表示価格 3,300円")),
        ]),
        ..GraphNode::default()
    }
}

fn describes(from_id: &str, to_id: &str) -> GraphEdge {
    GraphEdge {
        from_id: from_id.into(),
        to_id: to_id.into(),
        edge_type: "DESCRIBES".into(),
        ..GraphEdge::default()
    }
}

fn fixture() -> GetGraphSnapshotResponse {
    GetGraphSnapshotResponse {
        nodes: vec![
            product("p", NAME, "poco-ドライバーヘッドカバー"),
            product("m", OTHER_NAME, "momo-ドライバーヘッドカバー"),
            section("linked", NAME, CATALOG_DOC),
            section("wrong-target", NAME, CATALOG_DOC),
            section("other-name", OTHER_NAME, CATALOG_DOC),
            section("no-link", NAME, CATALOG_DOC),
            section("usual-manual", NAME, "guide"),
        ],
        edges: vec![
            describes("linked", "p"),
            describes("wrong-target", "m"),
            describes("other-name", "m"),
            describes("usual-manual", "p"),
        ],
        ..GetGraphSnapshotResponse::default()
    }
}

#[tokio::test]
async fn the_linked_sales_name_contributes_only_to_its_own_published_product_row() {
    let db = Arc::new(VegapunkClient::connect_lazy("http://127.0.0.1:1", "test").unwrap());
    let store = ManualStore::new(db.clone(), Arc::new(CorpusLoader::new(db)), true);
    let snapshot = fixture();
    let search = |q| {
        store
            .search_with_snapshot("agent", q, &SignalSet::new(), None, 10, &snapshot, &[])
            .unwrap()
    };
    let prices = search(QUESTION);
    assert_eq!(prices[0].section_key, "linked");
    assert!(prices[0].score >= 0.6, "{prices:?}");
    for hit in prices.iter().skip(1) {
        assert!(hit.score < prices[0].score, "{hit:?}");
    }
    let unknown = search("Pocoドライバーヘッドカバーの保証期間と破損時の補償条件を教えてください");
    assert!(unknown.iter().all(|h| h.score < 0.6), "{unknown:?}");
}

#[test]
fn an_ambiguous_sales_name_does_not_raise_the_price_evidence_score() {
    let mut snapshot = fixture();
    snapshot.nodes.push(product("p2", NAME, "poco-alternate"));
    let sections: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| n.node_type == KIND_SECTION)
        .collect();
    let bodies: Vec<_> = sections
        .iter()
        .map(|n| n.attributes["body"].clone())
        .collect();
    let mut scores = vec![
        SectionScore {
            score: 0.0,
            density: 0.0
        };
        sections.len()
    ];
    include_named_product_scores(
        QUESTION,
        &normalize_key(QUESTION),
        &sections,
        &bodies,
        &snapshot,
        &mut scores,
    );
    assert!(scores.iter().all(|s| s.score == 0.0));
}

#[test]
fn a_product_name_and_sales_channel_alone_do_not_cover_an_unpublished_attribute() {
    let body = format!("{NAME}\n公式オンラインストア（日本）\n表示価格 3,300円");
    for request in [
        "",
        "の素材",
        "の日本の公式オンラインストアでの保証期間",
        "の税込価格",
    ] {
        assert!(
            !covers_subject(&content_runs(&format!("{NAME}{request}")), NAME, &body),
            "{request}"
        );
    }
    assert!(covers_subject(
        &content_runs(&format!("{NAME}の日本の公式オンラインストアの表示価格")),
        NAME,
        &body
    ));
}
