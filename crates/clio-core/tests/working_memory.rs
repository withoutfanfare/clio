//! The working set changes what is offered automatically, without rewriting the library.
use clio_core::assembly::{self, ResumeRequest};
use clio_core::models::{RecallQuery, UpdateInput};
use clio_core::settings::ScoringConfig;
use clio_core::working_memory::{self, Tier};
use clio_core::{attention, db, embeddings, events, repository};
use rusqlite::{Connection, params};

const A: &str = "project:orchard";
const B: &str = "project:harbour";

// Equal scores, timestamps and reverse insertion order make the ID tie-break visible.
fn seed(db: &Connection, namespace: &str, prefix: &str, count: usize) {
    for i in (1..=count).rev() {
        let id = format!("{prefix}{i:03}");
        db.execute(
            "INSERT INTO memories(id,namespace,kind,content,created_at,updated_at)
             VALUES (?1,?2,'fact',?3,'2020-01-01T00:00:00Z','2020-01-01T00:00:00Z')",
            params![id, namespace, format!("Evidence {id}")],
        )
        .unwrap();
    }
}

fn enabled() -> RecallQuery {
    RecallQuery {
        namespace: Some(A.into()),
        limit: 200,
        exclude_expired: true,
        scoring: Some(ScoringConfig {
            working_memory: true,
            decay_lambda: 0.0,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn ids(db: &Connection, query: &RecallQuery) -> Vec<String> {
    repository::recall(db, query)
        .unwrap()
        .items
        .into_iter()
        .map(|i| i.memory.id)
        .collect()
}

fn long_term(db: &Connection) -> Vec<String> {
    ids(
        db,
        &RecallQuery {
            tier: Some(Tier::LongTerm),
            ..enabled()
        },
    )
}

#[test]
fn preview_cannot_create_or_migrate_a_missing_or_unrelated_store() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("preview.db");
    assert!(working_memory::preview(&path).is_err());
    assert!(!path.exists());
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE unrelated(id INTEGER)")
        .unwrap();
    let original = std::fs::read(&path).unwrap();
    assert!(working_memory::preview(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn preview_is_private_read_only_and_matches_the_live_projection() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("preview.db");
    let db = db::open(&path).unwrap();
    seed(&db, A, "a", 54);
    seed(&db, B, "b", 3);
    seed(&db, "global", "g", 2);
    db.execute_batch(
        r#"UPDATE memories SET kind='constraint' WHERE id='a054';
           UPDATE memories SET title='docker login -p dummy' WHERE id='a052';
           UPDATE memories SET metadata_json='{"private":true}',title='Private fixture' WHERE id='a053';
           UPDATE memories SET title='Tagged fixture',tags_text='SeNsItIvE' WHERE id='a050';
           INSERT INTO memory_tags VALUES ('a050','SeNsItIvE','2020-01-01');
           UPDATE memories SET content='Hidden raw content' WHERE id='a051';"#,
    ).unwrap();
    let version = || {
        db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    let report = working_memory::preview(&path).unwrap();
    assert_eq!(version(), before);
    assert!(report.preview_only);
    assert_eq!(report.cap, 50);
    assert_eq!(report.excluded_non_project, 2);
    assert_eq!(report.projects.len(), 2);
    let project = &report.projects[0];
    assert_eq!(project.namespace, A);
    assert_eq!(
        (project.working, project.long_term, project.protected),
        (50, 3, 1)
    );
    assert_eq!(project.items[49].rank, Some(50));
    assert_eq!(project.items[50].rank, Some(51));
    let offloaded: Vec<_> = project
        .items
        .iter()
        .filter(|m| m.tier == Tier::LongTerm)
        .map(|m| m.id.clone())
        .collect();
    assert_eq!(offloaded, long_term(&db));
    let rendered = serde_json::to_string(&report).unwrap();
    for private in [
        "dummy",
        "Private fixture",
        "Tagged fixture",
        "Hidden raw content",
    ] {
        assert!(!rendered.contains(private));
    }
    let accesses: i64 = db
        .query_row("SELECT sum(access_count) FROM memories", [], |r| r.get(0))
        .unwrap();
    assert_eq!(accesses, 0);
}

#[test]
fn opt_in_caps_each_project_before_sort_filters_and_paging() {
    let db = db::open_in_memory().unwrap();
    seed(&db, A, "a", 53);
    seed(&db, B, "b", 51);
    seed(&db, "global", "g", 1);
    let mut q = enabled();
    q.scoring = Some(Default::default());
    assert_eq!(ids(&db, &q).len(), 53);
    let mut q = enabled();
    assert_eq!(
        ids(&db, &q),
        (1..=50).map(|n| format!("a{n:03}")).collect::<Vec<_>>()
    );
    assert_eq!(long_term(&db), ["a051", "a052", "a053"]);
    q.namespace = None;
    assert_eq!(ids(&db, &q).len(), 101);
    q.tier = Some(Tier::LongTerm);
    assert_eq!(ids(&db, &q), ["a051", "a052", "a053", "b051"]);
    q.namespace = Some("Orchard".into());
    q.limit = 2;
    q.offset = 2;
    assert_eq!(ids(&db, &q), ["a053"]);
    q.offset = 3;
    let end = repository::recall(&db, &q).unwrap();
    assert_eq!((end.count, end.total), (0, 3));
    db.execute("UPDATE memories SET kind='decision' WHERE id='a053'", [])
        .unwrap();
    let mut filtered = RecallQuery {
        kind: Some("decision".into()),
        ..enabled()
    };
    assert!(ids(&db, &filtered).is_empty());
    filtered.tier = Some(Tier::All);
    assert_eq!(ids(&db, &filtered), ["a053"]);
    let scoped = repository::recall_scoped(&db, &enabled(), A).unwrap();
    assert_eq!(scoped.total, 51);
    assert_eq!(scoped.items.last().unwrap().memory.id, "g001");
    assert!(scoped.items.iter().all(|row| row.memory.namespace != B));
}

#[test]
fn commitments_pins_and_constraints_do_not_consume_slots_or_leak_across_projects() {
    let db = db::open_in_memory().unwrap();
    seed(&db, A, "a", 59);
    seed(&db, B, "b", 1);
    db.execute_batch(
        r#"UPDATE memories SET kind='constraint' WHERE id IN ('a052','b001');
           UPDATE memories SET kind='preference' WHERE id='a053';
           UPDATE memories SET kind='task' WHERE id='a054';
           UPDATE memories SET source='clio-consolidate' WHERE id='a055';
           UPDATE memories SET metadata_json='{"pinned":true}' WHERE id='a056';
           INSERT INTO memory_tags VALUES ('a057','pinned','2020-01-01');"#,
    )
    .unwrap();
    for id in ["a058", "a059"] {
        let a = attention::create_attention(
            &db,
            &attention::AttentionInput {
                memory_id: id.into(),
                ..Default::default()
            },
        )
        .unwrap();
        if id == "a059" {
            attention::snooze(&db, &a.id, "2999-01-01T00:00:00Z", None).unwrap();
        }
    }
    let mut q = enabled();
    assert_eq!(ids(&db, &q).len(), 58);
    assert_eq!(long_term(&db), ["a051"]);
    q.tier = Some(Tier::Protected);
    assert_eq!(
        ids(&db, &q),
        [
            "a052", "a053", "a054", "a055", "a056", "a057", "a058", "a059"
        ]
    );
    q.tier = Some(Tier::Working);
    assert_eq!(ids(&db, &q).len(), 50);
}

#[test]
fn expired_future_archived_and_replaced_records_do_not_occupy_slots() {
    let db = db::open_in_memory().unwrap();
    seed(&db, A, "a", 55);
    db.execute_batch(
        "UPDATE memories SET valid_until='2001-01-01' WHERE id='a001';
         UPDATE memories SET valid_from='2999-01-01' WHERE id='a002';
         UPDATE memories SET archived_at=updated_at WHERE id='a003';
         INSERT INTO memory_links VALUES ('a005','a004','supersedes','{}','2020-01-01');",
    )
    .unwrap();
    let mut q = enabled();
    let current = ids(&db, &q);
    assert_eq!(current.len(), 50);
    assert_eq!(current[0], "a005");
    assert_eq!(long_term(&db), ["a055"]);
    q.exclude_expired = false;
    assert!(ids(&db, &q).contains(&"a001".to_owned()));
    q.include_archived = true;
    assert_eq!(ids(&db, &q).len(), 55);
    q.archived_only = true;
    assert_eq!(ids(&db, &q), ["a003"]);
    db.execute(
        "UPDATE memories SET valid_until='2001-01-01' WHERE id='a006'",
        [],
    )
    .unwrap();
    assert!(long_term(&db).is_empty());
    assert_eq!(ids(&db, &enabled()).last().unwrap(), "a055");
}

#[test]
fn deliberate_retrieval_promotes_a_result_and_the_boost_ages_out() {
    let db = db::open_in_memory().unwrap();
    seed(&db, A, "a", 51);
    let mut q = RecallQuery {
        query: Some("a051".into()),
        tier: Some(Tier::Working),
        ..enabled()
    };
    assert!(ids(&db, &q).is_empty());
    q.tier = None;
    assert_eq!(ids(&db, &q), ["a051"]);
    assert_eq!(long_term(&db), ["a050"]);
    db.execute(
        "UPDATE memories SET last_accessed_at=datetime('now','-15 days') WHERE id='a051'",
        [],
    )
    .unwrap();
    assert_eq!(long_term(&db), ["a051"]);
}

#[test]
fn feedback_applies_to_a_revision_and_an_edit_can_promote_it_again() {
    let db = db::open_in_memory().unwrap();
    seed(&db, A, "a", 51);
    events::record_feedback(&db, "a051", "useful", Some("one"), None).unwrap();
    assert_eq!(long_term(&db), ["a050"]);
    events::record_feedback(&db, "a051", "wrong", Some("two"), None).unwrap();
    assert_eq!(long_term(&db), ["a051"]);
    repository::update(
        &db,
        "a051",
        &UpdateInput {
            content: Some("Verified correction".into()),
            ..Default::default()
        },
        &Default::default(),
    )
    .unwrap();
    assert_eq!(long_term(&db), ["a050"]);
}

#[test]
fn linked_targets_follow_the_requested_tier_even_when_the_anchor_is_visible() {
    let db = db::open_in_memory().unwrap();
    seed(&db, A, "a", 51);
    seed(&db, B, "b", 51);
    db.execute_batch(
        "INSERT INTO memory_links VALUES ('a001','a051','relates_to','{}','2020-01-01');
         INSERT INTO memory_links VALUES ('b051','a001','relates_to','{}','2020-01-01');
         INSERT INTO memory_links VALUES ('a002','a001','relates_to','{}','2020-01-01');",
    )
    .unwrap();
    let mut q = RecallQuery {
        include_links: true,
        limit: 1,
        ..enabled()
    };
    assert_eq!(ids(&db, &q), ["a001", "a002"]);
    q.tier = Some(Tier::LongTerm);
    assert_eq!(ids(&db, &q), ["a051"]);
    q.tier = Some(Tier::All);
    assert!(ids(&db, &q).iter().any(|id| id == "a051"));
}

#[test]
fn background_briefs_skip_long_term_decisions_but_task_matches_can_recall_them() {
    let db = db::open_in_memory().unwrap();
    seed(&db, A, "a", 51);
    db.execute("UPDATE memories SET kind='decision' WHERE id='a051'", [])
        .unwrap();
    let mut req = ResumeRequest {
        namespace: Some(A.into()),
        session_id: Some("preview-session".into()),
        scoring: enabled().scoring,
        ..Default::default()
    };
    let visible = |req: &ResumeRequest| {
        assembly::build_resume_brief_unrecorded(&db, req)
            .unwrap()
            .sections
            .into_iter()
            .flat_map(|s| s.items)
            .any(|i| i.memory_id == "a051")
    };
    assert!(!visible(&req));
    req.query = Some("a051".into());
    assert!(visible(&req));
    assert_eq!(
        long_term(&db),
        ["a051"],
        "automatic recall must not promote itself"
    );
    embeddings::store_embedding(&db, "a051", "sample", 2, &[1., 0.]).unwrap();
    let matches = embeddings::semantic_recall(
        &db,
        "other",
        &[1., 0.],
        "sample",
        Some(A),
        false,
        true,
        req.scoring.as_ref(),
        1,
    )
    .unwrap();
    assert_eq!(matches[0].memory.id, "a051");
}
