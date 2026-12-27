//! Atomic file replacement helpers shared across components.

use std::io;
use std::path::Path;
#[cfg(windows)]
use std::thread;
#[cfg(windows)]
use std::time::Duration;

#[cfg(any(windows, test))]
pub(crate) fn is_retryable_rename_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::AlreadyExists
    ) || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

/// Atomically replace `dst` with `tmp`.
/// On Windows, retries transient AV/indexer sharing violations before failing.
pub fn replace_file_atomic(tmp: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        match std::fs::rename(tmp, dst) {
            Ok(()) => Ok(()),
            Err(err) => {
                let _ = std::fs::remove_file(tmp);
                Err(err)
            }
        }
    }

    #[cfg(windows)]
    {
        const BACKOFF_MS: [u64; 8] = [10, 20, 30, 50, 80, 120, 200, 300];
        let mut last_err = None;
        for (attempt, delay) in std::iter::once(0u64).chain(BACKOFF_MS).enumerate() {
            if attempt > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            match std::fs::rename(tmp, dst) {
                Ok(()) => return Ok(()),
                Err(err) if is_retryable_rename_error(&err) => {
                    last_err = Some(err);
                }
                Err(err) => {
                    let _ = std::fs::remove_file(tmp);
                    return Err(err);
                }
            }
        }
        let _ = std::fs::remove_file(tmp);
        Err(last_err.expect("at least one rename attempt ran"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("yi-agent-paths-{tag}-{}-{id}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn replace_file_atomic_replaces_existing_destination_and_removes_tmp() {
        let dir = TempDir::new("replace");
        let tmp = dir.path().join("value.tmp");
        let dst = dir.path().join("value.txt");
        std::fs::write(&tmp, b"new content").expect("write tmp");
        std::fs::write(&dst, b"old content").expect("write dst");

        replace_file_atomic(&tmp, &dst).expect("replace should succeed");

        assert_eq!(std::fs::read(&dst).expect("read dst"), b"new content");
        assert!(!tmp.exists(), "tmp must be removed after replace");
    }

    #[test]
    fn replace_file_atomic_missing_tmp_returns_not_found() {
        let dir = TempDir::new("missing");
        let tmp = dir.path().join("does-not-exist.tmp");
        let dst = dir.path().join("value.txt");

        let err = replace_file_atomic(&tmp, &dst).expect_err("missing tmp must error");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn is_retryable_rename_error_matches_kinds_and_win32_codes() {
        assert!(is_retryable_rename_error(&io::Error::new(
            io::ErrorKind::PermissionDenied,
            "denied"
        )));
        assert!(is_retryable_rename_error(&io::Error::new(
            io::ErrorKind::AlreadyExists,
            "exists"
        )));
        assert!(is_retryable_rename_error(&io::Error::from_raw_os_error(32)));
        assert!(is_retryable_rename_error(&io::Error::from_raw_os_error(5)));
        assert!(!is_retryable_rename_error(&io::Error::new(
            io::ErrorKind::NotFound,
            "missing"
        )));
    }

    #[test]
    fn lock_violation_33_is_retryable() {
        let err = io::Error::from_raw_os_error(33);
        assert!(is_retryable_rename_error(&err));
    }
}
