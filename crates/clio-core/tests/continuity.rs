//! Project handovers, reviewed commitments and separately approved shared lessons.
use clio_core::assembly::{self, ResumeBrief, ResumeRequest};
use clio_core::continuity::{self, Decision};
use clio_core::error::ClioError;
use clio_core::models::{Memory, UpdateInput, now_utc};
use clio_core::{attention, db, events, quality, repository};
use rusqlite::Connection;
use serde_json::{Value, json};

const PROJECT: &str = "project:parcel";
const OTHER: &str = "project:orchard";
const TASK: &str = "Deploy parcel gateway to staging and verify parcel delivery";
const DEPLOYED: &str = "Parcel gateway deployed to staging";
const LESSON: &str = "Check parcel labels against the dispatch manifest.";
const KEY: &str = "gateway.release";

fn store(db: &Connection, fields: Value) -> Memory {
    let input = serde_json::from_value(fields).unwrap();
    repository::remember(db, &input, &Default::default()).unwrap()
}

fn task(db: &Connection) -> Memory {
    let memory = store(
        db,
        json!({"namespace":PROJECT, "kind":"task", "content":TASK}),
    );
    attention::create_attention(
        db,
        &attention::AttentionInput {
            memory_id: memory.id.clone(),
            remind_at: Some("2000-01-01T00:00:00Z".into()),
            ..Default::default()
        },
    )
    .unwrap();
    memory
}

fn observation(text: &str) -> Value {
    json!({"namespace":PROJECT, "kind":"fact", "content":text,
        "source":"monitor", "source_ref":text,
        "metadata":{"fact_key":KEY, "evidence":"runtime", "observed_at":now_utc()}})
}

fn revise(db: &Connection, memory: &Memory, text: &str) -> Memory {
    repository::update(
        db,
        &memory.id,
        &UpdateInput {
            content: Some(text.into()),
            expected_updated_at: Some(memory.updated_at.clone()),
            ..Default::default()
        },
        &Default::default(),
    )
    .unwrap()
}

fn report(db: &Connection) -> continuity::Report {
    continuity::report(db, "parcel", None, None, Some(KEY)).unwrap()
}

fn preview(db: &Connection, action: &str) -> Decision {
    let mut report = report(db);
    assert_eq!(report.reviews.len(), 1, "{report:?}");
    let item = report.reviews.pop().unwrap();
    Decision {
        namespace: report.namespace,
        memory_id: item.memory_id,
        evidence_id: item.evidence_id,
        revision: item.revision,
        action: action.into(),
        remaining: if action == "partial" {
            item.remaining
        } else {
            None
        },
    }
}

fn brief(db: &Connection, namespace: &str, session: &str, query: Option<&str>) -> ResumeBrief {
    assembly::build_resume_brief_unrecorded(
        db,
        &ResumeRequest {
            namespace: Some(namespace.into()),
            session_id: Some(session.into()),
            query: query.map(String::from),
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn preview_is_read_only_and_requires_a_positive_outcome_for_the_right_environment() {
    let db = db::open_in_memory().unwrap();
    let original = task(&db);
    store(&db, observation("Parcel gateway deployed to production"));
    store(&db, observation("Parcel gateway not deployed to staging"));
    let mut plan = observation("Parcel gateway deployed to staging according to configuration");
    plan["metadata"]["evidence"] = json!("config");
    store(&db, plan);
    assert!(report(&db).reviews.is_empty());

    let proof = store(&db, observation(DEPLOYED));
    let before = db.total_changes();
    let review = preview(&db, "partial");
    assert_eq!(review.namespace, PROJECT);
    assert_eq!(review.memory_id, original.id);
    assert_eq!(review.evidence_id, proof.id);
    assert_eq!(review.remaining.as_deref(), Some("verify parcel delivery"));
    assert_eq!(preview(&db, "keep").revision, review.revision);
    assert_eq!(db.total_changes(), before);
    assert!(report(&db).since.is_none());
}

#[test]
fn partial_preserves_the_original_and_only_the_remainder_is_surfaced_until_reviewed() {
    let db = db::open_in_memory().unwrap();
    let original = task(&db);
    store(&db, observation(DEPLOYED));
    let mut partial = preview(&db, "partial");
    let rest = "Verify parcel delivery with a test order";
    partial.remaining = Some(rest.into());
    assert!(continuity::decide(&db, &partial).unwrap());
    assert!(!continuity::decide(&db, &partial).unwrap());

    let after = report(&db);
    assert!(after.reviews.is_empty());
    assert_eq!(after.open.len(), 1);
    assert_eq!(after.open[0].detail, rest);
    assert_eq!(after.next_step.as_deref(), Some(rest));
    let pending = brief(&db, PROJECT, "followup", None);
    let shown = pending
        .sections
        .iter()
        .flat_map(|s| &s.items)
        .find(|m| m.memory_id == original.id)
        .unwrap();
    assert_eq!(shown.content, rest);
    assert_eq!(repository::get(&db, &original.id).unwrap().content, TASK);

    let proof = store(
        &db,
        observation("Parcel delivery verified with a test order"),
    );
    let resolve = preview(&db, "resolve");
    assert_eq!(resolve.evidence_id, proof.id);
    assert!(continuity::decide(&db, &resolve).unwrap());
    assert!(!continuity::decide(&db, &resolve).unwrap());
    assert!(report(&db).open.is_empty());
    let item = attention::get_by_memory(&db, &original.id)
        .unwrap()
        .unwrap();
    assert_eq!(item.status, "resolved");
    assert!(
        repository::get(&db, &original.id)
            .unwrap()
            .archived_at
            .is_some()
    );
    let links = repository::get_links(&db, &original.id).unwrap();
    assert_eq!(
        links
            .iter()
            .filter(|l| l.relationship == "resolved_by" && l.to_memory_id == proof.id)
            .count(),
        1
    );
}

#[test]
fn keeping_an_obligation_dismisses_only_the_evidence_revision_seen() {
    let db = db::open_in_memory().unwrap();
    task(&db);
    let evidence = store(&db, observation(DEPLOYED));
    let mut decision = preview(&db, "keep");
    assert!(continuity::decide(&db, &decision).unwrap());
    assert!(!continuity::decide(&db, &decision).unwrap());
    assert_eq!(report(&db).open[0].detail, TASK);
    assert!(report(&db).reviews.is_empty());

    decision.action = "resolve".into();
    assert!(matches!(
        continuity::decide(&db, &decision),
        Err(ClioError::Conflict(_))
    ));
    revise(
        &db,
        &evidence,
        "Parcel gateway deployed to staging on both hosts",
    );
    let fresh = preview(&db, "resolve");
    assert_ne!(fresh.revision, decision.revision);
    assert_eq!(fresh.evidence_id, decision.evidence_id);
    assert!(matches!(
        continuity::decide(&db, &decision),
        Err(ClioError::Conflict(_))
    ));
    assert!(continuity::decide(&db, &fresh).unwrap());
}

#[test]
fn a_decision_requires_the_same_scope_task_attention_state_and_evidence() {
    let db = db::open_in_memory().unwrap();
    let original = task(&db);
    let proof = store(&db, observation(DEPLOYED));
    let mut decision = preview(&db, "resolve");
    decision.namespace = OTHER.into();
    assert!(matches!(
        continuity::decide(&db, &decision),
        Err(ClioError::Conflict(_))
    ));
    decision.namespace = PROJECT.into();

    revise(&db, &proof, "Parcel gateway deployed to staging today");
    assert!(matches!(
        continuity::decide(&db, &decision),
        Err(ClioError::Conflict(_))
    ));
    let stale = preview(&db, "resolve");
    revise(
        &db,
        &original,
        "Deploy parcel gateway to staging and test the label printer",
    );
    assert!(matches!(
        continuity::decide(&db, &stale),
        Err(ClioError::Conflict(_))
    ));
    let newer = store(&db, observation("Parcel gateway deployed to staging again"));
    let pending = preview(&db, "resolve");
    assert_eq!(pending.evidence_id, newer.id);
    let attention = attention::get_by_memory(&db, &original.id)
        .unwrap()
        .unwrap();
    attention::snooze(&db, &attention.id, "2099-01-01T00:00:00Z", None).unwrap();
    assert!(matches!(
        continuity::decide(&db, &pending),
        Err(ClioError::Conflict(_))
    ));
    assert!(repository::get_links(&db, &original.id).unwrap().is_empty());
}

#[test]
fn private_archived_and_other_project_evidence_stays_out_of_all_handover_sections() {
    let db = db::open_in_memory().unwrap();
    let original = task(&db);
    for (suffix, field) in [
        ("with restricted metadata", "private"),
        ("on an internal host", "sensitive"),
    ] {
        let mut restricted = observation(&format!("{DEPLOYED} {suffix}"));
        restricted["metadata"][field] = json!(true);
        store(&db, restricted);
    }
    let mut tagged = observation("Parcel gateway deployed to staging by the night shift");
    tagged["tags"] = json!(["Private"]);
    store(&db, tagged);
    let mut foreign = observation("Parcel gateway deployed to staging for orchard");
    foreign["namespace"] = json!(OTHER);
    store(&db, foreign);
    store(
        &db,
        observation("Parcel gateway deployed to staging with password rotation"),
    );
    let archived = store(&db, observation(DEPLOYED));
    repository::archive(&db, &archived.id).unwrap();

    let handover = report(&db);
    assert!(handover.reviews.is_empty());
    assert!(handover.changes.is_empty());
    assert!(handover.facts.unwrap().observations.is_empty());
    assert_eq!(handover.open[0].id, original.id);
    repository::archive(&db, &original.id).unwrap();
    assert!(report(&db).open.is_empty());
    assert!(continuity::report(&db, "global", None, None, None).is_err());
    assert!(continuity::report(&db, PROJECT, Some("2999-01-01T00:00:00Z"), None, None).is_err());
}

#[test]
fn equally_supported_observations_disagree_until_one_is_withdrawn() {
    let db = db::open_in_memory().unwrap();
    let blue = observation("Parcel gateway runs blue");
    let mut green = observation("Parcel gateway runs green");
    green["metadata"]["observed_at"] = blue["metadata"]["observed_at"].clone();
    let first = store(&db, blue);
    let second = store(&db, green);
    let conflict = report(&db).facts.unwrap();
    assert_eq!(conflict.status, "conflicting");
    assert!(conflict.current.is_none());
    assert_eq!(conflict.observations.len(), 2);

    repository::archive(&db, &second.id).unwrap();
    let mut prediction = observation("Parcel gateway may run orange");
    prediction["metadata"]["evidence"] = json!("inference");
    store(&db, prediction);
    let supported = report(&db).facts.unwrap();
    assert_eq!(supported.status, "supported");
    assert_eq!(supported.current.as_deref(), Some(first.id.as_str()));
    repository::archive(&db, &first.id).unwrap();
    let insufficient = report(&db).facts.unwrap();
    assert_eq!(insufficient.status, "insufficient");
    assert!(insufficient.current.is_none());
}

#[test]
fn shared_lesson_approval_binds_the_exact_wording_and_cannot_undo_withdrawal() {
    let db = db::open_in_memory().unwrap();
    let lookup = |session| brief(&db, OTHER, session, Some("parcel labels"));
    store(
        &db,
        json!({"namespace":"topic:shared-lessons", "kind":"process",
        "source":"shared-lesson","content":"Never print parcel labels without approval."}),
    );
    let before = db.total_changes();
    let proposed = continuity::publish_lesson(&db, LESSON, None).unwrap();
    let digest = proposed["approval"].as_str().unwrap();
    assert_eq!(proposed["wording"], LESSON);
    assert_eq!(db.total_changes(), before);
    assert_eq!(lookup("a").total_items, 0);
    assert!(matches!(
        continuity::publish_lesson(&db, "Send parcel labels.", Some(digest)),
        Err(ClioError::Conflict(_))
    ));

    let publish = || continuity::publish_lesson(&db, LESSON, Some(digest));
    let created = publish().unwrap();
    let id = created["id"].as_str().unwrap();
    assert_eq!(created["created"], true);
    assert_eq!(publish().unwrap(), json!({"id":id, "created":false}));
    let shown = lookup("a");
    assert_eq!(shown.total_items, 1);
    assert_eq!(shown.sections[0].items[0].content, LESSON);
    assembly::acknowledge_resume(&db, &shown, &[id.into()]).unwrap();
    assert_eq!(lookup("a").total_items, 0);
    assert_eq!(lookup("b").total_items, 1);
    assert_eq!(brief(&db, OTHER, "c", Some("parcel")).total_items, 0);
    assert_eq!(
        brief(&db, OTHER, "d", Some("Are parcel labels enabled?")).total_items,
        0
    );

    let lesson = repository::get(&db, id).unwrap();
    quality::feedback(&db, id, &lesson.updated_at, "mute").unwrap();
    assert_eq!(lookup("b").total_items, 0);
    quality::feedback(&db, id, &lesson.updated_at, "unmute").unwrap();
    assert_eq!(lookup("b").total_items, 1);
    repository::archive(&db, id).unwrap();
    assert_eq!(lookup("b").total_items, 0);
    assert!(matches!(publish(), Err(ClioError::Conflict(_))));
}

#[test]
fn only_standalone_guidance_can_be_previewed_and_only_safe_remainders_can_be_saved() {
    let db = db::open_in_memory().unwrap();
    for text in [
        "project:parcel",
        "Follow ABC-42",
        "Read /tmp/example",
        "Test password reset",
    ] {
        assert!(matches!(
            continuity::publish_lesson(&db, text, None),
            Err(ClioError::Validation(_))
        ));
    }
    task(&db);
    store(&db, observation(DEPLOYED));
    let mut partial = preview(&db, "partial");
    for text in ["  ", "Write the password", "Split\nlines", &"x".repeat(401)] {
        partial.remaining = Some(text.into());
        assert!(matches!(
            continuity::decide(&db, &partial),
            Err(ClioError::Validation(_))
        ));
    }
    assert_eq!(preview(&db, "partial").revision, partial.revision);
}

#[test]
fn missed_feedback_is_scoped_deduplicated_and_separate_from_actual_delivery() {
    let db = db::open_in_memory().unwrap();
    let target = store(&db, observation(DEPLOYED));
    let miss = |session| events::record_feedback(&db, &target.id, "missed", session, Some("agent"));
    assert!(matches!(miss(None), Err(ClioError::Validation(_))));
    miss(Some("absent")).unwrap();
    miss(Some("absent")).unwrap();
    let scoped = quality::report(&db, Some(PROJECT), true).unwrap();
    assert_eq!(scoped.weeks.last().unwrap().missed, Some(1));
    assert_eq!((scoped.shown, scoped.useful, scoped.wrong), (0, 0, 0));
    let unrelated = quality::report(&db, Some(OTHER), true).unwrap();
    assert_eq!(unrelated.weeks.last().unwrap().missed, Some(0));

    let seen = brief(&db, PROJECT, "seen", Some("parcel gateway"));
    assembly::acknowledge_resume(&db, &seen, std::slice::from_ref(&target.id)).unwrap();
    assert!(matches!(miss(Some("seen")), Err(ClioError::Conflict(_))));
    revise(&db, &target, "Revised parcel gateway procedure");
    miss(Some("seen")).unwrap();
    repository::archive(&db, &target.id).unwrap();
    assert!(matches!(miss(Some("another")), Err(ClioError::Conflict(_))));
    let report = quality::report(&db, Some(PROJECT), true).unwrap();
    assert_eq!(report.weeks.last().unwrap().missed, Some(2));
    assert_eq!(report.shown, 1);
}

#[test]
fn handover_starts_at_the_first_acknowledged_delivery_of_the_previous_session() {
    let db = db::open_in_memory().unwrap();
    let first = store(&db, observation(DEPLOYED));
    let pending = brief(&db, PROJECT, "previous", Some("parcel gateway"));
    assert!(report(&db).since.is_none());
    assembly::acknowledge_resume(&db, &pending, std::slice::from_ref(&first.id)).unwrap();
    let start = events::list_events(&db, &first.id, 10)
        .unwrap()
        .into_iter()
        .find(|event| event.actor.as_deref() == Some("resume:ack"))
        .unwrap()
        .created_at;

    let change = store(&db, observation("Courier labels verified on staging"));
    for session in ["previous", "current"] {
        let seen = brief(&db, PROJECT, session, Some("courier labels"));
        assembly::acknowledge_resume(&db, &seen, std::slice::from_ref(&change.id)).unwrap();
    }

    let handover = continuity::report(&db, PROJECT, None, Some("current"), None).unwrap();
    assert_eq!(handover.since, Some(start));
    assert_eq!(handover.changes.len(), 1);
    assert_eq!(handover.changes[0].id, change.id);
}

#[test]
fn editing_a_lesson_invalidates_approval_even_when_the_wording_is_restored() {
    let db = db::open_in_memory().unwrap();
    let preview = continuity::publish_lesson(&db, LESSON, None).unwrap();
    let publish = || continuity::publish_lesson(&db, LESSON, preview["approval"].as_str());
    let created = publish().unwrap();
    let lesson = repository::get(&db, created["id"].as_str().unwrap()).unwrap();
    let lookup = || brief(&db, OTHER, "test", Some("parcel labels")).total_items;
    assert_eq!(lookup(), 1);

    let edited = revise(
        &db,
        &lesson,
        "Check parcel labels against the packing slip.",
    );
    assert_eq!(lookup(), 0);
    revise(&db, &edited, LESSON);
    assert_eq!(lookup(), 0);
    assert!(matches!(publish(), Err(ClioError::Conflict(_))));
}

#[test]
fn negated_or_staging_only_deployments_do_not_offer_to_resolve_production() {
    let mut false_positives = Vec::new();
    for text in [
        "Parcel gateway wasn’t deployed to production",
        "Parcel gateway deployed to staging, production tomorrow",
    ] {
        let db = db::open_in_memory().unwrap();
        revise(&db, &task(&db), "Deploy parcel gateway to production");
        store(&db, observation(text));
        if !report(&db).reviews.is_empty() {
            false_positives.push(text);
        }
    }
    assert!(false_positives.is_empty(), "{false_positives:?}");
}

#[test]
fn automatic_current_briefs_abstain_when_the_best_observations_disagree() {
    let db = db::open_in_memory().unwrap();
    let query = Some("Which parcel gateway version is deployed now?");
    let first = store(&db, observation("Parcel gateway deployed version 1.2.3"));
    let before = brief(&db, PROJECT, "before", query);
    assert_eq!(before.sections[0].items[0].memory_id, first.id);

    let mut conflicting = observation("Parcel gateway deployed version 1.2.4");
    conflicting["metadata"]["observed_at"] = first.metadata["observed_at"].clone();
    store(&db, conflicting);
    assert_eq!(brief(&db, PROJECT, "after", query).total_items, 0);
}

#[test]
fn reports_distinguish_work_and_acceptance_and_exclude_other_projects() {
    use clio_core::work_reports::{self, EvidenceStatus, NextActor, State, WorkReport};
    let db = db::open_in_memory().unwrap();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let mut work = WorkReport {
        project: "parcel".into(),
        task: "pack".into(),
        task_title: "Prepare parcels".into(),
        source: "local".into(),
        session_id: "one".into(),
        run_id: "run".into(),
        sequence: 0,
        observed_at: now - 45,
        worktree: "/tmp/example".into(),
        revision: "0123456789abcdef".into(),
        state: State::Implemented,
        summary: "Local verification passed".into(),
        next_step: "Review the manifest".into(),
        next_actor: NextActor::User,
        evidence: vec!["test-log".into()],
        evidence_status: EvidenceStatus::Current,
        supersedes: None,
    };
    let receipt = work_reports::report(&db, &work, now - 20).unwrap();
    work.run_id = "private".into();
    work.task = "internal".into();
    work.summary = "password withheld".into();
    work_reports::report(&db, &work, now).unwrap();
    work.project = "orchard".into();
    work.run_id = "foreign".into();
    work.summary = "Orchard details".into();
    work_reports::report(&db, &work, now).unwrap();
    let before = report(&db);
    assert_eq!(before.changes.len(), 1);
    assert_eq!(before.changes[0].kind, "Ready for review");
    assert_eq!(before.next_step.as_deref(), Some("Review the manifest"));
    work_reports::accept_current(&db, receipt.id, now).unwrap();
    let since = time::OffsetDateTime::from_unix_timestamp(now - 10)
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let after = continuity::report(&db, PROJECT, Some(&since), None, None).unwrap();
    assert_eq!(after.changes.len(), 1);
    assert_eq!(after.changes[0].kind, "Accepted");
    assert!(after.next_step.is_none());
}

#[test]
fn reliability_counts_only_local_metadata_and_recognised_generations() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let spool = home.join("spool");
    let generations = home.join(".local/share/clio-recovery/generations");
    assert_eq!(
        continuity::reliability(home, None),
        json!({"capture":null,"backup":null})
    );
    std::fs::create_dir_all(&generations).unwrap();
    for bucket in ["pending", "processing", "dead"] {
        std::fs::create_dir_all(spool.join(bucket)).unwrap();
    }
    std::fs::write(spool.join("pending/work.json"), "private digest").unwrap();
    std::fs::write(generations.join("other.db.age"), "ignored").unwrap();
    let missing = continuity::reliability(home, Some(&spool));
    assert!(missing["backup"].is_null());
    assert!(missing["capture"].as_str().unwrap().contains("1 pending"));
    std::fs::write(
        generations.join(format!(
            "clio-v1-20240101T000000.123456Z-{}.db.age",
            "a".repeat(64)
        )),
        "opaque",
    )
    .unwrap();
    let overdue = continuity::reliability(home, Some(&spool));
    assert!(overdue["backup"].as_str().unwrap().contains("Overdue"));
    assert!(!overdue.to_string().contains("private digest"));
}
