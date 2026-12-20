//! Automatic context has strict limits. Manual inspection stays available.
use clio_core::assembly::{
    ResumeBrief, ResumeRequest, acknowledge_resume, build_resume_brief,
    build_resume_brief_unrecorded,
};
use clio_core::{attention, db, events, repository};
use rusqlite::Connection;
use serde_json::json;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

const NS: &str = "project:shipping";

fn put(db: &Connection, kind: &str, text: &str, summary: Option<String>) -> String {
    let input = serde_json::from_value(json!({
        "namespace": NS, "kind": kind, "title": text, "content": text, "summary": summary
    }))
    .unwrap();
    repository::remember(db, &input, &Default::default())
        .unwrap()
        .id
}

// Fixed-size UTF-8 fixtures. Include the UUID, renderer overhead and reason
// so one extra byte can be tested independently of character count.
fn sized(db: &Connection, kind: &str, text: &str, size: usize) -> String {
    let reason = match kind {
        "decision" => "recent decision in this project",
        "fact" => "matches task terms",
        _ => unreachable!(),
    };
    let bytes = size - (36 + 128 + kind.len() + text.len() + reason.len());
    let summary = "é".repeat(bytes / 2) + &"x".repeat(bytes % 2);
    put(db, kind, text, Some(summary))
}

fn request(session: &str, query: Option<&str>) -> ResumeRequest {
    ResumeRequest {
        namespace: Some(NS.into()),
        session_id: Some(session.into()),
        query: query.map(str::to_owned),
        ..Default::default()
    }
}

fn deferred(db: &Connection, req: &ResumeRequest) -> ResumeBrief {
    build_resume_brief_unrecorded(db, req).unwrap()
}

#[test]
fn automatic_item_caps_leave_manual_start_and_prompt_unchanged() {
    let db = db::open_in_memory().unwrap();
    for i in 0..6 {
        put(&db, "constraint", &format!("Parcel rule {i}"), None);
        put(&db, "fact", &format!("Parcel route {i}"), None);
    }
    for (query, limit) in [(None, 5), (Some("parcel"), 3)] {
        let req = request("a", query);
        let auto = deferred(&db, &req);
        assert_eq!(auto.total_items, limit);
        assert_eq!(auto.pending_delivery.len(), limit as usize);
        assert!(build_resume_brief(&db, &req).unwrap().total_items > limit);
    }
}

#[test]
fn startup_fits_3200_bytes_and_prompt_fits_2000_bytes() {
    for extra in [0, 1] {
        let db = db::open_in_memory().unwrap();
        for i in 0..5 {
            sized(&db, "decision", &format!("Packaging {i}"), 800 + extra);
            sized(&db, "fact", &format!("Parcel {i}"), 1000 + extra);
        }
        let start = deferred(&db, &request("a", None));
        let prompt = deferred(&db, &request("a", Some("parcel")));
        assert_eq!(start.total_items, 4 - extra as u32);
        assert_eq!(prompt.total_items, 2 - extra as u32);
    }
}

#[test]
fn a_smaller_explicit_budget_drops_even_the_first_item_only_for_automatic_delivery() {
    let db = db::open_in_memory().unwrap();
    put(&db, "constraint", "Parcel addresses are sensitive", None);
    for query in [None, Some("parcel")] {
        let mut req = request("a", query);
        req.char_budget = Some(1);
        let auto = deferred(&db, &req);
        assert_eq!(auto.total_items, 0);
        assert!(auto.pending_delivery.is_empty());
        assert_eq!(build_resume_brief(&db, &req).unwrap().total_items, 1);
    }
}

#[test]
fn only_acknowledged_bytes_count_against_the_10000_byte_session_allowance() {
    let db = db::open_in_memory().unwrap();
    for letter in 'a'..='j' {
        let topic = format!("route{letter}");
        let id = sized(&db, "fact", &topic, 1000);
        let req = request("a", Some(&topic));
        assert_eq!(deferred(&db, &req).total_items, 1);
        let again = deferred(&db, &req);
        assert_eq!(again.total_items, 1);
        // Retrying the same acknowledgement cannot double charge the session.
        for _ in 0..2 {
            acknowledge_resume(&db, &again, std::slice::from_ref(&id)).unwrap();
        }
        let shown = events::list_events(&db, &id, 10).unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].metadata["size_bytes"], 1000);
    }
    put(&db, "fact", "Fresh parcel", None);
    let full = request("a", Some("parcel"));
    assert_eq!(deferred(&db, &full).total_items, 0);
    assert_eq!(build_resume_brief(&db, &full).unwrap().total_items, 1);
    assert_eq!(deferred(&db, &request("b", Some("parcel"))).total_items, 1);
}

#[test]
fn repeated_prompt_suppresses_only_what_was_acknowledged_in_this_session() {
    let db = db::open_in_memory().unwrap();
    let first = put(&db, "fact", "Parcel routing", None);
    let second = put(&db, "fact", "Parcel tracking", None);
    let req = request("a", Some("parcel"));
    let selected = deferred(&db, &req);
    assert_eq!(selected.total_items, 2);
    acknowledge_resume(&db, &selected, &[first]).unwrap();

    let next = deferred(&db, &req);
    assert_eq!(next.total_items, 1);
    assert_eq!(next.pending_delivery[0].memory_id, second);
    assert_eq!(deferred(&db, &request("b", Some("parcel"))).total_items, 2);
}

#[test]
fn short_confirmations_suppress_matching_background_but_keep_due_reminders() {
    let db = db::open_in_memory().unwrap();
    put(
        &db,
        "constraint",
        "Yes please continue with parcel tracking",
        None,
    );
    for text in ["OK!", " Yes please. ", "Thank you", "Go ahead", "continue"] {
        assert_eq!(deferred(&db, &request("a", Some(text))).total_items, 0);
    }
    assert_eq!(
        deferred(&db, &request("a", Some("Continue parcel tracking"))).total_items,
        1
    );
    reminder(&db);
    let due = deferred(&db, &request("a", Some("OK!")));
    assert_eq!(due.total_items, 1);
    assert_eq!(due.sections[0].heading, "Needs attention");
}

fn reminder(db: &Connection) -> String {
    let id = put(db, "task", "Check parcel tracking", None);
    attention::create_attention(
        db,
        &attention::AttentionInput {
            memory_id: id.clone(),
            remind_at: Some("2000-01-01T00:00:00Z".into()),
            ..Default::default()
        },
    )
    .unwrap();
    id
}

#[test]
fn acknowledged_reminder_cannot_leak_as_task_knowledge_and_returns_after_a_day_or_an_edit() {
    let db = db::open_in_memory().unwrap();
    let id = reminder(&db);
    let first = deferred(&db, &request("a", None));
    acknowledge_resume(&db, &first, std::slice::from_ref(&id)).unwrap();
    let ack = events::list_events(&db, &id, 10)
        .unwrap()
        .into_iter()
        .find(|e| e.actor.as_deref() == Some("resume:ack"))
        .unwrap();
    let sent = OffsetDateTime::parse(&ack.created_at, &Rfc3339).unwrap();
    let later = |elapsed: Duration| (sent + elapsed).format(&Rfc3339).unwrap();
    let mut next = request("b", Some("parcel"));
    next.now = Some(later(Duration::hours(24) - Duration::seconds(1)));
    assert_eq!(deferred(&db, &next).total_items, 0);
    assert_eq!(
        build_resume_brief(&db, &request("manual", Some("parcel")))
            .unwrap()
            .total_items,
        1
    );
    next.now = Some(later(Duration::hours(24)));
    assert_eq!(deferred(&db, &next).total_items, 1);

    attention::snooze(&db, &id, &later(Duration::minutes(10)), None).unwrap();
    next.now = Some(later(Duration::minutes(11)));
    let edited = deferred(&db, &next);
    assert_eq!(edited.total_items, 1);
    assert_eq!(edited.sections[0].heading, "Needs attention");
}

#[test]
fn verbose_answers_share_three_slots_with_constraints_and_urgent_work() {
    let db = db::open_in_memory().unwrap();
    reminder(&db);
    let waiting = put(&db, "task", "Await courier", None);
    attention::create_attention(
        &db,
        &attention::AttentionInput {
            memory_id: waiting,
            waiting_on: Some("courier".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let rule = put(&db, "constraint", "No real emails", Some("é".repeat(470)));
    let fact = put(&db, "fact", "Routing key", Some("é".repeat(470)));
    let brief = deferred(&db, &request("mixed", Some("routing key")));
    assert_eq!(brief.total_items, 3);
    let ids: Vec<_> = brief
        .sections
        .iter()
        .flat_map(|s| &s.items)
        .map(|i| i.memory_id.clone())
        .collect();
    assert!(ids.contains(&fact) && ids.contains(&rule));
    assert!(
        brief
            .sections
            .iter()
            .any(|s| s.heading == "Needs attention")
    );
}

#[test]
fn editing_the_memory_rearms_a_reminder_even_when_attention_is_unchanged() {
    let db = db::open_in_memory().unwrap();
    let id = reminder(&db);
    let first = deferred(&db, &request("first", None));
    acknowledge_resume(&db, &first, std::slice::from_ref(&id)).unwrap();
    db.execute(
        "UPDATE memories SET content='New route',updated_at='2026-01-01T00:00:00Z' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert_eq!(deferred(&db, &request("again", None)).total_items, 1);
}

#[test]
fn unrelated_prompt_does_not_page_through_leftover_startup_context() {
    let db = db::open_in_memory().unwrap();
    for n in 0..8 {
        put(
            &db,
            "constraint",
            &format!("Sensitive shipping label {n}"),
            None,
        );
    }
    let start = deferred(&db, &request("loaded", None));
    let ids = start
        .sections
        .iter()
        .flat_map(|s| &s.items)
        .map(|m| m.memory_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 5);
    acknowledge_resume(&db, &start, &ids).unwrap();
    assert_eq!(
        deferred(
            &db,
            &request("loaded", Some("What weather should I expect tomorrow?"))
        )
        .total_items,
        0
    );
    assert!(deferred(&db, &request("loaded", Some("shipping label"))).total_items > 0);
}

#[test]
fn deferred_restarts_skip_an_acknowledged_decision_until_edited() {
    let db = db::open_in_memory().unwrap();
    let id = put(&db, "decision", "Route via depot", None);
    let req = request("a", None);
    let brief = deferred(&db, &req);
    assert_eq!(deferred(&db, &req).total_items, 1);
    acknowledge_resume(&db, &brief, std::slice::from_ref(&id)).unwrap();
    assert_eq!(deferred(&db, &req).total_items, 0);
    assert_eq!(deferred(&db, &request("b", None)).total_items, 0);
    assert_eq!(deferred(&db, &request("b", Some("depot"))).total_items, 1);
    db.execute(
        "UPDATE memories SET content='Use ferry',updated_at='2025-01-01T00:00:00Z' WHERE id=?1",
        [id],
    )
    .unwrap();
    assert_eq!(deferred(&db, &req).total_items, 1);
}

#[test]
fn unaffordable_first_choice_releases_its_slot_for_a_shorter_answer() {
    let db = db::open_in_memory().unwrap();
    for n in 0..10 {
        let text = format!("dispatch{n}");
        let id = sized(&db, "fact", &text, 960);
        let brief = deferred(&db, &request("a", Some(&text)));
        acknowledge_resume(&db, &brief, &[id]).unwrap();
    }
    let short = sized(&db, "fact", "Parcel plan", 300);
    let long = sized(&db, "fact", "Parcel routing", 600);
    db.execute("UPDATE memories SET importance=5 WHERE id=?1", [&long])
        .unwrap();
    let mut req = request("fresh", Some("parcel"));
    req.max_items = 1;
    assert_eq!(deferred(&db, &req).pending_delivery[0].memory_id, long);
    req.session_id = Some("a".into());
    assert_eq!(deferred(&db, &req).pending_delivery[0].memory_id, short);
}

#[test]
fn warning_does_not_hide_a_due_reminder_on_confirmation() {
    let db = db::open_in_memory().unwrap();
    let id = reminder(&db);
    events::record_feedback(&db, &id, "stale", None, Some("desktop")).unwrap();
    let brief = deferred(&db, &request("quiet", Some("OK!")));
    assert_eq!(brief.total_items, 1);
    assert_eq!(brief.sections[0].items[0].memory_id, id);
}

#[test]
fn waiting_can_use_an_unfunded_priority_slot() {
    let db = db::open_in_memory().unwrap();
    let id = put(&db, "task", "Wait", None);
    attention::create_attention(
        &db,
        &attention::AttentionInput {
            memory_id: id.clone(),
            waiting_on: Some("Lee".into()),
            ..Default::default()
        },
    )
    .unwrap();
    put(&db, "constraint", &"Long".repeat(52), None);
    let mut req = request("one", Some("routing"));
    req.max_items = 1;
    req.char_budget = Some(210);
    let brief = deferred(&db, &req);
    assert_eq!(brief.total_items, 1);
    assert_eq!(brief.sections[0].items[0].memory_id, id);
}

#[test]
fn a_new_critical_constraint_reaches_an_active_session() {
    let db = db::open_in_memory().unwrap();
    let fact = put(&db, "fact", "Parcel route", None);
    let first = deferred(&db, &request("a", Some("parcel")));
    acknowledge_resume(&db, &first, std::slice::from_ref(&fact)).unwrap();
    let ordinary = put(&db, "constraint", "Label every crate", None);
    let critical = put(&db, "constraint", "Never ship lithium by air", None);
    db.execute(
        "UPDATE memories SET importance = 5 WHERE id = ?1",
        [&critical],
    )
    .unwrap();
    let ids: Vec<_> = deferred(&db, &request("a", Some("invoice totals")))
        .sections
        .into_iter()
        .flat_map(|s| s.items)
        .map(|i| i.memory_id)
        .collect();
    assert!(ids.contains(&critical));
    assert!(!ids.contains(&ordinary));
}

#[test]
fn a_restarted_critical_rule_can_be_rated_at_its_new_position_without_double_counting() {
    let db = db::open_in_memory().unwrap();
    let rule = put(&db, "constraint", "Prevent unverified dispatch", None);
    db.execute("UPDATE memories SET importance=5 WHERE id=?1", [&rule])
        .unwrap();
    let first = deferred(&db, &request("same", None));
    acknowledge_resume(&db, &first, std::slice::from_ref(&rule)).unwrap();
    reminder(&db);
    let next = deferred(&db, &request("same", None));
    assert_ne!(first.feedback_ref, next.feedback_ref);
    assert_eq!(
        next.sections
            .iter()
            .flat_map(|s| &s.items)
            .nth(1)
            .unwrap()
            .memory_id,
        rule
    );
    for _ in 0..2 {
        acknowledge_resume(&db, &next, std::slice::from_ref(&rule)).unwrap();
    }
    let rate = |b: &ResumeBrief, n: u8| {
        clio_core::quality::rate_suggestions(&db, b.feedback_ref.as_deref().unwrap(), &[n], &[])
    };
    assert!(rate(&next, 1).is_err());
    assert_eq!(rate(&next, 2).unwrap(), 1);
    assert_eq!(rate(&first, 1).unwrap(), 0);
    let report = clio_core::quality::report(&db, Some(NS), true).unwrap();
    assert_eq!(
        (report.shown, report.weeks.last().unwrap().agent_useful),
        (1, Some(1))
    );
}

#[test]
fn a_global_constraint_can_be_requested_during_its_background_pause() {
    let db = db::open_in_memory().unwrap();
    let rule = put(&db, "constraint", "Require windbreak inspection", None);
    db.execute(
        "UPDATE memories SET namespace='global', importance=4 WHERE id=?1",
        [&rule],
    )
    .unwrap();
    let first = deferred(&db, &request("one", None));
    acknowledge_resume(&db, &first, std::slice::from_ref(&rule)).unwrap();
    assert_eq!(deferred(&db, &request("two", None)).total_items, 0);
    assert_eq!(
        deferred(
            &db,
            &request("two", Some("Which windbreak inspection is required?"))
        )
        .total_items,
        1
    );
}

#[test]
fn dated_reminders_can_still_answer_a_ticket_or_specific_task_question() {
    let db = db::open_in_memory().unwrap();
    let id = put(&db, "task", "Check parcel tracking SHIP-421", None);
    attention::create_attention(
        &db,
        &attention::AttentionInput {
            memory_id: id.clone(),
            due_at: Some("2000-01-01T00:00:00Z".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let first = deferred(&db, &request("one", None));
    acknowledge_resume(&db, &first, &[id]).unwrap();
    for query in ["SHIP-421", "Which parcel tracking should I check?"] {
        let result = deferred(&db, &request("two", Some(query)));
        assert_eq!(result.total_items, 1);
        assert_eq!(result.sections[0].heading, "Relevant knowledge");
    }
    assert_eq!(deferred(&db, &request("two", None)).total_items, 0);
}

#[test]
fn untouched_dormant_tasks_have_a_daily_pause() {
    let db = db::open_in_memory().unwrap();
    let id = put(&db, "task", "Renew shipping account", None);
    attention::create_attention(
        &db,
        &attention::AttentionInput {
            memory_id: id.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    db.execute(
        "UPDATE attention_items SET updated_at=datetime('now','-4 days') WHERE memory_id=?1",
        [&id],
    )
    .unwrap();
    let mut req = request("one", None);
    req.dormant_days = 1;
    let first = deferred(&db, &req);
    assert_eq!(first.pending_delivery[0].reason, "dormant");
    acknowledge_resume(&db, &first, &[id]).unwrap();
    req.session_id = Some("two".into());
    assert_eq!(deferred(&db, &req).total_items, 0);
}
