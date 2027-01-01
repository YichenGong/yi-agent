//! A global concurrency lease shared across every project's board.
//!
//! The provider rate-limits us, and several boards may run at once — one per
//! project — so a per-project cap cannot bound the total. Each held slot is an
//! advisory `flock` in a **global** directory
//! (`$HOME/.yi-agent/superpowers-kanban/leases`), so every plugin process on the
//! machine draws from the same pool of `limit` slots.
//!
//! `flock` rather than a PID file, for the same reason the host's `InstanceLock`
//! uses it: the kernel releases the lock when the holding process exits,
//! *including* on `SIGKILL`. A PID file cannot — PIDs are recycled, so a slot
//! left by a dead plugin would look owned by an unrelated process and the quota
//! would be permanently short by one.
//!
//! All locking goes through [`yi_agent_paths::flock`], the workspace's single
//! `flock` site. That module also owns the "never unlink the lock file" rule: deleting a
//! lock file lets one process keep the old inode locked while another locks a
//! fresh inode at the same path, which is no lock at all.

use std::path::{Path, PathBuf};

/// One held concurrency slot. Releasing is dropping it: closing the descriptor
/// releases the `flock`, and a process that dies without unwinding releases it
/// just the same.
#[derive(Debug)]
pub struct Lease {
    /// Closing this descriptor is the entire release protocol, so it is never
    /// read — only kept alive for as long as the lease is held.
    _lock: yi_agent_paths::flock::FileLock,
    path: PathBuf,
}

impl Lease {
    /// The slot file backing this lease. Exposed for tests and diagnostics.
    pub fn slot_path(&self) -> &Path {
        &self.path
    }
}

/// The directory every project's plugin leases from:
/// `$HOME/.yi-agent/superpowers-kanban/leases`.
///
/// `None` when `HOME` is unset. A caller that cannot resolve it must **refuse to
/// start new automatic work**, not fall back to a per-project pool. That is what
/// the callers actually do (`service.rs` returns `"no lease directory"` from
/// `driver_step`, `next_launch` errors, `promote_merge_queue` declines). Inventing
/// a directory would hand out two disjoint pools and silently overrun the
/// provider — the bill grows and nothing reports an error.
///
/// This comment used to say "fall back to per-project limiting", which the code
/// has never done. The comment was the bug (G3 §6.2); the code is the contract.
///
/// The path comes from [`crate::quota::QuotaDomain::leases_dir`] rather than a
/// second hand-built join, so the lease pool and the quota domain cannot drift
/// apart.
pub fn global_leases_dir() -> Option<PathBuf> {
    let home = yi_agent_paths::os_home()?;
    crate::quota::QuotaDomain::resolve(&home).map(|domain| domain.leases_dir())
}

/// Takes one of `limit` slots in `dir`, or returns `None` when all are held.
///
/// Tries the slots in order, so a small `limit` reuses `slot-0`, `slot-1`, …
/// rather than scattering across a directory that has seen larger limits.
pub fn acquire_in(dir: &Path, limit: usize) -> Option<Lease> {
    if limit == 0 {
        return None;
    }
    std::fs::create_dir_all(dir).ok()?;
    for slot in 0..limit {
        let path = dir.join(format!("slot-{slot}.lock"));
        // `try_lock` already separates "slot is taken" from "the lock could not
        // be taken for a real reason". Only the former should move us on to the
        // next slot; the latter stops the scan so the failure is visible instead
        // of being reported as a full pool.
        match yi_agent_paths::flock::try_lock(&path) {
            Ok(yi_agent_paths::flock::TryLockOutcome::Acquired(lock)) => {
                return Some(Lease { _lock: lock, path });
            }
            Ok(yi_agent_paths::flock::TryLockOutcome::Contended) => continue,
            Err(_) => return None,
        }
    }
    None
}

/// Dedicated merge-channel lease (`merge-slot.lock`), independent of the dev
/// concurrency pool `slot-0..slot-(limit-1).lock`.
///
/// 合并回合有自己的名额，不跟开发会话抢同一批 `slot-*.lock`：开发名额被占满时，
/// 已经 `merge_queued` 的卡照样得能开跑，否则「开发满员 → 合并永远排不上」的
/// 饥饿就是必然的。`flock` 语义与 [`acquire_in`] 逐字一致（drop 或进程退出即释放），
/// 且同一目录下只有一把，因此全机同时至多一次合并派发。
///
/// 它**不**替代 `merge.lock`（项目内的合并门）：那把锁保证「一个项目同时只有一次
/// 合并」，这把名额保证「同一批 `leases` 目录只有一次合并」，两者都得拿。
pub fn acquire_merge_slot_in(dir: &Path) -> Option<Lease> {
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join("merge-slot.lock");
    match yi_agent_paths::flock::try_lock(&path) {
        Ok(yi_agent_paths::flock::TryLockOutcome::Acquired(lock)) => {
            Some(Lease { _lock: lock, path })
        }
        // `Contended`（别人正占着）与真 I/O 错误在这里同归 `None`：合并没有名额
        // 就不派发，下一拍再说——绝不无账地交出去。
        Ok(yi_agent_paths::flock::TryLockOutcome::Contended) | Err(_) => None,
    }
}

/// Convenience: lease from the global pool. `None` means either "no slot free"
/// or "no global pool resolvable" — callers use [`global_leases_dir`] to tell
/// those apart when the distinction matters.
pub fn acquire(limit: usize) -> Option<Lease> {
    acquire_in(&global_leases_dir()?, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support;
    use std::time::Duration;

    #[test]
    fn the_first_n_holders_get_slots_and_the_next_one_waits() {
        let dir = tempfile::tempdir().unwrap();
        let a = acquire_in(dir.path(), 2).unwrap();
        let _b = acquire_in(dir.path(), 2).unwrap();
        assert!(
            acquire_in(dir.path(), 2).is_none(),
            "第 3 个必须等：只有 2 个名额"
        );
        drop(a);
        // 内核在 `close()` 后**异步**释放 flock：drop 之后立刻非阻塞重领，
        // 负载下可能仍撞上正在释放的那把锁（实测并行跑全套时空载领得到、
        // 满载偶发领不到）。这里按同模块 `a_slot_held_by_a_dead_process_is_reclaimed`
        // 的写法做有界重试——释放本身是无界的，只是不保证与 close 同步。
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut reacquired = false;
        while std::time::Instant::now() < deadline {
            if acquire_in(dir.path(), 2).is_some() {
                reacquired = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(reacquired, "释放一个名额后必须能再领到");
    }

    #[test]
    fn a_zero_limit_grants_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(acquire_in(dir.path(), 0).is_none());
    }

    #[test]
    fn merge_slot_is_independent_of_dev_slot_pool() {
        let dir = tempfile::tempdir().unwrap();
        let _dev = acquire_in(dir.path(), 1).expect("dev slot 0 acquired");
        assert!(acquire_in(dir.path(), 1).is_none(), "dev pool is full");

        let merge =
            acquire_merge_slot_in(dir.path()).expect("merge slot acquired even when dev pool full");
        assert!(
            acquire_merge_slot_in(dir.path()).is_none(),
            "only one merge slot allowed"
        );
        drop(merge);

        assert!(
            acquire_merge_slot_in(dir.path()).is_some(),
            "merge slot reusable after drop"
        );
    }

    #[test]
    fn slots_are_reused_in_order_instead_of_scattering() {
        let dir = tempfile::tempdir().unwrap();
        let lease = acquire_in(dir.path(), 2).unwrap();
        assert_eq!(lease.slot_path().file_name().unwrap(), "slot-0.lock");
    }

    #[test]
    fn a_limit_of_one_admits_exactly_one_holder() {
        let dir = tempfile::tempdir().unwrap();
        let _only = acquire_in(dir.path(), 1).unwrap();
        assert!(acquire_in(dir.path(), 1).is_none());
    }

    /// A slot held by a process that is `SIGKILL`ed must come back.
    ///
    /// The holder is this very test binary re-invoked with `LEASE_HOLD_DIR` set
    /// to run only [`lease_holder_child`]; that child takes one slot and sleeps.
    /// Killing it with `-9` skips any unwinding, so the only thing that can free
    /// the slot is the kernel dropping the `flock` on process exit — which is
    /// exactly the property that keeps the quota from leaking slots.
    #[test]
    fn a_slot_held_by_a_dead_process_is_reclaimed() {
        let dir = tempfile::tempdir().unwrap();
        let mut holder = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "lease::tests::lease_holder_child", "--nocapture"])
            .env("LEASE_HOLD_DIR", dir.path())
            .spawn()
            .expect("re-invoke the test binary as a slot holder");

        // Wait until the child actually holds the only slot.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut held = false;
        while std::time::Instant::now() < deadline {
            if acquire_in(dir.path(), 1).is_none() {
                held = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(held, "子进程必须在时限内占住唯一的名额");

        test_support::terminate_hard(&mut holder);

        // Kernel releases the flock asynchronously with process teardown.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut reclaimed = false;
        while std::time::Instant::now() < deadline {
            if acquire_in(dir.path(), 1).is_some() {
                reclaimed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            reclaimed,
            "SIGKILL 之后名额必须可回收，否则额度会被永久占死"
        );
    }

    /// The slot holder, run only when re-invoked with `LEASE_HOLD_DIR` set.
    ///
    /// In a normal `cargo test` run the variable is absent and this returns
    /// immediately, so it never interferes with the suite.
    #[test]
    fn lease_holder_child() {
        let Ok(dir) = std::env::var("LEASE_HOLD_DIR") else {
            return;
        };
        let _lease = acquire_in(Path::new(&dir), 1).expect("holder must get the only slot");
        println!("LEASE-HELD");
        std::thread::sleep(Duration::from_secs(30));
    }
}
