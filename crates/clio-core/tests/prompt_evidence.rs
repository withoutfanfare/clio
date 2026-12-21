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

#[test]
fn deployment_targets_outrank_generic_app_terms_and_source_authority() {
    let db = db::open_in_memory().unwrap();
    put(
        &db,
        "fact",
        "Android app version 5",
        "runtime",
        NOW,
        "android",
    );
    assert!(automatic(&db, "Which iOS app version is deployed now?").is_empty());
    assert!(automatic(&db, "Which Parcel iOS app version is deployed now?").is_empty());
    assert!(automatic(&db, "Which version of the Parcel app is deployed on iOS?").is_empty());
    let ios = put(
        &db,
        "fact",
        "iOS app version 4",
        "documentation",
        NOW,
        "ios",
    );
    for q in [
        "Which iOS app version is deployed now?",
        "Which Parcel iOS app version is deployed now?",
        "Which version of the Parcel app is deployed on iOS?",
    ] {
        let got = automatic(&db, q);
        assert_eq!(got.len(), 1, "{q}");
        assert_eq!(got[0].memory_id, ios);
    }
    assert_eq!(
        automatic(&db, "Which app version is deployed now?").len(),
        2
    );
}

#[test]
fn introductory_past_tense_does_not_override_the_deployment_question() {
    let db = db::open_in_memory().unwrap();
    put(
        &db,
        "fact",
        "version blue",
        "runtime",
        "2025-01-01T12:00:00Z",
        "build",
    );
    assert!(automatic(&db, "I was asked which Parcel version is deployed").is_empty());
    assert_eq!(
        automatic(&db, "I was asked which Parcel version was deployed").len(),
        1
    );
    let new = put(&db, "fact", "version green", "runtime", NOW, "build");
    assert_eq!(
        automatic(&db, "I was asked which Parcel version is deployed")[0].memory_id,
        new
    );
    db.execute(
        "UPDATE memories SET content=replace(content, 'version ', '')",
        [],
    )
    .unwrap();
    assert_eq!(
        automatic(
            &db,
            "Compare the Parcel version deployed in 2025 with the version deployed in 2026"
        )
        .len(),
        2
    );
}

#[test]
fn a_build_error_question_is_debugging_not_a_runtime_question() {
    let db = db::open_in_memory().unwrap();
    let cause = put(
        &db,
        "fact",
        "lockfile mismatch causes the build error",
        "config",
        "2026-08-15T12:00:00Z",
        "build-error",
    );
    let items = automatic(&db, "What causes the parcel build error?");
    assert!(items.iter().any(|i| i.memory_id == cause));
}

#[test]
fn deployment_questions_keep_their_tense_despite_incidental_failures_or_follow_ups() {
    let db = db::open_in_memory().unwrap();
    let old = put(
        &db,
        "fact",
        "version 42 build",
        "runtime",
        "2026-09-30T12:00:00Z",
        "build",
    );
    for query in [
        "Which Parcel build is deployed with the invoice fix?",
        "Which build is deployed on the failing Parcel service?",
    ] {
        assert!(automatic(&db, query).is_empty(), "{query}");
    }
    for query in [
        "Which Parcel version was deployed and how long did it run?",
        "Which Parcel build was deployed and when?",
    ] {
        assert!(
            automatic(&db, query).iter().any(|m| m.memory_id == old),
            "{query}"
        );
    }
}

#[test]
fn a_shorter_deployment_revision_can_omit_an_unambiguous_app_or_platform() {
    let question = "Which Parcel iOS app version is deployed?";
    for (claim, same_target) in [
        ("Parcel build 5 deployed", true),
        ("Parcel deployed cb8eb7c", true),
        ("iOS app version 5 deployed", true),
        ("Build 5 deployed", true),
        ("Build deployed", false),
        ("Parcel deployed", false),
        ("Parcel Android app version 5 deployed", false),
        ("Courier iOS app version 5 deployed", false),
        ("Courier build 5 deployed", false),
    ] {
        let db = db::open_in_memory().unwrap();
        let old = put(
            &db,
            "fact",
            "iOS app version 4",
            "runtime",
            "2026-12-14T12:00:00Z",
            "mobile",
        );
        let input = serde_json::from_value(json!({
            "namespace": NS, "kind": "fact", "content": claim,
            "source": "monitor", "source_ref": "new",
            "metadata": {"evidence": "runtime", "observed_at": NOW, "fact_key": "mobile"}
        }))
        .unwrap();
        let new = repository::remember(&db, &input, &Default::default())
            .unwrap()
            .id;
        let items = automatic(&db, question);
        assert_eq!(items.len(), 1, "{claim}");
        assert_eq!(
            items[0].memory_id,
            if same_target { new } else { old },
            "{claim}"
        );
    }
}

#[test]
fn app_only_questions_accept_short_revisions_for_just_one_platform_per_key() {
    for (earlier, update, unambiguous) in [
        ("iOS app version 3", "Build 5 deployed", true),
        ("iOS app version 3", "iOS build 5 deployed", true),
        ("iOS app version 3", "Android build 5 deployed", false),
        ("iOS app version 3", "Courier build 5 deployed", false),
        ("Android app version 3", "Build 5 deployed", false),
        ("Android and iOS app version 3", "Build 5 deployed", false),
    ] {
        let db = db::open_in_memory().unwrap();
        put(
            &db,
            "fact",
            earlier,
            "runtime",
            "2026-12-10T12:00:00Z",
            "mobile",
        );
        let old = put(
            &db,
            "fact",
            "iOS app version 4",
            "runtime",
            "2026-12-14T12:00:00Z",
            "mobile",
        );
        let input = serde_json::from_value(json!({
            "namespace": NS, "kind": "fact", "content": update,
            "source": "monitor", "source_ref": "build-5",
            "metadata": {"evidence": "runtime", "observed_at": NOW, "fact_key": "mobile"}
        }))
        .unwrap();
        let new = repository::remember(&db, &input, &Default::default())
            .unwrap()
            .id;
        let items = automatic(&db, "Which Parcel app version is deployed?");
        assert_eq!(items.len(), 1, "{earlier}, {update}");
        assert_eq!(
            items[0].memory_id,
            if unambiguous { new } else { old },
            "{earlier}, {update}"
        );
    }
}

#[test]
fn old_platforms_can_prevent_inheritance_but_cannot_answer_a_current_question() {
    let db = db::open_in_memory().unwrap();
    put(
        &db,
        "fact",
        "Android app version 3",
        "runtime",
        "2026-12-11T12:00:00Z",
        "mobile",
    );
    let ios = put(
        &db,
        "fact",
        "iOS app version 4",
        "runtime",
        "2026-12-14T12:00:00Z",
        "mobile",
    );
    put(&db, "fact", "build 9", "runtime", NOW, "mobile");
    let items = automatic(&db, "Which Parcel iOS app version is deployed?");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].memory_id, ios);
    assert!(automatic(&db, "Which Parcel Android app version is deployed?").is_empty());
}

#[test]
fn ambiguous_or_unrelated_keys_cannot_supply_a_missing_platform() {
    let db = db::open_in_memory().unwrap();
    let ios = put(
        &db,
        "fact",
        "iOS app version 4",
        "runtime",
        "2026-12-14T12:00:00Z",
        "mobile",
    );
    put(
        &db,
        "fact",
        "Android app version 3",
        "runtime",
        "2026-12-14T13:00:00Z",
        "mobile",
    );
    put(&db, "fact", "build 5", "runtime", NOW, "mobile");
    put(&db, "fact", "build 6", "runtime", NOW, "other");
    let items = automatic(&db, "Which Parcel iOS app version is deployed?");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].memory_id, ios);

    let db = db::open_in_memory().unwrap();
    let both = put(
        &db,
        "fact",
        "iOS and Android app version 4",
        "runtime",
        "2026-12-14T12:00:00Z",
        "mobile",
    );
    put(&db, "fact", "build 5", "runtime", NOW, "mobile");
    let items = automatic(&db, "Which Parcel iOS app version is deployed?");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].memory_id, both);
}

#[test]
fn a_subject_year_does_not_turn_a_current_deployment_into_history() {
    let db = db::open_in_memory().unwrap();
    let old = put(
        &db,
        "fact",
        "build 4 for the 2025 tax rules",
        "runtime",
        "2025-11-15T12:00:00Z",
        "tax",
    );
    for query in [
        "Which Parcel build is deployed for the 2025 tax rules?",
        "Which Parcel build is deployed for the tax rules introduced in 2025?",
        "Which Parcel build has been deployed for rules introduced in 2025?",
        "Which Parcel build for tax rules introduced in 2025 is deployed?",
        "Which Parcel 2025 edition is installed?",
        "Is Parcel build 2025 deployed?",
        "Which Parcel build is deployed for rules introduced on 2025-11-15?",
        "Which Parcel build deployed on 2025-02-29?",
        "Which Parcel build deployed on 2025-13-01?",
        "Which Parcel build deployed on 2025-11?",
        "Which Parcel build deployed on 2026-12-16?",
    ] {
        assert!(automatic(&db, query).is_empty(), "{query}");
    }
    for query in [
        "Which Parcel build deployed in 2025?",
        "Which Parcel build deployed before 2026?",
        "Which Parcel build deployed in late 2025?",
        "In 2025, which Parcel build shipped?",
        "Which Parcel build deployed in November 2025?",
        "Which Parcel build deployed on 15 November 2025?",
        "Which Parcel build deployed on 2025-11-15?",
        "On 2025-11-15, which Parcel build shipped?",
    ] {
        let items = automatic(&db, query);
        assert!(items.iter().any(|m| m.memory_id == old), "{query}");
        assert!(items[0].reason.contains("historical"), "{query}");
    }

    let db = db::open_in_memory().unwrap();
    let january = put(
        &db,
        "fact",
        "build 5",
        "runtime",
        "2026-01-15T12:00:00Z",
        "tax",
    );
    let items = automatic(&db, "Which Parcel build deployed on 2026-01-15?");
    assert!(items.iter().any(|m| m.memory_id == january));
}

#[test]
fn coordinated_platforms_keep_evidence_for_each_requested_app() {
    let db = db::open_in_memory().unwrap();
    let ios = put(&db, "fact", "iOS app version 4", "runtime", NOW, "ios");
    let android = put(
        &db,
        "fact",
        "Android app version 5",
        "runtime",
        NOW,
        "android",
    );
    put(
        &db,
        "fact",
        "Windows app version 6",
        "runtime",
        NOW,
        "windows",
    );
    for query in [
        "Which iOS and Android app versions are deployed now?",
        "Which iOS app and Android app versions are deployed now?",
    ] {
        let got = automatic(&db, query);
        assert_eq!(got.len(), 2, "{query}");
        for expected in [&ios, &android] {
            assert!(got.iter().any(|item| item.memory_id == *expected));
        }
    }
}

#[test]
fn deployment_tense_products_and_conditional_instructions() {
    let db = db::open_in_memory().unwrap();
    let old = put(
        &db,
        "fact",
        "build 24 in 2025",
        "runtime",
        "2025-10-01T00:00:00Z",
        "history",
    );
    assert!(
        automatic(&db, "Which Parcel build ran in 2025?")
            .iter()
            .any(|m| m.memory_id == old)
    );
    put(
        &db,
        "fact",
        "build with invoice fix in production",
        "user",
        "2026-12-10T12:00:00Z",
        "build",
    );
    assert!(
        automatic(
            &db,
            "Which Parcel build has the invoice fix in production now?"
        )
        .is_empty()
    );
    let rule = put(
        &db,
        "fact",
        "Use the migration checklist. This checklist applies when the source schema is obsolete.",
        "user",
        NOW,
        "migration",
    );
    assert!(
        automatic(&db, "migration checklist")
            .iter()
            .any(|m| m.memory_id == rule)
    );
    let other = serde_json::from_value(json!({
        "namespace": NS, "kind": "fact", "content":"Courier deployed iOS app version 8",
        "metadata":{"evidence":"runtime", "observed_at":NOW}
    }))
    .unwrap();
    repository::remember(&db, &other, &Default::default()).unwrap();
    assert!(automatic(&db, "Which Parcel iOS app version is deployed now?").is_empty());
}
