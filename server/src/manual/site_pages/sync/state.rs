use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{bail, Context, Result};

use super::{with_retry, DbState, ExistingSection, RetryPolicy};
use crate::manual::schema_ids::{manual_node_id, KIND_DOC, KIND_PRODUCT, KIND_SECTION};
use crate::manual::site_pages::input::SitePage;
use crate::manual::site_pages::plan::DOC_KEY_PREFIX;
use crate::vegapunk::VegapunkClient;

const NODE_PAGE_SIZE: i32 = 200;
const VECTOR_PAGE_SIZE: i32 = 2000;

pub(super) async fn ensure_schema(client: &VegapunkClient, schema: &str) -> Result<()> {
    let yaml = client.get_schema(schema).await?.with_context(|| {
        format!("schema {schema} does not exist; the operator must create it before importing")
    })?;
    let value: serde_yaml::Value =
        serde_yaml::from_str(&yaml).with_context(|| format!("parse schema {schema}"))?;
    for node_type in [KIND_DOC, KIND_SECTION, KIND_PRODUCT] {
        if !value["nodes"][node_type].is_mapping() {
            bail!("schema {schema} does not declare the {node_type} node type");
        }
    }
    if value["nodes"][KIND_SECTION]["attributes"]["fetched_at"].is_null() {
        bail!("schema {schema} does not declare ManualSection.fetched_at");
    }
    for edge_type in ["HAS_SECTION", "DESCRIBES"] {
        if value["edges"][edge_type].is_null() {
            bail!("schema {schema} does not declare the {edge_type} edge type");
        }
    }
    Ok(())
}

pub(super) async fn ensure_products(
    client: &VegapunkClient,
    schema: &str,
    pages: &[SitePage],
) -> Result<()> {
    let wanted: BTreeSet<&str> = pages
        .iter()
        .flat_map(|page| page.product_models.iter().map(String::as_str))
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let existing: HashSet<String> = client
        .query_nodes_paged(schema, KIND_PRODUCT, Vec::new(), NODE_PAGE_SIZE)
        .await?
        .into_iter()
        .map(|node| node.node_id)
        .collect();
    let missing: Vec<&str> = wanted
        .into_iter()
        .filter(|model| !existing.contains(&manual_node_id(schema, KIND_PRODUCT, model)))
        .collect();
    if !missing.is_empty() {
        bail!(
            "product_models without a Product node in {schema}: {missing:?}; register them with \
             ingest_products first; nothing was written"
        );
    }
    Ok(())
}

pub(super) async fn load_state(
    client: &VegapunkClient,
    schema: &str,
    retry: RetryPolicy,
) -> Result<DbState> {
    let is_ours = |attrs: &HashMap<String, String>| {
        attrs
            .get("doc_key")
            .is_some_and(|key| key.starts_with(DOC_KEY_PREFIX))
    };
    let sections = with_retry(retry, "read ManualSection nodes", || {
        client.query_nodes_paged(schema, KIND_SECTION, Vec::new(), NODE_PAGE_SIZE)
    })
    .await?;
    let documents = with_retry(retry, "read ManualDocument nodes", || {
        client.query_nodes_paged(schema, KIND_DOC, Vec::new(), NODE_PAGE_SIZE)
    })
    .await?;
    let vectors = with_retry(retry, "read vectors", || {
        client.get_vectors_paged(schema, VECTOR_PAGE_SIZE)
    })
    .await?;
    Ok(DbState {
        sections: sections
            .into_iter()
            .filter(|node| is_ours(&node.attributes))
            .map(|mut node| {
                let mut take = |key: &str| node.attributes.remove(key).unwrap_or_default();
                let existing = ExistingSection {
                    content_hash: take("content_hash"),
                    fetched_at: take("fetched_at"),
                };
                (node.node_id, existing)
            })
            .collect(),
        documents: documents
            .into_iter()
            .filter(|node| is_ours(&node.attributes))
            .map(|node| node.node_id)
            .collect(),
        vectors: vectors.into_iter().map(|v| (v.node_id, v.text)).collect(),
    })
}
