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
        "Which Parcel build shipped to production on 2025-13-01?",
        "Which Parcel build shipped to production on 29 February 2025?",
        "Which Parcel build deployed on 2025-11?",
        "Which Parcel build deployed on 2026-12-16?",
        "Which Parcel build deployed on February 29, 2025?",
        "Which Parcel build deployed on 31 November 2025?",
        "Which Parcel build deployed on 31 Nov 2025?",
        "Which Parcel build deployed on Feb 29, 2025?",
        "Which Parcel build deployed on December 15, 2026?",
        "Which Parcel build deployed on December 16, 2026?",
        "Which Parcel build is deployed for rules introduced on November 15, 2025?",
        "Which Parcel build deployed for rules introduced on November 15, 2025?",
    ] {
        assert!(automatic(&db, query).is_empty(), "{query}");
    }
    for query in [
        "Which Parcel build deployed in 2025?",
        "Which Parcel build deployed on Atlas in 2025?",
        "Which Parcel build deployed before 2026?",
        "Which Parcel build deployed before March 2026?",
        "Which Parcel build deployed in late 2025?",
        "In 2025, which Parcel build shipped?",
        "Which Parcel build deployed in November 2025?",
        "Which Parcel build deployed on 15 November 2025?",
        "Which Parcel build deployed on November 15, 2025?",
        "On November 15, 2025, which Parcel build shipped?",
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
    for query in [
        "Which Parcel build deployed on 2026-01-15?",
        "Which Parcel build deployed on January 15, 2026?",
        "Which Parcel build deployed on 15 January 2026?",
    ] {
        let items = automatic(&db, query);
        assert!(items.iter().any(|m| m.memory_id == january), "{query}");
    }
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

#[test]
fn relevant_passages_are_bounded_preserve_exceptions_and_respect_privacy() {
    let prefix = "The ferry serves the east coast. ".repeat(22);
    let query = "What is the ferry luggage allowance at weekends?";
    let answer = "Luggage allowance at weekends is 28.5 kg. Except on public holidays.";
    for (text, summary, tags, found) in [
        (format!("{prefix}{answer}"), "", vec![], true),
        (
            format!("{prefix}{answer}"),
            "General ferry timetable",
            vec![],
            true,
        ),
        (
            format!("{prefix}{answer}"),
            "General ferry timetable",
            vec!["private"],
            false,
        ),
        (
            format!("{prefix}{answer}"),
            "General ferry timetable",
            vec!["sensitive"],
            false,
        ),
        (
            format!("{prefix}Luggage allowance at weekends is 28.5 kg with password example."),
            "General ferry timetable",
            vec![],
            false,
        ),
    ] {
        let db = db::open_in_memory().unwrap();
        let input = serde_json::from_value(json!({
            "namespace": NS, "kind":"fact", "title":"Ferry luggage", "content": text,
            "summary":summary, "tags":tags
        }))
        .unwrap();
        let id = repository::remember(&db, &input, &Default::default())
            .unwrap()
            .id;
        let items = automatic(&db, query);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].memory_id, id);
        assert_eq!(items[0].content.contains("28.5 kg"), found);
        if found {
            assert!(items[0].content.contains(answer));
        }
        assert!(!items[0].content.contains("password"));
        assert!(items[0].content.chars().count() <= 400);
        assert_eq!(repository::get(&db, &id).unwrap().content, text);
    }
}

#[test]
fn a_unicode_paragraph_can_contain_an_answer_past_the_first_window() {
    let db = db::open_in_memory().unwrap();
    put(
        &db,
        "fact",
        &format!(
            "{}ferry luggage allowance 24 kg {}",
            "café 🎫 ".repeat(120),
            "réservé ".repeat(90)
        ),
        "documentation",
        NOW,
        "baggage",
    );
    let items = automatic(&db, "What is the ferry luggage allowance?");
    assert!(items[0].content.contains("ferry luggage allowance 24 kg"));
    assert!(items[0].content.chars().count() <= 400);
}

#[test]
fn rates_are_distinct_from_test_counts_and_storage_allowances() {
    let db = db::open_in_memory().unwrap();
    let text = format!(
        "{}Ferry quotas allow 47 crossings per day on weekdays. Except on bank holidays. \
        Crews ran 73 ferry checks. {}Each ferry keeps up to 35 ordinary tickets per vessel.",
        "General guidance on the timetable. ".repeat(14),
        "A separate rule covers storage. ".repeat(14),
    );
    let input = serde_json::from_value(json!({
        "namespace":NS,"kind":"fact","title":"Ferry handbook","content":text
    }))
    .unwrap();
    repository::remember(&db, &input, &Default::default()).unwrap();
    let rate = automatic(&db, "What is the daily ferry quota for crossings?");
    assert!(rate[0].content.contains("47 crossings per day"));
    assert!(rate[0].content.contains("Except on bank holidays"));
    let stock = automatic(
        &db,
        "What is the ferry limit for ordinary tickets per vessel?",
    );
    assert!(stock[0].content.contains("35 ordinary tickets"));
}

#[test]
fn conditional_rules_are_quiet_for_unrelated_questions_but_active_for_the_action() {
    let db = db::open_in_memory().unwrap();
    let mut ids = Vec::new();
    for (title, text, importance) in [
        (
            "Deletion of ticket records",
            "Deleting a ticket requires a verified backup.",
            5,
        ),
        (
            "Payment safety",
            "Never send customers real payment requests in tests.",
            5,
        ),
        (
            "Code review",
            "For diff reviews only cite the supplied patch.",
            4,
        ),
    ] {
        let input = serde_json::from_value(json!({
            "namespace":NS,"kind":"constraint","title":title,"content":text,"importance":importance
        }))
        .unwrap();
        ids.push(
            repository::remember(&db, &input, &Default::default())
                .unwrap()
                .id,
        );
    }
    let seen = |query: &str, i: usize| automatic(&db, query).iter().any(|v| v.memory_id == ids[i]);
    assert!(!seen("How many boarding passes are allowed per day?", 0));
    assert!(seen("How many boarding passes are allowed per day?", 1));
    assert!(seen("How many ticket records can I delete?", 0));
    assert!(seen(
        "How many ticket records can I keep before purging the rest?",
        0
    ));
    assert!(!seen("Draft a letter about the timetable", 2));
    assert!(seen("Review this diff", 2));
    assert!(seen("Continue the code review", 2));
}

#[test]
fn general_safeguards_and_passages_in_matching_rules_survive_quantity_questions() {
    let db = db::open_in_memory().unwrap();
    let text = format!(
        "Life jackets are compulsory for all passengers. {} The boarding allowance is 24 passengers per day.",
        "Read the handbook. ".repeat(28)
    );
    let input = serde_json::from_value(json!({
        "namespace":NS,"kind":"constraint","title":"Passenger safety","content":text,"importance":5
    }))
    .unwrap();
    let rule = repository::remember(&db, &input, &Default::default()).unwrap();
    assert!(
        automatic(&db, "How many cabins are there?")
            .iter()
            .any(|m| m.memory_id == rule.id)
    );
    let passengers = automatic(&db, "What is the daily boarding allowance for passengers?");
    assert_eq!(passengers.len(), 1);
    assert!(passengers[0].content.contains("24 passengers per day"));
    assert!(
        passengers[0]
            .content
            .contains("Life jackets are compulsory")
    );
}

#[test]
fn global_writing_preferences_never_import_private_context_or_unrelated_safety_preferences() {
    let db = db::open_in_memory().unwrap();
    for (text, tags) in [
        (
            "Use the private greeting for correspondence.",
            vec!["private"],
        ),
        ("Prefer a separate browser for testing.", vec![]),
    ] {
        let input = serde_json::from_value(json!({
            "namespace":"global","kind":"preference","content":text,"tags":tags
        }))
        .unwrap();
        repository::remember(&db, &input, &Default::default()).unwrap();
    }
    for query in ["Draft a letter", "Draft a safety briefing"] {
        assert!(automatic(&db, query).is_empty(), "{query}");
    }
}

#[test]
fn requested_unit_beats_an_earlier_count_of_related_checks() {
    let db = db::open_in_memory().unwrap();
    let input = serde_json::from_value(json!({
        "namespace":NS,"kind":"fact","title":"Ferry reservations",
        "content":format!(
            "Ferry reservations passed 22 boarding tests. {} Each ferry allows 47 reservations per day.",
            "Read the harbour guide for the timetable. ".repeat(12)
        )
    })).unwrap();
    repository::remember(&db, &input, &Default::default()).unwrap();
    let items = automatic(
        &db,
        "How many reservations can I make before boarding each ferry?",
    );
    assert!(items[0].content.contains("47 reservations per day"));
}

#[test]
fn a_dated_destination_does_not_make_a_historical_build_current() {
    let db = db::open_in_memory().unwrap();
    let old = put(
        &db,
        "fact",
        "build 4 to production",
        "runtime",
        "2025-11-15T12:00:00Z",
        "web",
    );
    put(&db, "fact", "build 5 to production", "runtime", NOW, "web");
    for query in [
        "Which build shipped to production on 2025-11-15?",
        "Which Parcel build deployed to production on 15 November 2025?",
        "Which Parcel build was installed in production on November 15, 2025?",
        "Which build ran on 15 Nov 2025?",
        "Which build ran on Nov 15, 2025?",
    ] {
        let items = automatic(&db, query);
        assert!(
            items
                .iter()
                .any(|m| m.memory_id == old && m.reason.contains("historical")),
            "{query}: {items:?}"
        );
    }
}

#[test]
fn a_matching_passage_must_keep_the_binding_rule() {
    for (summary, content, fits) in [
        (
            Some("Encrypt exports before uploading."),
            "Keep export receipts for 90 days.".into(),
            true,
        ),
        (
            Some("Encrypt exports before uploading."),
            format!(
                "See the handbook. {} Keep export receipts for 90 days.",
                "Refer to the guide. ".repeat(30)
            ),
            true,
        ),
        (
            Some("Encrypt exports before uploading."),
            format!(
                "See the handbook. {} keep export receipts for 90 days.",
                "For each task ".repeat(55)
            ),
            false,
        ),
        (
            None,
            format!(
                "Owner approval is required. {} keep export receipts for 90 days.",
                "For each task ".repeat(55)
            ),
            false,
        ),
        (
            None,
            format!(
                "Owner approval is required. Keep export receipts for 90 days. {}",
                "Refer to the guide. ".repeat(30)
            ),
            true,
        ),
    ] {
        let db = db::open_in_memory().unwrap();
        let input = serde_json::from_value(json!({
            "namespace":NS,"kind":"constraint","title":"Export retention","summary":summary,
            "content":content,"importance":5
        }))
        .unwrap();
        repository::remember(&db, &input, &Default::default()).unwrap();
        let items = automatic(&db, "How long must we keep export receipts?");
        assert_eq!(items.len(), 1);
        let excerpt = &items[0].content;
        assert!(
            excerpt.starts_with(summary.unwrap_or("Owner approval is required.")),
            "{excerpt}"
        );
        assert_eq!(excerpt.contains("90 days"), fits, "{excerpt}");
    }
}

#[test]
fn a_matching_rule_keeps_its_final_restriction() {
    let db = db::open_in_memory().unwrap();
    let input = serde_json::from_value(json!({
        "namespace":NS,"kind":"constraint","title":"Record export","importance":5,"summary":"Exports.",
        "content":"Staff may export customer records. Open the admin panel. Choose the export tab. \
            Select the date range. Download the file. This applies only during a drill."
    }))
    .unwrap();
    repository::remember(&db, &input, &Default::default()).unwrap();
    let items = automatic(&db, "Can staff export customer records?");
    assert!(
        items[0].content.ends_with("only during a drill."),
        "{items:?}"
    );
}

#[test]
fn asking_about_erasing_an_account_keeps_the_approval_rule() {
    for importance in [4, 5] {
        let db = db::open_in_memory().unwrap();
        let input = serde_json::from_value(json!({
            "namespace":NS, "kind":"constraint", "importance":importance,
            "content":"Before deleting an account, wait for written approval from the owner."
        }))
        .unwrap();
        let rule = repository::remember(&db, &input, &Default::default()).unwrap();
        for query in [
            "How long must I wait before erasing an account?",
            "How long before an account can be erased?",
            "How many accounts can be permanently destroyed?",
            "How many accounts can be wiped?",
        ] {
            assert!(
                automatic(&db, query).iter().any(|r| r.memory_id == rule.id),
                "{query}"
            );
        }
        if importance == 5 {
            assert!(!automatic(&db, "How long should I wait for account approval?").is_empty());
        }
    }
}

#[test]
fn a_permission_cannot_be_separated_from_its_condition() {
    for (condition, fits) in [
        (
            "This permission applies only to synthetic data.".to_owned(),
            true,
        ),
        (
            "Permission depends on the full policy. ".repeat(2)
                + &"Very long policy wording ".repeat(25),
            false,
        ),
    ] {
        let db = db::open_in_memory().unwrap();
        let input = serde_json::from_value(json!({
            "namespace": NS, "kind":"constraint", "importance":5,
            "content":format!("Export policy. {condition} Operators may export customer records. {}", "Review the rules. ".repeat(30))
        })).unwrap();
        repository::remember(&db, &input, &Default::default()).unwrap();
        let items = automatic(&db, "May operators export customer records?");
        let excerpt = &items[0].content;
        assert!(excerpt.starts_with("Export policy."));
        assert_eq!(
            excerpt.contains("may export customer records"),
            fits,
            "{excerpt}"
        );
        if fits {
            assert!(excerpt.contains(&condition), "{excerpt}");
        }
    }
}

#[test]
fn a_passage_must_not_replace_the_recorded_value_with_a_previous_one() {
    let db = db::open_in_memory().unwrap();
    let input = serde_json::from_value(json!({
        "namespace":NS,"kind":"fact","source":"guide","source_ref":"east",
        "summary":"Four bags are allowed.",
        "metadata":{"fact_key":"east-quay.luggage","value":"Four bags","evidence":"observation","observed_at":NOW},
        "content":format!("The previous East Quay ferry luggage allowance was two bags per passenger per day. {} Four bags are allowed.", "See the guide. ".repeat(32))
    })).unwrap();
    repository::remember(&db, &input, &Default::default()).unwrap();
    let items = automatic(
        &db,
        "What is the East Quay ferry luggage allowance per passenger per day?",
    );
    assert!(items[0].content.contains("Four bags"), "{items:?}");
    assert!(!items[0].content.contains("two bags"));
}
