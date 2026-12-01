use std::collections::{HashMap, HashSet};

use super::{
    content_runs, nfkc_lowercase, score_against_corpus_ranked, ManualScoring, SectionScore,
};
use crate::manual::schema_ids::KIND_PRODUCT;
use crate::manual::site_pages::plan::DOC_KEY_PREFIX;
use crate::proto::graphrag::{GetGraphSnapshotResponse, GraphNode};
use crate::resolve::normalize_key;

pub(super) fn include_named_product_scores(
    question: &str,
    question_key: &str,
    sections: &[&GraphNode],
    bodies: &[String],
    snapshot: &GetGraphSnapshotResponse,
    scores: &mut [SectionScore],
) {
    let subject = question.trim_end_matches(['。', '？', '?', ' ', '　']);
    let subject = subject.strip_suffix("教えてください").unwrap_or(subject);
    let runs = content_runs(subject);
    let titles: HashMap<_, _> = sections
        .iter()
        .zip(bodies)
        .filter(|(s, _)| {
            s.attributes
                .get("doc_key")
                .is_some_and(|k| k.starts_with(DOC_KEY_PREFIX))
        })
        .filter_map(|(s, body)| {
            let raw = s.attributes.get("title")?;
            let title = normalize_key(raw);
            (!title.is_empty() && question_key.contains(&title) && covers_subject(&runs, raw, body))
                .then_some((s.node_id.as_str(), title))
        })
        .collect();
    if titles.is_empty() {
        return;
    }
    let mut products = HashMap::new();
    for node in snapshot
        .nodes
        .iter()
        .filter(|n| n.node_type == KIND_PRODUCT)
    {
        if let Some(name) = node.attributes.get("name") {
            products
                .entry(normalize_key(name))
                .and_modify(|id| *id = None)
                .or_insert(Some(node.node_id.as_str()));
        }
    }
    let linked: HashSet<_> = snapshot
        .edges
        .iter()
        .filter(|e| e.edge_type == "DESCRIBES")
        .filter_map(|e| {
            (products.get(titles.get(e.from_id.as_str())?)? == &Some(e.to_id.as_str()))
                .then_some(e.from_id.as_str())
        })
        .collect();
    if linked.is_empty() {
        return;
    }
    let with_names = score_against_corpus_ranked(subject, bodies, &ManualScoring::default());
    for ((node, score), with_name) in sections.iter().zip(scores).zip(with_names) {
        if linked.contains(node.node_id.as_str()) {
            score.score = score.score.max(with_name.score);
        }
    }
}

fn covers_subject(runs: &[String], title: &str, body: &str) -> bool {
    let name: HashSet<_> = content_runs(title).into_iter().collect();
    let mut subject = runs.iter().filter(|run| !name.contains(*run)).peekable();
    let body = nfkc_lowercase(body);
    subject.peek().is_some() && subject.all(|run| body.contains(run))
}

#[cfg(test)]
mod tests;
