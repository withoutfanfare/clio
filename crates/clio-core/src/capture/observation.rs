//! Optional evidence supplied by a distiller. An extractor cannot promote
//! its own report to the authority of a live check or a user decision.
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use crate::{error::Result, housekeeping::sensitive};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Observation {
    pub fact_key: String,
    pub value: String,
    pub evidence: String,
    // Null means an undated report. Omitting the field entirely
    // would let older clients mistake the write time for an observation.
    pub observed_at: Option<String>,
}

impl Observation {
    pub(crate) fn read(item: &Value, content: &str) -> Option<Self> {
        Self::checked(
            item["fact_key"].as_str()?.trim(),
            item["value"].as_str()?.trim(),
            item["evidence"].as_str()?,
            match &item["observed_at"] {
                Value::Null => None,
                at => Some(at.as_str()?.trim()),
            },
            content,
        )
    }

    pub(crate) fn valid_key(key: &str) -> bool {
        key.len() <= 160
            && key.contains('.')
            && key.split('.').all(|part| {
                part.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                    && part.bytes().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_')
                    })
            })
            && !sensitive(key)
    }

    pub(crate) fn checked(
        key: &str,
        value: &str,
        evidence: &str,
        observed_at: Option<&str>,
        content: &str,
    ) -> Option<Self> {
        let observed_at = match observed_at {
            Some(raw) => {
                let at = OffsetDateTime::parse(raw, &Rfc3339).ok()?;
                if at > OffsetDateTime::now_utc() {
                    return None;
                }
                Some(at.to_offset(UtcOffset::UTC).format(&Rfc3339).ok()?)
            }
            None if matches!(evidence, "session" | "inference") => None,
            None => return None,
        };
        if !Self::valid_key(key)
            || value.is_empty()
            || value.chars().count() > 160
            || value.chars().any(char::is_control)
            || !crate::validate::contains_phrase(content, value)
            || sensitive(content)
        {
            return None;
        }
        let evidence = match evidence {
            "observation" => "observation",
            "session" => "session",
            "inference" => "inference",
            _ => return None,
        };
        Some(Self {
            fact_key: key.into(),
            value: value.into(),
            evidence: evidence.into(),
            observed_at,
        })
    }
}

pub(crate) enum State {
    Current,
    Archived,
    Superseded,
}

/// A return to an earlier value can have identical prose. Use the same
/// identity for a replay, an archived twin and a superseded claim.
pub(crate) fn duplicate(
    conn: &Connection,
    namespace: &str,
    content: &str,
    reading: Option<&Observation>,
    state: State,
) -> Result<Option<String>> {
    let Some(reading) = reading else {
        let find = match state {
            State::Current => crate::repository::find_content_duplicate,
            State::Archived => crate::repository::find_archived_duplicate,
            State::Superseded => crate::repository::find_superseded_duplicate,
        };
        return find(conn, namespace, content);
    };
    let filter = match state {
        State::Current => format!("archived_at IS NULL {}", crate::knowledge::CURRENT_SQL),
        State::Archived => "archived_at IS NOT NULL".into(),
        State::Superseded => "EXISTS (SELECT 1 FROM memory_links s WHERE s.to_memory_id=m.id
            AND s.relationship='supersedes')"
            .into(),
    };
    // Checkpoint and distillation receipts already identify exact retries.
    // Without a date, only a consecutive sighting can reuse the last value.
    let latest = if matches!(state, State::Current) && reading.observed_at.is_none() {
        "ORDER BY created_at DESC,id DESC LIMIT 1"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id FROM (
            SELECT id, created_at, metadata_json FROM memories m WHERE namespace=?1 AND {filter}
            AND json_valid(metadata_json)
            AND json_extract(metadata_json,'$.fact_key')=?2
            {latest}
         ) WHERE json_extract(metadata_json,'$.value')=?3
         AND json_extract(metadata_json,'$.observed_at') IS ?4
         AND json_extract(metadata_json,'$.evidence')=?5
         ORDER BY created_at,id LIMIT 1"
    );
    let matched = conn
        .query_row(
            &sql,
            params![
                namespace,
                reading.fact_key,
                reading.value,
                reading.observed_at,
                reading.evidence
            ],
            |row| row.get(0),
        )
        .optional()?;
    if matched.is_some() || matches!(state, State::Current) {
        return Ok(matched);
    }
    // An archive or supersession made before structured capture still applies.
    // A different dated reading of the same value has its own identity.
    Ok(conn.query_row(
        &format!("SELECT id FROM memories m
         WHERE namespace=?1 AND length(content)=length(?2) AND content=?2
         AND {filter}
         AND CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json,'$.fact_key') END IS NULL
         ORDER BY created_at,id LIMIT 1"),
        params![namespace, content],
        |row| row.get(0),
    ).optional()?)
}
