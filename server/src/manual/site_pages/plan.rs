use std::collections::BTreeSet;

use anyhow::{Context, Result};
use serde_json::json;

use super::chunk::{split_text, MAX_CHUNK_CHARS};
use super::input::SitePage;
use crate::manual::ingest_model::{
    build_document_node, build_section_graph, content_hash, ManualSectionInput,
};
use crate::manual::schema_ids::{manual_node_id, KIND_PRODUCT};
use crate::model::{GraphEdge, GraphNode};

/// Prefix of every `doc_key` this importer writes; nodes without it belong to other importers.
pub const DOC_KEY_PREFIX: &str = "site-";

const PENDING_HASH_PREFIX: &str = "pending:";

/// The graph rows and embedding input of one page.
#[derive(Debug, Clone)]
pub struct PlannedPage {
    /// The `ManualDocument` node of the page.
    pub doc_node: GraphNode,
    /// The `ManualSection` chunks of the page in reading order.
    pub sections: Vec<PlannedSection>,
}

/// The graph rows and embedding input of one stored section chunk.
#[derive(Debug, Clone)]
pub struct PlannedSection {
    /// The `ManualSection` node carrying the final `content_hash`.
    pub node: GraphNode,
    /// `HAS_SECTION` and `DESCRIBES` edges of the chunk.
    pub edges: Vec<GraphEdge>,
    /// Text embedded for the chunk's search vector.
    pub embed_text: String,
    /// Hash of everything stored for the chunk except `fetched_at`.
    pub content_hash: String,
    /// `fetched_at` of the page the chunk came from.
    pub fetched_at: String,
    /// Node ids of the `Product` nodes the chunk describes.
    pub product_ids: BTreeSet<String>,
}

impl PlannedSection {
    /// Returns the node id of the chunk.
    pub fn id(&self) -> &str {
        &self.node.id
    }

    /// Returns the chunk node with a `content_hash` that marks it as not yet committed.
    pub fn pending_node(&self) -> GraphNode {
        let mut node = self.node.clone();
        set_attr(
            &mut node,
            "content_hash",
            &format!("{PENDING_HASH_PREFIX}{}", self.content_hash),
        );
        node
    }
}

/// Returns the deterministic `doc_key` of a canonical page URL.
pub fn doc_key(url: &str) -> String {
    format!("{DOC_KEY_PREFIX}{}", &content_hash(url)[..24])
}

/// Builds the nodes, edges, hashes, and embedding texts of every page for `schema`.
///
/// # Errors
///
/// Returns an error when a page holds more chunks than an `i32` order can number.
pub fn plan_pages(schema: &str, pages: &[SitePage]) -> Result<Vec<PlannedPage>> {
    pages.iter().map(|page| plan_page(schema, page)).collect()
}

fn plan_page(schema: &str, page: &SitePage) -> Result<PlannedPage> {
    let doc_key = doc_key(&page.url);
    let doc_node = build_document_node(schema, &doc_key, &page.title, &page.url, &page.fetched_at);
    let mut sections = Vec::new();
    for (section_index, section) in page.sections.iter().enumerate() {
        let heading = section.heading.trim();
        let title = if heading.is_empty() {
            page.title.trim()
        } else {
            heading
        };
        let chunks = split_text(&section.text, MAX_CHUNK_CHARS);
        let chunk_count = chunks.len();
        let product_models: Vec<_> = page
            .product_models
            .iter()
            .chain(&section.product_models)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .cloned()
            .collect();
        for (chunk_index, body) in chunks.into_iter().enumerate() {
            let order = i32::try_from(sections.len()).context("page has too many chunks")?;
            let breadcrumb = match chunk_count {
                1 => format!("{} > {title}", page.title.trim()),
                _ => format!(
                    "{} > {title} ({}/{chunk_count})",
                    page.title.trim(),
                    chunk_index + 1
                ),
            };
            let input = ManualSectionInput {
                slug: format!("{doc_key}-s{section_index}-c{chunk_index}"),
                title: title.to_owned(),
                body,
                source_url: page.url.clone(),
                breadcrumb,
                section_no: None,
                order,
                parent_slug: None,
                product_models: product_models.clone(),
                signal_values: Vec::new(),
                body_original: None,
                original_hash: None,
                concept_keys: Vec::new(),
            };
            sections.push(plan_section(schema, &doc_key, page, &input)?);
        }
    }
    Ok(PlannedPage { doc_node, sections })
}

fn plan_section(
    schema: &str,
    doc_key: &str,
    page: &SitePage,
    input: &ManualSectionInput,
) -> Result<PlannedSection> {
    let embed_text = format!("{}\n{}", input.breadcrumb, input.body);
    let product_ids: BTreeSet<String> = input
        .product_models
        .iter()
        .map(|model| manual_node_id(schema, KIND_PRODUCT, model))
        .collect();
    let hash = content_hash(
        &json!([
            page.language,
            input.source_url,
            input.title,
            input.breadcrumb,
            input.body,
            input.order,
            product_ids,
            embed_text,
        ])
        .to_string(),
    );
    let build = build_section_graph(schema, doc_key, input, &hash);
    let mut node = build
        .nodes
        .into_iter()
        .next()
        .context("section graph has no section node")?;
    set_attr(&mut node, "source_lang", &page.language);
    set_attr(&mut node, "fetched_at", &page.fetched_at);
    Ok(PlannedSection {
        node,
        edges: build.edges,
        embed_text,
        content_hash: hash,
        fetched_at: page.fetched_at.clone(),
        product_ids,
    })
}

fn set_attr(node: &mut GraphNode, key: &str, value: &str) {
    match node.attributes.iter_mut().find(|(k, _)| k == key) {
        Some((_, v)) => *v = value.to_owned(),
        None => node.attributes.push((key.to_owned(), value.to_owned())),
    }
}

#[cfg(test)]
mod tests;
