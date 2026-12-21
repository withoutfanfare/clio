//! Exercise the same read-only file boundary as the CLI, using disposable stores.
use clio_core::db;
use clio_core::housekeeping::{Cadence, Inventory, preview};
use rusqlite::Connection;
use serde_json::json;
use std::fs;

fn record(db: &Connection, id: &str, project: &str, content: &str) {
    db.execute(
        "INSERT INTO memories (id,namespace,kind,content,created_at,updated_at)
         VALUES (?1,?2,'fact',?3,'2020-01-01T00:00:00Z','2020-01-01T00:00:00Z')",
        [id, project, content],
    )
    .unwrap();
}

#[test]
fn explicitly_private_evidence_is_withheld_from_duplicate_review() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("snapshot.db");
    let db = db::open(&path).unwrap();
    for id in ["private", "sensitive"] {
        record(&db, id, "project:test", "Unannounced date");
        db.execute(
            "UPDATE memories SET metadata_json=json_object(id,1) WHERE id=?1",
            [id],
        )
        .unwrap();
    }
    record(&db, "tag", "project:test", "Unannounced date");
    db.execute_batch(
        "UPDATE memories SET tags_text='PRivAtE' WHERE id='tag';
         INSERT INTO memory_tags VALUES ('tag','PRivAtE','2020-01-01')",
    )
    .unwrap();
    let report = preview(&path, Cadence::Historical, None).unwrap();
    assert_eq!(report.findings.len(), 2);
    assert!(
        report
            .findings
            .iter()
            .flat_map(|finding| &finding.records)
            .all(|r| !r.provider_eligible && r.excerpt == "[withheld]")
    );
}

#[test]
fn preview_never_creates_or_migrates_a_store() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("missing.db");
    assert!(preview(&path, Cadence::Historical, None).is_err());
    assert!(!path.exists());
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE unrelated (id INTEGER)")
        .unwrap();
    let before = fs::read(&path).unwrap();
    assert!(preview(&path, Cadence::Weekly, None).is_err());
    assert_eq!(before, fs::read(path).unwrap());
}

#[test]
fn only_current_atomic_records_reach_the_report_and_access_stays_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("snapshot.db");
    let db = db::open(&path).unwrap();
    for id in [
        "one", "two", "archived", "future", "expired", "replaced", "digest",
    ] {
        record(
            &db,
            id,
            "project:demo",
            "Do not expose password dummy-in-test",
        );
    }
    db.execute_batch(
        "UPDATE memories SET archived_at=updated_at WHERE id='archived';
         UPDATE memories SET valid_from='2999-01-01T00:00:00Z' WHERE id='future';
         UPDATE memories SET valid_until=updated_at WHERE id='expired';
         UPDATE memories SET source='clio-consolidate' WHERE id='digest';
         INSERT INTO memory_links(from_memory_id,to_memory_id,relationship,created_at)
         VALUES ('one','replaced','supersedes','2021-01-01T00:00:00Z');",
    )
    .unwrap();
    let version = || {
        db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    let report = preview(&path, Cadence::Historical, None).unwrap();
    assert_eq!(version(), before, "a second connection committed a write");
    assert_eq!((report.scanned, report.namespaces), (2, 1));
    assert_eq!(report.findings.len(), 1);
    let pair = &report.findings[0];
    assert_eq!(pair.category, "duplicate");
    assert_eq!(pair.records.len(), 2);
    assert!(
        pair.records
            .iter()
            .all(|r| ["one", "two"].contains(&r.id.as_str()))
    );
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("dummy-in-test")
    );
}

#[test]
fn a_missing_folder_requires_independent_complete_inventories() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("snapshot.db");
    let db = db::open(&path).unwrap();
    for slug in [
        "gone",
        "old",
        "on-mini",
        "on-mac",
        "hosted",
        "collision",
        "recent",
    ] {
        record(&db, slug, &format!("project:{slug}"), "Example decision");
    }
    record(&db, "global", "global", "Example decision");
    db.execute(
        "UPDATE memories SET updated_at=?1 WHERE id='recent'",
        [clio_core::models::now_utc()],
    )
    .unwrap();
    let mut inventory = json!({
        "hosts": [
            {"name":"mbpro","projects":["on-mac"],"complete":true},
            {"name":"mini","projects":["on_mini"],"complete":true}
        ],
        "github":{"active":["hosted","collision"],"archived":["old","collision"],"complete":true}
    });
    let check = |value: &serde_json::Value, expected: &[&str], warn: bool| {
        let inv: Inventory = serde_json::from_value(value.clone()).unwrap();
        let report = preview(&path, Cadence::Monthly, Some(&inv)).unwrap();
        assert_eq!(!report.warnings.is_empty(), warn);
        let flagged: Vec<_> = report
            .findings
            .iter()
            .filter(|f| f.category == "repository")
            .map(|f| f.namespace.as_str())
            .collect();
        assert_eq!(flagged, expected);
    };
    check(&inventory, &["project:gone", "project:old"], false);
    inventory["hosts"][1]["complete"] = json!(false);
    check(&inventory, &["project:old"], true);
    inventory["hosts"][1]["complete"] = json!(true);
    inventory["hosts"][1]["name"] = json!("MBPRO");
    check(&inventory, &["project:old"], true);
    inventory["hosts"][1]["name"] = json!(" MBPRO ");
    check(&inventory, &["project:old"], true);
}

#[test]
fn follow_ups_respect_due_dates_reminders_and_status_and_use_only_local_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("snapshot.db");
    let db = db::open(&path).unwrap();
    for id in [
        "open",
        "due",
        "reminder",
        "snoozed",
        "resolved",
        "cancelled",
    ] {
        record(&db, id, "project:demo", "Verify signed package release");
    }
    db.execute_batch(
        "UPDATE memories SET kind='task';
         INSERT INTO attention_items(id,memory_id,namespace,created_at,updated_at)
         SELECT 'task-'||id,id,namespace,created_at,updated_at FROM memories;
         UPDATE attention_items SET status=memory_id WHERE memory_id IN ('snoozed','resolved','cancelled');
         UPDATE attention_items SET due_at='2999-01-01T00:00:00Z' WHERE memory_id='due';
         UPDATE attention_items SET remind_at='2999-01-01T00:00:00Z' WHERE memory_id='reminder';"
    ).unwrap();
    record(
        &db,
        "other",
        "project:other",
        "Verified signed package release",
    );
    db.execute(
        "UPDATE memories SET updated_at='2021-01-01T00:00:00Z' WHERE id='other'",
        [],
    )
    .unwrap();
    let report = preview(&path, Cadence::Weekly, None).unwrap();
    assert_eq!(report.findings.len(), 1);
    let follow_up = &report.findings[0];
    assert_eq!(follow_up.category, "follow_up");
    assert_eq!(follow_up.records.len(), 1);
    assert_eq!(follow_up.records[0].id, "open");
    assert!(follow_up.records[0].open);
    record(
        &db,
        "not-done",
        "project:demo",
        "Signed package release not yet deployed",
    );
    db.execute(
        "UPDATE memories SET updated_at='2021-01-01T00:00:00Z' WHERE id='not-done'",
        [],
    )
    .unwrap();
    let report = preview(&path, Cadence::Weekly, None).unwrap();
    assert_eq!(report.findings[0].records.len(), 1);
    record(
        &db,
        "later",
        "project:demo",
        "Verified signed package release",
    );
    db.execute(
        "UPDATE memories SET updated_at='2021-01-01T00:00:00Z' WHERE id='later'",
        [],
    )
    .unwrap();
    let report = preview(&path, Cadence::Weekly, None).unwrap();
    assert_eq!(report.findings[0].records[1].id, "later");
    db.execute_batch(
        "INSERT INTO memory_links(from_memory_id,to_memory_id,relationship,created_at)
         VALUES ('not-done','later','contradicts',datetime('now'));",
    )
    .unwrap();
    let disputed = preview(&path, Cadence::Weekly, None).unwrap();
    let aged = disputed
        .findings
        .iter()
        .find(|f| f.category == "follow_up")
        .unwrap();
    assert_eq!(aged.records.len(), 1);
    db.execute(
        "UPDATE memories SET archived_at=datetime('now') WHERE id='not-done'",
        [],
    )
    .unwrap();
    let clear = preview(&path, Cadence::Weekly, None).unwrap();
    assert_eq!(clear.findings[0].records[1].id, "later");
    assert_eq!(
        db.query_row(
            "SELECT status FROM attention_items WHERE memory_id='open'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "open"
    );
}

#[test]
fn time_clauses_preserve_completed_checks_and_replacements_but_not_instructions() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("snapshot.db");
    let db = db::open(&path).unwrap();
    record(
        &db,
        "task",
        "project:demo",
        "Verify copper invoice reconciliation",
    );
    record(
        &db,
        "guide",
        "project:demo",
        "Run copper package signing script",
    );
    db.execute_batch(
        "UPDATE memories SET kind='task' WHERE id='task';
         INSERT INTO attention_items(id,memory_id,namespace,created_at,updated_at)
         SELECT 'open',id,namespace,created_at,updated_at FROM memories WHERE id='task';",
    )
    .unwrap();
    record(&db, "later", "project:demo", "Placeholder");
    let evidence = |text: &str, category: &str| {
        db.execute(
            "UPDATE memories SET content=?1, updated_at='2021-01-01T00:00:00Z' WHERE id='later'",
            [text],
        )
        .unwrap();
        preview(&path, Cadence::Monthly, None)
            .unwrap()
            .findings
            .iter()
            .any(|f| f.category == category && f.records.get(1).is_some_and(|r| r.id == "later"))
    };
    assert!(evidence(
        "Copper invoice reconciliation was verified when finance closed the November ledger.",
        "follow_up"
    ));
    assert!(evidence(
        "Copper package signing script was retired once the release shipped.",
        "workflow"
    ));
    assert!(evidence(
        "Copper invoice reconciliation was verified. If needed, contact finance.",
        "follow_up"
    ));
    assert!(evidence(
        "If needed, contact finance.\nCopper invoice reconciliation was verified.",
        "follow_up"
    ));
    assert!(evidence(
        "Check whether receipts arrived. Copper invoice reconciliation was verified when finance closed the ledger.",
        "follow_up"
    ));
    assert!(evidence(
        "Copper invoice reconciliation has been verified once finance signed off.",
        "follow_up"
    ));
    for text in [
        "If v1.2 is approved, reuse the verified copper invoice reconciliation.",
        "Copper invoice reconciliation would have been verified once finance signed off.",
        "Copper invoice reconciliation could have been verified.",
        "If finance approves,\nmark copper invoice reconciliation verified.",
        "Check whether\ncopper invoice reconciliation was verified.",
        "Once finance approves,\r\nmark copper invoice reconciliation as verified.",
        "Check whether copper invoice reconciliation was verified when finance closed the ledger.",
        "Confirm whether copper invoice reconciliation was verified.",
        "Find out whether copper invoice reconciliation was verified once finance signed off.",
        "Another release was verified. Ask whether copper invoice reconciliation was verified.",
        "When copper invoice reconciliation is verified, notify finance.",
        "Copper invoice reconciliation is verified only if finance agrees.",
        "Mark copper invoice reconciliation verified once finance agrees.",
        "Report the copper invoice reconciliation as verified once finance signs off.",
        "Log copper invoice reconciliation as completed when finance signs off.",
        "Copper invoice reconciliation to be verified when finance agrees.",
        "Copper invoice reconciliation was verified unless the export failed.",
        "A separate release shipped. If copper invoice reconciliation is verified, notify finance.",
    ] {
        assert!(!evidence(text, "follow_up"), "{text}");
    }
    assert!(!evidence(
        "If the copper package signing script is retired, use the replacement.",
        "workflow"
    ));
    assert!(!evidence(
        "If the replacement works,\nmark copper package signing script retired.",
        "workflow"
    ));
    assert!(!evidence(
        "Check whether the copper package signing script was retired once the replacement shipped.",
        "workflow"
    ));
}

#[test]
fn workflow_review_needs_a_newer_instruction_in_the_same_project() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("snapshot.db");
    let db = db::open(&path).unwrap();
    record(
        &db,
        "guide",
        "project:demo",
        "Always run copper package deployment script",
    );
    record(
        &db,
        "early",
        "project:demo",
        "Copper package deployment script deprecated",
    );
    record(
        &db,
        "elsewhere",
        "project:other",
        "Copper package deployment script deprecated",
    );
    db.execute(
        "UPDATE memories SET updated_at='2021-01-01T00:00:00Z' WHERE id='elsewhere'",
        [],
    )
    .unwrap();
    let check = |cadence| {
        preview(&path, cadence, None)
            .unwrap()
            .findings
            .into_iter()
            .filter(|f| f.category == "workflow")
            .collect::<Vec<_>>()
    };
    assert!(check(Cadence::Monthly).is_empty());
    db.execute(
        "UPDATE memories SET updated_at='2022-01-01T00:00:00Z' WHERE id='early'",
        [],
    )
    .unwrap();
    assert!(check(Cadence::Weekly).is_empty());
    let findings = check(Cadence::Quarterly);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].records[0].id, "guide");
    assert_eq!(findings[0].records[1].id, "early");
}

#[test]
fn workflow_evidence_uses_distinct_terms_and_preserves_the_strongest_match() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("snapshot.db");
    let db = db::open(&path).unwrap();
    for (id, content) in [
        ("guide", "Run copper package signing script"),
        ("weak", "Copper copper package package retired"),
        ("related", "Copper package script deprecated"),
        ("best", "Copper package signing script deprecated"),
        ("negated", "Copper package signing script not retired"),
    ] {
        record(&db, id, "project:demo", content);
    }
    db.execute(
        "UPDATE memories SET updated_at='2021-01-01T00:00:00Z' WHERE id!='guide'",
        [],
    )
    .unwrap();
    let report = preview(&path, Cadence::Monthly, None).unwrap();
    let finding = report
        .findings
        .iter()
        .find(|f| f.category == "workflow" && f.records[0].id == "guide")
        .unwrap();
    assert_eq!(finding.records[1].id, "best");
    db.execute(
        "UPDATE memories SET kind='task' WHERE id IN ('best', 'related')",
        [],
    )
    .unwrap();
    assert!(
        preview(&path, Cadence::Monthly, None)
            .unwrap()
            .findings
            .iter()
            .all(|f| f.category != "workflow")
    );
}

#[test]
fn stale_workflow_feedback_uses_its_recorded_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("snapshot.db");
    let db = db::open(&path).unwrap();
    record(
        &db,
        "guide",
        "project:demo",
        "Run copper package signing script",
    );
    db.execute(
        "INSERT INTO memory_events (id, memory_id, event_type, reason, metadata_json, created_at)
         VALUES ('feedback', 'guide', 'feedback', 'stale', ?1, '2020-01-01T00:00:00.345Z')",
        [json!({"memory_updated_at":"2020-01-01T00:00:00Z"}).to_string()],
    )
    .unwrap();
    let report = preview(&path, Cadence::Monthly, None).unwrap();
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].category, "workflow");
    db.execute(
        "UPDATE memories SET updated_at='2020-01-01T00:00:00.100Z' WHERE id='guide'",
        [],
    )
    .unwrap();
    let after = preview(&path, Cadence::Monthly, None).unwrap();
    assert_eq!(after.findings.len(), 1);
    assert_eq!(
        after.findings[0].category, "revalidation",
        "age alone is no longer a workflow complaint"
    );
}

#[test]
fn age_checks_are_bounded_per_project_and_local_only() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("snapshot.db");
    let db = db::open(&path).unwrap();
    for id in [
        "a",
        "b",
        "c",
        "d",
        "e",
        "important",
        "pinned",
        "decision",
        "current",
        "private",
    ] {
        record(&db, id, "project:a", &format!("Unique {id}"));
    }
    record(&db, "another", "project:b", "Regional");
    record(&db, "general", "global", "Universal");
    db.execute_batch(
        "UPDATE memories SET importance=5 WHERE id='important';
         UPDATE memories SET kind='decision' WHERE id='decision';
         UPDATE memories SET updated_at=strftime('%Y-%m-%dT%H:%M:%SZ','now','-89 days') WHERE id='current';
         UPDATE memories SET metadata_json=json_object(id,1) WHERE id IN ('pinned','private');",
    ).unwrap();
    let ids = |cadence| {
        preview(&path, cadence, None)
            .unwrap()
            .findings
            .into_iter()
            .filter(|f| f.category == "revalidation")
            .map(|f| {
                assert!(!f.records[0].provider_eligible);
                f.records[0].id.clone()
            })
            .collect::<Vec<_>>()
    };
    assert!(ids(Cadence::Weekly).is_empty());
    for cadence in [Cadence::Monthly, Cadence::Quarterly, Cadence::Historical] {
        assert_eq!(ids(cadence), ["a", "b", "c", "d", "important", "another"]);
    }
}

#[test]
fn repeated_delivery_needs_distinct_sessions_since_the_last_action() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("snapshot.db");
    let db = db::open(&path).unwrap();
    record(&db, "task", "project:demo", "Check inventory");
    db.execute_batch(
        "UPDATE memories SET kind='task',updated_at=strftime('%Y-%m-%dT%H:%M:%SZ','now','-7 days');
         INSERT INTO attention_items(id,memory_id,namespace,created_at,updated_at,due_at)
         SELECT 'a',id,namespace,created_at,updated_at,updated_at FROM memories;",
    )
    .unwrap();
    let event = |id, session, actor, kind, days| {
        db.execute(
            "INSERT INTO memory_events(id,memory_id,session_id,actor,event_type,reason,created_at)
             VALUES (?1,'task',?2,?3,?4,'overdue',strftime('%Y-%m-%dT%H:%M:%SZ','now',?5))",
            [id, session, actor, kind, days],
        )
        .unwrap();
    };
    let findings = || preview(&path, Cadence::Weekly, None).unwrap().findings;
    for id in ["one", "two"] {
        event(id, id, "resume:ack", "surfaced", "-5 days");
    }
    event("retry", "two", "resume:ack", "surfaced", "-5 days");
    event("old", "previous", "resume:ack", "surfaced", "-9 days");
    event("preview", "three", "resume", "surfaced", "-3 days");
    assert!(findings().is_empty());
    event("delivered", "three", "resume:ack", "surfaced", "-3 days");
    let review = findings();
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].category, "follow_up");
    assert!(review[0].reason.contains("3 sessions"));
    assert!(!review[0].records[0].provider_eligible);
    event("acted", "other", "user", "acted", "-1 day");
    assert!(findings().is_empty());
}

#[test]
fn streaming_workspaces_preserves_cross_project_disputes_and_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("preview.db");
    let db = db::open(&path).unwrap();
    for ns in ["one", "two", "three"] {
        for id in ["a", "b"] {
            record(
                &db,
                &format!("{ns}-{id}"),
                &format!("project:{ns}"),
                "Keep encrypted backups",
            );
        }
    }
    db.execute(
        "INSERT INTO memory_links(from_memory_id,to_memory_id,relationship,created_at)
        VALUES ('one-a','two-a','contradicts','2020-01-01')",
        [],
    )
    .unwrap();
    let report = preview(&path, Cadence::Weekly, None).unwrap();
    assert_eq!((report.scanned, report.namespaces), (6, 3));
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].namespace, "project:three");
    assert_eq!(report.findings[0].category, "duplicate");
}

#[test]
fn explicit_links_take_priority_over_earlier_workspaces_in_a_full_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("preview.db");
    let db = db::open(&path).unwrap();
    db.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1001)
        INSERT INTO memories(id,namespace,kind,content,created_at,updated_at)
        SELECT printf('fact-%04d',i),'project:early','fact',
          CASE WHEN i=1 THEN 'Enable exports' ELSE 'Disable exports' END,datetime('now'),datetime('now') FROM n;").unwrap();
    record(&db, "left", "project:late", "Use the first option");
    record(&db, "right", "project:late", "Use the second option");
    db.execute(
        "INSERT INTO memory_links(from_memory_id,to_memory_id,relationship,created_at)
        VALUES ('left','right','contradicts','2020-01-01')",
        [],
    )
    .unwrap();
    let report = preview(&path, Cadence::Weekly, None).unwrap();
    assert_eq!(report.findings.len(), 1000);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.namespace == "project:late" && f.category == "contradiction")
    );
    assert_eq!(
        report
            .warnings
            .iter()
            .filter(|s| s.contains("contradiction pairs"))
            .count(),
        1
    );
}
