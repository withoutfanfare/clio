use clio_core::{
    db,
    models::{Memory, new_id},
    quality::{
        self,
        checks::{self, Check, Gap, Outcome, files},
    },
    repository,
};
use rusqlite::Connection;
use serde_json::json;

const A: &str = "project:orchard";
const B: &str = "project:market";

fn check(question: &str, expected: &str) -> Check {
    Check {
        namespace: A.into(),
        question: question.into(),
        expected: expected.into(),
    }
}

fn store(db: &Connection, ns: &str, content: &str, private: bool) -> Memory {
    let input = serde_json::from_value(json!({
        "namespace":ns,"kind":"fact","title":"Comice winter pears","content":content,
        "summary":"Comice winter pears are dispatched on Fridays.",
        "tags": if private { vec!["Private"] } else { vec![] }
    }))
    .unwrap();
    repository::remember(db, &input, &Default::default()).unwrap()
}

fn run(db: &Connection, question: &str, expected: &str) -> checks::ResultRow {
    checks::run(db, &check(question, expected), &Default::default(), None).unwrap()
}

#[test]
fn distinguishes_an_omission_from_a_poor_excerpt_without_training_or_rating() {
    let db = db::open_in_memory().unwrap();
    let q = "Comice winter pears";
    let other = "Moonstone lantern";
    assert_eq!(run(&db, other, "FROSTPROOF").outcome, Outcome::NotFound);
    let m = store(
        &db,
        A,
        "The cartons are frostproof. Standard capacity is 110 or 10.7 kg. A bale costs 2,500. Store at -18 °C, −14 °C or +11 °C. Épicerie.",
        false,
    );
    let writes = db.total_changes();
    let full = run(&db, q, "FRIDAYS");
    assert_eq!((full.outcome, full.position), (Outcome::Present, Some(1)));
    let answer = run(&db, q, "frostproof");
    assert_eq!(
        (answer.outcome, answer.position),
        (Outcome::Incomplete, Some(1))
    );
    let missed = run(&db, other, "épicerie");
    assert_eq!((missed.outcome, missed.position), (Outcome::Missed, None));
    assert_eq!(missed.source.unwrap().memory_id, m.id);
    for phrase in ["-18 °C", "−14 °C", "+11 °C"] {
        assert_eq!(run(&db, other, phrase).outcome, Outcome::Missed);
    }
    for phrase in [
        "10", "7", "proof", "FROST", "10.70", "500", "2", "18 °C", "14 °C", "11 °C",
    ] {
        assert_eq!(run(&db, other, phrase).outcome, Outcome::NotFound);
    }
    assert_eq!(db.total_changes(), writes);
    let r = quality::report(&db, Some(A), true).unwrap();
    assert_eq!(
        (r.shown, r.missed, r.uncaptured, r.incomplete),
        (0, 0, 0, 0)
    );
    assert_eq!(
        db.query_row("SELECT sum(access_count) FROM memories", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn excluded_knowledge_cannot_be_found_or_confirmed_via_a_check() {
    for mode in [
        "muted", "archived", "private", "foreign", "expired", "disputed",
    ] {
        let db = db::open_in_memory().unwrap();
        let m = store(
            &db,
            if mode == "foreign" { B } else { A },
            "Frostproof cartons",
            mode == "private",
        );
        match mode {
            "muted" => {
                quality::feedback(&db, &m.id, &m.updated_at, "mute").unwrap();
            }
            "archived" => {
                repository::archive(&db, &m.id).unwrap();
            }
            "expired" => {
                db.execute(
                    "UPDATE memories SET valid_until='2001-01-01' WHERE id=?1",
                    [&m.id],
                )
                .unwrap();
            }
            "disputed" => {
                quality::feedback(&db, &m.id, &m.updated_at, "wrong").unwrap();
            }
            _ => {}
        }
        let result = run(&db, "Moonstone lantern", "Frostproof");
        assert_eq!(result.outcome, Outcome::NotFound, "{mode}");
        assert!(result.source.is_none());
        let gap = Gap {
            namespace: A.into(),
            kind: "missed".into(),
            check_id: new_id(),
            memory_id: Some(m.id),
            updated_at: Some(m.updated_at),
        };
        assert!(checks::report_gap(&db, &gap).is_err(), "{mode}");
    }
}

#[test]
fn one_explicit_report_per_result_with_no_question_or_phrase_in_events() {
    let db = db::open_in_memory().unwrap();
    let m = store(&db, A, "Frostproof cartons", false);
    let mut gap = Gap {
        namespace: A.into(),
        kind: "uncaptured".into(),
        check_id: new_id(),
        memory_id: None,
        updated_at: None,
    };
    for _ in 0..2 {
        assert!(checks::report_gap(&db, &gap).unwrap());
    }
    gap.kind = "missed".into();
    assert!(checks::report_gap(&db, &gap).is_err());
    gap.memory_id = Some(m.id);
    gap.updated_at = Some(m.updated_at);
    for _ in 0..2 {
        assert!(checks::report_gap(&db, &gap).unwrap());
    }
    db.execute("UPDATE memories SET updated_at='2020-01-01T00:00:00Z'", [])
        .unwrap();
    // A lost reply is still an exact retry. A new check on the old
    // revision has no prior confirmation and must be refused.
    assert!(checks::report_gap(&db, &gap).unwrap());
    let saved = std::mem::replace(&mut gap.check_id, new_id());
    assert!(checks::report_gap(&db, &gap).is_err());
    gap.check_id = saved;
    gap.updated_at = Some("2020-01-01T00:00:00Z".into());
    for _ in 0..2 {
        assert!(checks::report_gap(&db, &gap).unwrap());
    }
    let other = store(&db, A, "Another frostproof box", false);
    gap.memory_id = Some(other.id);
    gap.updated_at = Some(other.updated_at);
    for _ in 0..2 {
        assert!(checks::report_gap(&db, &gap).unwrap());
    }
    let r = quality::report(&db, Some(A), true).unwrap();
    assert_eq!((r.missed, r.uncaptured, r.shown), (3, 1, 0));
    let week = r.weeks.last().unwrap();
    assert_eq!((week.missed, week.uncaptured), (Some(3), Some(1)));
    let b = quality::report(&db, Some(B), true).unwrap();
    assert_eq!((b.missed, b.uncaptured), (0, 0));
    let logged:String=db.query_row("SELECT group_concat(metadata_json) FROM memory_events WHERE event_type IN ('recall_missed','capture_missed')",[],|r|r.get(0)).unwrap();
    assert!(!logged.contains("Frostproof") && !logged.contains("Comice"));
}

#[test]
fn examples_are_opt_in_scoped_and_never_use_a_question_as_a_path() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("checks");
    for question in [
        "",
        "My password",
        "https://example.org",
        "hello\nworld",
        &"é".repeat(321),
    ] {
        assert!(files::save(&root, check(question, "orchard")).is_err());
    }
    let a = files::save(&root, check("Where / when? ", "  Winter ")).unwrap();
    let b = files::save(&root, check("Where / when?", "Winter")).unwrap();
    assert_eq!(a.id, b.id);
    assert_eq!(files::list(&root, A).unwrap().len(), 1);
    assert!(files::list(&root, B).unwrap().is_empty());
    assert!(files::remove(&root, B, &a.id).is_err());
    assert!(files::remove(&root, A, "../example").is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(root.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        let path = root.join(format!("{}.json", a.id));
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let link = root.join(format!("{}.json", new_id()));
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(files::list(&root, A).is_err());
        std::fs::remove_file(link).unwrap();
    }
    files::remove(&root, A, &a.id).unwrap();
    assert!(files::list(&root, A).unwrap().is_empty());
}

#[test]
fn a_pre_upgrade_confirmation_is_not_counted_twice() {
    let db = db::open_in_memory().unwrap();
    let mut gap = Gap {
        namespace: A.into(),
        check_id: new_id(),
        kind: "uncaptured".into(),
        memory_id: None,
        updated_at: None,
    };
    assert!(checks::report_gap(&db, &gap).unwrap());
    db.execute(
        "UPDATE memory_events SET idempotency_key=?1 WHERE actor='recall-check'",
        [format!("recall-check:{}", gap.check_id)],
    )
    .unwrap();
    assert!(checks::report_gap(&db, &gap).unwrap());
    let m = store(&db, A, "Frostproof cartons", false);
    gap.kind = "missed".into();
    gap.memory_id = Some(m.id);
    gap.updated_at = Some(m.updated_at);
    assert!(checks::report_gap(&db, &gap).unwrap());
    let r = quality::report(&db, Some(A), true).unwrap();
    assert_eq!((r.missed, r.uncaptured), (1, 1));
}

#[test]
fn damaged_examples_cannot_block_valid_private_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("checks");
    let first = files::save(&root, check("Winter pears", "Comice")).unwrap();
    for data in [
        b"{".to_vec(),
        serde_json::to_vec(&check("", "invalid")).unwrap(),
        vec![b' '; 8193],
    ] {
        let id = new_id();
        let path = root.join(format!("{id}.json"));
        std::fs::write(&path, &data).unwrap();
        assert_eq!(files::list(&root, A).unwrap()[0].id, first.id);
        assert!(files::remove(&root, A, &id).is_err());
        assert_eq!(std::fs::read(path).unwrap(), data);
    }
    let mut other = check("Summer pears", "Williams");
    other.namespace = B.into();
    let second = files::save(&root, other).unwrap();
    assert_eq!(files::list(&root, B).unwrap()[0].id, second.id);
    assert_eq!(files::list(&root, A).unwrap().len(), 1);
}

#[test]
fn concurrent_saves_publish_only_one_example() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("checks");
    let start = std::sync::Barrier::new(12);
    let results = std::thread::scope(|s| {
        let threads: Vec<_> = (0..12)
            .map(|_| {
                s.spawn(|| {
                    start.wait();
                    files::save(&root, check(" Comice pears? ", "Friday"))
                        .unwrap()
                        .id
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<std::collections::HashSet<_>>()
    });
    assert_eq!(results.len(), 1);
    assert_eq!(files::list(&root, A).unwrap().len(), 1);
}

#[test]
fn numeric_checks_match_the_complete_grouped_quantity() {
    for space in [" ", "\u{a0}", "\u{202f}"] {
        let db = db::open_in_memory().unwrap();
        let amount = format!("10{space}000");
        let input = serde_json::from_value(json!({
            "namespace":A,"kind":"fact",
            "content":format!("The Comice shipping limit is {amount} cartons.")
        }))
        .unwrap();
        repository::remember(&db, &input, &Default::default()).unwrap();
        let q = "What is the Comice shipping limit?";
        assert_eq!(run(&db, q, &amount).outcome, Outcome::Present);
        for partial in ["10", "000 cartons", "limit is 10"] {
            assert_eq!(run(&db, q, partial).outcome, Outcome::NotFound, "{partial}");
        }
    }
}

#[test]
fn a_confirmed_legacy_miss_can_be_retried_after_the_source_changes() {
    let db = db::open_in_memory().unwrap();
    let m = store(&db, A, "Frostproof cartons", false);
    let gap = Gap {
        namespace: A.into(),
        check_id: new_id(),
        kind: "missed".into(),
        memory_id: Some(m.id.clone()),
        updated_at: Some(m.updated_at),
    };
    assert!(checks::report_gap(&db, &gap).unwrap());
    db.execute(
        "UPDATE memory_events SET idempotency_key=?1 WHERE actor='recall-check'",
        [format!("recall-check:{}", gap.check_id)],
    )
    .unwrap();
    repository::archive(&db, &m.id).unwrap();
    assert!(checks::report_gap(&db, &gap).unwrap());
    assert_eq!(quality::report(&db, Some(A), true).unwrap().missed, 1);
}
