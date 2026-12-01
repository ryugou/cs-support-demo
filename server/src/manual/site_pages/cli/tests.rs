use super::*;
use crate::manual::schema_ids::{manual_node_id, with_schema_name, KIND_PRODUCT, KIND_SECTION};
use crate::reply_test_harness::fake_vegapunk::{FakeVegapunk, GraphStore, WriteFailure};
use crate::reply_test_harness::temp_dir::TempDir;

const PROJECT_ID: &str = "7c1e9a52-3d4b-4f6a-8e2c-5b9d0a1f3e47";
const SCHEMA: &str = "agent-7c1e9a52-3d4b-4f6a-8e2c-5b9d0a1f3e47";
const TOKEN: &str = "site-pages-test-token";

#[tokio::test]
async fn catalog_entries_describe_only_their_own_products() {
    let env = Env::start().await;
    let mut listing = serde_json::json!({
        "url": "https://example.com/catalog",
        "title": "Products",
        "language": "en",
        "fetched_at": T0,
        "sections": [
            {"heading": "Small", "text": "Small costs 100.", "product_models": ["ADC-V724"]},
            {"heading": "Large", "text": "Large costs 200.", "product_models": ["MISSING"]},
            {"heading": "Contact", "text": "Contact customer service."}
        ]
    });
    let error = run(&env.args(&[listing.to_string()], &[]))
        .await
        .expect_err("unregistered section product");
    assert!(error.to_string().contains("MISSING"));
    assert!(section_ids(env.store()).is_empty());
    listing["sections"][1]["product_models"] = serde_json::json!(["ADC-V723"]);
    let report = run(&env.args(&[listing.to_string()], &[]))
        .await
        .expect("import");
    assert_eq!(report.verified_sections, 3);
    let client = env.client().await;
    for id in section_ids(env.store()) {
        let section = env.store().node(&id).expect("section");
        let model = match section.attr("title") {
            Some("Small") => Some("ADC-V724"),
            Some("Large") => Some("ADC-V723"),
            Some("Contact") => None,
            other => panic!("unexpected section {other:?}"),
        };
        let expected: Vec<_> = model
            .into_iter()
            .map(|m| manual_node_id(SCHEMA, KIND_PRODUCT, m))
            .collect();
        let actual = client
            .traverse_neighbor_ids(SCHEMA, KIND_PRODUCT, "DESCRIBES", "outgoing", &id, 100)
            .await
            .expect("section products");
        assert_eq!(actual, expected);
    }
}

struct Env {
    fake: FakeVegapunk,
    dir: TempDir,
}

impl Env {
    async fn start() -> Self {
        let store = GraphStore::default();
        let template = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../schema/cs-support.yml"
        ))
        .expect("read schema template");
        store.put_schema(
            SCHEMA,
            &with_schema_name(&template, SCHEMA).expect("schema"),
        );
        for model in ["ADC-V724", "ADC-V723"] {
            store.upsert_node(
                &manual_node_id(SCHEMA, KIND_PRODUCT, model),
                KIND_PRODUCT,
                [("product_key".to_owned(), model.to_owned())],
            );
        }
        let dir = TempDir::new();
        std::fs::write(dir.path().join("token"), TOKEN).expect("write token");
        Self {
            fake: FakeVegapunk::start(store).await,
            dir,
        }
    }

    fn store(&self) -> &GraphStore {
        &self.fake.store
    }

    fn args(&self, lines: &[String], extra: &[&str]) -> CliArgs {
        let pages = self.dir.path().join("pages.jsonl");
        std::fs::write(&pages, lines.join("\n")).expect("write pages");
        let token = self.dir.path().join("token");
        let mut argv = vec![
            "ingest_site_pages".to_owned(),
            "--project-id".to_owned(),
            PROJECT_ID.to_owned(),
            "--pages-file".to_owned(),
            pages.display().to_string(),
            "--endpoint".to_owned(),
            self.fake.endpoint.clone(),
            "--token-file".to_owned(),
            token.display().to_string(),
            "--retry-attempts".to_owned(),
            "2".to_owned(),
            "--retry-delay-ms".to_owned(),
            "0".to_owned(),
        ];
        argv.extend(extra.iter().map(|s| (*s).to_owned()));
        CliArgs::try_parse_from(argv).expect("parse args")
    }

    async fn client(&self) -> VegapunkClient {
        VegapunkClient::connect(&self.fake.endpoint, TOKEN)
            .await
            .expect("connect")
    }
}

fn page(path: &str, fetched_at: &str, models: &str, sections: &[(&str, String)]) -> String {
    let sections: Vec<serde_json::Value> = sections
        .iter()
        .map(|(heading, text)| serde_json::json!({"heading": heading, "text": text}))
        .collect();
    let mut value = serde_json::json!({
        "url": format!("https://example.com/{path}"),
        "title": format!("title {path}"),
        "language": "ja",
        "fetched_at": fetched_at,
        "sections": sections,
    });
    if !models.is_empty() {
        value["product_models"] = serde_json::json!(models.split(',').collect::<Vec<_>>());
    }
    value.to_string()
}

const T0: &str = "2026-11-30T10:00:00+09:00";
const T1: &str = "2026-12-01T10:00:00+09:00";

fn corpus(fetched_at: &str) -> Vec<String> {
    let long = "長い説明の文です。".repeat(400);
    vec![
        page(
            "a",
            fetched_at,
            "ADC-V724",
            &[("概要", "a0".into()), ("手順", long)],
        ),
        page(
            "b",
            fetched_at,
            "",
            &[("", "b0".into()), ("FAQ", "b1".into())],
        ),
        page("c", fetched_at, "ADC-V724,ADC-V723", &[("x", "c0".into())]),
    ]
}

fn section_ids(store: &GraphStore) -> Vec<String> {
    let mut ids: Vec<String> = store
        .nodes_of_type(SCHEMA, KIND_SECTION)
        .into_iter()
        .map(|n| n.node_id)
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn imports_verifies_and_does_not_embed_again() {
    let env = Env::start().await;
    let report = run(&env.args(&corpus(T0), &["--batch-size", "2"]))
        .await
        .expect("import");
    let sections = report.sections;
    assert!(sections > 7, "long text is chunked: {sections}");
    assert!(report.complete);
    assert_eq!(report.pages, 3);
    assert_eq!(
        (report.embedded, report.to_embed, report.already_complete),
        (sections, sections, 0)
    );
    assert_eq!(report.verified_sections, sections);
    assert_eq!(report.verified_documents, 3);
    assert_eq!(report.upserted_vectors, sections as i64);
    assert_eq!(report.batches, sections.div_ceil(2));
    assert_eq!(env.store().embed_calls(), sections);
    let ids = section_ids(env.store());
    assert_eq!(ids.len(), sections);
    assert!(ids.iter().all(|id| env.store().vector(id).is_some()));
    assert!(env.store().nodes_of_type("urtect", KIND_SECTION).is_empty());

    let client = env.client().await;
    let c0 = ids.iter().find(|id| {
        env.store()
            .node(id)
            .is_some_and(|n| n.attr("body") == Some("c0"))
    });
    let c0 = c0.expect("c0 section");
    let mut products = client
        .traverse_neighbor_ids(SCHEMA, KIND_PRODUCT, "DESCRIBES", "outgoing", c0, 100)
        .await
        .expect("traverse");
    products.sort();
    assert_eq!(
        products,
        vec![
            manual_node_id(SCHEMA, KIND_PRODUCT, "ADC-V723"),
            manual_node_id(SCHEMA, KIND_PRODUCT, "ADC-V724"),
        ]
    );
    let doc = env
        .store()
        .node(&ids[0])
        .and_then(|n| n.attr("doc_key").map(str::to_owned));
    let doc_id = manual_node_id(SCHEMA, "ManualDocument", &doc.expect("doc_key"));
    let has = client
        .traverse_neighbor_ids(
            SCHEMA,
            KIND_SECTION,
            "HAS_SECTION",
            "outgoing",
            &doc_id,
            100,
        )
        .await
        .expect("traverse");
    assert!(!has.is_empty());

    let again = run(&env.args(&corpus(T0), &[])).await.expect("rerun");
    assert_eq!((again.embedded, again.already_complete), (0, sections));
    assert!(again.complete);
    assert_eq!(env.store().embed_calls(), sections);

    let refreshed = run(&env.args(&corpus(T1), &[])).await.expect("refetch");
    assert_eq!(
        (refreshed.embedded, refreshed.fetched_at_refreshed),
        (0, sections)
    );
    assert!(ids.iter().all(|id| env
        .store()
        .node(id)
        .is_some_and(|n| n.attr("fetched_at") == Some(T1))));
}

#[tokio::test]
async fn dry_run_reports_the_plan_and_writes_nothing() {
    let env = Env::start().await;
    let report = run(&env.args(&corpus(T0), &["--dry-run"]))
        .await
        .expect("dry run");
    assert!(report.dry_run && !report.complete);
    assert_eq!(report.to_embed, report.sections);
    assert!(section_ids(env.store()).is_empty());
    assert_eq!(env.store().embed_calls(), 0);
}

#[tokio::test]
async fn an_interrupted_run_resumes_without_embedding_committed_chunks_again() {
    let env = Env::start().await;
    env.store().fail_embeds_after(Some(5));
    let err = run(&env.args(&corpus(T0), &["--batch-size", "2"]))
        .await
        .expect_err("embed failure stops the run");
    assert!(
        format!("{err:#}").contains("rerun the same command"),
        "{err:#}"
    );
    let committed_before = env.store().embed_calls() / 2 * 2;
    env.store().fail_embeds_after(None);
    let calls_before = env.store().embed_calls();

    let report = run(&env.args(&corpus(T0), &["--batch-size", "2"]))
        .await
        .expect("resume");
    assert!(report.complete);
    assert_eq!(report.already_complete, committed_before);
    assert_eq!(report.embedded, report.sections - committed_before);
    assert_eq!(env.store().embed_calls() - calls_before, report.embedded);
}

#[tokio::test]
async fn a_chunk_with_only_its_node_or_only_its_vector_is_written_again() {
    let env = Env::start().await;
    run(&env.args(&corpus(T0), &[])).await.expect("import");
    let ids = section_ids(env.store());
    env.store().remove_vector(&ids[0]);
    let node = env.store().node(&ids[1]).expect("node");
    let attributes = node.attributes.into_iter().map(|(k, v)| match k.as_str() {
        "content_hash" => (k, format!("pending:{v}")),
        _ => (k, v),
    });
    env.store().upsert_node(&ids[1], KIND_SECTION, attributes);
    let removed = env.store().remove_node(&ids[2]).expect("node");

    let report = run(&env.args(&corpus(T0), &[])).await.expect("repair");
    assert_eq!(report.embedded, 3);
    assert!(report.complete);
    assert!(env.store().vector(&ids[0]).is_some());
    assert_eq!(
        env.store().node(&ids[2]).map(|n| n.attributes),
        Some(removed.attributes)
    );
}

#[tokio::test]
async fn removed_sections_pages_and_products_are_reported_and_nothing_is_written() {
    let env = Env::start().await;
    run(&env.args(&corpus(T0), &[])).await.expect("import");
    let before = section_ids(env.store());
    let calls = env.store().embed_calls();
    let shrunk = vec![
        page("a", T1, "ADC-V724", &[("概要", "a0 changed".into())]),
        page("c", T1, "ADC-V724", &[("x", "c0".into())]),
    ];

    let report = run(&env.args(&shrunk, &[])).await.expect("report");
    let err = format!("{:#}", report.ensure_no_stale().expect_err("stale"));
    assert!(err.contains("nothing was deleted"), "{err}");
    assert_eq!(report.stale.documents.len(), 1);
    assert!(report.stale.sections.len() >= 3);
    assert_eq!(report.stale.describes_edges.len(), 1);
    assert!(report.stale.describes_edges[0].ends_with(":Product:ADC-V723"));
    assert!(!report.complete && report.embedded == 0);
    assert_eq!(env.store().embed_calls(), calls);
    assert_eq!(section_ids(env.store()), before);
    let a0 = before
        .iter()
        .filter_map(|id| env.store().node(id))
        .any(|n| n.attr("body") == Some("a0"));
    assert!(a0, "old content stays untouched");

    let dry = run(&env.args(&shrunk, &["--dry-run"])).await.expect("dry");
    assert!(dry.ensure_no_stale().is_err());
}

#[tokio::test]
async fn unknown_products_and_missing_or_unsuitable_schemas_fail_before_writing() {
    let env = Env::start().await;
    let unknown = vec![page("a", T0, "ADC-V999", &[("x", "a0".into())])];
    let err = format!(
        "{:#}",
        run(&env.args(&unknown, &[])).await.expect_err("unknown")
    );
    assert!(
        err.contains("ADC-V999") && err.contains("ingest_products"),
        "{err}"
    );
    assert!(section_ids(env.store()).is_empty());

    env.store()
        .put_schema(SCHEMA, "name: x\nnodes:\n  Product: {}\nedges: {}\n");
    let err = format!(
        "{:#}",
        run(&env.args(&corpus(T0), &[])).await.expect_err("schema")
    );
    assert!(err.contains("ManualDocument"), "{err}");

    let other = Env::start().await;
    let mut args = other.args(&corpus(T0), &[]);
    args.project_id = "0f8e2b9c-1a2b-4c3d-8e4f-5a6b7c8d9e0f".into();
    let err = format!("{:#}", run(&args).await.expect_err("missing schema"));
    assert!(err.contains("does not exist"), "{err}");
    assert_eq!(other.store().embed_calls(), 0);
    assert!(other
        .store()
        .schema_yaml("agent-0f8e2b9c-1a2b-4c3d-8e4f-5a6b7c8d9e0f")
        .is_none());
}

#[tokio::test]
async fn invalid_project_ids_and_pages_fail_before_any_connection() {
    let env = Env::start().await;
    let mut args = env.args(&corpus(T0), &[]);
    args.endpoint = "http://127.0.0.1:1".into();
    for bad in ["urtect", "homesec", "7c1e9a52-3d4b-1f6a-8e2c-5b9d0a1f3e47"] {
        args.project_id = bad.into();
        let err = format!("{:#}", run(&args).await.expect_err("bad id"));
        assert!(err.contains("not a UUID v4"), "{err}");
    }
    let mut lines = corpus(T0);
    lines.push("{\"url\":\"https://example.com/z\"}".into());
    let mut args = env.args(&lines, &[]);
    args.endpoint = "http://127.0.0.1:1".into();
    let err = format!("{:#}", run(&args).await.expect_err("bad page"));
    assert!(
        err.contains("line 4") && err.contains("nothing was written"),
        "{err}"
    );
}

#[test]
fn agent_schema_is_the_lowercase_registry_name() {
    assert_eq!(
        agent_schema("7C1E9A52-3D4B-4F6A-8E2C-5B9D0A1F3E47").expect("v4"),
        SCHEMA
    );
}

#[tokio::test]
async fn a_failure_after_the_node_write_leaves_the_chunk_uncommitted_until_rerun() {
    let env = Env::start().await;
    env.store()
        .fail_write(KIND_SECTION, WriteFailure::AfterCommit);
    run(&env.args(&corpus(T0), &["--batch-size", "2"]))
        .await
        .expect_err("node write failure stops the run");
    env.store().clear_write_failures();
    let report = run(&env.args(&corpus(T0), &["--batch-size", "2"]))
        .await
        .expect("resume");
    assert_eq!(report.already_complete, 0);
    assert_eq!(report.embedded, report.sections);
    let client = env.client().await;
    for id in section_ids(env.store()) {
        let doc_key = env
            .store()
            .node(&id)
            .and_then(|n| n.attr("doc_key").map(str::to_owned))
            .expect("doc_key");
        let doc_id = manual_node_id(SCHEMA, "ManualDocument", &doc_key);
        let members = client
            .traverse_neighbor_ids(
                SCHEMA,
                KIND_SECTION,
                "HAS_SECTION",
                "outgoing",
                &doc_id,
                1000,
            )
            .await
            .expect("traverse");
        assert!(members.contains(&id), "{id} has no HAS_SECTION edge");
    }
}
