//! 原子文件替换与跨进程文件锁。
//!
//! 桌面壳写盘的三处（`preferences.json`、`remote.json`、`window-state.json`）都必须
//! 先写唯一临时名、再原子替换：进程被杀在写了一半的位置时，读者只会看到旧文件或
//! 新文件。Windows 上杀软 / 索引器可能短暂占用目标文件，`rename` 会瞬时返回
//! `PermissionDenied` / `AlreadyExists`（Win32 5 / 32 / 33），必须退避重试。
//!
//! 退避表与 [`yi_agent_paths::fs_atomic`] 一致（8 步 10→300 ms），两处必须一起改：
//! 全仓的原子替换语义只有这一份规则。

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(windows)]
use std::thread;
#[cfg(windows)]
use std::time::Duration;

/// Windows 瞬时共享冲突的退避表（毫秒）。与 `yi-agent-paths::fs_atomic` 逐项相同。
#[cfg(windows)]
const BACKOFF_MS: [u64; 8] = [10, 20, 30, 50, 80, 120, 200, 300];

/// Win32 `ERROR_ACCESS_DENIED` (5) / `ERROR_SHARING_VIOLATION` (32) /
/// `ERROR_LOCK_VIOLATION` (33)。
#[cfg(any(windows, test))]
fn is_retryable_rename_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::AlreadyExists
    ) || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

/// Atomically replace `dst` with `tmp`.
///
/// On Windows, retries transient AV/indexer sharing violations before failing.
/// On failure the temporary file is removed so no `.tmp` litter survives.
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

/// 一个跨进程排他锁的持有者；drop 时关闭句柄、内核释放锁。
///
/// 锁文件本身永不删除：删掉会让另一个仍持有旧 inode 锁的进程与新建同名文件的
/// 第三个进程各自以为自己持锁。
pub struct ExclusiveLock {
    _file: File,
}

/// 阻塞式获取跨进程排他锁（`flock` / `LockFileEx`），被信号打断则重试。
///
/// 临界区只覆盖「读-改-写 + 原子替换」，极短，因此不做非阻塞重试。
pub fn acquire_exclusive_lock(lock_path: &Path) -> io::Result<ExclusiveLock> {
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // 锁文件只用来加锁，内容永不读写；显式 `truncate(false)` 说明不截断是有意的。
    let file = File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)?;
    loop {
        match file.lock() {
            Ok(()) => return Ok(ExclusiveLock { _file: file }),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 唯一临时路径：同目录、同扩展 `.tmp`，并发写者不会共享它。
fn unique_temp_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    path.with_file_name(format!(
        "{file_name}.{}.{}.tmp",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

/// 写 `contents` 到 `path`：唯一临时文件 + 原子替换。父目录不存在时自动创建。
pub fn write_file_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = unique_temp_path(path);
    if let Err(err) = std::fs::write(&tmp, contents) {
        // Do not leave a partial `.tmp` behind if the write failed midway.
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    replace_file_atomic(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_file_atomic_replaces_existing_destination_and_removes_tmp() {
        let dir = tempfile::TempDir::new().unwrap();
        let tmp = dir.path().join("value.tmp");
        let dst = dir.path().join("value.txt");
        std::fs::write(&tmp, b"new content").unwrap();
        std::fs::write(&dst, b"old content").unwrap();

        replace_file_atomic(&tmp, &dst).expect("replace should succeed");

        assert_eq!(std::fs::read(&dst).unwrap(), b"new content");
        assert!(!tmp.exists(), "tmp must be removed after replace");
    }

    #[test]
    fn replace_file_atomic_missing_tmp_returns_not_found() {
        let dir = tempfile::TempDir::new().unwrap();
        let tmp = dir.path().join("does-not-exist.tmp");
        let dst = dir.path().join("value.txt");

        let err = replace_file_atomic(&tmp, &dst).expect_err("missing tmp must error");
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn is_retryable_rename_error_matches_kinds_and_win32_codes() {
        assert!(is_retryable_rename_error(&io::Error::new(
            io::ErrorKind::PermissionDenied,
            "denied",
        )));
        assert!(is_retryable_rename_error(&io::Error::new(
            io::ErrorKind::AlreadyExists,
            "exists",
        )));
        assert!(is_retryable_rename_error(&io::Error::from_raw_os_error(32)));
        assert!(is_retryable_rename_error(&io::Error::from_raw_os_error(5)));
        assert!(!is_retryable_rename_error(&io::Error::new(
            io::ErrorKind::NotFound,
            "missing",
        )));
    }

    #[test]
    fn lock_violation_33_is_retryable() {
        let err = io::Error::from_raw_os_error(33);
        assert!(is_retryable_rename_error(&err));
    }

    #[test]
    fn write_file_atomic_writes_and_leaves_no_temp_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("nested").join("state.json");
        write_file_atomic(&path, b"{\"ok\":true}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"ok\":true}");
        check_no_temp_files(dir.path());
    }

    #[test]
    fn acquire_exclusive_lock_creates_the_lock_file_and_releases_on_drop() {
        let dir = tempfile::TempDir::new().unwrap();
        let lock_path = dir.path().join(".preferences.json.lock");

        let guard = acquire_exclusive_lock(&lock_path).expect("lock must be acquirable");
        assert!(lock_path.is_file(), "lock file must be created");
        drop(guard);

        // 释放后可再次获取（同进程内同一路径的新句柄）。
        acquire_exclusive_lock(&lock_path).expect("lock must be re-acquirable after drop");
    }

    fn check_no_temp_files(dir: &Path) {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(current) = stack.pop() {
            for entry in std::fs::read_dir(&current).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    assert!(!name.ends_with(".tmp"), "temp file leaked: {path:?}");
                }
            }
        }
    }
}
