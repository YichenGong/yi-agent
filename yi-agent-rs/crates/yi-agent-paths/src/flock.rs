//! 跨进程建议性文件锁原语（基于 std `File::lock`，Unix 走 `flock`，Windows 走
//! `LockFileEx`）。
//!
//! 全工作区**唯一**允许调用文件锁原语的模块。所有领域锁（`board.lock`、
//! `operations.lock`、`plugin.lock`、`merge.lock`、`leases/slot-*.lock`、
//! `activity/*.activity`、`app-server.lock`、`.<filename>.lock`）都通过本模块
//! 获取与释放，以统一保证四条硬不变量：
//!
//! 1. 自动创建父目录，并以 `.create(true).read(true).write(true).truncate(false)` 打开；
//! 2. 所有锁系统调用遇到 `EINTR` 自动循环重试；
//! 3. `Drop` 关闭底层文件句柄即释放锁（包括进程崩溃或 `kill -9`）；
//! 4. **永不 unlink 锁文件**（删文件会导致旧 inode 与新 inode 同时被两个进程持有）。

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 独占/共享文件锁句柄。关闭内部 `_file` 即释放锁，永不删除锁文件。
#[derive(Debug)]
pub struct FileLock {
    _file: File,
    path: PathBuf,
}

impl FileLock {
    /// 锁文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// 非阻塞尝试获取文件锁的结果。
#[derive(Debug)]
pub enum TryLockOutcome {
    Acquired(FileLock),
    Contended,
}

/// 阻塞获取独占锁。遇到 `EINTR` 自动重试。
pub fn lock_blocking(path: &Path) -> io::Result<FileLock> {
    let file = open_lock_file(path)?;
    lock_retry(&file)?;
    Ok(FileLock {
        _file: file,
        path: path.to_path_buf(),
    })
}

/// 非阻塞尝试获取独占锁。
///
/// 明确区分三类结果：拿到锁（`Acquired`）、被其他持锁者占用（`Contended`）、
/// 以及真实 I/O 或系统调用错误（`Err`）。遇到 `EINTR` 自动重试。
pub fn try_lock(path: &Path) -> io::Result<TryLockOutcome> {
    let file = open_lock_file(path)?;
    match try_lock_retry(&file)? {
        true => Ok(TryLockOutcome::Acquired(FileLock {
            _file: file,
            path: path.to_path_buf(),
        })),
        false => Ok(TryLockOutcome::Contended),
    }
}

/// 在 `budget` 时限内以 `poll_interval` 步长轮询 `try_lock`。
///
/// `budget == Duration::ZERO` 时仅尝试一次。遇到非 `Contended` 的真实 I/O
/// 错误立即返回 `Err`。
pub fn try_lock_within(
    path: &Path,
    budget: Duration,
    poll_interval: Duration,
) -> io::Result<TryLockOutcome> {
    let step = if poll_interval.is_zero() {
        Duration::from_millis(1)
    } else {
        poll_interval
    };
    let deadline = Instant::now() + budget;
    loop {
        match try_lock(path)? {
            TryLockOutcome::Acquired(lock) => return Ok(TryLockOutcome::Acquired(lock)),
            TryLockOutcome::Contended => {
                let now = Instant::now();
                if now >= deadline {
                    return Ok(TryLockOutcome::Contended);
                }
                std::thread::sleep((deadline - now).min(step));
            }
        }
    }
}

/// 阻塞获取共享锁。遇到 `EINTR` 自动重试。
pub fn acquire_shared(path: &Path) -> io::Result<FileLock> {
    let file = open_lock_file(path)?;
    loop {
        match file.lock_shared() {
            Ok(()) => {
                return Ok(FileLock {
                    _file: file,
                    path: path.to_path_buf(),
                });
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

/// 非阻塞探测 `path` 上是否已有其他句柄持锁。文件不存在时直接返回 `Ok(false)`，
/// 不产生磁盘副作用（不创建文件）。
///
/// 试锁成功说明当前无持有者：立即 `unlock()`（带 `EINTR` 重试）并返回 `Ok(false)`。
/// `TryLockError::WouldBlock` 说明正被占用：返回 `Ok(true)`。
pub fn is_exclusive_held(path: &Path) -> io::Result<bool> {
    let file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match try_lock_retry(&file)? {
        true => {
            unlock_retry(&file);
            Ok(false)
        }
        false => Ok(true),
    }
}

/// 非破坏性探活：不创建新文件，仅打开已存在路径做非阻塞独占试锁。
///
/// - 试锁成功说明当前无持有者：立即 `unlock()`（带 `EINTR` 重试）并返回 `Ok(false)`。
/// - `TryLockError::WouldBlock` 说明正被占用：返回 `Ok(true)`。
/// - 其他打开或系统调用错误（含 `NotFound`）原样返回 `Err`，由调用方按策略处理。
pub fn probe_contended(path: &Path) -> io::Result<bool> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    match try_lock_retry(&file)? {
        true => {
            unlock_retry(&file);
            Ok(false)
        }
        false => Ok(true),
    }
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
}

/// 阻塞独占锁，`EINTR` 重试。
fn lock_retry(file: &File) -> io::Result<()> {
    loop {
        match file.lock() {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

/// 非阻塞独占锁：`Ok(true)` 已拿到、`Ok(false)` 被占用、`Err` 真故障。
fn try_lock_retry(file: &File) -> io::Result<bool> {
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Interrupted => {
                continue;
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// 释放锁，`EINTR` 重试；失败只影响探活残余状态，由调用方忽略。
fn unlock_retry(file: &File) {
    loop {
        match file.unlock() {
            Ok(()) => return,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};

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

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exclusive_lock_blocks_second_holder_and_releases_on_drop() {
        let dir = TempDir::new("flock-exclusive");
        let lock_path = dir.path().join("app-server.lock");

        assert!(!is_exclusive_held(&lock_path).unwrap());

        let first = match try_lock(&lock_path).unwrap() {
            TryLockOutcome::Acquired(lock) => lock,
            TryLockOutcome::Contended => panic!("first acquire must succeed"),
        };
        assert!(is_exclusive_held(&lock_path).unwrap());
        assert!(matches!(
            try_lock(&lock_path).unwrap(),
            TryLockOutcome::Contended
        ));

        drop(first);
        assert!(!is_exclusive_held(&lock_path).unwrap());
        assert!(matches!(
            try_lock(&lock_path).unwrap(),
            TryLockOutcome::Acquired(_)
        ));
    }

    #[test]
    fn shared_leases_block_exclusive_until_last_holder_drops() {
        let dir = TempDir::new("flock-shared");
        let lease_path = dir.path().join("tui-kanban.lease");

        let lease_1 = acquire_shared(&lease_path).unwrap();
        let lease_2 = acquire_shared(&lease_path).unwrap();
        assert!(matches!(
            try_lock(&lease_path).unwrap(),
            TryLockOutcome::Contended
        ));

        drop(lease_1);
        assert!(
            matches!(try_lock(&lease_path).unwrap(), TryLockOutcome::Contended),
            "one shared lease still held"
        );

        drop(lease_2);
        assert!(
            matches!(try_lock(&lease_path).unwrap(), TryLockOutcome::Acquired(_)),
            "all shared leases released"
        );
    }

    #[test]
    fn is_exclusive_held_returns_false_when_lock_file_missing() {
        let dir = TempDir::new("flock-missing");
        let missing = dir
            .path()
            .join("nonexistent-subdir")
            .join("app-server.lock");
        assert!(!is_exclusive_held(&missing).unwrap());
        assert!(!missing.exists(), "probing must not create missing files");
    }

    #[test]
    fn lock_blocking_creates_parent_and_serializes_threads() {
        let dir = TempDir::new("flock-blocking");
        let path = dir.path().join("nested/sub/board.lock");
        let first = lock_blocking(&path).unwrap();
        assert_eq!(first.path(), path.as_path());

        let started = Arc::new(Barrier::new(2));
        let acquired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let path_clone = path.clone();
        let started_clone = Arc::clone(&started);
        let acquired_clone = Arc::clone(&acquired);

        let handle = std::thread::spawn(move || {
            started_clone.wait();
            let _second = lock_blocking(&path_clone).unwrap();
            acquired_clone.store(true, Ordering::SeqCst);
        });

        started.wait();
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            !acquired.load(Ordering::SeqCst),
            "second thread must wait while first holds the blocking lock"
        );
        drop(first);
        handle.join().unwrap();
        assert!(acquired.load(Ordering::SeqCst));
        assert!(path.exists(), "lock file must never be unlinked on drop");
    }

    #[test]
    fn try_lock_distinguishes_acquired_and_contended() {
        let dir = TempDir::new("flock-try");
        let path = dir.path().join("slot-0.lock");

        let guard = match try_lock(&path).unwrap() {
            TryLockOutcome::Acquired(lock) => lock,
            TryLockOutcome::Contended => panic!("expected first acquire to succeed"),
        };
        assert!(matches!(
            try_lock(&path).unwrap(),
            TryLockOutcome::Contended
        ));
        drop(guard);
        assert!(path.exists(), "lock file must remain after drop");
        assert!(matches!(
            try_lock(&path).unwrap(),
            TryLockOutcome::Acquired(_)
        ));
    }

    #[test]
    fn try_lock_within_waits_for_release_and_times_out_when_busy() {
        let dir = TempDir::new("flock-within");
        let path = dir.path().join("plugin.lock");
        let guard = match try_lock(&path).unwrap() {
            TryLockOutcome::Acquired(lock) => lock,
            TryLockOutcome::Contended => panic!("initial lock must succeed"),
        };

        // Zero budget tries once and returns Contended immediately.
        assert!(matches!(
            try_lock_within(&path, Duration::ZERO, Duration::from_millis(10)).unwrap(),
            TryLockOutcome::Contended
        ));

        // Non-zero budget times out while still held.
        assert!(matches!(
            try_lock_within(&path, Duration::from_millis(40), Duration::from_millis(10)).unwrap(),
            TryLockOutcome::Contended
        ));

        // Releasing within the budget succeeds.
        let path_clone = path.clone();
        let waiter = std::thread::spawn(move || {
            try_lock_within(
                &path_clone,
                Duration::from_millis(500),
                Duration::from_millis(10),
            )
            .unwrap()
        });
        std::thread::sleep(Duration::from_millis(40));
        drop(guard);
        assert!(matches!(
            waiter.join().unwrap(),
            TryLockOutcome::Acquired(_)
        ));
    }

    #[test]
    fn probe_contended_reports_liveness_without_creating_missing_file() {
        let dir = TempDir::new("flock-probe");
        let missing = dir.path().join("missing.activity");
        let err = probe_contended(&missing).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!missing.exists(), "probe_contended must not create files");

        let path = dir.path().join("owner.activity");
        let guard = match try_lock(&path).unwrap() {
            TryLockOutcome::Acquired(lock) => lock,
            TryLockOutcome::Contended => panic!("expected acquire"),
        };
        assert!(probe_contended(&path).unwrap());

        drop(guard);
        assert!(!probe_contended(&path).unwrap());
        // Probing unlocked file must leave it unlocked for subsequent callers.
        assert!(matches!(
            try_lock(&path).unwrap(),
            TryLockOutcome::Acquired(_)
        ));
    }
}
