//! Legacy notes lack fact keys. Only suppress an old rate for a direct
//! question when stronger evidence explicitly replaces that rate.
use super::{authority, current_evidence, observed_at, words};
use crate::models::Memory;
use std::collections::HashSet;
use time::OffsetDateTime;

fn tokens(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.strip_suffix('s').unwrap_or(w))
}

fn rates(text: &str) -> Vec<(usize, &str, &str, &str)> {
    let parts: Vec<_> = tokens(text).collect();
    let mut result = Vec::new();
    for (i, n) in parts.iter().enumerate() {
        if n.parse::<u32>().is_err() {
            continue;
        }
        let rest = &parts[i + 1..];
        let Some(unit) = rest
            .iter()
            .take(2)
            .find(|w| !matches!(**w, "model" | "api"))
        else {
            continue;
        };
        if let Some(period) = rest
            .iter()
            .take(8)
            .find(|w| matches!(**w, "hour" | "day" | "week" | "month" | "year"))
            && !rest
                .iter()
                .take_while(|w| *w != period)
                .any(|w| w.parse::<u32>().is_ok())
        {
            result.push((i, *n, *unit, *period));
        }
    }
    result
}

// The number and unit alone cannot identify a policy. Compare the
// remaining subject words, including qualifications after the rate.
// Ambiguous legacy wording is safer left visible.
fn subject<'a>(text: &'a str, unit: &str, period: &str) -> HashSet<&'a str> {
    // A device number may itself equal a quota. Skip only rate positions.
    let quantities: HashSet<_> = rates(text).into_iter().map(|r| r.0).collect();
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .enumerate()
        .filter_map(|(i, word)| (!quantities.contains(&i)).then_some(word))
        .filter(|w| {
            !matches!(
                *w,
                "a" | "an"
                    | "the"
                    | "has"
                    | "have"
                    | "is"
                    | "was"
                    | "are"
                    | "of"
                    | "per"
                    | "limit"
                    | "allows"
                    | "receive"
                    | "original"
                    | "previous"
                    | "old"
                    | "new"
                    | "now"
                    | "supersedes"
                    | "replaces"
            )
        })
        .map(|w| w.strip_suffix('s').unwrap_or(w))
        .filter(|w| *w != unit && *w != period)
        .collect()
}

pub(super) fn suppress_old_rates(
    found: &mut Vec<(Memory, &str)>,
    named: &HashSet<String>,
    terms: &HashSet<String>,
    now: OffsetDateTime,
) {
    if found.len() < 2 {
        return;
    }
    let mut obsolete = HashSet::new();
    for (new, _) in found.iter() {
        if authority(new).0 < 3 || !current_evidence(new, now, false) {
            continue;
        }
        let body = new.content.to_lowercase();
        for marker in ["supersedes ", "replaces "] {
            let Some((intro, tail)) = body.split_once(marker) else {
                continue;
            };
            if intro.ends_with("never ") || intro.ends_with("not ") {
                continue;
            }
            let Some((retired, rest)) = tail.split_once(['.', '\n']) else {
                continue;
            };
            let next = rest.chars().take(400).collect::<String>();
            let replacements = rates(&next);
            for (_, n, unit, period) in rates(retired) {
                if !replacements
                    .iter()
                    .any(|&(_, v, u, p)| u == unit && p == period && n != v)
                {
                    continue;
                }
                let scope = subject(&body, unit, period);
                if scope.is_empty() {
                    continue;
                }
                let topic = words(&body);
                for (old, _) in found.iter() {
                    if new.namespace != old.namespace
                        || authority(old).0 >= authority(new).0
                        || observed_at(old) >= observed_at(new)
                        || named.contains(&old.id)
                        || !matches!(
                            old.kind.as_str(),
                            "observation" | "decision" | "fact" | "note"
                        )
                        || old.importance >= 5
                        || super::fact_key(old).is_some()
                    {
                        continue;
                    }
                    let text = old.content.to_lowercase();
                    if !rates(&text)
                        .iter()
                        .any(|&(_, v, u, p)| (v, u, p) == (n, unit, period))
                        || subject(&text, unit, period) != scope
                    {
                        continue;
                    }
                    let prior = words(&text);
                    if ["production", "staging", "sandbox", "development", "testnet"]
                        .iter()
                        .any(|v| topic.contains(*v) != prior.contains(*v))
                    {
                        continue;
                    }
                    if prior.intersection(&topic).any(|w| {
                        terms.contains(w)
                            && w.len() >= 4
                            && !matches!(
                                w.as_str(),
                                "limit" | "daily" | "attempts" | "each" | "both"
                            )
                    }) {
                        obsolete.insert(old.id.clone());
                    }
                }
            }
        }
    }
    found.retain(|(m, _)| !obsolete.contains(&m.id));
}
