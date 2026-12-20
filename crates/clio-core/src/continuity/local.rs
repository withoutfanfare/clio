//! Client-only sources. A shared server never reads a client-supplied path.
use super::*;
use std::{fs, io::Read, path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let result = Command::new("git")
        .current_dir(dir)
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "log.showSignature=false",
        ])
        .args(args)
        .output()
        .ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8_lossy(&result.stdout).into_owned())
}

pub fn local_evidence(dir: &Path, report: &mut Report) -> Result<()> {
    if !crate::context::detect_namespace(dir).is_some_and(|c| c.namespace == report.namespace) {
        return Err(ClioError::Validation(
            "Local evidence requires the selected project checkout.".into(),
        ));
    }
    let since = report
        .since
        .as_deref()
        .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok());
    let mut entries = Vec::new();
    let root = git(dir, &["rev-parse", "--show-toplevel"])
        .ok_or_else(|| ClioError::Config("No local Git checkout.".into()))?;
    let root = Path::new(root.trim_end());
    if let Some(lines) = git(
        root,
        &[
            "log",
            "-4",
            "--no-show-signature",
            "--format=%cI%x09%h%x09%s",
        ],
    ) {
        for line in lines.lines() {
            let mut fields = line.splitn(3, '\t');
            if let (Some(at), Some(id), Some(subject)) =
                (fields.next(), fields.next(), fields.next())
                && let Ok(stamp) = OffsetDateTime::parse(at, &Rfc3339)
                && since.is_none_or(|s| stamp >= s)
            {
                entries.push(Entry {
                    id: format!("git:{id}"),
                    kind: "Local commit".into(),
                    title: snippet(subject, 120),
                    detail: format!("Revision {id}. Deployment and tests unverified."),
                    at: at.into(),
                });
            }
        }
    }
    let state = git(
        root,
        &[
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=all",
        ],
    );
    let detail = match state {
        None => "Unavailable",
        Some(s) if s.is_empty() => "Clean",
        _ => "Uncommitted changes present",
    };
    entries.push(Entry {
        id: "checkout".into(),
        title: "Local checkout".into(),
        kind: "Working tree".into(),
        detail: detail.into(),
        at: report.generated_at.clone(),
    });
    let folder = root.join(".support");
    let log = folder.join("Log.md");
    let mut has_log = false;
    if !folder.is_symlink()
        && !log.is_symlink()
        && fs::symlink_metadata(&log).is_ok_and(|m| m.is_file() && m.len() <= 1_048_576)
        && let Ok(file) = fs::File::open(&log)
    {
        let mut contents = String::new();
        if file.take(1_048_577).read_to_string(&mut contents).is_ok() && contents.len() <= 1_048_576
        {
            has_log = true;
            for line in contents
                .lines()
                .rev()
                .filter_map(|s| s.strip_prefix("- "))
                .take(20)
            {
                let Some((day, text)) = line.split_once(' ') else {
                    continue;
                };
                let Ok(at) = OffsetDateTime::parse(&format!("{day}T00:00:00Z"), &Rfc3339) else {
                    continue;
                };
                if since.is_some_and(|v| at.date() < v.date()) || sensitive(text) {
                    continue;
                }
                entries.push(Entry {
                    id: format!("log:{day}"),
                    kind: "Project log".into(),
                    title: ".support/Log.md".into(),
                    detail: snippet(text, 300),
                    at: format!("{day}T00:00:00Z"),
                });
                if entries.iter().filter(|i| i.kind == "Project log").count() == 3 {
                    break;
                }
            }
        }
    }
    if !has_log {
        entries.push(Entry {
            id: "log".into(),
            title: "Project log".into(),
            kind: "Unavailable".into(),
            detail: "No readable local .support/Log.md within the 1 MiB limit.".into(),
            at: report.generated_at.clone(),
        });
    }
    report.changes.extend(entries);
    Ok(())
}

fn generation_age(path: &Path, now: OffsetDateTime) -> Option<i64> {
    let name = path
        .file_name()?
        .to_str()?
        .strip_prefix("clio-v1-")?
        .strip_suffix(".db.age")?;
    let (time, hash) = name.split_once('-')?;
    if hash.len() != 64
        || !hash.bytes().all(|b| b.is_ascii_hexdigit())
        || !time.is_ascii()
        || time.len() < 16
        || !time.ends_with('Z')
        || !time.contains('T')
    {
        return None;
    }
    let stamp = format!(
        "{}-{}-{}T{}:{}:{}",
        &time[..4],
        &time[4..6],
        &time[6..8],
        &time[9..11],
        &time[11..13],
        &time[13..]
    );
    let age = now - OffsetDateTime::parse(&stamp, &Rfc3339).ok()?;
    Some(age.whole_seconds())
}

/// Read names, file types and ages only. A file's presence cannot prove recovery.
pub fn reliability(home: &Path, spool: Option<&Path>) -> serde_json::Value {
    let default = home.join("Library/Application Support/clio/capture-spool");
    let health = crate::capture_queue::health(spool.unwrap_or(&default));
    let capture = match (
        health["pending"].as_u64(),
        health["processing"].as_u64(),
        health["dead"].as_u64(),
    ) {
        (Some(p), Some(r), Some(d)) => {
            let age = health["oldest_pending_age_secs"]
                .as_f64()
                .map(|s| format!(" · oldest pending {:.0} min", s / 60.))
                .unwrap_or_default();
            Some(format!("{p} pending · {r} processing · {d} failed{age}"))
        }
        _ => None,
    };
    let now = OffsetDateTime::now_utc();
    let backup = fs::read_dir(home.join(".local/share/clio-recovery/generations"))
        .ok()
        .and_then(|ls| {
            ls.flatten()
                .filter(|entry| {
                    entry.file_type().is_ok_and(|f| f.is_file())
                        && entry.metadata().is_ok_and(|m| m.len() > 0)
                })
                .filter_map(|e| generation_age(&e.path(), now))
                .min()
        })
        .map(|age| {
            let state = if age < -300 {
                "Check clock"
            } else if age > 36 * 3600 {
                "Overdue"
            } else {
                "Present"
            };
            format!(
                "{state} · newest encrypted file {} h old · integrity unverified",
                age.max(0) / 3600
            )
        });
    serde_json::json!({"backup":backup,"capture":capture})
}
