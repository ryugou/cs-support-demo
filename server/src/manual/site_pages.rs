/// Splitting long section text into stored chunks.
pub mod chunk;
/// Command-line entry of `ingest_site_pages`.
pub mod cli;
/// Parsing and validation of the JSONL page corpus.
pub mod input;
/// Deterministic node, edge, hash, and embedding-text construction.
pub mod plan;
/// Resumable, verified writes of planned pages into vegapunk.
pub mod sync;
