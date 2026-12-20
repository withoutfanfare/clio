//! Preview-only checks on disposable stores. No provider or shared database.
use clio_core::db;
use clio_core::housekeeping::{Cadence, Finding, preview};
use rusqlite::Connection;
use serde_json::json;
use std::path::Path;

fn insert(db: &Connection, id: &str, content: &str, day: u8) {
    db.execute(
        "INSERT INTO memories(id,namespace,kind,content,created_at,updated_at)
         VALUES (?1,'project:billing','fact',?2,?3,?3)",
        rusqlite::params![id, content, format!("2026-01-{day:02}T00:00:00Z")],
    )
    .unwrap();
}

fn suggestions(path: &Path, cadence: Cadence) -> Vec<Finding> {
    preview(path, cadence, None)
        .unwrap()
        .findings
        .into_iter()
        .filter(|f| f.category == "supersession")
        .collect()
}

#[test]
fn previews_report_a_later_fix_and_exact_summary_citation_without_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.db");
    let db = db::open(&path).unwrap();
    insert(
        &db,
        "old",
        "APP-42 invoice export fails on receipt upload",
        1,
    );
    insert(
        &db,
        "fixed",
        "Fixed APP-42 invoice export on receipt upload",
        2,
    );
    for id in ["old", "fixed"] {
        clio_core::embeddings::store_embedding(&db, id, "fixture", 2, &[1.0, 0.0]).unwrap();
    }
    insert(&db, "summary", "Unrelated confidential summary text", 3);
    let doc = json!({"citations":{"sections":[{"heading":"Billing","statements":[
        {"text":"Original claim","cites":["old"]}
    ]}]}});
    db.execute(
        "UPDATE memories SET source='clio-consolidate',kind='summary',metadata_json=?1 WHERE id='summary'",
        [doc.to_string()],
    ).unwrap();
    let version = || {
        db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    for cadence in [
        Cadence::Weekly,
        Cadence::Monthly,
        Cadence::Quarterly,
        Cadence::Historical,
    ] {
        let findings = preview(&path, cadence, None).unwrap().findings;
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].category, "supersession");
        let records = &findings[0].records;
        assert_eq!(
            records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["old", "fixed", "summary"]
        );
        assert!(
            !serde_json::to_string(&findings)
                .unwrap()
                .contains("confidential")
        );
    }
    assert_eq!(version(), before);
    db.execute("UPDATE memories SET metadata_json=replace(metadata_json,'old','old-extra') WHERE id='summary'", []).unwrap();
    assert_eq!(suggestions(&path, Cadence::Weekly)[0].records.len(), 2);
    db.execute(
        "INSERT INTO memory_links(from_memory_id,to_memory_id,relationship,created_at)
         VALUES ('fixed','old','supersedes','2026-02-01T00:00:00Z')",
        [],
    )
    .unwrap();
    assert!(suggestions(&path, Cadence::Historical).is_empty());
}

#[test]
fn unrelated_mixed_and_withdrawn_outcomes_do_not_resolve_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.db");
    let db = db::open(&path).unwrap();
    insert(
        &db,
        "old",
        "APP-42 invoice export fails on receipt upload",
        1,
    );
    insert(
        &db,
        "unrelated",
        "APP-42 invoice export is broken. Completed training.",
        2,
    );
    insert(
        &db,
        "other",
        "APP-42 invoice export crashes after receipt upload was fixed",
        3,
    );
    insert(
        &db,
        "separate",
        "APP-42 invoice export on receipt upload. Completed training.",
        4,
    );
    assert!(suggestions(&path, Cadence::Weekly).is_empty());
    insert(
        &db,
        "fix",
        "Fixed APP-42 invoice export on receipt upload",
        5,
    );
    assert_eq!(suggestions(&path, Cadence::Weekly).len(), 1);
    insert(
        &db,
        "undo",
        "Reverted APP-42 invoice export fix on receipt upload",
        6,
    );
    assert!(suggestions(&path, Cadence::Weekly).is_empty());
}

#[test]
fn bare_pull_request_status_requires_closure_of_the_same_number() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.db");
    let db = db::open(&path).unwrap();
    insert(&db, "old", "PR #40 blocked", 1);
    insert(&db, "next", "PR #41 merged", 2);
    insert(&db, "tests", "PR #40 tests completed", 3);
    assert!(suggestions(&path, Cadence::Weekly).is_empty());
    insert(&db, "merged", "PR #40 merged", 4);
    let findings = suggestions(&path, Cadence::Weekly);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].records[1].id, "merged");
}

#[test]
fn only_specific_changes_to_the_same_subject_are_suggested() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.db");
    let db = db::open(&path).unwrap();
    insert(
        &db,
        "decision",
        "Copper invoices require automatic approval",
        1,
    );
    db.execute("UPDATE memories SET kind='decision'", [])
        .unwrap();
    insert(
        &db,
        "reversal",
        "Reverted automatic approval for copper invoices",
        3,
    );
    insert(
        &db,
        "problem",
        "Missing receipt backfill for project APP-52",
        1,
    );
    insert(
        &db,
        "completion",
        "Completed receipt backfill for APP-52",
        3,
    );
    insert(&db, "general", "Release tests failed before deployment", 1);
    insert(
        &db,
        "general-ok",
        "Release tests completed after deployment",
        2,
    );
    insert(&db, "other", "APP-51 receipt backfill failed", 1);
    insert(&db, "different", "APP-52 login throttling failed", 1);
    let findings = suggestions(&path, Cadence::Weekly);
    let pairs = findings
        .iter()
        .map(|f| (f.records[0].id.as_str(), f.records[1].id.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(pairs, [("decision", "reversal"), ("problem", "completion")]);
}

#[test]
fn uncertain_or_ineligible_evidence_never_confirms_a_fix() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.db");
    let db = db::open(&path).unwrap();
    insert(&db, "old", "APP-25 payment receipt upload is blocked", 2);
    for (id, what) in [
        ("denial", "wasn't fixed"),
        ("uncertain", "may be fixed"),
        ("plan", "will be fixed"),
        ("condition", "if fixed"),
        ("test", "fixed?"),
        ("partial", "partially fixed"),
        ("mixed", "fixed but a regression remains"),
        ("undo", "fix reverted"),
        ("wrong-ticket", "fixed in APP-26"),
    ] {
        insert(&db, id, &format!("APP-25 payment receipt upload {what}"), 3);
    }
    for id in [
        "other-project",
        "global",
        "archived",
        "expired",
        "future",
        "open",
        "task",
        "private",
        "pinned",
        "tagged",
        "stale",
        "wrong",
        "conflict",
    ] {
        insert(&db, id, "Fixed APP-25 payment receipt upload", 3);
    }
    insert(&db, "same", "Fixed APP-25 payment receipt upload", 2);
    insert(&db, "earlier", "Fixed APP-25 payment receipt upload", 1);
    db.execute_batch(
        "UPDATE memories SET namespace='project:other' WHERE id='other-project';
         UPDATE memories SET namespace='global' WHERE id='global';
         UPDATE memories SET archived_at=updated_at WHERE id='archived';
         UPDATE memories SET valid_until=updated_at WHERE id='expired';
         UPDATE memories SET valid_from='2999-01-01T00:00:00Z' WHERE id='future';
         UPDATE memories SET kind='task' WHERE id='task';
         UPDATE memories SET metadata_json=json_object('private',1) WHERE id='private';
         UPDATE memories SET metadata_json=json_object('pinned',1) WHERE id='pinned';
         INSERT INTO memory_tags(memory_id,tag,created_at) VALUES ('tagged','pinned','2026-01-03T00:00:00Z');
         INSERT INTO attention_items(id,memory_id,namespace,status,created_at,updated_at)
         SELECT id,id,namespace,'snoozed',created_at,updated_at FROM memories WHERE id='open';
         INSERT INTO memory_events(id,memory_id,event_type,reason,created_at)
         SELECT id,id,'feedback',id,updated_at FROM memories WHERE id IN ('stale','wrong');
         INSERT INTO memory_links(from_memory_id,to_memory_id,relationship,created_at)
         VALUES('conflict','old','contradicts','2026-01-03T00:00:00Z');",
    )
    .unwrap();
    assert!(suggestions(&path, Cadence::Weekly).is_empty());
    db.execute(
        "UPDATE memories SET archived_at=updated_at WHERE id='conflict'",
        [],
    )
    .unwrap();
    assert!(suggestions(&path, Cadence::Weekly).is_empty());
}

#[test]
fn a_named_regression_can_be_the_subject_of_its_fix() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.db");
    let db = db::open(&path).unwrap();
    insert(&db, "old", "#42 invoice export regression", 1);
    insert(
        &db,
        "mixed",
        "#42 invoice export regression fixed. Another error remains",
        2,
    );
    assert!(suggestions(&path, Cadence::Weekly).is_empty());
    insert(&db, "new", "#42 invoice export regression fixed", 3);
    assert_eq!(suggestions(&path, Cadence::Weekly).len(), 1);
}
