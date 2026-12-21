//! Opt-in examples live in the desktop application's private data folder.
//! No session transcript, generated context or expected answer enters the event log.
use super::{Check, ClioError, Result, new_id};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::{fs, io::Write, path::Path};

#[derive(Debug, Serialize, Deserialize)]
pub struct Saved {
    pub id: String,
    pub check: Check,
}

pub(super) fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|u| u.to_string() == id && !u.is_nil())
}

fn io_error(_: std::io::Error) -> ClioError {
    ClioError::Storage("Private recall checks are unavailable on this device.".into())
}

fn directory(root: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(root).map_err(io_error)?;
    let info = root.symlink_metadata().map_err(io_error)?;
    if !info.is_dir() {
        return Err(ClioError::Config("Expected a private folder.".into()));
    }
    #[cfg(unix)]
    if info.permissions().mode() & 0o077 != 0 {
        return Err(ClioError::Config(
            "Recall checks require an owner-only folder.".into(),
        ));
    }
    Ok(())
}

fn read(root: &Path, id: &str) -> Result<Saved> {
    if !valid_id(id) {
        return Err(ClioError::Validation("Invalid check identifier.".into()));
    }
    let path = root.join(format!("{id}.json"));
    let info = path.symlink_metadata().map_err(io_error)?;
    if !info.is_file() || info.len() > 8192 {
        return Err(ClioError::Config("Invalid check file.".into()));
    }
    let check: Check = serde_json::from_slice(&fs::read(path).map_err(io_error)?)
        .map_err(|_| ClioError::Storage("Unreadable private check.".into()))?;
    check.validate()?;
    Ok(Saved {
        id: id.to_string(),
        check,
    })
}

pub fn list(root: &Path, namespace: &str) -> Result<Vec<Saved>> {
    directory(root)?;
    let mut rows = Vec::new();
    for file in fs::read_dir(root).map_err(io_error)? {
        let path = file.map_err(io_error)?.path();
        if path.extension().is_some_and(|s| s == "json")
            && let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|id| valid_id(id))
        {
            let row = read(root, id)?;
            if row.check.namespace == namespace {
                rows.push(row);
            }
        }
    }
    rows.sort_by(|a, b| b.id.cmp(&a.id));
    Ok(rows)
}

pub fn save(root: &Path, mut check: Check) -> Result<Saved> {
    check.validate()?;
    check.question = check.question.trim().into();
    check.expected = check.expected.trim().into();
    for saved in list(root, &check.namespace)? {
        if saved.check.question == check.question && saved.check.expected == check.expected {
            return Ok(saved);
        }
    }
    let id = new_id();
    let tmp = root.join(format!("{id}.tmp"));
    let data = serde_json::to_vec(&check)?;
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&tmp).map_err(io_error)?;
    let saved = file
        .write_all(&data)
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            drop(file);
            fs::rename(&tmp, root.join(format!("{id}.json")))
        });
    if let Err(e) = saved {
        let _ = fs::remove_file(&tmp);
        return Err(io_error(e));
    }
    Ok(Saved { id, check })
}

pub fn remove(root: &Path, namespace: &str, id: &str) -> Result<()> {
    directory(root)?;
    let saved = read(root, id)?;
    if saved.check.namespace != namespace {
        return Err(ClioError::Conflict(
            "This check belongs to another workspace.".into(),
        ));
    }
    fs::remove_file(root.join(format!("{id}.json"))).map_err(io_error)
}
