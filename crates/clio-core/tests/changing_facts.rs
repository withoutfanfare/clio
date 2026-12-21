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

#[test]
fn checked_values_are_append_only_and_reconcile_with_existing_captures() {
    let db = db::open_in_memory().unwrap();
    let original = reading(&db, EAST, 12, &date(5), "session");
    let at = date(1);
    let prepare = |scope, key, value, when: &str| {
        continuity::prepare_reading(scope, key, value, "Harbour board", Some(when)).unwrap()
    };
    let input = prepare(NS, EAST, "30 kg", &at);
    assert_eq!(input.namespace, NS);
    assert_eq!(input.kind, "fact");
    assert!(!input.upsert);
    assert!(input.content.contains("Harbour board"));
    assert_eq!(input.metadata["value"], "30 kg");
    assert_eq!(input.metadata["evidence"], "observation");
    assert_eq!(input.metadata["observed_at"], at);
    assert_eq!(input.metadata["fact_key"], EAST);
    assert_eq!(
        continuity::report(&db, NS, None, None, Some(EAST))
            .unwrap()
            .facts
            .unwrap()
            .current,
        Some(original)
    );
    let save =
        |i: &clio_core::models::RememberInput| repository::remember(&db, i, &Default::default());
    let current = save(&input).unwrap();
    assert!(save(&prepare(NS, EAST, "30 kg", &at)).is_err());
    let delayed = save(&prepare(NS, EAST, "25 kg", &date(3))).unwrap();
    let other = save(&prepare("project:other", EAST, "30 kg", &at)).unwrap();
    let west = save(&prepare(NS, WEST, "30 kg", &at)).unwrap();
    let report = || {
        continuity::report(&db, NS, None, None, Some(EAST))
            .unwrap()
            .facts
            .unwrap()
    };
    let facts = report();
    assert_eq!(facts.observations.len(), 3);
    assert_eq!(facts.observations[1].entry.id, delayed.id);
    assert_eq!(facts.current.as_ref(), Some(&current.id));
    assert_ne!(current.id, other.id);
    assert_ne!(current.id, west.id);
    let conflict = save(&prepare(NS, EAST, "31 kg", &at)).unwrap();
    assert_eq!(report().status, "conflicting");
    assert_eq!(report().current, None);
    repository::archive(&db, &conflict.id).unwrap();
    assert_eq!(report().current, Some(current.id));
}

#[test]
fn checked_values_need_a_project_scope_source_and_past_or_present_time() {
    for (scope, key, value, source, time) in [
        ("global", EAST, "3 kg", "Scale", None),
        ("project:", EAST, "3 kg", "Scale", None),
        ("project: a", EAST, "3 kg", "Scale", None),
        ("project:a\x00b", EAST, "3 kg", "Scale", None),
        (NS, "baggage", "3 kg", "Scale", None),
        (NS, "case..limit", "3 kg", "Scale", None),
        (NS, "case.password", "3 kg", "Scale", None),
        (NS, EAST, "3\nkg", "Scale", None),
        (NS, EAST, "  ", "Scale", None),
        (NS, EAST, "3 kg", "  ", None),
        (NS, EAST, "3 kg", "https://private.invalid", None),
        (NS, EAST, "3 kg", "Scale", Some("yesterday")),
        (NS, EAST, "3 kg", "Scale", Some("2999-01-01T00:00:00Z")),
    ] {
        assert!(continuity::prepare_reading(scope, key, value, source, time).is_err());
    }
    let input = continuity::prepare_reading(NS, EAST, " 3 kg ", " Scale ", None).unwrap();
    assert_eq!(input.metadata["value"], "3 kg");
    assert!(
        input.metadata["observed_at"]
            .as_str()
            .unwrap()
            .ends_with('Z')
    );
}

#[test]
fn a_named_device_limits_the_readings_without_hiding_other_devices_in_comparisons() {
    let db = db::open_in_memory().unwrap();
    let save = |key, value, at: &str| {
        let input =
            continuity::prepare_reading(NS, key, value, "Subscription settings", Some(at)).unwrap();
        repository::remember(&db, &input, &Default::default())
            .unwrap()
            .id
    };
    let old = save("mac-mini.capture-limit", "12 attempts per day", &date(10));
    let at = date(2);
    let mini = save("mac-mini.capture-limit", "30 attempts per day", &at);
    let pro = save(
        "macbook-pro.capture-limit",
        "110 attempts per day",
        &date(1),
    );
    let check = |cases: &[(&str, &[&String])]| {
        for &(query, expected) in cases {
            let found = auto(&db, query);
            assert_eq!(found.len(), expected.len(), "{query}: {found:?}");
            assert!(
                expected.iter().all(|id| found.contains(id)),
                "{query}: {found:?}"
            );
        }
    };
    check(&[
        ("Which capture limit applies to the Pro?", &[&pro]),
        ("What are both current capture limits?", &[&mini, &pro]),
        ("What are the capture limits for both Macs?", &[&mini, &pro]),
        ("What is the capture limit on the Studio?", &[]),
        ("Which capture limit applies to the Air?", &[]),
        ("What is the capture limit for the MacBook Air?", &[]),
        (
            "How many capture attempts per day does the mini allow?",
            &[&mini],
        ),
        ("Which devices have a capture limit?", &[&mini, &pro]),
        ("What is the mini capture limit right now?", &[&mini]),
        (
            "What is the daily limit for capture on the MacBook?",
            &[&pro],
        ),
        (
            "What was the old capture limit on the mini?",
            &[&mini, &old],
        ),
        (
            "Compare the capture limits on the mini and Pro.",
            &[&mini, &pro],
        ),
        ("What is the daily backup limit for both machines?", &[]),
        (
            "What are both current capture limits and when did we check them?",
            &[&mini, &pro],
        ),
        ("What is the current Mac mini capture limit?", &[&mini]),
        ("What is the Mac mini capture limit?", &[&mini]),
        ("What is the MacBook Pro capture limit?", &[&pro]),
        ("Which capture limit applies to the mini?", &[&mini]),
        (
            "What were the previous Mac mini capture limits?",
            &[&mini, &old],
        ),
        (
            "What are the capture limits for both machines?",
            &[&mini, &pro],
        ),
        (
            "Compare the Mac mini and MacBook Pro capture limits",
            &[&mini, &pro],
        ),
    ]);
    // A match on the device alone is insufficient when multiple settings
    // share a unit or a word in the property name.
    let studio = save("mac-studio.capture-limit", "80 attempts per day", &date(3));
    let mini_backup = save("mac-mini.backup-limit", "2 copies per day", &date(2));
    let pro_backup = save("macbook-pro.backup-limit", "3 copies per day", &date(2));
    let interval = save("mac-mini.capture-interval", "15 minutes", &date(2));
    check(&[
        ("What is the capture limit on the mini?", &[&mini]),
        ("Which capture limit applies to the Pro?", &[&pro]),
        (
            "What are the capture limits on all machines?",
            &[&mini, &pro, &studio],
        ),
        (
            "What are the backup limits on the mini and pro?",
            &[&mini_backup, &pro_backup],
        ),
        ("What is the capture limit on the Mac mini today?", &[&mini]),
        ("What is the Mac mini capture limit right now?", &[&mini]),
        ("What is the Mac mini backup limit?", &[&mini_backup]),
        ("What is the capture limit on my MacBook Pro?", &[&pro]),
        ("What is the capture limit on the MacBook Air?", &[]),
        ("What is the capture limit on MacBook Air?", &[]),
        ("What is the MacBook Air capture limit?", &[]),
        ("What is the iMac capture limit?", &[]),
        ("Which capture limit applies to the laptop?", &[]),
        (
            "What are the MacBook Pro and Mac mini capture limits?",
            &[&mini, &pro],
        ),
        (
            "What are the Mac mini and Studio capture limits?",
            &[&mini, &studio],
        ),
        ("What is the capture interval on the mini?", &[&interval]),
        (
            "What was the previous Mac mini capture limit?",
            &[&mini, &old],
        ),
        ("What is the daily login limit for the mini?", &[]),
        (
            "How many capture attempts per day does the mini allow?",
            &[&mini],
        ),
    ]);
    check(&[
        (
            "Which capture limit applies to the mac mini right now?",
            &[&mini],
        ),
        ("What is the current capture limit on the mini?", &[&mini]),
        (
            "What is the capture limit on the MacBook Pro today?",
            &[&pro],
        ),
        ("What’s the MacBook Air capture limit?", &[]),
        ("What is the capture limit for the Studio?", &[&studio]),
        (
            "What are the capture limits for the mini and Pro?",
            &[&mini, &pro],
        ),
        ("What is the Mac Studio capture limit?", &[&studio]),
        ("What are the old Mac mini capture limits?", &[&mini, &old]),
        ("Which capture limit applies to the unknown host?", &[]),
        (
            "What are the mini and studio capture limits?",
            &[&mini, &studio],
        ),
        ("What is the capture limit on my mini per day?", &[&mini]),
        ("What is the Mac mini’s capture limit?", &[&mini]),
        ("Tell me the capture limit for the mini", &[&mini]),
        (
            "What is the capture limit on the mini in attempts per day?",
            &[&mini],
        ),
        (
            "What is the subscription capture limit on my MacBook Pro?",
            &[&pro],
        ),
        ("What is the capture limit on the mini, please?", &[&mini]),
        (
            "How many attempts does the MacBook Pro have for capture per day?",
            &[&pro],
        ),
        ("What are today’s capture limits?", &[&mini, &pro, &studio]),
        (
            "What is the latest known capture limit on the mini?",
            &[&mini],
        ),
        ("How often do backups run on the studio?", &[]),
        ("What is the backup limit on the Studio?", &[]),
        (
            "What is the maximum number of captures allowed each day on the mini?",
            &[&mini],
        ),
        ("What is the current capture limit on the MacBook Air?", &[]),
        ("What is the Mac mini capture interval?", &[&interval]),
        ("What is the current backup limit on the MacBook Air?", &[]),
    ]);
    let conflict = continuity::prepare_reading(
        NS,
        "mac-mini.capture-limit",
        "15 attempts per day",
        "Other source",
        Some(&at),
    )
    .unwrap();
    repository::remember(&db, &conflict, &Default::default()).unwrap();
    assert!(auto(&db, "Which capture limit applies to the mini?").is_empty());
    check(&[(
        "What are the capture limits for all machines?",
        &[&pro, &studio],
    )]);
}

#[test]
fn a_device_named_only_in_the_source_cannot_supply_its_own_reading() {
    let db = db::open_in_memory().unwrap();
    let input = continuity::prepare_reading(
        NS,
        "east-pier.loading-limit",
        "7 tonnes",
        "West Pier monitor",
        None,
    )
    .unwrap();
    let row = repository::remember(&db, &input, &Default::default()).unwrap();
    assert!(auto(&db, "What is the loading limit on West Pier?").is_empty());
    assert_eq!(
        auto(&db, "What is the loading limit on East Pier?"),
        vec![row.id]
    );
}

#[test]
fn numeric_device_names_and_spaces_in_the_project_name_are_preserved() {
    let db = db::open_in_memory().unwrap();
    let save = |name, key, value| {
        let input = continuity::prepare_reading(name, key, value, "Site checklist", None).unwrap();
        repository::remember(&db, &input, &Default::default()).unwrap()
    };
    let harbour = save("project:East Harbour", "gate-1.entry-limit", "18 visitors");
    assert_eq!(harbour.namespace, "project:East Harbour");
    let first = save(NS, "gate-1.entry-limit", "40 visitors");
    save(NS, "gate-2.entry-limit", "20 visitors");
    assert_eq!(
        auto(&db, "What is the entry limit for gate 1?"),
        vec![first.id]
    );
    assert!(auto(&db, "What is the entry limit for gate 3?").is_empty());
}

fn report_reading(
    db: &Connection,
    session: &str,
    at: serde_json::Value,
) -> clio_core::checkpoint::CheckpointResult {
    let req = serde_json::from_value(json!({
        "default_namespace":NS, "namespace_override":NS,"source":"test-session","session_id":session,"cursor":1
    })).unwrap();
    let mut item = json!({"content":"Ferry luggage allowance is 13 kg.","kind":"fact","fact_key": EAST,
                          "value":"13 kg","evidence":"session","confidence":0.98});
    if session != "omitted" {
        item["observed_at"] = at;
    }
    let items = parse_distillation(&json!([item]).to_string()).unwrap();
    store_checkpoint(db, &req, &items, &Default::default()).unwrap()
}

#[test]
fn undated_session_readings_keep_their_scope_without_borrowing_the_write_time() {
    let db = db::open_in_memory().unwrap();
    let id = report_reading(&db, "omitted", json!(null)).stored_memory_ids[0].clone();
    let m = repository::get(&db, &id).unwrap();
    assert_eq!(m.metadata["fact_key"], EAST);
    assert_eq!(m.metadata["value"], "13 kg");
    assert_eq!(m.metadata["evidence"], "session");
    assert!(m.metadata["observed_at"].is_null());
    let facts = || {
        continuity::report(&db, NS, None, None, Some(EAST))
            .unwrap()
            .facts
            .unwrap()
    };
    assert_eq!(facts().status, "insufficient");
    assert!(facts().observations[0].undated);
    assert!(auto(&db, "What is the current ferry luggage allowance?").is_empty());
    assert!(auto(&db, "What was the previous ferry luggage allowance?").contains(&id));
    assert_eq!(
        report_reading(&db, "null", json!(null)).stored_memory_ids,
        vec![id]
    );
    let known = report_reading(&db, "dated", json!(date(3))).stored_memory_ids[0].clone();
    assert_eq!(facts().current, Some(known));
    assert_eq!(facts().observations.len(), 2);
}

#[test]
fn a_new_reading_does_not_revive_an_earlier_copy_with_identical_wording() {
    for supersede in [false, true] {
        let db = db::open_in_memory().unwrap();
        let original = date(8);
        let first = report_reading(&db, "first", json!(original)).stored_memory_ids[0].clone();
        if supersede {
            let other = reading(&db, EAST, 32, &date(6), "correction");
            repository::link(
                &db,
                &serde_json::from_value(json!({
                    "from_memory_id": other, "to_memory_id": first, "relationship":"supersedes"
                }))
                .unwrap(),
            )
            .unwrap();
        } else {
            repository::archive(&db, &first).unwrap();
        }
        let repeated = report_reading(&db, "repeat", json!(original));
        assert_eq!(repeated.queued_review_ids.len(), 1);
        clio_core::review::reject_review(&db, &repeated.queued_review_ids[0]).unwrap();
        let fresh = report_reading(&db, "fresh", json!(date(1)));
        assert_eq!(fresh.stored_memory_ids.len(), 1, "superseded = {supersede}");
        assert!(fresh.queued_review_ids.is_empty());
        let facts = continuity::report(&db, NS, None, None, Some(EAST))
            .unwrap()
            .facts
            .unwrap();
        assert_eq!(facts.current.as_ref(), fresh.stored_memory_ids.first());
        assert_ne!(facts.current, Some(first));
    }
}

#[test]
fn a_busy_fact_cannot_crowd_other_visible_keys_out_of_the_picker() {
    let db = db::open_in_memory().unwrap();
    reading(&db, WEST, 14, &date(4), "west");
    for i in 0..251 {
        let input =
            continuity::prepare_reading(NS, EAST, &format!("{i} kg"), "Board", None).unwrap();
        repository::remember(&db, &input, &Default::default()).unwrap();
    }
    assert_eq!(
        continuity::report(&db, NS, None, None, None)
            .unwrap()
            .fact_keys,
        vec![EAST, WEST]
    );
}

#[test]
fn an_unsigned_value_cannot_be_read_from_a_negative_quantity() {
    for sign in ["-", "−"] {
        let raw = json!([{"content":format!("The storage temperature is {sign}10 °C."), "kind":"fact", "value":"10 °C",
            "evidence":"observation", "observed_at":date(1), "fact_key":"hold.temperature"}]);
        assert!(
            parse_distillation(&raw.to_string()).unwrap()[0]
                .observation
                .is_none()
        );
    }
}

#[test]
fn regular_topic_briefs_do_not_repeat_an_unchanged_answer() {
    let db = db::open_in_memory().unwrap();
    let west = reading(&db, WEST, 12, &date(8), "west");
    let changed = reading(&db, EAST, 16, &date(7), "first");
    for h in 1..=5 {
        reading(&db, EAST, 12, &date(h), &format!("east-{h}"));
    }
    let manual = |query: &str| {
        clio_core::assembly::build_resume_brief(
            &db,
            &ResumeRequest {
                namespace: Some(NS.into()),
                query: Some(query.into()),
                max_items: 8,
                char_budget: Some(3500),
                ..Default::default()
            },
        )
        .unwrap()
        .sections
        .into_iter()
        .flat_map(|section| section.items)
        .map(|m| m.memory_id)
        .collect::<Vec<_>>()
    };
    let topic = manual("Ferry luggage allowance");
    assert_eq!(topic.len(), 3, "{topic:?}");
    assert!(topic.contains(&west) && topic.contains(&changed));
    assert!(manual("Compare the previous ferry luggage allowance readings").len() > 3);
}

#[test]
fn a_policy_comparison_preserves_readings_on_both_sides_of_the_change() {
    let db = db::open_in_memory().unwrap();
    let old = reading(&db, EAST, 12, &date(150), "first");
    let new = reading(&db, EAST, 15, &date(2), "second");
    let got = auto(
        &db,
        "Compare the ferry luggage allowance before and after the policy change",
    );
    assert!(got.contains(&old) && got.contains(&new), "{got:?}");
}

#[test]
fn rates_for_different_groups_are_not_replacements() {
    for (old, new) in [
        (
            "Under the ferry voucher policy children receive 8 tickets per week.",
            "The adult ferry voucher policy supersedes 8 tickets per week. The limit is 17 tickets per week.",
        ),
        (
            "The ferry voucher policy for children has an 8 ticket limit per week.",
            "The adult ferry voucher policy supersedes 8 tickets per week. The limit is 17 tickets per week.",
        ),
        (
            "The ferry voucher policy allows 8 tickets per week for children.",
            "The ferry voucher policy supersedes 8 tickets per week for adults. The limit is 17 tickets per week.",
        ),
        (
            "The ferry voucher policy has an 8 ticket limit per week.",
            "The adult ferry voucher policy supersedes 8 tickets per week. The limit is 17 tickets per week.",
        ),
    ] {
        let db = db::open_in_memory().unwrap();
        for (content, at, evidence) in [
            (old, date(6), "observation"),
            (new, date(2), "documentation"),
        ] {
            let input = serde_json::from_value(json!({"content":content, "kind":"fact","namespace":NS,"source":"guide","source_ref":content,
                "metadata":{"evidence":evidence,"observed_at":at}})).unwrap();
            repository::remember(&db, &input, &Default::default()).unwrap();
        }
        assert_eq!(
            auto(&db, "What is the ferry voucher policy limit?").len(),
            2,
            "{old}"
        );
    }
}

#[test]
fn explicit_device_questions_match_each_named_owner_independently() {
    let db = db::open_in_memory().unwrap();
    let save = |key, value| {
        let input =
            continuity::prepare_reading(NS, key, value, "Subscription settings", Some(&date(1)))
                .unwrap();
        repository::remember(&db, &input, &Default::default())
            .unwrap()
            .id
    };
    let mini = save("mac-mini.capture-limit", "30 attempts per day");
    assert!(auto(&db, "What is the capture limit on the Studio per day?").is_empty());
    assert_eq!(
        auto(&db, "What is the capture limit on the mini per day?").as_slice(),
        std::slice::from_ref(&mini)
    );
    let pro = save("macbook-pro.capture-limit", "110 attempts per day");
    assert!(
        auto(
            &db,
            "How many capture attempts per day does the MacBook Air allow?"
        )
        .is_empty()
    );
    assert!(
        auto(
            &db,
            "How many capture attempts per day are allowed on the MacBook Air?"
        )
        .is_empty()
    );
    let base = save("macbook.capture-limit", "60 attempts per day");
    for q in [
        "Compare the capture limits on the MacBook and MacBook Pro",
        "Compare the MacBook and MacBook Pro capture limits",
        "What are the capture limits on both the MacBook and MacBook Pro?",
        "Compare the capture limits on the MacBook Pro and MacBook",
    ] {
        let got = auto(&db, q);
        assert_eq!(got.len(), 2, "{q}: {got:?}");
        assert!(got.contains(&pro) && got.contains(&base), "{q}");
    }
    let pair = auto(
        &db,
        "Compare the capture limits on the MacBook and Mac mini",
    );
    assert_eq!(pair.len(), 2);
    assert!(pair.contains(&base) && pair.contains(&mini));
    assert_eq!(
        auto(
            &db,
            "What are the current capture limits and do they differ?"
        )
        .len(),
        3
    );
    assert!(
        auto(
            &db,
            "How many capture attempts per day do we allow on the MacBook Air?"
        )
        .is_empty()
    );
    for q in [
        "How many capture attempts per day does the MacBook allow?",
        "What is the capture limit on the MacBook?",
    ] {
        assert_eq!(auto(&db, q).as_slice(), std::slice::from_ref(&base), "{q}");
    }
    assert_eq!(auto(&db, "What is the MacBook Pro capture limit?"), [pro]);
}

#[test]
fn structured_capture_respects_archives_from_before_readings_existed() {
    let db = db::open_in_memory().unwrap();
    let input = serde_json::from_value(json!({
        "namespace": NS, "content": "Ferry luggage allowance is 13 kg.", "kind":"fact"
    }))
    .unwrap();
    let old = repository::remember(&db, &input, &Default::default()).unwrap();
    repository::archive(&db, &old.id).unwrap();
    let seen = report_reading(&db, "after-upgrade", json!(date(2)));
    assert!(seen.stored_memory_ids.is_empty());
    let proposal = clio_core::review::get_review(&db, &seen.queued_review_ids[0]).unwrap();
    assert_eq!(proposal.metadata["revive_memory_id"], old.id);
    clio_core::review::reject_review(&db, &proposal.id).unwrap();
    let later = report_reading(&db, "after-rejection", json!(date(1)));
    assert!(later.stored_memory_ids.is_empty());
    assert!(later.queued_review_ids.is_empty());
    assert!(repository::get(&db, &old.id).unwrap().archived_at.is_some());
    assert!(auto(&db, "What is the ferry luggage allowance?").is_empty());
}

#[test]
fn structured_capture_reviews_a_fact_superseded_before_readings_existed() {
    let db = db::open_in_memory().unwrap();
    let remember = |content: &str| {
        let input =
            serde_json::from_value(json!({"namespace": NS, "content": content, "kind":"fact"}))
                .unwrap();
        repository::remember(&db, &input, &Default::default())
            .unwrap()
            .id
    };
    let old = remember("Ferry luggage allowance is 13 kg.");
    let new = remember("Ferry luggage allowance is now 16 kg.");
    repository::link(
        &db,
        &serde_json::from_value(json!({
            "from_memory_id": new, "to_memory_id": old, "relationship":"supersedes"
        }))
        .unwrap(),
    )
    .unwrap();
    let seen = report_reading(&db, "after-upgrade", json!(date(2)));
    assert!(seen.stored_memory_ids.is_empty());
    let proposal = clio_core::review::get_review(&db, &seen.queued_review_ids[0]).unwrap();
    assert_eq!(proposal.metadata["superseded_match"], old);
}

#[test]
fn a_reversal_without_a_timestamp_keeps_its_reason_and_retries_only_once() {
    let db = db::open_in_memory().unwrap();
    let store = |session: &str, value: &str, reason: &str, evidence: &str| {
        let req = serde_json::from_value(json!({
            "default_namespace":NS, "namespace_override":NS, "source":"test-session",
            "session_id":session, "cursor":1
        }))
        .unwrap();
        let raw = json!([{"kind":"fact","content":format!("Ferry limit is {value}. {reason}"),
            "fact_key":EAST,"value":value,"evidence":evidence,"confidence":0.99}]);
        let items = parse_distillation(&raw.to_string()).unwrap();
        store_checkpoint(&db, &req, &items, &Default::default()).unwrap()
    };
    let first = store("one", "10 kg", "Initial limit.", "session");
    store("two", "20 kg", "Extra capacity.", "session");
    let back = || store("three", "10 kg", "Capacity fell.", "session");
    let third = back();
    assert_ne!(first.stored_memory_ids, third.stored_memory_ids);
    assert_eq!(back().stored_memory_ids, third.stored_memory_ids);
    let third_id = &third.stored_memory_ids[0];
    assert!(
        repository::get(&db, third_id)
            .unwrap()
            .content
            .contains("Capacity fell.")
    );
    assert_eq!(
        store("four", "10 kg", "Confirmed.", "session").stored_memory_ids,
        third.stored_memory_ids
    );
    let inferred = store("five", "15 kg", "Estimated.", "inference");
    assert!(inferred.stored_memory_ids.is_empty());
    let pending = clio_core::review::get_review(&db, &inferred.queued_review_ids[0]).unwrap();
    assert_eq!(pending.metadata["evidence"], "inference");
    assert_eq!(pending.metadata.get("observed_at"), Some(&json!(null)));
    let facts = continuity::report(&db, NS, None, None, Some(EAST))
        .unwrap()
        .facts
        .unwrap();
    assert_eq!(facts.observations.len(), 3);
    assert!(facts.current.is_none());
}

#[test]
fn the_fact_picker_orders_keys_by_the_first_visible_reading() {
    let db = db::open_in_memory().unwrap();
    for (day, key, private) in [
        (1, EAST, false),
        (2, WEST, false),
        (3, EAST, true),
        (4, "private.only", true),
    ] {
        let mut input =
            continuity::prepare_reading(NS, key, &format!("{day} kg"), "Board", None).unwrap();
        if private {
            input.tags.push("private".into());
        }
        let m = repository::remember(&db, &input, &Default::default()).unwrap();
        db.execute(
            "UPDATE memories SET updated_at=?1 WHERE id=?2",
            [format!("2026-01-{day:02}T12:00:00Z"), m.id],
        )
        .unwrap();
    }
    assert_eq!(
        continuity::report(&db, NS, None, None, None)
            .unwrap()
            .fact_keys,
        vec![WEST, EAST]
    );
}

#[test]
fn a_time_qualifier_does_not_replace_the_device_name() {
    let db = db::open_in_memory().unwrap();
    let input = continuity::prepare_reading(
        NS,
        "atlas.capture-limit",
        "17 attempts per day",
        "Settings",
        None,
    )
    .unwrap();
    let atlas = repository::remember(&db, &input, &Default::default()).unwrap();
    for question in [
        "How many capture attempts does Atlas allow on weekdays?",
        "What was the initial Atlas capture limit?",
        "What was the original Atlas capture limit?",
    ] {
        assert!(auto(&db, question).contains(&atlas.id), "{question}");
    }
    assert!(auto(&db, "How many capture attempts does West allow on Atlas?").is_empty());
}

#[test]
fn replacing_a_rate_preserves_a_numeric_device_name() {
    for (device, replaced) in [("1", false), ("2", true), ("10", false)] {
        let db = db::open_in_memory().unwrap();
        for (content, at, evidence) in [
            (
                format!("Atlas {device} allows 10 requests per day."),
                date(6),
                "observation",
            ),
            (
                "Atlas 2 supersedes 10 requests per day. The limit is 20 requests per day."
                    .to_owned(),
                date(2),
                "documentation",
            ),
        ] {
            let input = serde_json::from_value(json!({"content":content, "kind":"fact","namespace":NS,"source":"guide","source_ref":content,
                "metadata":{"evidence":evidence,"observed_at":at}})).unwrap();
            repository::remember(&db, &input, &Default::default()).unwrap();
        }
        assert_eq!(
            auto(&db, "Atlas requests").len(),
            if replaced { 1 } else { 2 },
            "Atlas {device}"
        );
    }
}
