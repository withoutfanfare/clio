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

#[test]
fn weekly_ratings_distinguish_relevance_from_accuracy_and_allow_rating_a_new_delivery() {
    let db = db::open_in_memory().unwrap();
    let m = store(&db, A, "Quince");
    let report = || quality::report(&db, Some(A), true).unwrap();
    let rate = |verdict| {
        quality::feedback_for_delivery(
            &db,
            &m.id,
            &m.updated_at,
            verdict,
            report().recent[0].delivery_id.as_deref(),
        )
        .unwrap()
    };
    assert!(quality::feedback(&db, &m.id, &m.updated_at, "unhelpful").is_err());
    deliver(&db, &m, "delivery-one");
    let prior = report().recent[0].delivery_id.clone().unwrap();
    rate("unhelpful");
    assert_eq!(report().unhelpful, 1);
    assert_eq!(report().recent[0].verdict.as_deref(), Some("unhelpful"));
    assert_eq!(brief(&db, &m, "delivery-two").total_items, 1);
    deliver(&db, &m, "delivery-two");
    assert!(
        quality::feedback_for_delivery(&db, &m.id, &m.updated_at, "useful", Some(&prior)).is_err()
    );
    assert_eq!(report().recent[0].verdict, None);
    rate("wrong");
    rate("unhelpful");
    assert_eq!(brief(&db, &m, "delivery-three").total_items, 0);
    rate("useful");
    let total = report();
    assert_eq!(
        (total.shown, total.unhelpful, total.wrong, total.useful),
        (2, 2, 1, 1)
    );
    let rated = total.rated_deliveries.as_ref().unwrap();
    assert_eq!((rated.useful, rated.unhelpful, rated.wrong), (1, 1, 0));
    let week = total.weeks.last().unwrap();
    assert_eq!(
        (week.shown, week.unhelpful, week.wrong, week.useful),
        (2, 1, 0, 1)
    );
    let json = serde_json::to_string(&total.weeks).unwrap();
    assert!(!json.contains("Quince") && !json.contains("delivery-one") && !json.contains(&m.id));
}

#[test]
fn current_conflicts_count_once_in_each_affected_project() {
    let db = db::open_in_memory().unwrap();
    let a = store(&db, A, "Apple");
    let b = store(&db, B, "Pear");
    link(&db, &a, &b, "contradicts");
    let conflicts = |scope| quality::report(&db, scope, true).unwrap().conflicts;
    assert_eq!(conflicts(None), 1);
    assert_eq!(conflicts(Some(A)), 1);
    assert_eq!(conflicts(Some(B)), 1);
    assert_eq!(conflicts(Some("project:unrelated")), 0);
    link(&db, &store(&db, B, "Replacement"), &b, "supersedes");
    assert_eq!(conflicts(Some(A)), 0);
    assert_eq!(conflicts(Some(B)), 0);
    assert_eq!(conflicts(None), 0);
}

#[test]
fn exact_receipts_credit_late_reviews() {
    let db = db::open_in_memory().unwrap();
    let m = store(&db, A, "Quince");
    deliver(&db, &m, "earlier");
    db.execute(
        "UPDATE memory_events SET created_at=datetime('now','-12 days') WHERE actor='resume:ack'",
        [],
    )
    .unwrap();
    let report = || quality::report(&db, Some(A), true).unwrap();
    let receipt = report().recent[0].delivery_id.clone().unwrap();
    for verdict in ["useful", "unhelpful"] {
        quality::feedback_for_delivery(&db, &m.id, &m.updated_at, verdict, Some(&receipt)).unwrap();
        let total = report();
        let week = total.weeks.iter().find(|w| w.shown == 1).unwrap();
        assert_eq!(
            (week.useful, week.unhelpful),
            if verdict == "useful" { (1, 0) } else { (0, 1) }
        );
    }
}

#[test]
fn only_actual_deliveries_allow_agent_ratings_and_retries_do_not_change_knowledge() {
    let db = db::open_in_memory().unwrap();
    let m = store(&db, A, "Quince");
    let pending = brief(&db, &m, "agent-one");
    let receipt = pending.feedback_ref.as_deref().unwrap();
    let rate = |a: &[u8], b: &[u8]| quality::rate_suggestions(&db, receipt, a, b);
    assert!(rate(&[1], &[]).is_err());
    assembly::acknowledge_resume(&db, &pending, std::slice::from_ref(&m.id)).unwrap();
    assert!(rate(&[1], &[1]).is_err());
    assert!(rate(&[1], &[2]).is_err());
    assert!(rate(&[], &[]).is_err());
    assert_eq!(rate(&[1], &[]).unwrap(), 1);
    assert_eq!(rate(&[1], &[]).unwrap(), 0);
    assert!(rate(&[], &[1]).is_err());
    let report = quality::report(&db, Some(A), true).unwrap();
    assert_eq!(report.weeks.last().unwrap().agent_useful, Some(1));
    assert_eq!(report.recent[0].verdict, None);
    // A desktop verdict wins the delivery but keeps the agent's rating in its totals.
    let delivery = report.recent[0].delivery_id.clone().unwrap();
    quality::feedback_for_delivery(&db, &m.id, &m.updated_at, "unhelpful", Some(&delivery))
        .unwrap();
    let week = quality::report(&db, Some(A), true)
        .unwrap()
        .weeks
        .pop()
        .unwrap();
    assert_eq!((week.unhelpful, week.useful), (1, 0));
    assert_eq!((week.agent_rated, week.agent_useful), (Some(1), Some(1)));
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM memory_events WHERE event_type='feedback'",
            [],
            |r| r.get::<_, usize>(0)
        )
        .unwrap(),
        0
    );
    db.execute(
        "UPDATE memory_events SET created_at=datetime('now','-8 days') WHERE actor='resume:ack'",
        [],
    )
    .unwrap();
    assert!(rate(&[1], &[]).is_err());
}

#[test]
fn muted_routine_followups_stay_quiet_but_due_items_are_still_delivered() {
    for due in [false, true] {
        let db = db::open_in_memory().unwrap();
        let m = store(&db, A, "Quince");
        attention::create_attention(
            &db,
            &attention::AttentionInput {
                memory_id: m.id.clone(),
                waiting_on: Some("review".into()),
                trigger: Some(attention::TRIGGER_PROJECT_SESSION.into()),
                due_at: due.then(|| "2020-01-01T00:00:00Z".into()),
                ..Default::default()
            },
        )
        .unwrap();
        quality::feedback(&db, &m.id, &m.updated_at, "mute").unwrap();
        assert_eq!(brief(&db, &m, "muted").total_items, u32::from(due));
    }
}

#[test]
fn routine_reminders_pause_until_edited_but_a_direct_match_still_works() {
    let db = db::open_in_memory().unwrap();
    let m = store(&db, A, "Quince");
    attention::create_attention(
        &db,
        &attention::AttentionInput {
            memory_id: m.id.clone(),
            trigger: Some(attention::TRIGGER_PROJECT_SESSION.into()),
            ..Default::default()
        },
    )
    .unwrap();
    let start = |id: &str| {
        assembly::build_resume_brief_unrecorded(
            &db,
            &ResumeRequest {
                namespace: Some(A.into()),
                session_id: Some(id.into()),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let first = start("one");
    assert_eq!(start("two").total_items, 1);
    assembly::acknowledge_resume(&db, &first, std::slice::from_ref(&m.id)).unwrap();
    assert_eq!(start("two").total_items, 0);
    assert_eq!(brief(&db, &m, "two").total_items, 1);
    db.execute(
        "UPDATE attention_items SET updated_at=datetime('now','-1 hour') WHERE memory_id=?1",
        [&m.id],
    )
    .unwrap();
    assert_eq!(start("three").total_items, 1);
}

#[test]
fn incomplete_requires_delivery_and_does_not_dispute_the_source() {
    let db = db::open_in_memory().unwrap();
    let m = store(&db, A, "Bramley");
    let pending = brief(&db, &m, "orchard-one");
    let receipt = pending.feedback_ref.as_deref().unwrap();
    assert!(quality::feedback(&db, &m.id, &m.updated_at, "incomplete").is_err());
    let rate = |also: &[u8]| quality::rate_excerpts(&db, receipt, also, &[], &[1]);
    assert!(rate(&[]).is_err());
    assembly::acknowledge_resume(&db, &pending, std::slice::from_ref(&m.id)).unwrap();
    assert!(rate(&[1]).is_err());
    assert_eq!(rate(&[]).unwrap(), 1);
    assert_eq!(rate(&[]).unwrap(), 0);
    let report = || quality::report(&db, Some(A), true).unwrap();
    let delivery = report().recent[0].delivery_id.clone().unwrap();
    let respond =
        |v| quality::feedback_for_delivery(&db, &m.id, &m.updated_at, v, Some(&delivery)).unwrap();
    respond("incomplete");
    let r = report();
    assert_eq!(r.recent[0].verdict.as_deref(), Some("incomplete"));
    assert_eq!(r.rated_deliveries.unwrap().incomplete, 1);
    assert_eq!(r.weeks.last().unwrap().incomplete, 1);
    assert_eq!(brief(&db, &m, "again").total_items, 1);
    respond("useful");
    let latest = report().rated_deliveries.unwrap();
    assert_eq!((latest.useful, latest.incomplete), (1, 0));
}
