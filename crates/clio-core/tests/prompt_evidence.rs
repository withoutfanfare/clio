//! Automatic prompts ask for current evidence without rewriting the underlying history.
use clio_core::assembly::{self, ResumeItem, ResumeRequest};
use clio_core::models::RecallQuery;
use clio_core::{db, events, repository};
use rusqlite::Connection;
use serde_json::json;

const NS: &str = "project:parcel";
const NOW: &str = "2026-12-15T12:00:00Z";
const CURRENT: &str = "Which parcel version is deployed now?";

fn put(
    db: &Connection,
    kind: &str,
    claim: &str,
    evidence: &str,
    observed: &str,
    key: &str,
) -> String {
    let input = serde_json::from_value(json!({
        "namespace": NS, "kind": kind, "content": format!("Parcel deployed {claim}"),
        "source": "monitor", "source_ref": claim,
        "metadata": {"evidence": evidence, "observed_at": observed, "fact_key": key}
    }))
    .unwrap();
    repository::remember(db, &input, &Default::default())
        .unwrap()
        .id
}

fn automatic(db: &Connection, query: &str) -> Vec<ResumeItem> {
    assembly::build_resume_brief_unrecorded(
        db,
        &ResumeRequest {
            namespace: Some(NS.into()),
            session_id: Some("parcel-session".into()),
            query: Some(query.into()),
            now: Some(NOW.into()),
            max_items: 8,
            char_budget: Some(3500),
            ..Default::default()
        },
    )
    .unwrap()
    .sections
    .into_iter()
    .flat_map(|s| s.items)
    .collect()
}

#[test]
fn sourced_runtime_beats_newer_inference_and_documentation_for_the_same_fact() {
    let db = db::open_in_memory().unwrap();
    let deployment = put(
        &db,
        "fact",
        "green",
        "runtime",
        "2026-12-14T16:00:00Z",
        "worker",
    );
    put(&db, "fact", "blue", "config", NOW, "worker");
    put(&db, "fact", "verified red", "inference", NOW, "worker");
    let other = put(&db, "fact", "amber", "inference", NOW, "gateway");

    let items = automatic(&db, CURRENT);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].memory_id, deployment);
    assert!(items[0].reason.contains("runtime evidence"));
    assert!(items[0].reason.contains("observed 2026-12-14"));
    assert_eq!(items[1].memory_id, other);
    assert!(items[1].reason.contains("unverified"));
}

#[test]
fn observed_time_breaks_ties_instead_of_insertion_order() {
    let db = db::open_in_memory().unwrap();
    let newest = put(
        &db,
        "fact",
        "green",
        "runtime",
        "2026-12-15T09:00:00Z",
        "version",
    );
    put(
        &db,
        "fact",
        "blue",
        "runtime",
        "2026-12-15T10:00:00+02:00",
        "version",
    );

    let items = automatic(&db, CURRENT);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].memory_id, newest);
}

#[test]
fn runtime_expires_at_72_hours_and_invalid_or_future_observations_never_fall_back_to_edit_time() {
    let db = db::open_in_memory().unwrap();
    let recent = put(
        &db,
        "fact",
        "green",
        "runtime",
        "2026-12-12T12:00:01Z",
        "worker",
    );
    put(
        &db,
        "fact",
        "blue",
        "runtime",
        "2026-12-12T12:00:00Z",
        "gateway",
    );
    put(
        &db,
        "fact",
        "red",
        "runtime",
        "2026-12-15T12:00:01Z",
        "database",
    );
    put(&db, "fact", "amber", "runtime", "yesterday", "app");

    let items = automatic(&db, CURRENT);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].memory_id, recent);
}

#[test]
fn old_claims_remain_available_for_historical_questions_and_explicit_recall() {
    let db = db::open_in_memory().unwrap();
    let old = put(
        &db,
        "fact",
        "blue",
        "runtime",
        "2025-01-01T12:00:00Z",
        "worker",
    );
    let new = put(&db, "fact", "green", "runtime", NOW, "worker");

    let history = automatic(&db, "What was previously deployed for parcel?");
    for id in [&old, &new] {
        assert!(history.iter().any(|item| &item.memory_id == id));
    }
    let result = repository::recall(
        &db,
        &RecallQuery {
            namespace: Some(NS.into()),
            query: Some("parcel deployed".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(result.total, 2);
    assert!(result.items.iter().any(|item| item.memory.id == old));
}

#[test]
fn stale_or_disputed_facts_do_not_answer_current_questions() {
    let db = db::open_in_memory().unwrap();
    let stale = put(&db, "fact", "blue", "runtime", NOW, "worker");
    let disputed = put(&db, "fact", "green", "runtime", NOW, "database");
    events::record_feedback(&db, &stale, "stale", None, None).unwrap();
    events::record_feedback(&db, &disputed, "wrong", None, None).unwrap();

    assert!(automatic(&db, CURRENT).is_empty());
    assert!(automatic(&db, "What was deployed for parcel?").is_empty());
}

#[test]
fn disputed_constraints_and_stale_decisions_cannot_reappear_in_current_prompt_background() {
    let db = db::open_in_memory().unwrap();
    let stale = put(&db, "decision", "blue", "user", NOW, "worker");
    let disputed = put(&db, "constraint", "green", "user", NOW, "database");
    events::record_feedback(&db, &stale, "stale", None, None).unwrap();
    events::record_feedback(&db, &disputed, "wrong", None, None).unwrap();

    assert!(automatic(&db, CURRENT).is_empty());
}

#[test]
fn excluded_receipt_cannot_consume_the_only_eligible_fact_key() {
    let db = db::open_in_memory().unwrap();
    let fact = put(
        &db,
        "fact",
        "green",
        "runtime",
        "2026-12-15T11:59:00Z",
        "worker",
    );
    put(&db, "receipt", "blue", "runtime", NOW, "worker");

    let items = automatic(&db, CURRENT);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].memory_id, fact);
}

#[test]
fn current_intent_outranks_introductory_words_and_unrelated_services() {
    let db = db::open_in_memory().unwrap();
    put(
        &db,
        "fact",
        "old",
        "runtime",
        "2026-10-30T12:00:00Z",
        "worker",
    );
    assert!(
        automatic(
            &db,
            "Before deploying, what parcel worker is currently running?"
        )
        .is_empty()
    );
    put(&db, "fact", "v1.2.3", "runtime", NOW, "worker");
    assert!(automatic(&db, "Which version is deployed on our payroll server?").is_empty());
}

#[test]
fn an_older_wordier_observation_never_hides_a_newer_revision_of_the_same_key() {
    let db = db::open_in_memory().unwrap();
    put(
        &db,
        "fact",
        "London worker version v1.2.3",
        "runtime",
        "2026-12-14T12:00:00Z",
        "worker",
    );
    let new = put(&db, "fact", "v1.2.4", "runtime", NOW, "worker");
    let items = automatic(&db, "Which London parcel worker version is deployed?");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].memory_id, new);
}

#[test]
fn past_and_present_comparisons_retain_both_dated_revisions() {
    let db = db::open_in_memory().unwrap();
    put(
        &db,
        "fact",
        "API build v1",
        "runtime",
        "2026-12-11T12:00:00Z",
        "api",
    );
    put(&db, "fact", "API build v2", "runtime", NOW, "api");
    for query in [
        "Compare the current API build with the previous one",
        "Compare the previous and current Parcel versions",
    ] {
        assert_eq!(automatic(&db, query).len(), 2, "{query}");
    }
}

#[test]
fn concise_summary_cannot_mask_an_old_deployment_claim() {
    let db = db::open_in_memory().unwrap();
    let id = put(&db, "fact", "v1", "user", "2026-12-11T12:00:00Z", "api");
    db.execute("UPDATE memories SET summary='Parcel v1' WHERE id=?1", [id])
        .unwrap();
    assert!(automatic(&db, "Parcel deployed?").is_empty());
}

#[test]
fn short_subjects_and_replacement_instructions_are_not_discarded() {
    for topic in ["S3", "CI", "Go"] {
        let db = db::open_in_memory().unwrap();
        let id = put(&db, "fact", topic, "user", NOW, "subject");
        db.execute(
            "UPDATE memories SET content=?1 WHERE id=?2",
            rusqlite::params![
                format!("The old {topic} polling interval is obsolete. Poll every 10 minutes."),
                id
            ],
        )
        .unwrap();
        assert_eq!(automatic(&db, topic).len(), 1, "{topic}");
    }
}

#[test]
fn wording_does_not_revive_old_evidence_or_hide_the_current_revision() {
    let db = db::open_in_memory().unwrap();
    put(
        &db,
        "fact",
        "serving red",
        "runtime",
        "2026-12-10T12:00:00Z",
        "server",
    );
    assert!(automatic(&db, "What is Parcel serving now?").is_empty());
    put(
        &db,
        "fact",
        "London version 1",
        "runtime",
        "2026-12-15T11:00:00Z",
        "build",
    );
    let new = put(&db, "fact", "version 2", "runtime", NOW, "build");
    let items = automatic(&db, "Which version is deployed in London now?");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].memory_id, new);
    put(
        &db,
        "fact",
        "Moonrise sailing timetable before boarding. This rule is obsolete!",
        "user",
        NOW,
        "ship",
    );
    assert!(automatic(&db, "Check the Moonrise sailing timetable before boarding").is_empty());
    assert!(automatic(&db, "Check the Moonrise sailing timetable").is_empty());
}
