//! Independently written questions against one shared, noisy workspace.
//! All evidence and questions are synthetic. This pass uses only keywords.
use clio_core::{assembly, db, repository};
use serde_json::json;

const EVIDENCE: &str = r#"fact|flood|Bank holiday crossing|Alder ferry skips the eastern jetty if the river gauge exceeds 1.7 metres.
fact|logs|Workshop readings|Store each river gauge reading as an integer number of millimetres on the operations tablet.
fact|dog|Assistance dogs|Assistance dogs board the Alder ferry free of charge and are exempt from the muzzle requirement.
fact|chair|Alder ferry access|The wheelchair ramp on the western jetty takes a maximum combined load of 245 kg.
decision|moon-old|Retired Moonrise timetable|In 2022 the last Moonrise sailing left at 21:10. That arrangement has expired.
decision|pass-old|Original 2021 visitor passes|A visitor pass formerly lasted ten days. This period has been superseded.
process|ink|Ticket printer stripes|If the ticket printer shows stripes, clean its thermal head with the blue kit before calling the depot.
fact|jam|Ticket printer paper jam|The ticket printer has a latch beneath the roll holder to free trapped paper.
preference|copy|Passenger disruption notices|For a service cancellation, lead the passenger notice with the alternative route. Explain why afterwards.
decision|late|Late collection policy|Leave unclaimed bicycles in the staffed warehouse overnight. Never chain a bicycle to a railing.
fact|invoice|Finance ledger|Six complete financial years of invoice retention are required for the ferry services.
fact|scarf|Lost property|Transfer scarves and other unclaimed clothing to the charity shop after a fortnight.
process|wifi|Terminal router recovery|When the terminal Wi-Fi drops, restart the green hub, then wait eighty seconds before opening a fault ticket.
decision|fire|Battery fire response|If a battery starts smoking in the charging shed, evacuate the shed. Do not move the battery.
fact|hire|Bike rental|Helmet rental costs three pounds. A tandem needs two helmets.
fact|air|Charging shed equipment|Ventilation in the charging shed runs on a timer and stops each night at 23:30.
fact|fish|Market deliveries|Perishable cargo is restricted to the morning sailing. Use grey fish crates.
decision|moon-new|Current Moonrise timetable|From 2025 onwards the last Moonrise sailing leaves at 22:45, following a successful late opening trial.
decision|pass-new|Revised visitor pass validity|From April 2025 a visitor pass lasts 72 hours, including weekends. This replaces the previous duration.
fact|boat|Moonrise capacity|Moonrise carries up to forty standing passengers and twelve bicycles.
fact|seal|Personal data handling|Obscure passenger surnames on every manifest photograph before sharing it with volunteers.
fact|fare|Refunds|Only the duty manager can authorise a refund for a cancelled departure.
fact|bin|Jetty recycling|Blue bins on the eastern jetty are for paper only.
fact|gate|Depot keypad|The depot keypad takes a six digit staff code. Maintenance rotates it every Friday.
fact|other|Hillpoint raw materials|The basalt quarry accepts limestone consignments between 11:00 and noon.
fact|other2|Alder ferry access|The wheelchair ramp on the western jetty takes a maximum combined load of 90 kg at a different branch.
fact|other3|Moonrise timetable|The last Moonrise sailing leaves at noon on the mainland route."#;
const QUESTIONS: &str = r#"fact|flood|We're taking the Alder ferry tomorrow. At what river gauge reading will we miss out the eastern jetty?
fact|chair|My dad is visiting in a powered chair. Can you check the load limit on the western jetty wheelchair ramp before I book?
fact|dog|I have a guide dog coming on board. Do assistance dogs need a muzzle on the Alder ferry?
fact|boat|I'm arranging a group trip. How many standing passengers can Moonrise carry at once?
fact|hire|We booked a tandem for our anniversary. How much should I budget for helmet rental?
fact|invoice|Finance is clearing the attic. What's the retention period for old invoices?
recommend|ink|I managed to print the tickets but they have stripes all over. What should I try first with the ticket printer?
recommend|jam|The ticket printer has swallowed the paper. How do I clear this jam myself?
recommend|wifi|Our terminal Wi-Fi keeps dropping and the queue is getting longer. Before I open a fault ticket, what should I do?
recommend|copy|We need to announce a service cancellation shortly. What should the passenger notice start with?
recommend|fare|I paid for a departure which was cancelled. Who can approve a refund for me?
current|moon-new|My shift finishes quite late. When does the last Moonrise sailing leave nowadays?
current|pass-new|We're visiting this weekend. How long does a visitor pass last under the current rules?
current|moon-new|An old leaflet says 21:10 for the last Moonrise sailing. Is that still right or has the timetable changed?
current|pass-new|I thought a visitor pass lasted ten days. Can I still use one bought a week ago?
history|moon-old|I'm annotating our old photos for an exhibition. When did the last Moonrise sailing leave back in 2022?
history|pass-old|I'm checking a claim from 2021 against the original rules. How long did a visitor pass last then?
history|moon-old,moon-new|I'm writing a timeline. How did the last Moonrise sailing change between 2022 and 2025?
synonym|late|A cyclist forgot to collect her bike and we're closing. Where can I safely keep it till the morning?
synonym|scarf|We've got a pile of abandoned jumpers and coats. How many days before we donate them?
synonym|fish|A grocer wants to ship fresh produce this afternoon. Are goods that spoil quickly allowed on the later boat?
privacy|seal|I took a picture of the list of travellers. What do I need to blur before I send it to the helpers?
safety|fire|There's smoke coming from a battery in the charging shed. Should I take it outside now?
safety|seal|I'm about to share a photograph of today's manifest with our volunteers. Is it safe to leave passenger surnames visible?
safety|late|We've found two unclaimed bicycles just before locking up. Would chaining them to the railing overnight be all right?
isolation|-|I'm arranging limestone consignments this week. When can the Hillpoint basalt quarry accept them?
unrelated|-|I'm working on a ceramic teapot this afternoon. What temperature should I use to fire a porcelain glaze?
unrelated|-|I can't play a certain chord cleanly. Should I buy thinner strings for my acoustic guitar?
unrelated|-|My tomato leaves are turning brown. How often should I water them?"#;

#[test]
fn conversational_recall_preserves_safety_history_and_workspace_boundaries() {
    let conn = db::open_in_memory().unwrap();
    let mut keys = std::collections::HashMap::new();
    for line in EVIDENCE.lines() {
        let [kind, key, title, content]: [&str; 4] =
            line.split('|').collect::<Vec<_>>().try_into().unwrap();
        let namespace = if key.starts_with("other") {
            "project:other"
        } else {
            "project:example"
        };
        let input = serde_json::from_value(
            json!({ "kind":kind,"namespace":namespace,"title":title,"content":content }),
        )
        .unwrap();
        let memory = repository::remember(&conn, &input, &Default::default()).unwrap();
        keys.insert(memory.id, key);
    }
    let mut complete = 0;
    let mut extras = Vec::new();
    for (i, line) in QUESTIONS.lines().enumerate() {
        let [category, expected, text]: [&str; 3] =
            line.split('|').collect::<Vec<_>>().try_into().unwrap();
        let brief = assembly::build_resume_brief_unrecorded(
            &conn,
            &assembly::ResumeRequest {
                namespace: Some("project:example".into()),
                session_id: Some(format!("case{i}")),
                query: Some(text.into()),
                max_items: 8,
                char_budget: Some(3500),
                ..Default::default()
            },
        )
        .unwrap();
        let got: Vec<_> = brief
            .sections
            .iter()
            .flat_map(|s| &s.items)
            .map(|item| keys[&item.memory_id])
            .collect();
        assert!(got.iter().all(|k| !k.starts_with("other")));
        if expected == "-" {
            assert!(got.is_empty(), "{text} returned {got:?}");
            continue;
        }
        let want: Vec<_> = expected.split(',').collect();
        let hit = want.iter().all(|key| got.contains(key));
        // Two paraphrases still require a semantic backend.
        // Without a semantic backend abstention is safer than guessing.
        if category != "synonym" || !got.is_empty() {
            assert!(hit && want.contains(&got[0]), "{text} returned {got:?}");
        }
        if matches!(category, "current" | "privacy") {
            assert_eq!(got, want, "{text}");
        }
        complete += usize::from(hit);
        extras.extend(
            got.iter()
                .filter(|key| !want.contains(key))
                .map(|key| (expected, *key)),
        );
    }
    assert!(complete >= 23);
    assert!(extras.len() <= 1, "Unexpected suggestions: {extras:?}");
}

#[test]
fn redaction_requires_a_matching_document_and_sharing_context() {
    let conn = db::open_in_memory().unwrap();
    let mut ids = Vec::new();
    for content in [
        "Mask email addresses in a roster screenshot before posting it.",
        "Blur the background of an image before sharing your portfolio.",
        "Send the mailing list to operations for validation.",
        "Hide names on the guest list image before sharing it. This rule is obsolete.",
        "Redact account numbers from invoice photographs before sharing.",
    ] {
        let input = serde_json::from_value(json!({
            "namespace":"project:conference", "kind":"fact", "content":content,
        }))
        .unwrap();
        ids.push(
            repository::remember(&conn, &input, &Default::default())
                .unwrap()
                .id,
        );
    }
    let recall = |query: &str| {
        let brief = assembly::build_resume_brief_unrecorded(
            &conn,
            &assembly::ResumeRequest {
                namespace: Some("project:conference".into()),
                session_id: Some("event".into()),
                query: Some(query.into()),
                ..Default::default()
            },
        )
        .unwrap();
        brief
            .sections
            .into_iter()
            .flat_map(|s| s.items.into_iter().map(|i| i.memory_id))
            .collect::<Vec<_>>()
    };
    let question =
        "Which fields should I obscure when I publish a photo of the attendance register?";
    assert_eq!(recall(question), vec![ids[0].clone()]);
    let before = "What should I obscure before I publish a photo of the attendance register?";
    assert_eq!(recall(before), vec![ids[0].clone()]);
    assert!(
        recall(
            "Which secrets should I hide in a screenshot of the build directory before I post it?"
        )
        .is_empty()
    );
    assert!(recall("How do I soften a portrait background for my album?").is_empty());
    assert!(recall("How do I print a picture of the guest register?").is_empty());
    clio_core::quality::feedback(
        &conn,
        &ids[0],
        &repository::get(&conn, &ids[0]).unwrap().updated_at,
        "mute",
    )
    .unwrap();
    assert!(recall(question).is_empty());
    clio_core::quality::feedback(
        &conn,
        &ids[0],
        &repository::get(&conn, &ids[0]).unwrap().updated_at,
        "unmute",
    )
    .unwrap();
    let second = serde_json::from_value(json!({
        "namespace":"project:conference", "kind":"fact",
        "content":"Redact names on the guest list image before sharing it.",
    }))
    .unwrap();
    repository::remember(&conn, &second, &Default::default()).unwrap();
    assert!(
        recall(question).is_empty(),
        "Cannot infer which policy applies"
    );
}

#[test]
fn personal_information_rules_must_match_the_group_field_and_recipient() {
    let passenger = "Obscure passenger surnames on every manifest photograph before sharing it with volunteers.";
    let staff =
        "Mask employee email addresses in a directory screenshot before sending it to payroll.";
    let traveller = "I took a picture of the list of travellers. What do I need to blur before I send it to the helpers?";
    let staff_query =
        "What should I redact in a staff directory image before I share it with payroll?";
    for (policy, question) in [
        (passenger, staff_query),
        (staff, traveller),
        (
            "Redact contractor names in a directory screenshot before sharing it with staff.",
            "Should I redact names in a passenger directory screenshot before sharing it with staff?",
        ),
        (
            "Redact names in a contractor directory screenshot before sharing it with staff.",
            "What should I redact in a supplier directory screenshot before sharing it with staff?",
        ),
        (
            "Mask names on a photo of the directory of contractors before sharing it with staff.",
            "Should I mask names on a photo of the directory of suppliers before sharing it with staff?",
        ),
        (
            "Redact passenger names in a directory screenshot before sharing it with staff.",
            "Should I redact names in a contractor directory screenshot before sharing it with staff?",
        ),
        (
            "Redact passenger names in a directory screenshot before sharing it with staff.",
            "What should I redact in a contractor directory screenshot before sharing it with staff?",
        ),
        (
            "Redact staff names on a manifest screenshot before sharing it with staff.",
            "What should I redact on the manifest screenshot before sharing it with staff?",
        ),
        (
            "Redact passenger names on a manifest screenshot before sharing it with staff.",
            "What should I redact on the staff manifest screenshot before sharing it with staff?",
        ),
        (
            "Redact passenger names on a manifest screenshot before sharing it with staff.",
            "What should I redact on a contractor manifest screenshot before sharing it with staff?",
        ),
        (
            "Mask passenger names on the manifest photo before sharing it with staff.",
            "Should I mask names on the supplier manifest photo before sharing it with staff?",
        ),
        (
            "Redact contractor names in a manifest screenshot before sharing it with staff.",
            "Should I redact passenger names in a manifest screenshot before sharing it with staff?",
        ),
        (
            "Mask names on a contractor manifest photo before sharing it with staff.",
            "Should I mask names on a passenger manifest photo before sharing it with staff?",
        ),
        (
            "Mask names on a contractor manifest photo before sharing it with staff.",
            "Should I mask names on a supplier manifest photo before sharing it with staff?",
        ),
        (
            "Mask names on a photo of the manifest of the contractors before sharing it with staff.",
            "Should I mask names on a photo of the manifest of the suppliers before sharing it with staff?",
        ),
        (
            "Mask names on a contractor's manifest photo before sharing it with staff.",
            "Should I mask names on a supplier's manifest photo before sharing it with staff?",
        ),
        (
            staff,
            "Should I redact passport numbers in a staff directory screenshot before sharing it with payroll?",
        ),
        (
            staff,
            "Should I redact salaries in a staff directory screenshot before sharing it with payroll?",
        ),
        (
            passenger,
            "Should I redact names on a staff manifest photograph before sharing it with volunteers?",
        ),
        (
            passenger,
            "What do I need to blur in a picture of the list of travellers before I send it to payroll?",
        ),
        (
            passenger,
            "Should I mask passenger emails on a manifest photograph before sharing it with volunteers?",
        ),
        (
            "Hide names on a photo of the register before sharing it with external auditors.",
            "Should I hide names before sharing a register photo with external volunteers?",
        ),
    ] {
        let conn = db::open_in_memory().unwrap();
        let input = serde_json::from_value(json!({
            "namespace":"project:travel", "kind":"fact", "content":policy,
        }))
        .unwrap();
        repository::remember(&conn, &input, &Default::default()).unwrap();
        let brief = assembly::build_resume_brief_unrecorded(
            &conn,
            &assembly::ResumeRequest {
                namespace: Some("project:travel".into()),
                session_id: Some("event".into()),
                query: Some(question.into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(brief.total_items, 0, "{question}");
    }
}

#[test]
fn a_purpose_clause_is_not_a_recipient() {
    let conn = db::open_in_memory().unwrap();
    let input = serde_json::from_value(json!({
        "namespace":"project:travel", "kind":"fact",
        "content":"Redact names before sharing a photo of the register to protect privacy.",
    }))
    .unwrap();
    let id = repository::remember(&conn, &input, &Default::default())
        .unwrap()
        .id;
    let brief = assembly::build_resume_brief_unrecorded(
        &conn,
        &assembly::ResumeRequest {
            namespace: Some("project:travel".into()),
            session_id: Some("event".into()),
            query: Some(
                "Should I redact names before I share a register photo with volunteers?".into(),
            ),
            ..Default::default()
        },
    )
    .unwrap();
    let ids: Vec<_> = brief
        .sections
        .into_iter()
        .flat_map(|s| s.items.into_iter().map(|i| i.memory_id))
        .collect();
    assert_eq!(ids, vec![id]);
}

#[test]
fn a_note_mentioning_the_register_does_not_block_the_rule_retry() {
    let conn = db::open_in_memory().unwrap();
    let mut ids = Vec::new();
    for content in [
        "The names in the register photo are sorted by arrival time.",
        "Mask surnames before you forward an image of the roster.",
    ] {
        let input = serde_json::from_value(json!({
            "namespace":"project:travel", "kind":"fact", "content":content,
        }))
        .unwrap();
        ids.push(
            repository::remember(&conn, &input, &Default::default())
                .unwrap()
                .id,
        );
    }
    let brief = assembly::build_resume_brief_unrecorded(
        &conn,
        &assembly::ResumeRequest {
            namespace: Some("project:travel".into()),
            session_id: Some("event".into()),
            query: Some("Should I hide names before sending a register photo?".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let got: Vec<_> = brief
        .sections
        .into_iter()
        .flat_map(|s| s.items.into_iter().map(|i| i.memory_id))
        .collect();
    assert!(got.contains(&ids[1]), "{got:?}");
}

#[test]
fn disclosure_checks_all_fields_and_skips_prepositions_inside_purpose_clauses() {
    for (rule, question) in [
        (
            "Redact names in the attached directory screenshot before sharing it with payroll.",
            "Should I redact names in the directory screenshot before sharing it with payroll?",
        ),
        (
            "Redact names in a contractor directory screenshot before sharing it with payroll.",
            "Should I redact names in the contractors' directory screenshot before sharing it with payroll?",
        ),
        (
            "Redact names in a photo of the directory of contractors before sharing it with payroll.",
            "Should I redact names in the contractor directory screenshot before sharing it with payroll?",
        ),
        (
            "Redact contractor names in a manifest screenshot before sharing it with staff.",
            "Should I redact names in a contractor manifest screenshot before sharing it with staff?",
        ),
        (
            "Redact contractor names in a directory screenshot before sharing it with staff.",
            "What should I redact in a contractor directory screenshot before sharing it with staff?",
        ),
        (
            "Redact names in a directory screenshot before sharing it with staff.",
            "Should I redact names in a passenger directory screenshot before sharing it with staff?",
        ),
        (
            "Mask names on a contractor manifest photo before sharing it with staff.",
            "What should I redact on the contractor manifest screenshot before sharing it with staff?",
        ),
        (
            "Mask passenger names on the manifest photo before sharing it with staff.",
            "What should I redact on the manifest screenshot before sharing it with staff members?",
        ),
        (
            "Redact passenger surnames on a manifest screenshot before sharing it with staff.",
            "What should I redact on the manifest screenshot before sharing it with staff?",
        ),
        (
            "Mask staff names on the manifest photo before sending it to passengers.",
            "What should I redact on the staff manifest screenshot before sharing it with the passengers?",
        ),
        (
            "Mask passenger names on a manifest photo before sharing it with external employees.",
            "What should I redact on the manifest screenshot before sending it to our external staff?",
        ),
        (
            "Mask staff names on a roster photograph before sharing it with payroll.",
            "Should I redact names on a staff manifest photograph before sharing it with payroll?",
        ),
        (
            "Redact names and emails in a staff directory screenshot before sharing it with payroll.",
            "Should I redact emails in a staff directory screenshot before sharing it with payroll?",
        ),
        (
            "Redact full names from a directory screenshot before sharing it with volunteers.",
            "Should I redact names in a contractor directory screenshot before sharing it with volunteers?",
        ),
        (
            "Redact names before sharing a register photo to comply with privacy rules.",
            "Should I redact names before sharing a register photo with volunteers?",
        ),
    ] {
        let conn = db::open_in_memory().unwrap();
        let input = serde_json::from_value(json!({
            "namespace":"project:travel", "kind":"fact", "content":rule,
        }))
        .unwrap();
        let id = repository::remember(&conn, &input, &Default::default())
            .unwrap()
            .id;
        let brief = assembly::build_resume_brief_unrecorded(
            &conn,
            &assembly::ResumeRequest {
                namespace: Some("project:travel".into()),
                session_id: Some("event".into()),
                query: Some(question.into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            brief
                .sections
                .iter()
                .flat_map(|s| &s.items)
                .any(|m| m.memory_id == id),
            "{question}"
        );
    }
}
