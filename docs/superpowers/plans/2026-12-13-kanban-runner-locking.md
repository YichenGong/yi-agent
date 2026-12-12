# Kanban Runner Locking & Concurrency Discipline Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Unify all 8 `libc::flock` call sites in `yi-agent-kanban-runner` into a single `src/file_lock.rs` primitive with `EINTR` retry and no-unlink invariants, unify `leases_dir` path construction, and eliminate all disk I/O, external locks, and `git` subprocesses held under `BoardService::inner` or `board.lock`.

**Architecture:** Introduce `pub(crate) mod file_lock` owning all `unsafe { libc::flock }` calls, then migrate the 6 domain lock modules (`persist`, `operations`, `single_instance`, `lease`, `merge_lock`, `quota`) onto it while preserving their domain semantics and public signatures. In `service.rs`, hoist immutable `leases_dir` onto `BoardService`, isolate `activity` into its own `Mutex`, and refactor the 6 lock-discipline violations (`publish_activity`, `release_dispatch_resources`, `merge_finish`, `reconcile_leases`/`adopt_running_leases`, `next_launch`, `promote_merge_queue`/`dispatch_resume`/`dispatch_standalone`) into strict short-lock and two-phase claim flows.

**Tech Stack:** Rust (`yi-agent-kanban-runner`, Unix `libc::flock`), `cargo nextest` / `just test-crate yi-agent-kanban-runner` / `just ci`, `cargo fmt --all`.

## Global Constraints

- Spec reference: `docs/superpowers/specs/2026-12-13-kanban-runner-locking-design.md`.
- Crate root: `yi-agent-rs/crates/yi-agent-kanban-runner` (workspace root: `yi-agent-rs/`).
- Out of scope: Do **not** refactor the 6 Merge enums or 9 settlement functions in `service.rs`. Do **not** change any on-disk file path or JSON format. Do **not** add Windows/non-Unix fallbacks.
- Lock file invariant: **Never unlink** any `.lock` or `.activity` lock file on drop or release.
- Single-site invariant: After Task 3, `grep -rn "libc::flock" yi-agent-rs/crates/yi-agent-kanban-runner/src` must match **only** `src/file_lock.rs`.
- Formatting & CI: Run `cargo fmt --all` in `yi-agent-rs/` before final commit and ensure `just ci` passes before merging.
- Commit style: Conventional commits (`feat:`, `refactor:`, `test:`), no `Co-Authored-By:` line.

---

### Task 1: Create `src/file_lock.rs` Primitive and Unit Tests

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-kanban-runner/src/file_lock.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs:1-25`

**Interfaces:**
- Produces:
  - `pub(crate) struct FileLock` with `lock_blocking(&Path) -> io::Result<Self>`, `try_lock(&Path) -> io::Result<TryLockOutcome>`, `try_lock_within(&Path, Duration, Duration) -> io::Result<TryLockOutcome>`, `path(&self) -> &Path`
  - `pub(crate) enum TryLockOutcome { Acquired(FileLock), Contended }`
  - `pub(crate) fn probe_contended(path: &Path) -> io::Result<bool>`

- [ ] **Step 1: Register `pub(crate) mod file_lock;` in `src/lib.rs`**

Edit `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs` to add `pub(crate) mod file_lock;` right after `pub mod drain;`:

```rust
pub mod cli;
pub mod client;
pub mod drain;
pub(crate) mod file_lock;
pub mod inbox;
```

- [ ] **Step 2: Write `src/file_lock.rs` with implementation and unit tests**

Create `yi-agent-rs/crates/yi-agent-kanban-runner/src/file_lock.rs`:

```rust
//! 独占文件锁原语（`flock(LOCK_EX)`）。
//!
//! 全 crate **唯一**允许调用 `libc::flock` 的模块。所有领域锁（`board.lock`、
//! `operations.lock`、`plugin.lock`、`merge.lock`、`leases/slot-*.lock`、
//! `activity/*.activity`）都必须通过本模块获取与释放，以统一保证四条硬不变量：
//!
//! 1. 自动创建父目录，并以 `.create(true).write(true).truncate(false)` 打开；
//! 2. 所有 `flock` 系统调用遇到 `EINTR` 自动循环重试；
//! 3. `Drop` 关闭底层文件描述符即释放锁；
//! 4. **永不 unlink 锁文件**（删文件会导致旧 inode 与新 inode 同时被两个进程持有）。

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 独占文件锁句柄。关闭内部 `_file` 即释放锁，永不删除锁文件。
#[derive(Debug)]
pub(crate) struct FileLock {
    _file: File,
    path: PathBuf,
}

/// 非阻塞尝试获取文件锁的结果。
#[derive(Debug)]
pub(crate) enum TryLockOutcome {
    Acquired(FileLock),
    Contended,
}

impl FileLock {
    /// 阻塞获取独占锁（`LOCK_EX`）。遇到 `EINTR` 自动重试。
    pub(crate) fn lock_blocking(path: &Path) -> io::Result<Self> {
        let file = open_lock_file(path)?;
        flock_retry(file.as_raw_fd(), libc::LOCK_EX)?;
        Ok(Self {
            _file: file,
            path: path.to_path_buf(),
        })
    }

    /// 非阻塞尝试获取独占锁（`LOCK_EX | LOCK_NB`）。
    ///
    /// 明确区分三类结果：拿到锁（`Acquired`）、被其他持锁者占用（`Contended`）、
    /// 以及真实 I/O 或系统调用错误（`Err`）。遇到 `EINTR` 自动重试。
    pub(crate) fn try_lock(path: &Path) -> io::Result<TryLockOutcome> {
        let file = open_lock_file(path)?;
        match flock_retry(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) {
            Ok(()) => Ok(TryLockOutcome::Acquired(Self {
                _file: file,
                path: path.to_path_buf(),
            })),
            Err(error) if is_would_block(&error) => Ok(TryLockOutcome::Contended),
            Err(error) => Err(error),
        }
    }

    /// 在 `budget` 时限内以 `poll_interval` 步长轮询 `try_lock`。
    ///
    /// `budget == Duration::ZERO` 时仅尝试一次。遇到非 `Contended` 的真实 I/O
    /// 错误立即返回 `Err`。
    pub(crate) fn try_lock_within(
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
            match Self::try_lock(path)? {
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

    /// 锁文件路径。
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// 非破坏性探活：不创建新文件，仅打开已存在路径做 `LOCK_EX | LOCK_NB`。
///
/// - 试锁成功说明当前无持有者：立即 `LOCK_UN`（带 `EINTR` 重试）并返回 `Ok(false)`。
/// - 返回 `EWOULDBLOCK` / `EAGAIN` 说明正被占用：返回 `Ok(true)`。
/// - 其他打开或系统调用错误（含 `NotFound`）原样返回 `Err`，由调用方按策略处理。
pub(crate) fn probe_contended(path: &Path) -> io::Result<bool> {
    let file = OpenOptions::new().write(true).open(path)?;
    match flock_retry(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) {
        Ok(()) => {
            let _ = flock_retry(file.as_raw_fd(), libc::LOCK_UN);
            Ok(false)
        }
        Err(error) if is_would_block(&error) => Ok(true),
        Err(error) => Err(error),
    }
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
}

fn flock_retry(fd: std::os::unix::io::RawFd, op: libc::c_int) -> io::Result<()> {
    loop {
        let rc = unsafe { libc::flock(fd, op) };
        if rc == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(error);
    }
}

fn is_would_block(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use tempfile::TempDir;

    #[test]
    fn lock_blocking_creates_parent_and_serializes_threads() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nested/sub/board.lock");
        let first = FileLock::lock_blocking(&path).unwrap();
        assert_eq!(first.path(), path.as_path());

        let started = Arc::new(Barrier::new(2));
        let acquired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let path_clone = path.clone();
        let started_clone = Arc::clone(&started);
        let acquired_clone = Arc::clone(&acquired);

        let handle = std::thread::spawn(move || {
            started_clone.wait();
            let _second = FileLock::lock_blocking(&path_clone).unwrap();
            acquired_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        });

        started.wait();
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            !acquired.load(std::sync::atomic::Ordering::SeqCst),
            "second thread must wait while first holds the blocking lock"
        );
        drop(first);
        handle.join().unwrap();
        assert!(acquired.load(std::sync::atomic::Ordering::SeqCst));
        assert!(path.exists(), "lock file must never be unlinked on drop");
    }

    #[test]
    fn try_lock_distinguishes_acquired_and_contended() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("slot-0.lock");

        let guard = match FileLock::try_lock(&path).unwrap() {
            TryLockOutcome::Acquired(lock) => lock,
            TryLockOutcome::Contended => panic!("expected first acquire to succeed"),
        };
        assert!(matches!(
            FileLock::try_lock(&path).unwrap(),
            TryLockOutcome::Contended
        ));
        drop(guard);
        assert!(path.exists(), "lock file must remain after drop");
        assert!(matches!(
            FileLock::try_lock(&path).unwrap(),
            TryLockOutcome::Acquired(_)
        ));
    }

    #[test]
    fn try_lock_within_waits_for_release_and_times_out_when_busy() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("plugin.lock");
        let guard = match FileLock::try_lock(&path).unwrap() {
            TryLockOutcome::Acquired(lock) => lock,
            TryLockOutcome::Contended => panic!("initial lock must succeed"),
        };

        // Zero budget tries once and returns Contended immediately.
        assert!(matches!(
            FileLock::try_lock_within(&path, Duration::ZERO, Duration::from_millis(10)).unwrap(),
            TryLockOutcome::Contended
        ));

        // Non-zero budget times out while still held.
        assert!(matches!(
            FileLock::try_lock_within(
                &path,
                Duration::from_millis(40),
                Duration::from_millis(10)
            )
            .unwrap(),
            TryLockOutcome::Contended
        ));

        // Releasing within the budget succeeds.
        let path_clone = path.clone();
        let waiter = std::thread::spawn(move || {
            FileLock::try_lock_within(
                &path_clone,
                Duration::from_millis(500),
                Duration::from_millis(10),
            )
            .unwrap()
        });
        std::thread::sleep(Duration::from_millis(40));
        drop(guard);
        assert!(matches!(waiter.join().unwrap(), TryLockOutcome::Acquired(_)));
    }

    #[test]
    fn probe_contended_reports_liveness_without_creating_missing_file() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing.activity");
        let err = probe_contended(&missing).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!missing.exists(), "probe_contended must not create files");

        let path = dir.path().join("owner.activity");
        let guard = match FileLock::try_lock(&path).unwrap() {
            TryLockOutcome::Acquired(lock) => lock,
            TryLockOutcome::Contended => panic!("expected acquire"),
        };
        assert!(probe_contended(&path).unwrap());

        drop(guard);
        assert!(!probe_contended(&path).unwrap());
        // Probing unlocked file must leave it unlocked for subsequent callers.
        assert!(matches!(
            FileLock::try_lock(&path).unwrap(),
            TryLockOutcome::Acquired(_)
        ));
    }
}
```

- [ ] **Step 3: Run `file_lock` unit tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(file_lock::)'
```
Expected: 4 tests PASS.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/file_lock.rs
git commit -m "feat(kanban-runner): add unified FileLock primitive with EINTR retry"
```

---

### Task 2: Migrate `persist.rs`, `operations.rs`, and `single_instance.rs` to `FileLock`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/persist.rs:75-130`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/operations.rs:335-357`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/single_instance.rs:1-69`

**Interfaces:**
- Consumes: `crate::file_lock::{FileLock, TryLockOutcome}`
- Produces: unchanged public APIs on `persist`, `operations`, `single_instance`, now backed by `FileLock`.

- [ ] **Step 1: Update `persist.rs` to use `FileLock::lock_blocking` and document `with_board` lock discipline**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/persist.rs`:
1. Remove unused `use std::os::unix::io::AsRawFd;` (if no longer used in the file).
2. Replace `struct BoardLock` and `acquire_board_lock`:

```rust
struct BoardLock {
    _lock: crate::file_lock::FileLock,
}

fn acquire_board_lock(state_dir: &Path) -> std::io::Result<BoardLock> {
    let lock = crate::file_lock::FileLock::lock_blocking(&state_dir.join("board.lock"))?;
    Ok(BoardLock { _lock: lock })
}
```

3. Add explicit lock-discipline doc comment on `pub fn with_board`:

```rust
/// 锁纪律：闭包 `f` 在持有阻塞锁 `board.lock` 期间执行，**严禁**：
/// - 调用任何 `BoardService` 方法（特别是获取 `Inner` 互斥锁）；
/// - 嵌套调用 `with_board`（同进程打开第二个 fd 对同一文件 `flock` 会自死锁）；
/// - 启动子进程（如 `git`），否则会把毫秒级临界区拉长到秒级并阻塞 CLI 与 daemon。
```

- [ ] **Step 2: Update `operations.rs` to use `FileLock::lock_blocking`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/operations.rs`:
1. Remove unused `use std::os::unix::io::AsRawFd;` and `OpenOptions` (if unused elsewhere in the file).
2. Replace `OperationLedger::lock`:

```rust
    fn lock(&self) -> Result<crate::file_lock::FileLock, LedgerError> {
        let path = self.path.with_extension("lock");
        crate::file_lock::FileLock::lock_blocking(&path)
            .map_err(|error| LedgerError::Io(error.to_string()))
    }
```

- [ ] **Step 3: Update `single_instance.rs` to use `FileLock::try_lock` and `FileLock::try_lock_within`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/single_instance.rs`:
1. Remove `use std::fs::{File, OpenOptions};` and `use std::os::unix::io::AsRawFd;`.
2. Replace `InstanceLock`, `acquire`, and `acquire_within`:

```rust
const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

#[derive(Debug)]
pub struct InstanceLock {
    _lock: crate::file_lock::FileLock,
    path: PathBuf,
}

impl InstanceLock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub fn acquire(state_dir: &Path) -> Option<InstanceLock> {
    let path = state_dir.join("plugin.lock");
    match crate::file_lock::FileLock::try_lock(&path) {
        Ok(crate::file_lock::TryLockOutcome::Acquired(lock)) => Some(InstanceLock {
            _lock: lock,
            path,
        }),
        Ok(crate::file_lock::TryLockOutcome::Contended) | Err(_) => None,
    }
}

pub fn acquire_within(state_dir: &Path, budget: std::time::Duration) -> Option<InstanceLock> {
    let path = state_dir.join("plugin.lock");
    match crate::file_lock::FileLock::try_lock_within(&path, budget, POLL_INTERVAL) {
        Ok(crate::file_lock::TryLockOutcome::Acquired(lock)) => Some(InstanceLock {
            _lock: lock,
            path,
        }),
        Ok(crate::file_lock::TryLockOutcome::Contended) | Err(_) => None,
    }
}
```

- [ ] **Step 4: Run tests for `persist`, `operations`, and `single_instance`**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(persist::) | test(operations::) | test(single_instance::)'
```
Expected: All PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/persist.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/operations.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/single_instance.rs
git commit -m "refactor(kanban-runner): migrate persist, operations, and single_instance to FileLock"
```

---

### Task 3: Migrate `lease.rs`, `merge_lock.rs`, and `quota.rs` to `FileLock` & Unify `leases_dir`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/lease.rs:1-105`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_lock.rs:1-210`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/quota.rs:65-85,145-215,255-325`

**Interfaces:**
- Consumes: `crate::file_lock::{FileLock, TryLockOutcome, probe_contended}`, `crate::quota::QuotaDomain::leases_dir`
- Produces:
  - `lease::global_leases_dir() -> Option<PathBuf>` delegating to `QuotaDomain::resolve(&home).map(|d| d.leases_dir())`
  - `QuotaDomain::owners_dir` removed
  - `merge_lock::write_holder` calls `sync_all()` before rename
  - Zero remaining `libc::flock` outside `src/file_lock.rs`

- [ ] **Step 1: Update `lease.rs` to use `FileLock::try_lock` and `QuotaDomain::leases_dir`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/lease.rs`:
1. Remove `use std::fs::{File, OpenOptions};` and `use std::os::unix::io::AsRawFd;`.
2. Update `Lease`, `global_leases_dir`, and `acquire_in`:

```rust
#[derive(Debug)]
pub struct Lease {
    _lock: crate::file_lock::FileLock,
    path: PathBuf,
}

impl Lease {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub fn global_leases_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty())?;
    crate::quota::QuotaDomain::resolve(Path::new(&home)).map(|domain| domain.leases_dir())
}

pub fn acquire_in(dir: &Path, limit: usize) -> Option<Lease> {
    if limit == 0 {
        return None;
    }
    std::fs::create_dir_all(dir).ok()?;
    for slot in 0..limit {
        let path = dir.join(format!("slot-{slot}.lock"));
        match crate::file_lock::FileLock::try_lock(&path) {
            Ok(crate::file_lock::TryLockOutcome::Acquired(lock)) => {
                return Some(Lease { _lock: lock, path });
            }
            Ok(crate::file_lock::TryLockOutcome::Contended) => continue,
            Err(_) => return None,
        }
    }
    None
}
```

- [ ] **Step 2: Update `merge_lock.rs` to use `FileLock::try_lock` and add `sync_all()` to `write_holder`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_lock.rs`:
1. Replace `use std::fs::{File, OpenOptions};` + `use std::os::unix::io::AsRawFd;` with `use std::fs::File;` + `use std::io::Write;`.
2. Update `MergeLock` and `acquire`:

```rust
#[derive(Debug)]
pub struct MergeLock {
    _lock: crate::file_lock::FileLock,
    path: PathBuf,
}

impl MergeLock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub fn acquire(state_dir: &Path) -> Option<MergeLock> {
    let path = state_dir.join("merge.lock");
    match crate::file_lock::FileLock::try_lock(&path) {
        Ok(crate::file_lock::TryLockOutcome::Acquired(lock)) => Some(MergeLock {
            _lock: lock,
            path,
        }),
        Ok(crate::file_lock::TryLockOutcome::Contended) | Err(_) => None,
    }
}
```

3. Update `write_holder` to call `sync_all()` before `rename`:

```rust
fn write_holder(state_dir: &Path, holder: &Holder) -> Result<(), String> {
    let path = holder_path(state_dir);
    let tmp = path.with_extension("holder.tmp");
    let bytes = serde_json::to_vec_pretty(holder)
        .map_err(|error| format!("could not serialize merge lock holder: {error}"))?;
    {
        let mut file = File::create(&tmp)
            .map_err(|error| format!("could not create {}: {error}", tmp.display()))?;
        file.write_all(&bytes)
            .map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
        file.sync_all()
            .map_err(|error| format!("could not sync {}: {error}", tmp.display()))?;
    }
    std::fs::rename(&tmp, &path)
        .map_err(|error| format!("could not publish {}: {error}", path.display()))
}
```

- [ ] **Step 3: Update `quota.rs` to use `FileLock::try_lock`, `file_lock::probe_contended`, and remove `owners_dir()`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/quota.rs`:
1. Remove `QuotaDomain::owners_dir()` (lines 78-81).
2. Update `ActivityClaim` and `LocalActivity::publish`:

```rust
pub struct ActivityClaim {
    _lock: crate::file_lock::FileLock,
    path: PathBuf,
}

impl ActivityClaim {
    pub fn path(&self) -> &Path {
        &self.path
    }
}
```

In `LocalActivity::publish`:
```rust
    pub fn publish(&mut self, sessions: u32) -> Result<(), String> {
        self.sessions = sessions;
        if self.claim.is_none() {
            let dir = self.domain.activity_dir();
            let path = dir.join(format!("{}.activity", sanitize(&self.owner)));
            match crate::file_lock::FileLock::try_lock(&path) {
                Ok(crate::file_lock::TryLockOutcome::Acquired(lock)) => {
                    self.claim = Some(ActivityClaim { _lock: lock, path });
                }
                Ok(crate::file_lock::TryLockOutcome::Contended) => {
                    return Err(format!(
                        "activity file {} is held by another live instance; \
                         two instances must not share one owner name",
                        path.display()
                    ));
                }
                Err(error) => {
                    return Err(format!(
                        "could not lock activity file {}: {error}",
                        path.display()
                    ));
                }
            }
        }
        let claim = self.claim.as_ref().expect("just established");
        std::fs::write(&claim.path, self.sessions.to_string())
            .map_err(|error| format!("could not write {}: {error}", claim.path.display()))
    }
```

3. Update `observe_machine` to call `crate::file_lock::probe_contended(&path)`:
```rust
        match crate::file_lock::probe_contended(&path) {
            Ok(false) => {
                activity.dead_claims += 1;
                continue;
            }
            Ok(true) | Err(_) => {
                // 正被占用或无法证明已死：保守按活着计入，避免低估导致超发。
                let count = read_count(&path);
                activity
                    .per_owner
                    .entry(owner)
                    .and_modify(|existing| *existing = (*existing).max(count))
                    .or_insert(count);
            }
        }
```
Remove unused `use std::os::unix::io::AsRawFd;` imports from `quota.rs`.

- [ ] **Step 4: Run tests and verify single-site `libc::flock` invariant**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(lease::) | test(merge_lock::) | test(quota::)'
```
And verify `libc::flock` appears only in `src/file_lock.rs`:
```bash
grep -rn "libc::flock" yi-agent-rs/crates/yi-agent-kanban-runner/src
```
Expected: All tests PASS; grep outputs only `file_lock.rs`.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/lease.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_lock.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/quota.rs
git commit -m "refactor(kanban-runner): migrate lease, merge_lock, and quota to FileLock"
```

---

### Task 4: Restructure `BoardService` Fields and Decouple `publish_activity`, `release_dispatch_resources`, and `merge_finish`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs:325-505,730-740,1185-1197,1765-1785,2525-2560,5770-5785`

**Interfaces:**
- Consumes: `crate::quota::QuotaDomain::resolve`, `crate::lease::global_leases_dir`
- Produces:
  - `BoardService.leases_dir: Option<PathBuf>` (immutable, lock-free read)
  - `BoardService.activity: Mutex<Option<quota::LocalActivity>>` (isolated leaf mutex)
  - `BoardService::lock_activity(&self) -> MutexGuard<'_, Option<quota::LocalActivity>>`
  - Explicit lock-discipline doc comments on `struct Inner` and `struct BoardService`

- [ ] **Step 1: Hoist `leases_dir` and split `activity` out of `Inner` onto `BoardService`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`:
1. Remove `leases_dir: Option<PathBuf>` and `activity: Option<quota::LocalActivity>` from `struct Inner` (`:327-362`), and add module/struct lock-discipline doc comment stating:
   - `Inner` holds only in-memory state and OS lock handle handoff: **zero disk I/O, zero `with_board`, zero `FileLock`, zero subprocesses, zero `kill(pid, 0)` while locked**.
   - Move `Lease` / `MergeLock` out of `Inner` into local variables and `drop(inner)` before touching disk or dropping OS handles.
2. Add `leases_dir: Option<PathBuf>` and `activity: Mutex<Option<quota::LocalActivity>>` fields to `struct BoardService` (`:399-428`).
3. In `BoardService::new` (`:456-501`), compute `leases_dir` via `QuotaDomain`:
```rust
        let leases_dir = home
            .as_deref()
            .and_then(crate::quota::QuotaDomain::resolve)
            .map(|domain| domain.leases_dir())
            .or_else(lease::global_leases_dir);
```
Initialize `leases_dir` and `activity: Mutex::new(None)` directly on `Self`, removing them from `Inner { ... }`.
4. Add helper method right next to `self.lock()` (`:563-567`):
```rust
    fn lock_activity(&self) -> MutexGuard<'_, Option<quota::LocalActivity>> {
        self.activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
```
5. Update lock-free `leases_dir` reads:
   - `driver_step_with_loaded` (`:736`): `if self.leases_dir.is_none() { return Err("no lease directory".into()); }`
   - `promote_merge_queue` (`:1263`): `let leases_dir = self.leases_dir.clone()?;`
   - `next_launch` (`:1908`): `let Some(dir) = self.leases_dir.clone() else { return Err("no lease directory".into()); };`
   - `reconcile_leases_locked` (`:2007`): `let Some(dir) = self.leases_dir.clone() else { return; };`
   - Test at `:5777`: `let leases_dir = service.leases_dir.clone().unwrap();`

- [ ] **Step 2: Decouple `publish_activity` onto `self.activity`**

Replace `publish_activity` (`:1767-1783`):
```rust
    fn publish_activity(&self, sessions: u32) {
        let Some(domain) = self.quota_domain() else {
            eprintln!(
                "yi-agent kanban: no shared quota domain (HOME unset); \
                 cross-instance activity cannot be published"
            );
            return;
        };
        let owner = format!("{}-{}", self.instance_owner_prefix(), std::process::id());
        let mut guard = self.lock_activity();
        let activity =
            guard.get_or_insert_with(|| crate::quota::LocalActivity::new(domain, owner));
        if let Err(error) = activity.publish(sessions) {
            eprintln!("yi-agent kanban: could not publish activity: {error}");
        }
    }
```

- [ ] **Step 3: Decouple `release_dispatch_resources` and `merge_finish` from `Inner`**

Replace `release_dispatch_resources` (`:1185-1196`):
```rust
    fn release_dispatch_resources(&self, card_id: &str, action_id: &str) {
        let cleared = crate::merge_attempt::clear_if_matches(&self.state_dir, card_id, action_id);
        if let Err(error) = cleared {
            // 清不掉:安全门仍在,这是**正确**的保守结局,但必须让人看见。
            eprintln!("yi-agent kanban: {error}");
        }
        let (gate, lease) = {
            let mut inner = self.lock();
            inner.merge_accepted_on_tick = None;
            (
                inner.merge_gate.take(),
                inner.leases.remove(&CardId::new(card_id)),
            )
        };
        // 锁外清 holder 再放 OS 锁：清 holder 时仍持有 gate（若本进程拥有），
        // 防止其他进程提前抢锁后再被我们误删。
        crate::merge_lock::clear_holder_if_matches(&self.state_dir, card_id, std::process::id());
        drop(gate);
        drop(lease);
    }
```

Replace `merge_finish` (`:2528-2559`):
```rust
    pub fn merge_finish(&self, card_id: &str) -> Result<MergeFinish, String> {
        let attempt = crate::merge_attempt::read(&self.state_dir)?;
        if attempt.is_some() {
            return Ok(MergeFinish::Waiting);
        }
        let gate = {
            let mut inner = self.lock();
            inner.merge_gate.take()
        };
        let Some(gate) = gate else {
            if crate::merge_lock::read_holder(&self.state_dir).is_some_and(|holder| {
                holder.card_id == card_id && !crate::merge_lock::holder_alive(&holder)
            }) {
                crate::merge_lock::clear_holder(&self.state_dir);
            }
            return Ok(MergeFinish::Cleared);
        };
        if crate::merge_lock::read_holder(&self.state_dir)
            .is_some_and(|holder| holder.card_id == card_id)
        {
            crate::merge_lock::clear_holder(&self.state_dir);
        }
        drop(gate);
        Ok(MergeFinish::Released)
    }
```

- [ ] **Step 4: Run `yi-agent-kanban-runner` test suite**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-kanban-runner
```
Expected: All existing tests PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "refactor(kanban-runner): isolate activity mutex and hoist immutable leases_dir"
```

---

### Task 5: Decouple `reconcile_leases` / `adopt_running_leases` and Convert `next_launch` to Two-Phase Claim

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs:1900-2101`

**Interfaces:**
- Consumes: `self.leases_dir`, `self.lock()`, `persist::with_board`, `lease::acquire_in`
- Produces:
  - `fn reconcile_leases(&self, limit: u16)` (no `&mut Inner` parameter; zero I/O or `flock` under `Inner`)
  - `pub fn adopt_running_leases(&self, limit: u16)` calling `self.reconcile_leases(limit)`
  - `pub fn next_launch(&self, budget: usize, now: ...) -> Result<Option<LaunchClaim>, String>` with two-phase `with_board` and lock-free `git` execution

- [ ] **Step 1: Refactor `reconcile_leases_locked` into lock-free-I/O `reconcile_leases`**

Replace `reconcile_leases_locked` and `adopt_running_leases` (`:2006-2100`):

```rust
    fn reconcile_leases(&self, limit: u16) {
        let Some(dir) = self.leases_dir.as_deref() else {
            return;
        };
        let observations = crate::observation::load(&self.state_dir);
        let cards = persist::read_board(&self.state_dir).cards().to_vec();
        let protected: std::collections::HashSet<CardId> =
            match crate::merge_attempt::read(&self.state_dir) {
                Ok(Some(record)) => match record.phase {
                    crate::merge_attempt::MergePhase::Pending
                    | crate::merge_attempt::MergePhase::Accepted
                    | crate::merge_attempt::MergePhase::Uncertain => {
                        std::collections::HashSet::from([CardId::new(record.card_id)])
                    }
                },
                Err(error) => {
                    eprintln!("yi-agent kanban: {error}; leaving leases untouched");
                    return;
                }
                Ok(None) => std::collections::HashSet::new(),
            };

        // 短锁：计算活会话集合、抽离过期租约（留到锁外 drop）、并列出待补领卡号。
        let (stale, missing) = {
            let mut inner = self.lock();
            let awaiting_thread: std::collections::HashSet<CardId> = inner
                .pending_actions
                .values()
                .filter(|pending| pending.kind == PendingKind::Launch)
                .map(|pending| pending.card_id.clone())
                .collect();
            let live: std::collections::HashSet<CardId> = cards
                .iter()
                .filter(
                    |card| match card.thread_id.as_deref().filter(|id| !id.is_empty()) {
                        Some(thread) => match observations.threads.get(thread) {
                            Some(observation) => observation.alive,
                            None => !matches!(card.state, CardState::Done | CardState::Cancelled),
                        },
                        None => {
                            card.state == CardState::Running && awaiting_thread.contains(&card.id)
                        }
                    },
                )
                .map(|card| card.id.clone())
                .collect();

            let stale_keys: Vec<CardId> = inner
                .leases
                .keys()
                .filter(|card_id| !live.contains(*card_id) && !protected.contains(*card_id))
                .cloned()
                .collect();
            let mut stale = Vec::with_capacity(stale_keys.len());
            for key in stale_keys {
                if let Some(lease) = inner.leases.remove(&key) {
                    stale.push(lease);
                }
            }

            let missing: Vec<CardId> = cards
                .iter()
                .filter(|card| live.contains(&card.id) && !inner.leases.contains_key(&card.id))
                .map(|card| card.id.clone())
                .collect();
            (stale, missing)
        };

        // 先在锁外归还过期槽位，确保本轮补领可立即复用。
        drop(stale);

        let mut acquired = Vec::new();
        for card_id in missing {
            match lease::acquire_in(dir, limit as usize) {
                Some(lease) => acquired.push((card_id, lease)),
                None => {
                    eprintln!(
                        "yi-agent kanban: {} has a live session but no slot could be re-adopted",
                        card_id.0
                    );
                }
            }
        }

        if !acquired.is_empty() {
            let mut excess = Vec::new();
            {
                let mut inner = self.lock();
                for (card_id, lease) in acquired {
                    if inner.leases.contains_key(&card_id) {
                        excess.push(lease);
                    } else {
                        inner.leases.insert(card_id, lease);
                    }
                }
            }
            drop(excess);
        }
    }

    /// 启动时补领本进程既有活会话的全局名额（`next_launch` 每拍也会做一次）。
    pub fn adopt_running_leases(&self, limit: u16) {
        self.reconcile_leases(limit);
    }
```

- [ ] **Step 2: Refactor `next_launch` into two-phase claim with lock-free `git` execution**

Replace the body of `next_launch` after `launch_blocked_reason()` (`:1907-1984`):

```rust
        let Some(dir) = self.leases_dir.as_deref() else {
            return Err("no lease directory".into());
        };
        // 租约池按**峰值**开，不用 `budget`：`acquire_in` 按 `0..limit` 编号复用
        // 槽位，拿会变小的 `budget` 去开池会让两批会话撞到同一个槽。
        let limit = self.calendar().limit_at(now) as usize;
        // 先补账，再占槽（全程不持 Inner）。
        self.reconcile_leases(limit as u16);
        let Some(lease) = lease::acquire_in(dir, limit) else {
            return Ok(None);
        };

        struct ClaimedCard {
            card_id: CardId,
            is_merge: bool,
            base_ref: Option<String>,
            title: String,
        }

        // 阶段 1：短 `board.lock` 认领并落盘 `Running`（无 Inner、无 git 子进程）。
        let claimed = persist::with_board(&self.state_dir, |board| {
            let Some(card_id) = board.claim_next_launch() else {
                return Ok(None);
            };
            let (is_merge, base_ref) = board
                .get(&card_id)
                .map(|card| (card.kind == CardKind::Merge, card.base_ref.clone()))
                .unwrap_or((false, None));
            let title = title_for(board, &card_id);
            Ok(Some(ClaimedCard {
                card_id,
                is_merge,
                base_ref,
                title,
            }))
        })?;
        let Some(claimed) = claimed else {
            drop(lease);
            return Ok(None);
        };

        // 阶段 2：双锁皆无，在锁外执行 git 子进程准备 worktree。
        let workdir_result = if claimed.is_merge {
            let base = claimed
                .base_ref
                .unwrap_or_else(|| merge::default_branch(&self.project_root));
            merge::prepare(&self.project_root, &base).map(|worktree| worktree.path)
        } else {
            let branch = format!("kanban/{}", slugify(&claimed.card_id));
            ensure_worktree(&self.project_root, &claimed.card_id, &branch)
                .map_err(|error| error.to_string())
        };

        // 阶段 3：短 `board.lock` 落账（写 workdir 或标 Failed），再短锁 Inner 入库租约。
        let workdir = match workdir_result {
            Ok(path) => path,
            Err(error) => {
                let reason = format!("worktree for {} failed: {error}", claimed.card_id);
                let _ = persist::with_board(&self.state_dir, |board| {
                    if board.get(&claimed.card_id).is_some() {
                        let _ = board.transition(&claimed.card_id, CardState::Failed);
                        let _ = board.set_detail(&claimed.card_id, Some(reason.clone()));
                    }
                    Ok(())
                });
                drop(lease);
                return Err(reason);
            }
        };

        if let Err(error) = persist::with_board(&self.state_dir, |board| {
            board
                .set_workdir(&claimed.card_id, workdir.clone())
                .map_err(|err| err.to_string())
        }) {
            drop(lease);
            return Err(error);
        }

        let replaced = {
            let mut inner = self.lock();
            inner.leases.insert(claimed.card_id.clone(), lease)
        };
        drop(replaced);

        Ok(Some(LaunchClaim {
            card_id: claimed.card_id.0,
            workdir,
            title: claimed.title,
            is_merge: claimed.is_merge,
        }))
```

- [ ] **Step 3: Run `yi-agent-kanban-runner` tests**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-kanban-runner
```
Expected: All existing tests PASS.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "refactor(kanban-runner): decouple reconcile_leases and two-phase next_launch"
```

---

### Task 6: Decouple `promote_merge_queue`, `dispatch_resume`, and `dispatch_standalone` from `Inner`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs:793-805,1214-1672`

**Interfaces:**
- Consumes: `self.leases_dir`, `self.lock()`, `self.mint_action_id()`
- Produces:
  - `fn promote_merge_queue(&self, limit: u16, capabilities: &DriverCapabilities, threads: &[ThreadFacts]) -> Option<DriverAction>`
  - `fn dispatch_resume(&self, card: &Card, ledger: &ResumeLedger, gate: MergeLock, lease: Option<Lease>) -> Option<DriverAction>`
  - `fn dispatch_standalone(&self, card: &Card, action_id: &str, gate: MergeLock, lease: Option<Lease>) -> Option<DriverAction>`
  - Unused `next_action_id(&self, inner: &mut Inner)` removed

- [ ] **Step 1: Remove `self.lock()` guard around `promote_merge_queue` in `driver_step_with_loaded`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs:796-802`:
```rust
        if budget > 0 && !settled_merge {
            if let Some(action) = self.promote_merge_queue(limit, capabilities, threads) {
                return Ok(Some(action));
            }
        }
```

- [ ] **Step 2: Remove `inner: &mut Inner` from `promote_merge_queue`**

In `promote_merge_queue` (`:1214-1347`):
1. Change signature to:
```rust
    fn promote_merge_queue(
        &self,
        limit: u16,
        capabilities: &DriverCapabilities,
        threads: &[ThreadFacts],
    ) -> Option<DriverAction>
```
2. Replace `let leases_dir = inner.leases_dir.clone()?;` with `let leases_dir = self.leases_dir.clone()?;`.
3. Replace `let already_leased = inner.leases.contains_key(&card.id);` with:
```rust
            let already_leased = self.lock().leases.contains_key(&card.id);
```
4. Replace `let action_id = self.next_action_id(inner);` with `let action_id = self.mint_action_id();`.
5. Update calls to `self.dispatch_resume(&card, &ledger, gate, lease)` and `self.dispatch_standalone(&card, &action_id, gate, lease)`.
6. Delete `fn next_action_id(&self, inner: &mut Inner) -> String` (`:1668-1671`, verify zero callers remain).

- [ ] **Step 3: Refactor `dispatch_resume` to remove `inner` parameter, merge its two `with_board` calls, reuse `base`, and commit under a short lock**

In `dispatch_resume` (`:1409-1547`):
1. Remove `inner: &mut Inner` parameter.
2. Compute `base` once at the top (reuse it at `queued_merge_objective`, removing the duplicate `merge::default_branch` call).
3. Inside the single `persist::with_board(&self.state_dir, |board| ...)` closure, after `board.transition(&card.id, CardState::Running)?`, call `if let Some(live) = board.get_mut(&card.id) { live.clear_merge_queued(); }` before `crate::merge_attempt::save(&self.state_dir, &record)`. Remove the second `persist::with_board` call that previously cleared `merge_queued`.
4. Commit `gate`, `lease`, and `pending_actions` under a short lock with defensive check:
```rust
        let committed = {
            let mut inner = self.lock();
            if inner.merge_gate.is_some() {
                Err((gate, lease))
            } else {
                inner.merge_gate = Some(gate);
                if let Some(lease) = lease {
                    inner.leases.insert(card.id.clone(), lease);
                }
                inner.pending_actions.insert(
                    ledger.action_id.clone(),
                    PendingAction {
                        card_id: card.id.clone(),
                        kind: PendingKind::ResumeForMerge,
                        resume: Some(ledger.clone()),
                    },
                );
                Ok(())
            }
        };
        if let Err((gate, lease)) = committed {
            eprintln!(
                "yi-agent kanban: merge gate already occupied while committing {}",
                card.id
            );
            let _ = crate::merge_attempt::clear_if_matches(
                &self.state_dir,
                &card.id.0,
                &ledger.action_id,
            );
            let _ = crate::merge_lock::clear_holder_if_matches(
                &self.state_dir,
                &card.id.0,
                std::process::id(),
            );
            drop(gate);
            drop(lease);
            return None;
        }
```

- [ ] **Step 4: Refactor `dispatch_standalone` to remove `inner` parameter and commit under a short lock**

In `dispatch_standalone` (`:1550-1648`):
1. Remove `inner: &mut Inner` parameter.
2. Replace direct `inner.merge_gate = Some(gate); ...` with the same short-lock commit + defensive rollback pattern as `dispatch_resume` (using `PendingKind::LaunchForMerge` and `resume: None`).

- [ ] **Step 5: Run `yi-agent-kanban-runner` tests**

Run:
```bash
cd yi-agent-rs && just test-crate yi-agent-kanban-runner
```
Expected: All existing tests PASS.

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "refactor(kanban-runner): decouple promote_merge_queue and merge dispatch from Inner"
```

---

### Task 7: Add Concurrency & Lock-Discipline Regression Tests and Run Full Verification

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` (append tests inside `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `crate::file_lock::FileLock`, `BoardService`, `crate::lease::acquire_in`, `crate::merge_lock`
- Produces: 4 regression tests proving `Inner` is never blocked by `board.lock` or `publish_activity`, `next_launch` two-phase failure rolls back cleanly, and `merge_finish` / `release_dispatch_resources` release cleanly outside `Inner`.

- [ ] **Step 1: Add the 4 regression tests to `service.rs`'s `#[cfg(test)] mod tests`**

Append to the end of `mod tests` in `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`:

```rust
    #[test]
    fn next_launch_waiting_on_board_lock_does_not_block_inner() {
        let dir = TempDir::new().unwrap();
        let state_dir = dir.path().join("state");
        let project_root = dir.path().join("repo");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&project_root).unwrap();
        let service = std::sync::Arc::new(BoardService::new(
            state_dir.clone(),
            project_root,
            Some(home),
        ));

        // 预先占住 board.lock，迫使 next_launch 阻塞在阶段 1 的 with_board 上。
        let board_lock =
            crate::file_lock::FileLock::lock_blocking(&state_dir.join("board.lock")).unwrap();

        let service_bg = std::sync::Arc::clone(&service);
        let launch_thread = std::thread::spawn(move || {
            service_bg.next_launch(1, chrono::Local::now())
        });

        // 给后台线程一点时间走到 board.lock。
        std::thread::sleep(std::time::Duration::from_millis(50));

        // 主线程此时调用依赖 Inner 和 activity 的方法，必须在短时间内完成。
        let start = std::time::Instant::now();
        let id1 = service.mint_action_id();
        let id2 = service.mint_action_id();
        assert_ne!(id1, id2);
        service.publish_activity(1);
        assert!(
            start.elapsed() < std::time::Duration::from_millis(500),
            "Inner / activity must not stall while next_launch waits on board.lock"
        );

        drop(board_lock);
        let outcome = launch_thread.join().unwrap().unwrap();
        assert!(outcome.is_none(), "empty board should return Ok(None)");
    }

    #[test]
    fn publish_activity_and_inner_operations_run_concurrently_without_deadlock() {
        let dir = TempDir::new().unwrap();
        let state_dir = dir.path().join("state");
        let project_root = dir.path().join("repo");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&project_root).unwrap();
        let service = std::sync::Arc::new(BoardService::new(state_dir, project_root, Some(home)));

        let s1 = std::sync::Arc::clone(&service);
        let t1 = std::thread::spawn(move || {
            for i in 0..30 {
                s1.publish_activity(i % 4);
            }
        });
        let s2 = std::sync::Arc::clone(&service);
        let t2 = std::thread::spawn(move || {
            for i in 0..30 {
                let action_id = s2.mint_action_id();
                let card_id = CardId::new(format!("card-{i}"));
                s2.remember_pending(&action_id, &card_id, PendingKind::Launch);
                assert!(s2.take_pending(&action_id).is_some());
            }
        });

        t1.join().unwrap();
        t2.join().unwrap();
    }

    #[test]
    fn next_launch_rolls_back_state_and_lease_when_worktree_creation_fails() {
        let dir = TempDir::new().unwrap();
        let state_dir = dir.path().join("state");
        // 不是 git 仓库：阶段 2 ensure_worktree 必定失败。
        let project_root = dir.path().join("not-a-git-repo");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&project_root).unwrap();

        let service = BoardService::new(state_dir.clone(), project_root, Some(home));
        service.enqueue_card_for_test("card-fail");

        let err = service
            .next_launch(1, chrono::Local::now())
            .expect_err("non-git project_root must fail worktree creation");
        assert!(err.contains("worktree for card-fail failed"));

        // 看板中该卡已落盘为 Failed 且附带原因。
        let board = persist::read_board(&state_dir);
        let card = board.get(&CardId::new("card-fail")).unwrap();
        assert_eq!(card.state, CardState::Failed);
        assert!(card
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("worktree for card-fail failed")));

        // 租约已归还且 Inner 无残留：limit=1 时可立刻再次拿到槽位。
        assert!(service.lock().leases.is_empty());
        let leases_dir = service.leases_dir.as_ref().unwrap();
        assert!(
            crate::lease::acquire_in(leases_dir, 1).is_some(),
            "lease slot must be released after stage-2 worktree failure"
        );
    }

    #[test]
    fn merge_finish_and_release_dispatch_resources_clear_holder_and_release_gate() {
        let dir = TempDir::new().unwrap();
        let state_dir = dir.path().join("state");
        let project_root = dir.path().join("repo");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&project_root).unwrap();

        let service = BoardService::new(state_dir.clone(), project_root, Some(home));
        let gate = match crate::merge_lock::acquire_with_holder(&state_dir, "card-m1").unwrap() {
            crate::merge_lock::MergeAttempt::Granted(lock) => lock,
            other => panic!("expected Granted, got {other:?}"),
        };
        let leases_dir = service.leases_dir.as_ref().unwrap();
        let lease = crate::lease::acquire_in(leases_dir, 1).unwrap();
        {
            let mut inner = service.lock();
            inner.merge_gate = Some(gate);
            inner.leases.insert(CardId::new("card-m1"), lease);
        }

        service.release_dispatch_resources("card-m1", "act-1");
        assert!(service.lock().merge_gate.is_none());
        assert!(service.lock().leases.is_empty());
        assert!(crate::merge_lock::read_holder(&state_dir).is_none());
        assert!(crate::lease::acquire_in(leases_dir, 1).is_some());

        // 再测试 merge_finish 的 Released 路径。
        let gate2 = match crate::merge_lock::acquire_with_holder(&state_dir, "card-m2").unwrap() {
            crate::merge_lock::MergeAttempt::Granted(lock) => lock,
            other => panic!("expected Granted, got {other:?}"),
        };
        service.lock().merge_gate = Some(gate2);
        assert_eq!(
            service.merge_finish("card-m2").unwrap(),
            MergeFinish::Released
        );
        assert!(service.lock().merge_gate.is_none());
        assert!(crate::merge_lock::read_holder(&state_dir).is_none());
        assert!(crate::merge_lock::acquire(&state_dir).is_some());
    }
```

- [ ] **Step 2: Run the 4 new regression tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(next_launch_waiting_on_board_lock_does_not_block_inner) | test(publish_activity_and_inner_operations_run_concurrently_without_deadlock) | test(next_launch_rolls_back_state_and_lease_when_worktree_creation_fails) | test(merge_finish_and_release_dispatch_resources_clear_holder_and_release_gate)'
```
Expected: All 4 PASS.

- [ ] **Step 3: Static checks, formatting, and full crate + CI verification**

Run:
```bash
grep -rn "libc::flock" yi-agent-rs/crates/yi-agent-kanban-runner/src
grep -rn "owners_dir" yi-agent-rs/
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-kanban-runner && just ci
```
Expected:
- `libc::flock` only in `src/file_lock.rs`
- `owners_dir` returns 0 matches
- `cargo fmt --all` clean
- `just test-crate yi-agent-kanban-runner` and `just ci` exit 0.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "test(kanban-runner): add lock discipline and two-phase rollback regression tests"
```
