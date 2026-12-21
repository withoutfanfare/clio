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
    pub observed_at: String,
}

impl Observation {
    pub(super) fn read(item: &Value, content: &str) -> Option<Self> {
        Self::checked(
            item["fact_key"].as_str()?.trim(),
            item["value"].as_str()?.trim(),
            item["evidence"].as_str()?,
            item["observed_at"].as_str()?.trim(),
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
        observed_at: &str,
        content: &str,
    ) -> Option<Self> {
        let at = OffsetDateTime::parse(observed_at, &Rfc3339).ok()?;
        if !Self::valid_key(key)
            || value.is_empty()
            || value.chars().count() > 160
            || value.chars().any(char::is_control)
            || !crate::validate::contains_phrase(content, value)
            || sensitive(content)
            || at > OffsetDateTime::now_utc()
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
            observed_at: at.to_offset(UtcOffset::UTC).format(&Rfc3339).ok()?,
        })
    }
}

/// A fresh reading, a return to an earlier value, and a reading from another
/// device can all have identical prose. Replays of one reading cost no slot.
pub(super) fn same_reading(
    conn: &Connection,
    namespace: &str,
    reading: &Observation,
) -> Result<Option<String>> {
    let sql = format!(
        "SELECT id FROM memories m WHERE namespace=?1 AND archived_at IS NULL {}
         AND json_valid(metadata_json)
         AND json_extract(metadata_json,'$.fact_key')=?2
         AND json_extract(metadata_json,'$.value')=?3
         AND json_extract(metadata_json,'$.observed_at')=?4
         AND json_extract(metadata_json,'$.evidence')=?5
         ORDER BY created_at,id LIMIT 1",
        crate::knowledge::CURRENT_SQL
    );
    Ok(conn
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
        .optional()?)
}
