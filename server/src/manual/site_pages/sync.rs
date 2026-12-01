use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tonic::Code;

use self::state::{ensure_products, ensure_schema, load_state};
use super::input::SitePage;
use super::plan::{plan_pages, PlannedPage, PlannedSection};
use crate::manual::schema_ids::{KIND_PRODUCT, KIND_SECTION};
use crate::manual::vectors::{embed_all, vector_entry, EMBED_CONCURRENCY};
use crate::model::{GraphEdge, GraphNode};
use crate::vegapunk::{VectorUpsertEntry, VegapunkClient};

mod state;

const NEIGHBOR_PAGE_SIZE: i32 = 1000;
const MAX_NODES_PER_BATCH: usize = 400;
const MAX_LISTED_FAILURES: usize = 20;

/// How often and how slowly a transient vegapunk error is retried.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// Total attempts per call, including the first.
    pub attempts: u32,
    /// Delay before the second attempt; each later delay doubles.
    pub base_delay: Duration,
}

/// Target and behaviour of one import run.
#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Existing physical schema to write, `agent-<project_id>`.
    pub schema: String,
    /// Reads and plans without writing when true.
    pub dry_run: bool,
    /// Largest number of chunks embedded and committed together.
    pub batch_size: usize,
    /// Retry behaviour for transient errors.
    pub retry: RetryPolicy,
}

/// Rows already in the schema that the input no longer produces; they are never deleted.
#[derive(Debug, Default, Serialize)]
pub struct StaleReport {
    /// `ManualDocument` node ids whose page is absent from the input.
    pub documents: Vec<String>,
    /// `ManualSection` node ids the input no longer produces.
    pub sections: Vec<String>,
    /// `DESCRIBES` edges, as `section -> product`, the input no longer produces.
    pub describes_edges: Vec<String>,
}

impl StaleReport {
    /// Returns true when no stale row was found.
    pub fn is_empty(&self) -> bool {
        self.documents.is_empty() && self.sections.is_empty() && self.describes_edges.is_empty()
    }
}

/// Counts and outcome of one import run.
#[derive(Debug, Default, Serialize)]
pub struct ImportReport {
    /// Schema the run read and wrote.
    pub schema: String,
    /// True when the run wrote nothing by request.
    pub dry_run: bool,
    /// Pages in the input.
    pub pages: usize,
    /// Section chunks the input produces.
    pub sections: usize,
    /// Chunks whose committed node and vector already matched the input.
    pub already_complete: usize,
    /// Complete chunks whose node is rewritten only to update `fetched_at`.
    pub fetched_at_refreshed: usize,
    /// Chunks that need embedding and a commit.
    pub to_embed: usize,
    /// Chunks embedded by this run.
    pub embedded: usize,
    /// Write batches committed by this run.
    pub batches: usize,
    /// Sum of `upserted_count` returned by vector upserts.
    pub upserted_vectors: i64,
    /// Sum of `upserted_count` returned by node upserts.
    pub upserted_nodes: i64,
    /// Sum of `upserted_count` returned by edge upserts.
    pub upserted_edges: i64,
    /// Chunks read back with the expected committed hash and a matching vector.
    pub verified_sections: usize,
    /// Documents read back after the run.
    pub verified_documents: usize,
    /// Stale rows that block the run.
    pub stale: StaleReport,
    /// True when every chunk and document was read back as committed.
    pub complete: bool,
}

impl ImportReport {
    /// Fails when the run found stale rows, so that stale answers never pass as success.
    ///
    /// # Errors
    ///
    /// Returns an error naming the stale row counts when any stale row was found.
    pub fn ensure_no_stale(&self) -> Result<()> {
        if self.stale.is_empty() {
            return Ok(());
        }
        bail!(
            "schema {} holds rows the input no longer produces ({} document(s), {} section(s), \
             {} DESCRIBES edge(s)); nothing was written and nothing was deleted; see the stale \
             list in the report",
            self.schema,
            self.stale.documents.len(),
            self.stale.sections.len(),
            self.stale.describes_edges.len()
        )
    }
}

#[derive(Debug)]
struct ExistingSection {
    content_hash: String,
    fetched_at: String,
}

#[derive(Debug, Default)]
struct DbState {
    sections: HashMap<String, ExistingSection>,
    documents: HashSet<String>,
    vectors: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkState {
    Complete,
    Refresh,
    Write,
}

#[derive(Default)]
struct Batch<'a> {
    documents: Vec<&'a GraphNode>,
    refresh: Vec<&'a PlannedSection>,
    write: Vec<&'a PlannedSection>,
}

impl Batch<'_> {
    fn node_count(&self) -> usize {
        self.documents.len() + self.refresh.len() + self.write.len()
    }
}

/// Imports validated pages into an existing agent schema and verifies the result by reading it
/// back.
///
/// Chunks whose committed node and vector already match the input are not embedded again. A
/// chunk is committed only after its vector, node, and edges are written, so a run stopped at any
/// point can be repeated.
///
/// # Errors
///
/// Returns an error when the schema is missing or lacks the manual node types, when a listed
/// product model has no `Product` node, when a vegapunk call fails after its retries, or when the
/// read-back does not show every chunk and document committed. Stale rows are returned in the
/// report, not as an error, and stop the run before any write.
pub async fn import_site_pages(
    client: &VegapunkClient,
    options: &ImportOptions,
    pages: &[SitePage],
) -> Result<ImportReport> {
    let schema = options.schema.as_str();
    ensure_schema(client, schema).await?;
    let plan = plan_pages(schema, pages)?;
    ensure_products(client, schema, &plan).await?;
    let db = load_state(client, schema, options.retry).await?;
    let mut report = ImportReport {
        schema: schema.to_owned(),
        dry_run: options.dry_run,
        pages: plan.len(),
        stale: find_stale(client, schema, &plan, &db, options.retry).await?,
        ..ImportReport::default()
    };
    for section in plan.iter().flat_map(|page| &page.sections) {
        report.sections += 1;
        match classify(section, &db) {
            ChunkState::Complete => report.already_complete += 1,
            ChunkState::Refresh => report.fetched_at_refreshed += 1,
            ChunkState::Write => report.to_embed += 1,
        }
    }
    if options.dry_run || !report.stale.is_empty() {
        return Ok(report);
    }
    write_all(client, options, &plan, &db, &mut report).await?;
    verify(client, schema, &plan, options.retry, &mut report).await?;
    Ok(report)
}

async fn find_stale(
    client: &VegapunkClient,
    schema: &str,
    plan: &[PlannedPage],
    db: &DbState,
    retry: RetryPolicy,
) -> Result<StaleReport> {
    let planned_docs: HashSet<&str> = plan.iter().map(|p| p.doc_node.id.as_str()).collect();
    let planned: HashMap<&str, &PlannedSection> = plan
        .iter()
        .flat_map(|p| &p.sections)
        .map(|s| (s.id(), s))
        .collect();
    let mut stale = StaleReport {
        documents: sorted(
            db.documents
                .iter()
                .filter(|id| !planned_docs.contains(id.as_str())),
        ),
        sections: sorted(
            db.sections
                .keys()
                .filter(|id| !planned.contains_key(id.as_str())),
        ),
        describes_edges: Vec::new(),
    };
    for (id, existing) in &db.sections {
        let Some(section) = planned.get(id.as_str()) else {
            continue;
        };
        if existing.content_hash == section.content_hash {
            continue;
        }
        let old_targets = with_retry(retry, "read DESCRIBES edges", || {
            client.traverse_neighbor_ids(
                schema,
                KIND_PRODUCT,
                "DESCRIBES",
                "outgoing",
                id,
                NEIGHBOR_PAGE_SIZE,
            )
        })
        .await?;
        stale.describes_edges.extend(
            old_targets
                .into_iter()
                .filter(|target| !section.product_ids.contains(target))
                .map(|target| format!("{id} -> {target}")),
        );
    }
    stale.describes_edges.sort();
    Ok(stale)
}

fn sorted<'a>(ids: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut ids: Vec<String> = ids.cloned().collect();
    ids.sort();
    ids
}

fn classify(section: &PlannedSection, db: &DbState) -> ChunkState {
    let Some(existing) = db.sections.get(section.id()) else {
        return ChunkState::Write;
    };
    let committed = existing.content_hash == section.content_hash
        && vector_matches(db.vectors.get(section.id()), &section.embed_text);
    match (committed, existing.fetched_at == section.fetched_at) {
        (false, _) => ChunkState::Write,
        (true, true) => ChunkState::Complete,
        (true, false) => ChunkState::Refresh,
    }
}

fn vector_matches(stored: Option<&String>, expected: &str) -> bool {
    let Some(stored) = stored else {
        return false;
    };
    let stored = stored.trim_end_matches(['…', '.']);
    stored == expected || (!stored.is_empty() && expected.starts_with(stored))
}

fn plan_batches<'a>(plan: &'a [PlannedPage], db: &DbState, batch_size: usize) -> Vec<Batch<'a>> {
    let mut batches = Vec::new();
    let mut batch = Batch::default();
    for page in plan {
        batch.documents.push(&page.doc_node);
        for section in &page.sections {
            match classify(section, db) {
                ChunkState::Complete => {}
                ChunkState::Refresh => batch.refresh.push(section),
                ChunkState::Write => batch.write.push(section),
            }
            if batch.write.len() >= batch_size || batch.node_count() >= MAX_NODES_PER_BATCH {
                batches.push(std::mem::take(&mut batch));
            }
        }
    }
    if batch.node_count() > 0 {
        batches.push(batch);
    }
    batches
}

async fn write_all(
    client: &VegapunkClient,
    options: &ImportOptions,
    plan: &[PlannedPage],
    db: &DbState,
    report: &mut ImportReport,
) -> Result<()> {
    let timestamp_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock is before the unix epoch")?
        .as_millis()
        .to_string();
    let batches = plan_batches(plan, db, options.batch_size.max(1));
    let total = batches.len();
    for (index, batch) in batches.iter().enumerate() {
        write_batch(client, options.retry, batch, &timestamp_ms, report)
            .await
            .with_context(|| {
                format!(
                    "batch {}/{total} failed; {} chunk(s) were committed before it; rerun the \
                     same command to resume",
                    index + 1,
                    report.embedded
                )
            })?;
        report.batches += 1;
        tracing::info!(
            batch = index + 1,
            batches = total,
            embedded = report.embedded,
            to_embed = report.to_embed,
            "site pages batch committed"
        );
    }
    Ok(())
}

async fn write_batch(
    client: &VegapunkClient,
    retry: RetryPolicy,
    batch: &Batch<'_>,
    timestamp_ms: &str,
    report: &mut ImportReport,
) -> Result<()> {
    if !batch.write.is_empty() {
        let entries = embed_batch(client, retry, &batch.write, timestamp_ms).await?;
        report.upserted_vectors += i64::from(
            with_retry(retry, "upsert vectors", || {
                client.upsert_vectors(entries.clone())
            })
            .await?,
        );
    }
    let first_nodes: Vec<GraphNode> = batch
        .documents
        .iter()
        .map(|node| (*node).clone())
        .chain(batch.write.iter().map(|s| s.pending_node()))
        .chain(batch.refresh.iter().map(|s| s.node.clone()))
        .collect();
    let edges: Vec<GraphEdge> = batch
        .write
        .iter()
        .flat_map(|s| s.edges.iter().cloned())
        .collect();
    let commits: Vec<GraphNode> = batch.write.iter().map(|s| s.node.clone()).collect();
    report.upserted_nodes += i64::from(
        with_retry(retry, "upsert nodes", || {
            client.upsert_nodes(first_nodes.clone())
        })
        .await?,
    );
    report.upserted_edges +=
        i64::from(with_retry(retry, "upsert edges", || client.upsert_edges(edges.clone())).await?);
    report.upserted_nodes += i64::from(
        with_retry(retry, "commit section nodes", || {
            client.upsert_nodes(commits.clone())
        })
        .await?,
    );
    report.embedded += batch.write.len();
    Ok(())
}

async fn embed_batch(
    client: &VegapunkClient,
    retry: RetryPolicy,
    sections: &[&PlannedSection],
    timestamp_ms: &str,
) -> Result<Vec<VectorUpsertEntry>> {
    let items: Vec<(String, String)> = sections
        .iter()
        .map(|s| (s.id().to_owned(), s.embed_text.clone()))
        .collect();
    let vectors = with_retry(retry, "embed sections", || {
        embed_all(client, items.clone(), EMBED_CONCURRENCY)
    })
    .await?;
    Ok(sections
        .iter()
        .zip(vectors)
        .map(|(s, vector)| {
            vector_entry(
                s.id().to_owned(),
                vector,
                &s.embed_text,
                KIND_SECTION,
                timestamp_ms,
            )
        })
        .collect())
}

async fn verify(
    client: &VegapunkClient,
    schema: &str,
    plan: &[PlannedPage],
    retry: RetryPolicy,
    report: &mut ImportReport,
) -> Result<()> {
    let db = load_state(client, schema, retry).await?;
    let mut failures = Vec::new();
    for page in plan {
        if db.documents.contains(&page.doc_node.id) {
            report.verified_documents += 1;
        } else {
            failures.push(format!("{} is missing", page.doc_node.id));
        }
        for section in &page.sections {
            match classify(section, &db) {
                ChunkState::Complete => report.verified_sections += 1,
                _ => failures.push(format!("{} is not committed with its vector", section.id())),
            }
        }
    }
    if !failures.is_empty() {
        let shown = failures.len().min(MAX_LISTED_FAILURES);
        bail!(
            "read-back of {schema} found {} incomplete row(s); rerun to resume:\n{}",
            failures.len(),
            failures[..shown].join("\n")
        );
    }
    report.complete = true;
    Ok(())
}

async fn with_retry<T, F, Fut>(policy: RetryPolicy, what: &str, mut op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut attempt = 1u32;
    loop {
        match op().await {
            Ok(value) => return Ok(value),
            Err(err) if attempt < policy.attempts && is_transient(&err) => {
                tracing::warn!(what, attempt, error = %format!("{err:#}"), "retrying");
                tokio::time::sleep(policy.base_delay.saturating_mul(1 << (attempt - 1).min(16)))
                    .await;
                attempt += 1;
            }
            Err(err) => {
                return Err(err.context(format!("failed to {what} after {attempt} attempt(s)")))
            }
        }
    }
}

fn is_transient(err: &anyhow::Error) -> bool {
    err.chain()
        .filter_map(|cause| cause.downcast_ref::<tonic::Status>())
        .any(|status| {
            matches!(
                status.code(),
                Code::Unavailable
                    | Code::DeadlineExceeded
                    | Code::ResourceExhausted
                    | Code::Aborted
            )
        })
}

#[cfg(test)]
mod tests;
