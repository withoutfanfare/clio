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
    tauri::async_runtime::spawn_blocking(move || read_preview(&home))
        .await
        .map_err(|_| CommandError::Core("Could not load the memory health preview.".into()))?
}

#[cfg(unix)]
fn open_preview(home: &Path) -> std::io::Result<File> {
    use std::ffi::CStr;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::OpenOptionsExt;

    fn child(parent: &File, name: &CStr, flags: libc::c_int) -> std::io::Result<File> {
        // SAFETY: the descriptor and nul-terminated basename stay alive through openat.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | flags,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: this is a newly opened file descriptor with no other owner.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    // Reading a known file needs directory traversal, not permission to list names.
    #[cfg(target_os = "macos")]
    const DIRECTORY: libc::c_int = libc::O_SEARCH;
    #[cfg(target_os = "linux")]
    const DIRECTORY: libc::c_int = libc::O_PATH | libc::O_DIRECTORY;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    const DIRECTORY: libc::c_int = libc::O_DIRECTORY;

    // Pin each directory below home separately. O_NOFOLLOW checks only the final component.
    let base = File::options()
        .read(true)
        .custom_flags(DIRECTORY)
        .open(home)?;
    let library = child(&base, c"Library", DIRECTORY)?;
    let support = child(&library, c"Application Support", DIRECTORY)?;
    let clio = child(&support, c"Clio", DIRECTORY)?;
    let reports = child(&clio, c"Housekeeping", DIRECTORY)?;
    child(&reports, c"latest.json", libc::O_NONBLOCK)
}

#[cfg(not(unix))]
fn open_preview(home: &Path) -> std::io::Result<File> {
    let mut path = home.to_path_buf();
    for name in [
        "Library",
        "Application Support",
        "Clio",
        "Housekeeping",
        "latest.json",
    ] {
        path.push(name);
        if path.is_symlink() {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    File::open(path)
}

fn read_preview(home: &Path) -> Result<Option<Report>, CommandError> {
    let inaccessible =
        || CommandError::Core("Cannot read the local preview. Check its permissions.".into());
    let file = match open_preview(home) {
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

    fn report_file(base: &Path) -> PathBuf {
        let dir = base.join("Library/Application Support/Clio/Housekeeping");
        fs::create_dir_all(&dir).unwrap();
        dir.join("latest.json")
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_pipe_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = report_file(dir.path());
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read_preview(dir.path()).is_err());
        });
        assert!(rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap());
    }

    #[test]
    fn reads_an_existing_report_without_following_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let path = report_file(dir.path());
        let report = br#"{"generated_at":"2026-12-19T10:15:00Z","cadence":"weekly",
            "scanned":17,"namespaces":3,"warnings":[],"findings":[]}"#;
        fs::write(&path, report).unwrap();
        assert_eq!(read_preview(dir.path()).unwrap().unwrap().scanned, 17);
        assert_eq!(fs::read(&path).unwrap(), report);
        #[cfg(unix)]
        {
            for relative in [
                "Library",
                "Library/Application Support",
                "Library/Application Support/Clio",
                "Library/Application Support/Clio/Housekeeping",
                "Library/Application Support/Clio/Housekeeping/latest.json",
            ] {
                let other = tempfile::tempdir().unwrap();
                let link = other.path().join(relative);
                fs::create_dir_all(link.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(dir.path().join(relative), &link).unwrap();
                assert!(read_preview(other.path()).is_err(), "{relative}");
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_traversable_directory_does_not_need_to_be_listable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = report_file(dir.path());
        let clio = dir.path().join("Library/Application Support/Clio");
        fs::write(
            &path,
            br#"{"generated_at":"2026-12-19T10:15:00Z","cadence":"weekly",
            "scanned":7,"namespaces":1,"warnings":[],"findings":[]}"#,
        )
        .unwrap();
        let permissions = fs::metadata(&clio).unwrap().permissions();
        fs::set_permissions(&clio, fs::Permissions::from_mode(0o100)).unwrap();
        let result = read_preview(dir.path());
        fs::set_permissions(&clio, permissions).unwrap();
        assert_eq!(result.unwrap().unwrap().scanned, 7);
    }

    #[test]
    fn missing_is_distinct_from_invalid_or_oversized() {
        let dir = tempfile::tempdir().unwrap();
        let path = report_file(dir.path());
        assert!(read_preview(dir.path()).unwrap().is_none());
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(report_file(directory.path())).unwrap();
        assert!(read_preview(directory.path()).is_err());
        fs::write(&path, r#"{"secret":"private data"}"#).unwrap();
        assert!(
            matches!(read_preview(dir.path()), Err(e) if !e.to_string().contains("private data"))
        );
        File::create(&path)
            .unwrap()
            .set_len(MAX_REPORT_BYTES + 1)
            .unwrap();
        assert!(matches!(read_preview(dir.path()), Err(e) if e.to_string().contains("16 MiB")));
    }
}
