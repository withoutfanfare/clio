//! Keep the evidence for a choice separate from its importance. These rules
//! apply to automatic extraction only. A manual memory is never reclassified.
use super::{ClassificationResult, DistilledAttention};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Basis {
    Accepted,
    Preference,
    Constraint,
    Finding,
    Commitment,
    Completion,
    Proposal,
    Activity,
}

fn proposal(text: &str) -> bool {
    [
        "the assistant recommends ",
        "the assistant recommended ",
        "the assistant proposed ",
        "the assistant suggests ",
        "i recommend ",
        "i propose ",
        "one suggestion is ",
        "a proposed approach is ",
        "the proposed solution is ",
    ]
    .iter()
    .any(|s| text.starts_with(s))
        && ![
            "user agreed",
            "user approved",
            "user accepted",
            "user chose",
            "user confirmed",
        ]
        .iter()
        .any(|s| text.contains(s))
}

fn rollout(text: &str) -> bool {
    // A release recap can also contain the diagnosis, rollback condition
    // or an outstanding obligation. Only drop a standalone success report.
    if text.len() > 220 || [". ", "\n", "; ", " — "].iter().any(|s| text.contains(s)) {
        return false;
    }
    [
        "was deployed",
        "were deployed",
        "deployed to ",
        "has been deployed",
        "was released",
        "was merged",
        "was shipped",
        "has been merged",
        "was pushed to ",
    ]
    .iter()
    .any(|s| text.contains(s))
        && [
            "passed",
            "all checks",
            "verified",
            "successfully",
            "tests green",
            "healthy",
        ]
        .iter()
        .any(|s| text.contains(s))
        && ![
            "because",
            "except ",
            " before ",
            " after ",
            " if ",
            " when ",
            " but ",
            " by ",
            " pending ",
            " remaining",
            " blocked",
            " rollback",
            "must ",
            "always ",
            "never ",
            "only if",
            "requires ",
            "failed",
            "causes ",
            "unless ",
            "cannot ",
            "from now on",
            "agreed ",
            "decided ",
        ]
        .iter()
        .any(|s| text.contains(s))
}

/// Filter before allocating the session's limited slots. An explicit
/// reminder or completion still goes through the normal evidence checks.
pub(super) fn keep(
    c: &mut ClassificationResult,
    content: &str,
    basis: Option<Basis>,
    attention: &mut Option<DistilledAttention>,
    resolves: bool,
    reading: bool,
) -> bool {
    let text = content.to_lowercase();
    // An accepted decision may explain who approved an earlier suggestion.
    // The label alone cannot turn an unaccepted proposal into a commitment.
    let accepted = basis == Some(Basis::Accepted)
        && c.kind == "decision"
        && content
            .split(['.', ';', '!', '\n', ','])
            .skip(1)
            .any(|clause| {
                let clause = clause.trim_start();
                let mut words = clause
                    .strip_prefix("which ")
                    .or_else(|| clause.strip_prefix("and "))
                    .unwrap_or(clause)
                    .split_whitespace();
                let Some(name) = words.next() else {
                    return false;
                };
                if !name.starts_with(char::is_uppercase)
                    || matches!(
                        name,
                        "If" | "Unless" | "When" | "Once" | "Nobody" | "Never" | "Not"
                    )
                {
                    return false;
                }
                matches!(
                    words.find(|w| !w.starts_with(char::is_uppercase)),
                    Some("approved" | "accepted" | "agreed" | "chose" | "confirmed")
                )
            });
    let proposed = basis == Some(Basis::Proposal) || (proposal(&text) && !accepted);
    if let Some(a) = attention {
        if proposed || basis == Some(Basis::Activity) {
            // Contradictory evidence cannot authorise an automatic reminder.
            a.explicitness = "suggested".into();
        }
        return true;
    }
    if resolves || c.kind == "receipt" {
        return true;
    }
    if proposed || basis == Some(Basis::Activity) {
        return false;
    }
    if !reading
        && basis != Some(Basis::Accepted)
        && !matches!(c.kind.as_str(), "preference" | "constraint" | "task")
        && rollout(&text)
    {
        return false;
    }
    if c.kind == "decision" {
        match basis {
            Some(Basis::Preference) => c.kind = "preference".into(),
            Some(Basis::Constraint) => c.kind = "constraint".into(),
            Some(Basis::Finding) => c.kind = "fact".into(),
            Some(Basis::Completion | Basis::Commitment) => return false,
            _ => {}
        }
    }
    // Normal context starts at three. Reserve four for actionable consequences,
    // accepted choices and demonstrated causes. Preserve legacy critical flags.
    if matches!(c.kind.as_str(), "fact" | "summary" | "note" | "observation")
        && (c.importance == 4 || basis.is_some())
    {
        let critical = [
            "data loss",
            "irreversible",
            "must never",
            "security risk",
            "corrupts ",
        ]
        .iter()
        .any(|s| text.contains(s));
        let consequence = [
            "because ",
            "fails ",
            "causes ",
            "prevents ",
            "requires ",
            "must ",
            "cannot ",
            "only if ",
            "unless ",
            "otherwise ",
            "incompatible ",
            "breaks ",
        ]
        .iter()
        .any(|s| text.contains(s));
        let ceiling = if critical {
            5
        } else if consequence {
            4
        } else {
            3
        };
        c.importance = c.importance.min(ceiling);
    }
    true
}
