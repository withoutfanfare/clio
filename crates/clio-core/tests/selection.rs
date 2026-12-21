//! Automatic capture keeps evidence of change. Manual choices remain explicit.
use clio_core::{capture::parse_distillation, db, quality, repository};
use serde_json::json;

#[test]
fn classification_filters_before_the_cap_and_preserves_the_evidence() {
    let raw = json!([
        {"kind":"decision","importance":5,"basis":"proposal","content":"Move all routes to Saturdays."},
        {"kind":"decision","importance":5,"content":"The assistant recommends paper vouchers."},
        {"kind":"decision","importance":5,"content":"The API was deployed and all tests passed."},
        {"kind":"decision","importance":5,"basis":"activity","content":"The API shipped."},
        {"kind":"decision","importance":4,"basis":"accepted","content":"The user accepted paper tickets because the quay has no internet."},
        {"kind":"decision","importance":4,"basis":"preference","content":"The user prefers short headings."},
        {"kind":"fact","importance":4,"basis":"finding","content":"The ferry operator is based at the quay."},
        {"kind":"task","basis":"commitment","content":"Call the supplier and confirm their booking.",
            "attention":{"explicitness":"explicit","owner":"user","completion_condition":"Booking number received."}}
    ]);
    let kept = parse_distillation(&raw.to_string()).unwrap();
    assert_eq!(
        kept.iter()
            .map(|m| (&*m.kind, m.importance))
            .collect::<Vec<_>>(),
        [("decision", 4), ("preference", 4), ("fact", 3), ("task", 3)]
    );
    let todo = kept[3].attention.as_ref().unwrap();
    assert!(todo.is_explicit());
    assert_eq!(
        todo.completion_condition.as_deref(),
        Some("Booking number received.")
    );
}

#[test]
fn obligations_and_deployment_findings_stay_separate_from_pure_activity() {
    let raw = json!([
        {"kind":"task","basis":"proposal","content":"The assistant suggests contacting the harbourmaster.",
            "attention":{"explicitness":"explicit","owner":"user"}},
        {"kind":"fact","importance":4,"content":"The patch was deployed and verified. A rollback requires pausing the queue."},
        {"kind":"note","basis":"activity","resolves":"ref","lifetime":"status","content":"The patch was deployed and all tests passed."},
        {"kind":"fact","basis":"finding","importance":5,"content":"The legacy adapter causes intermittent delays."}
    ]);
    let kept = parse_distillation(&raw.to_string()).unwrap();
    assert_eq!(kept.len(), 4);
    assert!(!kept[0].attention.as_ref().unwrap().is_explicit());
    assert_eq!(kept[1].importance, 4);
    assert_eq!(kept[2].resolves.as_deref(), Some("ref"));
    assert_eq!(kept[3].importance, 4);
}

#[test]
fn learnt_is_scoped_and_omits_hidden_or_sensitive_sources() {
    let conn = db::open_in_memory().unwrap();
    for (i, scope, tags, text) in [
        (1, "project:demo", vec![], "A ferry accepts a paper ticket."),
        (2, "project:other", vec![], "Other project"),
        (3, "project:demo", vec!["private"], "Private"),
        (4, "project:demo", vec![], "A password would go here."),
        (5, "project:demo", vec![], "Outdated"),
    ] {
        let input = serde_json::from_value(
            json!({"content":text,"kind":"decision","title":text,"source":"test-session",
            "namespace":scope,"tags":tags,"importance":5,"metadata":{"capture_basis":"accepted"}}),
        )
        .unwrap();
        let m = repository::remember(&conn, &input, &Default::default()).unwrap();
        if i == 5 {
            repository::archive(&conn, &m.id).unwrap();
        }
    }
    let report = quality::report(&conn, Some("project:demo"), true).unwrap();
    assert_eq!(report.learnt.len(), 1);
    assert_eq!(report.learnt[0].reason, "Accepted decision");
    assert_eq!(report.learnt[0].importance, 5);
    assert_eq!(report.shown, 0);
}

#[test]
fn a_named_approval_after_a_proposal_is_preserved_without_promoting_speculation() {
    let raw = json!([
        {"kind":"decision","basis":"accepted","content":"The assistant proposed SQLite. Danny approved it because the index must work offline."},
        {"kind":"decision","basis":"accepted","content":"The assistant proposed a nightly export, which Danny approved because it avoids peak load."},
        {"kind":"decision","basis":"accepted","content":"The assistant proposed a nightly service, which Danny has not approved."},
        {"kind":"decision","basis":"accepted","content":"The assistant proposed a nightly service, if Danny approved it."},
        {"kind":"decision","basis":"accepted","content":"The assistant proposed a service. Danny has not approved it."},
        {"kind":"decision","basis":"proposal","content":"The assistant proposed SQLite. If Danny approved it we could work offline."},
        {"kind":"decision","basis":"accepted","content":"The assistant proposed SQLite. If approved it could work offline."},
        {"kind":"decision","content":"The assistant proposed an online index."}
    ]);
    let kept = parse_distillation(&raw.to_string()).unwrap();
    assert_eq!(kept.len(), 2);
    assert!(kept.iter().all(|m| m.kind == "decision"));
    assert!(kept[0].content.contains("must work offline"));
    assert!(kept[1].content.contains("avoids peak load"));
}
