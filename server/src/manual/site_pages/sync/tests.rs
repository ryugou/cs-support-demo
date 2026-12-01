use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::manual::site_pages::input::PageSection;

const NO_DELAY: RetryPolicy = RetryPolicy {
    attempts: 3,
    base_delay: Duration::ZERO,
};

fn pages(count: usize, sections_per_page: usize) -> Vec<SitePage> {
    (0..count)
        .map(|i| SitePage {
            url: format!("https://example.com/p{i}"),
            title: format!("page {i}"),
            language: "ja".into(),
            fetched_at: "2026-11-30T10:00:00Z".into(),
            sections: (0..sections_per_page)
                .map(|j| PageSection {
                    heading: format!("h{j}"),
                    text: format!("text {i}-{j}"),
                    product_models: vec![],
                })
                .collect(),
            product_models: Vec::new(),
        })
        .collect()
}

#[test]
fn batches_cover_every_chunk_once_including_the_partial_tail() {
    let plan = plan_pages("s", &pages(7, 10)).expect("plan");
    let batches = plan_batches(&plan, &DbState::default(), 32);
    let sizes: Vec<usize> = batches.iter().map(|b| b.write.len()).collect();
    assert_eq!(sizes, vec![32, 32, 6]);
    let mut ids: Vec<&str> = batches
        .iter()
        .flat_map(|b| b.write.iter().map(|s| s.id()))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 70);
    assert_eq!(batches.iter().map(|b| b.documents.len()).sum::<usize>(), 7);
}

#[test]
fn a_committed_chunk_needs_both_its_hash_and_its_vector() {
    let plan = plan_pages("s", &pages(1, 1)).expect("plan");
    let section = &plan[0].sections[0];
    let mut db = DbState::default();
    assert_eq!(classify(section, &db), ChunkState::Write);
    db.sections.insert(
        section.id().to_owned(),
        ExistingSection {
            content_hash: section.content_hash.clone(),
            fetched_at: section.fetched_at.clone(),
        },
    );
    assert_eq!(classify(section, &db), ChunkState::Write);
    db.vectors
        .insert(section.id().to_owned(), section.embed_text.clone());
    assert_eq!(classify(section, &db), ChunkState::Complete);
    db.vectors
        .insert(section.id().to_owned(), "another text".into());
    assert_eq!(classify(section, &db), ChunkState::Write);
    db.vectors
        .insert(section.id().to_owned(), section.embed_text.clone());
    if let Some(existing) = db.sections.get_mut(section.id()) {
        existing.fetched_at = "2026-01-01T00:00:00Z".into();
    }
    assert_eq!(classify(section, &db), ChunkState::Refresh);
    if let Some(existing) = db.sections.get_mut(section.id()) {
        existing.content_hash = format!("pending:{}", section.content_hash);
    }
    assert_eq!(classify(section, &db), ChunkState::Write);
}

#[test]
fn a_truncated_stored_vector_text_still_matches() {
    let expected = "見出し\n本文".to_string();
    assert!(vector_matches(Some(&expected), &expected));
    assert!(vector_matches(Some(&"見出し\n本…".to_string()), &expected));
    assert!(!vector_matches(Some(&String::new()), &expected));
    assert!(!vector_matches(Some(&"別の本文".to_string()), &expected));
    assert!(!vector_matches(None, &expected));
}

#[tokio::test]
async fn transient_errors_are_retried_and_permanent_ones_are_not() {
    let calls = AtomicU32::new(0);
    let value = with_retry(NO_DELAY, "probe", || async {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            Err(anyhow::Error::from(tonic::Status::unavailable("down")).context("wrapped"))
        } else {
            Ok(7)
        }
    })
    .await
    .expect("second attempt succeeds");
    assert_eq!((value, calls.load(Ordering::SeqCst)), (7, 2));

    let calls = AtomicU32::new(0);
    let err = with_retry(NO_DELAY, "probe", || async {
        calls.fetch_add(1, Ordering::SeqCst);
        Err::<(), _>(anyhow::Error::from(tonic::Status::permission_denied("no")))
    })
    .await
    .expect_err("permanent");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(format!("{err:#}").contains("after 1 attempt"));

    let calls = AtomicU32::new(0);
    with_retry(NO_DELAY, "probe", || async {
        calls.fetch_add(1, Ordering::SeqCst);
        Err::<(), _>(anyhow::Error::from(tonic::Status::unavailable("down")))
    })
    .await
    .expect_err("exhausted");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}
