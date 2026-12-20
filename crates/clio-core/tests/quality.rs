//! Desktop quality measurements and feedback use the same database as recall.
use clio_core::assembly::{self, ResumeBrief, ResumeRequest};
use clio_core::models::{LinkInput, Memory};
use clio_core::{attention, db, events, quality, repository};
use rusqlite::Connection;
use serde_json::json;

const A: &str = "project:orchard";
const B: &str = "project:market";

fn store(db: &Connection, ns: &str, title: &str) -> Memory {
    let input = serde_json::from_value(json!({
        "namespace":ns,"kind":"fact","title":title,"content":format!("{title} cultivar")
    }))
    .unwrap();
    repository::remember(db, &input, &Default::default()).unwrap()
}

fn brief(db: &Connection, m: &Memory, session: &str) -> ResumeBrief {
    assembly::build_resume_brief_unrecorded(
        db,
        &ResumeRequest {
            namespace: Some(m.namespace.clone()),
            query: m.title.clone(),
            session_id: Some(session.into()),
            ..Default::default()
        },
    )
    .unwrap()
}

fn deliver(db: &Connection, m: &Memory, session: &str) {
    let pending = brief(db, m, session);
    for _ in 0..2 {
        assembly::acknowledge_resume(db, &pending, std::slice::from_ref(&m.id)).unwrap();
    }
}

fn link(db: &Connection, newer: &Memory, older: &Memory, relationship: &str) {
    repository::link(
        db,
        &LinkInput {
            from_memory_id: newer.id.clone(),
            to_memory_id: older.id.clone(),
            relationship: relationship.into(),
            metadata: json!({}),
        },
    )
    .unwrap();
}

#[test]
fn counted_only_after_delivery_scoped_to_workspace_and_window_without_training_recall() {
    let db = db::open_in_memory().unwrap();
    let apple = store(&db, A, "Apple");
    let pear = store(&db, B, "Pear");
    assert_eq!(brief(&db, &apple, "preview").total_items, 1);
    assert_eq!(quality::report(&db, Some(A), true).unwrap().shown, 0);
    deliver(&db, &apple, "early");
    quality::feedback(&db, &apple.id, &apple.updated_at, "useful").unwrap();
    db.execute(
        "UPDATE memory_events SET created_at=datetime('now','-31 days')",
        [],
    )
    .unwrap();
    deliver(&db, &apple, "first");
    deliver(&db, &apple, "second");
    deliver(&db, &pear, "third");
    quality::feedback(&db, &pear.id, &pear.updated_at, "stale").unwrap();
    let scoped = quality::report(&db, Some(A), true).unwrap();
    assert_eq!((scoped.days, scoped.cap), (30, 50));
    assert!(scoped.working_memory);
    assert_eq!(
        (
            scoped.shown,
            scoped.sessions,
            scoped.repeats,
            scoped.measured
        ),
        (2, 2, 1, 2)
    );
    assert!(scoped.estimated_tokens > 0);
    assert_eq!((scoped.useful, scoped.wrong, scoped.stale), (0, 0, 0));
    assert_eq!(scoped.recent.len(), 1);
    assert_eq!(scoped.recent[0].id, apple.id);
    assert!(!serde_json::to_string(&scoped).unwrap().contains("Pear"));
    let all = quality::report(&db, None, false).unwrap();
    assert_eq!((all.shown, all.sessions, all.stale), (3, 3, 1));
    assert_eq!(
        db.query_row("SELECT sum(access_count) FROM memories", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn hidden_or_revised_titles_are_never_revealed_by_old_deliveries() {
    let db = db::open_in_memory().unwrap();
    for (i, name) in ["Apple", "Pear", "Plum", "Quince", "Peach"]
        .iter()
        .enumerate()
    {
        let m = store(&db, A, name);
        deliver(&db, &m, "one");
        match i {
            0 => {
                repository::archive(&db, &m.id).unwrap();
            }
            1 => {
                db.execute(
                    "UPDATE memories SET valid_until='2001-01-01' WHERE id=?1",
                    [&m.id],
                )
                .unwrap();
            }
            2 => {
                db.execute(
                    "UPDATE memories SET valid_from='2099-01-01' WHERE id=?1",
                    [&m.id],
                )
                .unwrap();
            }
            3 => link(&db, &store(&db, A, "Replacement"), &m, "supersedes"),
            _ => {
                db.execute(
                    "UPDATE memories SET updated_at='2020-01-01',title='Revised' WHERE id=?1",
                    [&m.id],
                )
                .unwrap();
            }
        }
        assert!(quality::feedback(&db, &m.id, &m.updated_at, "wrong").is_err());
    }
    let report = quality::report(&db, Some(A), true).unwrap();
    assert_eq!(report.shown, 5);
    assert!(report.recent.is_empty());
}

#[test]
fn overdue_and_waiting_is_one_delivery_and_counts_are_current_and_scoped() {
    let db = db::open_in_memory().unwrap();
    let m = store(&db, A, "Prune");
    attention::create_attention(
        &db,
        &attention::AttentionInput {
            memory_id: m.id.clone(),
            due_at: Some("2020-01-01T00:00:00Z".into()),
            waiting_on: Some("review".into()),
            ..Default::default()
        },
    )
    .unwrap();
    deliver(&db, &m, "first");
    link(
        &db,
        &store(&db, A, "Early"),
        &store(&db, A, "Late"),
        "contradicts",
    );
    store(&db, A, "Duplicate");
    store(&db, A, "Duplicate");
    store(&db, B, "Duplicate");
    let report = quality::report(&db, Some(A), true).unwrap();
    assert_eq!(
        (
            report.shown,
            report.measured,
            report.overdue,
            report.duplicates,
            report.conflicts
        ),
        (1, 1, 1, 1, 1)
    );
    assert_eq!(quality::report(&db, None, true).unwrap().duplicates, 1);
    let other = quality::report(&db, Some(B), true).unwrap();
    assert_eq!(
        (
            other.shown,
            other.overdue,
            other.duplicates,
            other.conflicts
        ),
        (0, 0, 0, 0)
    );
}

#[test]
fn mute_is_reversible_beyond_the_recent_window_without_archiving_or_losing_explicit_search() {
    let db = db::open_in_memory().unwrap();
    let m = store(&db, A, "Apple");
    deliver(&db, &m, "first");
    for _ in 0..2 {
        quality::feedback(&db, &m.id, &m.updated_at, "mute").unwrap();
    }
    assert_eq!(brief(&db, &m, "second").total_items, 0);
    assert_eq!(
        repository::recall(
            &db,
            &clio_core::models::RecallQuery {
                namespace: Some(A.into()),
                query: m.title.clone(),
                ..Default::default()
            }
        )
        .unwrap()
        .total,
        1
    );
    db.execute(
        "UPDATE memory_events SET created_at=datetime('now','-31 days')",
        [],
    )
    .unwrap();
    let report = quality::report(&db, Some(A), true).unwrap();
    assert_eq!(report.shown, 0);
    assert!(report.recent[0].muted);
    assert!(report.recent[0].shown_at.is_none());
    quality::feedback(&db, &m.id, &m.updated_at, "unmute").unwrap();
    assert_eq!(brief(&db, &m, "third").total_items, 1);
    assert!(
        quality::report(&db, Some(A), true)
            .unwrap()
            .recent
            .is_empty()
    );
}

#[test]
fn only_current_desktop_verdict_applies_and_agent_warnings_survive() {
    let db = db::open_in_memory().unwrap();
    let m = store(&db, A, "Apple");
    deliver(&db, &m, "first");
    assert!(quality::feedback(&db, &m.id, "outdated", "mute").is_err());
    assert!(quality::feedback(&db, &m.id, &m.updated_at, "bogus").is_err());
    assert_eq!(brief(&db, &m, "second").total_items, 1);
    for (verdict, count) in [("wrong", 0), ("stale", 0), ("useful", 1)] {
        quality::feedback(&db, &m.id, &m.updated_at, verdict).unwrap();
        let report = quality::report(&db, Some(A), true).unwrap();
        assert_eq!(report.recent[0].verdict.as_deref(), Some(verdict));
        assert_eq!(brief(&db, &m, "second").total_items, count);
    }
    events::record_feedback(&db, &m.id, "wrong", Some("agent"), Some("agent")).unwrap();
    quality::feedback(&db, &m.id, &m.updated_at, "useful").unwrap();
    assert_eq!(brief(&db, &m, "third").total_items, 0);
    repository::archive(&db, &m.id).unwrap();
    assert!(quality::feedback(&db, &m.id, &m.updated_at, "mute").is_err());
}

#[test]
fn dashboard_redacts_flagged_and_sensitive_suggestions() {
    let db = db::open_in_memory().unwrap();
    for (title, tags, metadata, source) in [
        ("Orchard", json!([]), json!({"private":true}), "fixture"),
        ("Market", json!(["sensitive"]), json!({}), "fixture"),
        ("Token rotation", json!([]), json!({}), "fixture"),
        ("Inventory", json!([]), json!({}), "credential"),
    ] {
        let input = serde_json::from_value(json!({
            "namespace": A, "kind": "fact", "title": title, "content": title, "tags":tags,
            "metadata":metadata, "source":source
        }))
        .unwrap();
        let m = repository::remember(&db, &input, &Default::default()).unwrap();
        deliver(&db, &m, "first");
    }
    let report = quality::report(&db, None, true).unwrap();
    assert_eq!(report.recent.len(), 4);
    assert!(
        report
            .recent
            .iter()
            .all(|item| item.title == "[withheld]" && item.source.is_none())
    );
}
