//! Choose a verbatim passage after retrieval. No prompt text is persisted.
use super::RESUME_EXCERPT_CHARS;
use crate::{housekeeping::sensitive, models::Memory, repository::FTS_STOPWORDS};
use std::collections::HashSet;

fn term(word: &str) -> &str {
    let word = if word.len() > 3 {
        word.strip_suffix('s').unwrap_or(word)
    } else {
        word
    };
    match word {
        "allowance" | "budget" | "cap" | "quota" | "ceiling" | "headroom" | "limited" => "limit",
        "daily" => "day",
        "weekly" => "week",
        "monthly" => "month",
        _ => word,
    }
}

// Preserve decimals, filenames, version numbers and abbreviations within a word.
fn sentences(text: &str) -> impl Iterator<Item = &str> {
    let mut start = 0;
    text.match_indices(['.', '!', '?', '\n'])
        .filter(move |(i, p)| *p == "\n" || text[*i + 1..].starts_with(char::is_whitespace))
        .map(|(i, _)| i + 1)
        .chain(std::iter::once(text.len()))
        .map(move |end| {
            let s = text[start..end].trim();
            start = end;
            s
        })
        .filter(|s| !s.is_empty())
}

pub(super) fn select(m: &Memory, query: &str, fallback: &str) -> Option<String> {
    if m.content == fallback
        || m.title
            .as_deref()
            .is_some_and(|title| title.trim() == m.content.trim())
        || query.trim().is_empty()
        || ["private", "sensitive"].iter().any(|tag| {
            m.metadata.get(*tag).is_some() || m.tags.iter().any(|s| s.eq_ignore_ascii_case(tag))
        })
        || m.summary.as_deref().is_some_and(sensitive)
    {
        return None;
    }
    let lower = query.to_lowercase();
    let split = |c: char| !c.is_alphanumeric();
    let terms: HashSet<_> = lower
        .split(split)
        .filter(|w| w.len() >= 2 && !FTS_STOPWORDS.contains(w))
        .map(term)
        .take(64)
        .collect();
    let quantity = terms.contains("limit")
        || ["how many", "how often", "how much", "how long", "how far"]
            .iter()
            .any(|p| lower.contains(p));
    // On “how many reservations … before boarding”, a count of
    // reservations is more specific than a count of boarding tests.
    let requested = lower
        .split_once("how many ")
        .and_then(|(_, rest)| rest.split(split).find(|w| !w.is_empty()))
        .map(term)
        .map(|unit| HashSet::from([unit]));
    let history = ["previous", "original", "initial", "formerly", "historical"]
        .iter()
        .any(|w| terms.contains(w));
    let version = ["version", "build", "revision", "commit"]
        .iter()
        .any(|w| terms.contains(w));
    let value = crate::continuity::fact_key(m).and_then(|_| crate::continuity::fact_value(m));
    let presents_value =
        |text: &str| value.is_none_or(|v| crate::validate::contains_phrase(text, v));
    let score = |text: &str| {
        let text = text.to_lowercase();
        let hits = text
            .split(split)
            .map(term)
            .filter(|w| terms.contains(w))
            .collect::<HashSet<_>>()
            .len();
        if hits == 0 {
            return 0;
        }
        let number = quantity && text.split(split).any(|w| w.parse::<u64>().is_ok());
        let rate = number
            && crate::prompt::rate_positions(&text).next().is_some()
            && ((terms.contains("limit") && !lower.contains(" per "))
                || lower.contains("how much")
                || lower.contains("how far")
                || ["hour", "day", "week", "month", "year"]
                    .iter()
                    .any(|unit| terms.contains(unit)));
        let past = text.split(split).any(|w| {
            matches!(
                w,
                "previous" | "original" | "initial" | "formerly" | "superseded"
            )
        });
        2 * hits
            + 3 * usize::from(number)
            + 3 * usize::from(number && crate::prompt::measured_unit(&text, &terms))
            + 3 * usize::from(
                number
                    && requested
                        .as_ref()
                        .is_some_and(|unit| crate::prompt::measured_unit(&text, unit)),
            )
            + 6 * usize::from(rate)
            + usize::from(history == past)
            + 5 * usize::from(version && crate::prompt::has_revision(&text))
    };
    // A summary can intentionally omit sensitive text. Never replace it with
    // sensitive source material or let an unsafe neighbour widen the excerpt.
    let mut best = None;
    let mut high = 0;
    let lines: Vec<_> = sentences(&m.content).collect();
    for (i, &line) in lines.iter().enumerate() {
        if !presents_value(line) {
            continue;
        }
        let points = score(line).max(usize::from(value.is_some()));
        if points > high && !sensitive(line) && (i == 0 || !sensitive(lines[i - 1])) {
            high = points;
            best = Some(i);
        }
    }
    let i = best?;
    let line = lines[i];
    if m.summary.as_ref().is_some_and(|s| !s.is_empty())
        && presents_value(fallback)
        && high <= score(fallback)
    {
        return None;
    }
    let mut excerpt = line.to_owned();
    if excerpt.chars().count() > RESUME_EXCERPT_CHARS {
        // Cropping a rule could remove its condition or an exception.
        if m.kind == "constraint" {
            return None;
        }
        // Half-overlapping windows retain phrases that straddle a boundary.
        // Work in characters and trim partial words at either end.
        let width = RESUME_EXCERPT_CHARS - 2;
        let mut best = (0, String::new());
        for (i, _) in line.char_indices().step_by(width / 2) {
            let rest = &line[i..];
            let mut part = rest
                .char_indices()
                .nth(width)
                .map_or(rest, |(end, _)| &rest[..end]);
            if part.len() < rest.len() {
                part = part.rsplit_once(char::is_whitespace).map_or("", |(s, _)| s);
            }
            if i != 0 {
                part = part.split_once(char::is_whitespace).map_or("", |(_, s)| s);
            }
            if !presents_value(part) {
                continue;
            }
            let points = score(part).max(usize::from(value.is_some()));
            if points > best.0 {
                best = (points, format!("…{}…", part.trim()));
            }
        }
        return (best.0 > 0).then_some(best.1);
    }
    // Do not detach a permission from an intervening condition. Count
    // consecutive verbatim repetitions once and keep the fallback if the
    // entire rule up to the match cannot be shown safely.
    if m.kind == "constraint" {
        excerpt.clear();
        for repeated in lines[..=i].chunk_by(|a, b| a == b) {
            let part = repeated[0];
            if !excerpt.is_empty() {
                excerpt.push(' ');
            }
            if excerpt.chars().count() + part.chars().count() > RESUME_EXCERPT_CHARS
                || sensitive(part)
            {
                return None;
            }
            excerpt.push_str(part);
        }
        if let Some(lead) = m.summary.as_deref().filter(|s| !s.is_empty())
            && !excerpt.starts_with(lead)
        {
            if lead.chars().count() + 3 + excerpt.chars().count() > RESUME_EXCERPT_CHARS {
                return None;
            }
            excerpt = format!("{lead} … {excerpt}");
        }
    }
    // Keep the contiguous qualifications around the best line. Prioritise
    // following exceptions and consequences over unrelated introductory text.
    // A rule's final sentence can still restrict it, so keep all that fit.
    let following = if m.kind == "constraint" {
        lines.len()
    } else {
        3
    };
    for part in lines[i + 1..].iter().take(following) {
        if excerpt.chars().count() + 1 + part.chars().count() > RESUME_EXCERPT_CHARS
            || sensitive(part)
        {
            break;
        }
        excerpt.push(' ');
        excerpt.push_str(part);
    }
    if m.kind != "constraint"
        && let Some(before) = lines[..i].last()
        && before.chars().count() + 1 + excerpt.chars().count() <= RESUME_EXCERPT_CHARS
        && !sensitive(before)
    {
        excerpt = format!("{before} {excerpt}");
    }
    Some(excerpt)
}
