use crate::CommandError;
use clio_core::housekeeping::Report;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

const MAX_REPORT_BYTES: u64 = 16 * 1024 * 1024;

/// Only read the last preview generated on this Mac. Never open the memory store.
#[tauri::command]
pub async fn cmd_memory_health() -> Result<Option<Report>, CommandError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| CommandError::Config("Cannot locate the home folder.".into()))?;
    let path = home.join("Library/Application Support/Clio/Housekeeping/latest.json");
    tauri::async_runtime::spawn_blocking(move || read_preview(&path))
        .await
        .map_err(|_| CommandError::Core("Could not load the memory health preview.".into()))?
}

fn read_preview(path: &Path) -> Result<Option<Report>, CommandError> {
    let inaccessible =
        || CommandError::Core("Cannot read the local preview. Check its permissions.".into());
    let mut options = File::options();
    options.read(true);
    // A replaced path must not redirect the read or block on a pipe.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    if path.is_symlink() {
        return Err(inaccessible());
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        _ => return Err(inaccessible()),
    };
    let metadata = file.metadata().map_err(|_| inaccessible())?;
    if !metadata.is_file() {
        return Err(inaccessible());
    }
    let too_large = || CommandError::Core("The memory health preview exceeds 16 MiB.".into());
    if metadata.len() > MAX_REPORT_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(MAX_REPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| inaccessible())?;
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return Err(too_large());
    }
    serde_json::from_slice::<Report>(&bytes)
        .map(Some)
        .map_err(|_| {
            CommandError::Core(
                "Invalid memory health report. Generate a fresh preview on this Mac.".into(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    #[test]
    fn rejects_a_pipe_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("latest.json");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read_preview(&path).is_err());
        });
        assert!(rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap());
    }

    #[test]
    fn reads_an_existing_report_without_following_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("latest.json");
        let report = br#"{"generated_at":"2026-12-19T10:15:00Z","cadence":"weekly",
            "scanned":17,"namespaces":3,"warnings":[],"findings":[]}"#;
        fs::write(&path, report).unwrap();
        assert_eq!(read_preview(&path).unwrap().unwrap().scanned, 17);
        assert_eq!(fs::read(&path).unwrap(), report);
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(read_preview(&link).is_err());
        }
    }

    #[test]
    fn missing_is_distinct_from_invalid_or_oversized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("latest.json");
        assert!(read_preview(&path).unwrap().is_none());
        assert!(read_preview(dir.path()).is_err());
        fs::write(&path, r#"{"secret":"private data"}"#).unwrap();
        assert!(matches!(read_preview(&path), Err(e) if !e.to_string().contains("private data")));
        File::create(&path)
            .unwrap()
            .set_len(MAX_REPORT_BYTES + 1)
            .unwrap();
        assert!(matches!(read_preview(&path), Err(e) if e.to_string().contains("16 MiB")));
    }
}
