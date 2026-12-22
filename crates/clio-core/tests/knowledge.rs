use clio_core::assembly::{self, ResumeRequest};
use clio_core::knowledge::{KnowledgeState, current_replacement};
use clio_core::models::{LinkInput, Memory, RecallQuery, UpdateInput};
use clio_core::{db, embeddings, events, repository};
use rusqlite::Connection;
use serde_json::json;

fn remember(db: &Connection, kind: &str, text: &str, importance: u8) -> Memory {
    let input = serde_json::from_value(json!({
        "namespace":"project:demo", "kind":kind, "content":text, "importance":importance
    }))
    .unwrap();
    repository::remember(db, &input, &Default::default()).unwrap()
}

fn link(db: &Connection, new: &Memory, old: &Memory, relationship: &str) -> bool {
    repository::link(
        db,
        &LinkInput {
            from_memory_id: new.id.clone(),
            to_memory_id: old.id.clone(),
            relationship: relationship.into(),
            metadata: json!({}),
        },
    )
    .is_ok()
}

fn resume(db: &Connection, text: Option<&str>) -> Vec<assembly::ResumeItem> {
    let brief = assembly::build_resume_brief(
        db,
        &ResumeRequest {
            namespace: Some("project:demo".into()),
            query: text.map(String::from),
            ..Default::default()
        },
    )
    .unwrap();
    brief.sections.into_iter().flat_map(|s| s.items).collect()
}

#[test]
fn replacement_is_history_across_search_links_and_resume() {
    let db = db::open_in_memory().unwrap();
    let old = remember(&db, "decision", "release amber", 5);
    let new = remember(&db, "decision", "release green", 3);
    assert!(link(&db, &new, &old, "supersedes"));
    assert!(link(&db, &new, &old, "supersedes"));
    assert!(!link(&db, &old, &new, "supersedes"));
    assert!(!link(&db, &old, &old, "supersedes"));
    for query in [None, Some("release".to_owned())] {
        let mut q = RecallQuery {
            query,
            include_links: true,
            ..Default::default()
        };
        let result = repository::recall(&db, &q).unwrap();
        assert_eq!(result.total, 1);
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].memory.id, new.id);
        q.include_archived = true;
        assert_eq!(repository::recall(&db, &q).unwrap().total, 2);
    }
    let historical = repository::get(&db, &old.id).unwrap();
    assert_eq!(historical.knowledge_state, KnowledgeState::Superseded);
    assert_eq!(historical.superseded_by.as_ref(), Some(&new.id));
    assert!(historical.archived_at.is_none());
    for m in [&old, &new] {
        embeddings::store_embedding(&db, &m.id, "demo", 2, &[1., 0.]).unwrap();
    }
    let hits = embeddings::semantic_search(&db, &[1., 0.], "demo", None, false, true, 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].memory_id, new.id);
    let shown = resume(&db, Some("release"));
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].memory_id, new.id);
    let latest = remember(&db, "decision", "release purple", 3);
    assert!(!link(&db, &latest, &old, "supersedes"));
    assert!(link(&db, &latest, &new, "supersedes"));
    let before = repository::get_links(&db, &new.id).unwrap();
    assert!(link(&db, &new, &old, "supersedes"));
    let after = repository::get_links(&db, &new.id).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].created_at, before[0].created_at);
    assert_eq!(
        current_replacement(&db, &old.id).unwrap(),
        Some(latest.id.clone())
    );
    repository::archive(&db, &latest.id).unwrap();
    assert!(resume(&db, Some("release")).is_empty());
}

#[test]
fn competing_legacy_replacements_are_hidden_without_choosing_a_successor() {
    use clio_core::attention::{AttentionInput, create_attention};
    let db = db::open_in_memory().unwrap();
    let old = remember(&db, "fact", "obsolete route", 3);
    let a = remember(&db, "fact", "westbound route", 3);
    let b = remember(&db, "fact", "eastbound route", 3);
    assert!(link(&db, &a, &old, "supersedes"));
    // Earlier versions could write competing links.
    db.execute(
        "INSERT INTO memory_links (from_memory_id, to_memory_id, relationship, created_at)
         VALUES (?1, ?2, 'supersedes', ?3)",
        rusqlite::params![b.id, old.id, b.created_at],
    )
    .unwrap();
    assert!(current_replacement(&db, &old.id).is_err());
    let history = repository::get(&db, &old.id).unwrap();
    assert_eq!(history.knowledge_state, KnowledgeState::Superseded);
    assert!(history.superseded_by.is_none());
    let shown = resume(&db, Some("route"));
    assert_eq!(shown.len(), 2);
    assert!(shown.iter().all(|m| m.memory_id != old.id));
    assert!(
        create_attention(
            &db,
            &AttentionInput {
                memory_id: old.id,
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn disputed_and_stale_knowledge_carries_a_warning_until_corrected() {
    let db = db::open_in_memory().unwrap();
    let a = remember(&db, "fact", "seaside station", 3);
    let b = remember(&db, "fact", "inland station", 3);
    assert!(link(&db, &a, &b, "contradicts"));
    let claims = resume(&db, Some("station"));
    assert_eq!(claims.len(), 2);
    assert!(claims.iter().all(|item| item.reason.contains("Disputed")));
    repository::archive(&db, &b.id).unwrap();
    assert_eq!(
        repository::get(&db, &a.id).unwrap().knowledge_state,
        KnowledgeState::Current
    );
    events::record_feedback(&db, &a.id, "stale", Some("a"), None).unwrap();
    assert!(
        resume(&db, Some("seaside"))[0]
            .reason
            .contains("Needs verification")
    );
    events::record_feedback(&db, &a.id, "wrong", Some("b"), None).unwrap();
    assert_eq!(
        repository::get(&db, &a.id).unwrap().knowledge_state,
        KnowledgeState::Disputed
    );
    repository::update(
        &db,
        &a.id,
        &UpdateInput {
            content: Some("hilltop station".into()),
            ..Default::default()
        },
        &Default::default(),
    )
    .unwrap();
    assert_eq!(
        repository::get(&db, &a.id).unwrap().knowledge_state,
        KnowledgeState::Current
    );
}

#[test]
fn ticket_beats_general_feedback_and_useful_beats_stale() {
    let db = db::open_in_memory().unwrap();
    let a = remember(&db, "fact", "platform route", 3);
    let b = remember(&db, "fact", "platform track", 3);
    let ticket = remember(&db, "fact", "platform works for RAIL-712", 3);
    events::record_feedback(&db, &a.id, "useful", None, None).unwrap();
    events::record_feedback(&db, &b.id, "stale", None, None).unwrap();
    let items = resume(&db, Some("platform RAIL-712"));
    assert_eq!(items[0].memory_id, ticket.id);
    assert_eq!(items[1].memory_id, a.id);
    assert_eq!(items[2].memory_id, b.id);
    assert!(items[2].reason.contains("Needs verification"));
    let repeated = "RAIL-105 rail-105 ".repeat(6) + "platform RAIL-712";
    let items = resume(&db, Some(&repeated));
    assert_eq!(items[0].memory_id, ticket.id);
}

#[test]
fn background_break_only_counts_real_acknowledgements_and_protects_important_constraints() {
    let db = db::open_in_memory().unwrap();
    let general = remember(&db, "decision", "usual carriage", 3);
    let important = remember(&db, "constraint", "always check brakes", 5);
    for i in 0..3 {
        let brief = assembly::build_resume_brief_unrecorded(
            &db,
            &ResumeRequest {
                namespace: Some("project:demo".into()),
                session_id: Some(format!("visit{i}")),
                ..Default::default()
            },
        )
        .unwrap();
        assembly::acknowledge_resume(&db, &brief, &[general.id.clone(), important.id.clone()])
            .unwrap();
        // Space visits apart so the three-session limit is tested independently of the daily pause.
        db.execute("UPDATE memory_events SET created_at=datetime(created_at,'-25 hours')
                    WHERE actor='resume:ack'", []).unwrap();
    }
    let shown = resume(&db, None);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].memory_id, important.id);
    assert!(
        resume(&db, Some("carriage"))
            .iter()
            .any(|m| m.memory_id == general.id)
    );
    events::record_feedback(&db, &general.id, "useful", None, None).unwrap();
    assert!(resume(&db, None).iter().any(|m| m.memory_id == general.id));
}

#[test]
fn a_follow_up_cannot_be_hidden_and_a_delete_cannot_revive_history() {
    use clio_core::attention::{AttentionInput, create_attention};
    let db = db::open_in_memory().unwrap();
    let old = remember(&db, "fact", "prior rule", 3);
    let current = remember(&db, "fact", "current rule", 3);
    let proposed = remember(&db, "fact", "new proposal", 3);
    assert!(link(&db, &current, &old, "supersedes"));
    let follow_up = |m: &Memory| {
        create_attention(
            &db,
            &AttentionInput {
                memory_id: m.id.clone(),
                ..Default::default()
            },
        )
    };
    assert!(follow_up(&old).is_err());
    follow_up(&current).unwrap();
    assert!(!link(&db, &proposed, &current, "supersedes"));
    assert!(repository::delete(&db, &current.id).is_err());
    assert!(repository::delete_bulk(&db, &[proposed.id.clone(), current.id.clone()]).is_err());
    assert!(repository::get(&db, &proposed.id).is_ok());
    assert_eq!(
        repository::get(&db, &old.id).unwrap().knowledge_state,
        KnowledgeState::Superseded
    );
}
