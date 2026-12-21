//! Opt-in examples live in the desktop application's private data folder.
//! No session transcript, generated context or expected answer enters the event log.
use super::{Check, ClioError, Result, new_id};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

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

// Hold the directory lock through duplicate detection and publication.
// It also keeps removal from racing a reader between listing and opening.
#[cfg(unix)]
fn lock(root: &Path) -> Result<fs::File> {
    use std::os::fd::AsRawFd;
    directory(root)?;
    let dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)
        .map_err(io_error)?;
    // SAFETY: dir owns this descriptor and releases the lock on close.
    if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    Ok(dir)
}

#[cfg(not(unix))]
fn lock(root: &Path) -> Result<std::sync::MutexGuard<'static, ()>> {
    static WRITERS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    directory(root)?;
    Ok(WRITERS.lock().unwrap_or_else(|e| e.into_inner()))
}

fn read(root: &Path, id: &str) -> Result<Option<Saved>> {
    if !valid_id(id) {
        return Err(ClioError::Validation("Invalid check identifier.".into()));
    }
    let path = root.join(format!("{id}.json"));
    let info = path.symlink_metadata().map_err(io_error)?;
    if !info.is_file() {
        return Err(ClioError::Config("Invalid check file.".into()));
    }
    // Keep malformed or obsolete examples untouched. Permission errors
    // and unsafe paths still stop the operation.
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut data = Vec::new();
    options
        .open(path)
        .map_err(io_error)?
        .take(8193)
        .read_to_end(&mut data)
        .map_err(io_error)?;
    if data.len() > 8192 {
        return Ok(None);
    }
    Ok(serde_json::from_slice::<Check>(&data)
        .ok()
        .filter(|check| check.validate().is_ok())
        .map(|check| Saved {
            id: id.to_string(),
            check,
        }))
}

pub fn list(root: &Path, namespace: &str) -> Result<Vec<Saved>> {
    let _lock = lock(root)?;
    list_locked(root, namespace)
}

fn list_locked(root: &Path, namespace: &str) -> Result<Vec<Saved>> {
    let mut rows = Vec::new();
    for file in fs::read_dir(root).map_err(io_error)? {
        let path = file.map_err(io_error)?.path();
        if path.extension().is_some_and(|s| s == "json")
            && let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|id| valid_id(id))
            && let Some(row) = read(root, id)?
            && row.check.namespace == namespace
        {
            rows.push(row);
        }
    }
    rows.sort_by(|a, b| b.id.cmp(&a.id));
    Ok(rows)
}

pub fn save(root: &Path, mut check: Check) -> Result<Saved> {
    check.validate()?;
    check.question = check.question.trim().into();
    check.expected = check.expected.trim().into();
    let _lock = lock(root)?;
    for saved in list_locked(root, &check.namespace)? {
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
    let _lock = lock(root)?;
    let saved =
        read(root, id)?.ok_or_else(|| ClioError::Storage("Unreadable private check.".into()))?;
    if saved.check.namespace != namespace {
        return Err(ClioError::Conflict(
            "This check belongs to another workspace.".into(),
        ));
    }
    fs::remove_file(root.join(format!("{id}.json"))).map_err(io_error)
}
