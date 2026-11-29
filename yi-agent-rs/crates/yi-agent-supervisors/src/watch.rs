//! 保证「登记在册的项目」各自有一个活着的 daemon。
//!
//! 一份逻辑、两个宿主：常驻 watchman（launchd 托管）与 app-server 内循环都调它。
//! 幂等——daemon 已应答就什么都不做；daemon 自身有独占锁，重复探测/拉起不会双起。
//!
//! 这里没有「托管 / 内嵌」之分：运行时只剩内嵌这一条路，本进程自己拥有 daemon，
//! 不会有人替它起一个与它抢同一个 socket 的第二个。

use std::path::{Path, PathBuf};

/// 生产入口：用真实的 daemon 生命周期（复用已应答的 daemon，否则拉起一个）。
pub fn ensure_daemons(projects: &[PathBuf]) {
    ensure_daemons_with(projects, &mut crate::daemon::ensure_running);
}

/// [`ensure_daemons`] on a shared budget: once it is spent, no further daemon is
/// started.
///
/// Checking the budget *between* projects rather than only once up front matters
/// for the contract the caller published: "I did not start anything after the
/// budget" must hold for every project, not just the first one.
pub fn ensure_daemons_until(
    projects: &[PathBuf],
    budget: &yi_agent_lifecycle::deadline::Deadline,
) -> Vec<PathBuf> {
    ensure_daemons_with(projects, &mut |project: &Path| {
        crate::daemon::ensure_running_until(project, budget)
    })
}

/// 注入版：返回本次真正拉起的项目。单个失败只记日志，不影响其余项目。
pub fn ensure_daemons_with(
    projects: &[PathBuf],
    launcher: &mut dyn FnMut(&Path) -> Result<bool, String>,
) -> Vec<PathBuf> {
    let mut started = Vec::new();
    for project in projects {
        match launcher(project) {
            Ok(true) => started.push(project.clone()),
            Ok(false) => {}
            Err(error) => {
                eprintln!(
                    "resident watchman: could not ensure a daemon for {}: {error}",
                    project.display()
                );
            }
        }
    }
    started
}

/// How long one unattended tick may run before giving up.
const GATE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The unattended loop for the process that owns its daemon.
///
/// Reads the registration and ensures each project has a daemon. Returns `None` when
/// the loop must stand down, which is deliberately distinct from `Some(0)` (nothing
/// registered): the first means "this is not my job any more", the second means "my
/// job found no work". Collapsing them would make a stopped loop look like an idle one
/// and keep sleeping forever.
///
/// Only the embedded track remains: the registration is *configuration* ("this
/// project wants a daemon when a frontend is around"), and this process is that
/// frontend. There is no managed frontend to stand down for and no migration marker
/// to honour.
pub fn once_unattended(
    instance_home: &Path,
    resident_dir: &Path,
    ensure: &mut dyn FnMut(&[PathBuf]),
) -> Option<usize> {
    once_unattended_within(
        instance_home,
        resident_dir,
        true,
        &yi_agent_lifecycle::deadline::Deadline::after(GATE_WAIT),
        ensure,
    )
}

/// [`once_unattended`] against a caller-supplied budget.
///
/// `embedded` is kept in the signature because the app-server already knows the
/// answer from its own bring-up and passes it in; with one track it is always
/// `true`. A non-embedded caller stands down: it does not own the daemon and a
/// second one would race the owner for the same socket.
///
/// The budget matters because this whole tick may hold the instance gate: a tick
/// whose budget is spent before it does anything must not go on to start daemons,
/// or the gate is held for work the caller already gave up on.
pub fn once_unattended_within(
    _instance_home: &Path,
    resident_dir: &Path,
    embedded: bool,
    budget: &yi_agent_lifecycle::deadline::Deadline,
    ensure: &mut dyn FnMut(&[PathBuf]),
) -> Option<usize> {
    if !embedded {
        // A caller that does not own the daemon never starts one here.
        return None;
    }
    // Only a *count* of registrations is reported when the budget is gone: nothing
    // was ensured, and `None` would wrongly tell the caller to stand down for good.
    if budget.is_expired() {
        return Some(0);
    }
    Some(once(resident_dir, ensure))
}

/// 读通用登记并交给 `ensure`；返回登记项目数。CLI 与 app-server 共用这一份，
/// 不各自复制「读登记 → ensure」的胶水。
pub fn once(resident_dir: &Path, ensure: &mut dyn FnMut(&[PathBuf])) -> usize {
    let projects = yi_agent_store::resident::list(resident_dir);
    ensure(&projects);
    projects.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A tick must not start daemons on a budget somebody else already spent.
    ///
    /// Starting work after the caller gave up would spend time nobody is waiting
    /// for. `Some(0)` rather than `None`: the instance is still this loop's job,
    /// it just had no time this round.
    #[test]
    fn an_expired_budget_starts_nothing_unattended() {
        let instance = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            yi_agent_store::resident::registry_path(dir.path()),
            "{\"projects\":[{\"project\":\"/tmp/a\"},{\"project\":\"/tmp/b\"}]}",
        )
        .unwrap();
        let seen = RefCell::new(Vec::new());
        let budget = yi_agent_lifecycle::deadline::Deadline::after(std::time::Duration::ZERO);

        let outcome = once_unattended_within(
            instance.path(),
            dir.path(),
            true,
            &budget,
            &mut |projects| {
                seen.borrow_mut().push(projects.len());
            },
        );

        assert_eq!(
            outcome,
            Some(0),
            "an expired tick did no work, but still ran"
        );
        assert!(
            seen.borrow().is_empty(),
            "an expired tick must not ensure any daemon"
        );
    }

    /// The positive witness: the same call with budget left *does* ensure, so the
    /// assertion above is about the budget and not about a tick that never works.
    #[test]
    fn a_live_budget_still_ensures() {
        let instance = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            yi_agent_store::resident::registry_path(dir.path()),
            "{\"projects\":[{\"project\":\"/tmp/a\"}]}",
        )
        .unwrap();
        let seen = RefCell::new(Vec::new());
        let budget =
            yi_agent_lifecycle::deadline::Deadline::after(std::time::Duration::from_secs(5));

        let outcome = once_unattended_within(
            instance.path(),
            dir.path(),
            true,
            &budget,
            &mut |projects| {
                seen.borrow_mut().push(projects.len());
            },
        );

        assert_eq!(outcome, Some(1));
        assert_eq!(seen.borrow().as_slice(), &[1], "the tick must ensure once");
    }

    /// A caller that does not own the daemon must never start one here: a second
    /// embedded daemon would race the owner for the same socket.
    #[test]
    fn a_non_embedded_caller_starts_nothing_unattended() {
        let instance = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        yi_agent_store::resident::require(dir.path(), Path::new("/a"), "example-plugin").unwrap();
        let seen = RefCell::new(Vec::new());

        let outcome = once_unattended_within(
            instance.path(),
            dir.path(),
            false,
            &yi_agent_lifecycle::deadline::Deadline::after(std::time::Duration::from_secs(5)),
            &mut |projects| {
                seen.borrow_mut().push(projects.len());
            },
        );

        assert_eq!(outcome, None);
        assert!(
            seen.borrow().is_empty(),
            "a caller that does not own the daemon must not ensure any daemon"
        );
    }

    #[test]
    fn an_empty_registry_still_reports_that_it_ran() {
        let instance = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let seen = RefCell::new(Vec::new());
        let outcome = once_unattended(instance.path(), dir.path(), &mut |projects| {
            seen.borrow_mut().push(projects.len());
        });
        assert_eq!(outcome, Some(0));
        assert_eq!(*seen.borrow(), vec![0]);
    }

    #[test]
    fn every_registered_project_is_ensured() {
        let projects = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        let seen = RefCell::new(Vec::new());
        ensure_daemons_with(&projects, &mut |project| {
            seen.borrow_mut().push(project.to_path_buf());
            Ok(true)
        });
        assert_eq!(*seen.borrow(), projects);
    }

    #[test]
    fn once_reads_the_registry_and_hands_it_to_the_ensurer() {
        let dir = tempfile::tempdir().unwrap();
        let a = PathBuf::from("/a");
        yi_agent_store::resident::require(dir.path(), &a, "example-plugin").unwrap();
        let mut seen: Vec<PathBuf> = Vec::new();
        let count = once(dir.path(), &mut |projects| seen.extend_from_slice(projects));
        assert_eq!(count, 1);
        assert_eq!(seen, vec![a]);
    }

    #[test]
    fn one_failing_project_does_not_stop_the_others() {
        let projects = vec![
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/c"),
        ];
        let seen = RefCell::new(Vec::new());
        let started = ensure_daemons_with(&projects, &mut |project| {
            seen.borrow_mut().push(project.to_path_buf());
            if project == Path::new("/b") {
                return Err("boom".to_string());
            }
            Ok(true)
        });
        assert_eq!(seen.borrow().len(), 3, "all projects are attempted");
        assert_eq!(started, vec![PathBuf::from("/a"), PathBuf::from("/c")]);
    }
}
