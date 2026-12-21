//! Capture and replay stay scoped to one project and one property.
use clio_core::{
    assembly::{ResumeRequest, build_resume_brief_unrecorded},
    capture::parse_distillation,
    checkpoint::{CheckpointRequest, store_checkpoint},
    continuity, db, repository,
};
use rusqlite::Connection;
use serde_json::json;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

const NS: &str = "project:ferry";
const EAST: &str = "quay.east.baggage";
const WEST: &str = "quay.west.baggage";

fn date(hours: i64) -> String {
    (OffsetDateTime::now_utc() - Duration::hours(hours))
        .format(&Rfc3339)
        .unwrap()
}

fn reading(db: &Connection, key: &str, weight: u8, at: &str, session: &str) -> String {
    let raw = json!([{
        "kind":"fact","title":"Ferry luggage allowance",
        "content":format!("Ferry luggage allowance is {weight} kg."),
        "fact_key":key,"value":format!("{weight} kg"), "observed_at":at,
        "evidence":"observation","confidence":0.98
    }]);
    let req:CheckpointRequest = serde_json::from_value(json!({
        "default_namespace":NS,"namespace_override":NS,"source":"test-session","session_id":session,"cursor":1
    })).unwrap();
    let items = parse_distillation(&raw.to_string()).unwrap();
    let stored = store_checkpoint(db, &req, &items, &Default::default()).unwrap();
    assert!(stored.queued_review_ids.is_empty());
    stored.stored_memory_ids[0].clone()
}

fn auto(db: &Connection, query: &str) -> Vec<String> {
    build_resume_brief_unrecorded(
        db,
        &ResumeRequest {
            namespace: Some(NS.into()),
            session_id: Some("preview".into()),
            query: Some(query.into()),
            max_items: 8,
            char_budget: Some(3500),
            ..Default::default()
        },
    )
    .unwrap()
    .sections
    .into_iter()
    .flat_map(|s| s.items)
    .map(|m| m.memory_id)
    .collect()
}

#[test]
fn repeated_values_distinguish_a_retry_a_reversal_and_another_device() {
    let db = db::open_in_memory().unwrap();
    let early = date(6);
    let latest = date(1);
    let a = reading(&db, EAST, 13, &early, "s1");
    assert_eq!(a, reading(&db, EAST, 13, &early, "s1"));
    assert_eq!(a, reading(&db, EAST, 13, &early, "repeated"));
    let b = reading(&db, EAST, 13, &latest, "s2");
    let c = reading(&db, EAST, 27, &date(3), "delayed");
    let west = reading(&db, WEST, 13, &latest, "s3");
    assert_ne!(a, b);
    assert_ne!(b, west);
    let data = continuity::report(&db, NS, None, None, Some(EAST)).unwrap();
    assert_eq!(data.fact_keys.len(), 2);
    let facts = data.facts.unwrap();
    assert_eq!(facts.current.as_ref(), Some(&b));
    assert_eq!(facts.observations.len(), 3);
    assert_eq!(facts.observations[1].entry.id, c);
    assert_eq!(facts.observations[0].value.as_deref(), Some("13 kg"));
    assert_eq!(
        facts.observations[0].source.as_deref(),
        Some("test-session")
    );
    assert!(!auto(&db, "What is the ferry luggage allowance?").contains(&c));
    assert!(auto(&db, "What was the previous ferry luggage allowance?").contains(&c));
    assert!(
        continuity::report(&db, "project:elsewhere", None, None, None)
            .unwrap()
            .fact_keys
            .is_empty()
    );
    let conflicting = reading(&db, EAST, 40, &latest, "conflict");
    assert_eq!(
        continuity::report(&db, NS, None, None, Some(EAST))
            .unwrap()
            .facts
            .unwrap()
            .status,
        "conflicting"
    );
    let seen = auto(&db, "What is the current ferry luggage allowance?");
    assert!(
        !seen
            .iter()
            .any(|id| [&a, &b, &c, &conflicting].contains(&id))
    );
    repository::archive(&db, &west).unwrap();
    assert_eq!(
        continuity::report(&db, NS, None, None, None)
            .unwrap()
            .fact_keys,
        vec![EAST]
    );
}

#[test]
fn invalid_readings_cannot_become_authoritative() {
    for (key, value, evidence, at) in [
        (EAST, "3 kg", "observation", date(1)),
        (EAST, "14 kg", "observation", date(1)),
        (EAST, "13 kg", "observation", date(-2)),
        (EAST, "13 kg", "runtime", date(1)),
        ("unsafe\nkey", "13 kg", "observation", date(1)),
        ("bad.key.", "13 kg", "observation", date(1)),
        (EAST, "13 kg", "observation", "yesterday".into()),
    ] {
        let raw = json!([{"content":"The limit is 13 kg.", "kind":"fact", "value":value,
            "evidence":evidence, "observed_at":at, "fact_key":key}]);
        assert!(
            parse_distillation(&raw.to_string()).unwrap()[0]
                .observation
                .is_none()
        );
    }
}

#[test]
fn explicit_replacement_hides_a_matching_rate_only_for_current_questions() {
    for (claim, hide) in [
        (
            "The ferry voucher policy supersedes the original 8 tickets per week. The limit is 17 tickets per week.",
            true,
        ),
        (
            "The ferry voucher policy supersedes the original 8 tickets per day. The limit is 17 tickets per day.",
            false,
        ),
        (
            "The ferry voucher policy for staging supersedes the original 8 tickets per week. The limit is 17 tickets per week.",
            false,
        ),
        (
            "The ferry voucher policy supersedes the original 8 tickets per week. Check the limit with the operator.",
            false,
        ),
    ] {
        let db = db::open_in_memory().unwrap();
        let mut ids = Vec::new();
        for (text, at, evidence) in [
            (
                "The ferry voucher policy has an 8 ticket limit per week.",
                date(6),
                "observation",
            ),
            (claim, date(2), "documentation"),
        ] {
            let input=serde_json::from_value(json!({"content":text,"kind":"fact","namespace":NS,"source":"guide","source_ref":text,
                "metadata":{"evidence":evidence,"observed_at":at}})).unwrap();
            ids.push(
                repository::remember(&db, &input, &Default::default())
                    .unwrap()
                    .id,
            );
        }
        let query = auto(&db, "What is the ferry voucher policy limit?");
        assert!(query.contains(&ids[1]));
        assert_eq!(query.contains(&ids[0]), !hide, "{claim}");
        assert!(auto(&db, "What was the original ferry voucher policy limit?").contains(&ids[0]));
    }
}

#[test]
fn same_title_does_not_hide_distinct_scopes_with_deduplication_enabled() {
    let db = db::open_in_memory().unwrap();
    let a = reading(&db, EAST, 13, &date(6), "east");
    let b = reading(&db, WEST, 26, &date(5), "west");
    let brief = build_resume_brief_unrecorded(
        &db,
        &ResumeRequest {
            namespace: Some(NS.into()),
            session_id: Some("preview".into()),
            query: Some("What is the current ferry luggage allowance?".into()),
            scoring: Some(Default::default()),
            max_items: 8,
            char_budget: Some(3500),
            ..Default::default()
        },
    )
    .unwrap();
    let ids: Vec<_> = brief
        .sections
        .iter()
        .flat_map(|s| s.items.iter().map(|m| &m.memory_id))
        .collect();
    assert!(ids.contains(&&a) && ids.contains(&&b));
}
