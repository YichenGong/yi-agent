//! 进程级建议性文件锁的 store 门面。
//!
//! 锁原语统一在 [`yi_agent_paths::flock`]（零依赖 crate，全工作区唯一调用文件锁
//! 原语的地方）；本模块保留 store 原有的路径 helper 与对外 API 形状。锁文件本身
//! 保留不删除，Drop 关闭 fd 时内核自动释放锁，包括进程崩溃或 `kill -9`。

use std::io;
use std::path::{Path, PathBuf};

pub use yi_agent_paths::flock::FileLock;

pub fn app_server_lock_path(instance_home: &Path) -> PathBuf {
    instance_home.join("app-server.lock")
}

pub fn tui_kanban_lease_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("tui-kanban.lease")
}

pub fn tui_kanban_host_lock_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("tui-kanban-host.lock")
}

pub fn session_driver_lock_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("session-driver.lock")
}

pub fn try_acquire_exclusive(path: &Path) -> io::Result<Option<FileLock>> {
    match yi_agent_paths::flock::try_lock(path)? {
        yi_agent_paths::flock::TryLockOutcome::Acquired(lock) => Ok(Some(lock)),
        yi_agent_paths::flock::TryLockOutcome::Contended => Ok(None),
    }
}

pub fn acquire_shared(path: &Path) -> io::Result<FileLock> {
    yi_agent_paths::flock::acquire_shared(path)
}

/// 非阻塞探测 `path` 上是否已有其他句柄持锁。文件不存在时直接返回 `Ok(false)`，
/// 不产生磁盘副作用。
pub fn is_exclusive_held(path: &Path) -> io::Result<bool> {
    yi_agent_paths::flock::is_exclusive_held(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_helpers_join_the_expected_file_names() {
        let dir = Path::new("/tmp/example");
        assert_eq!(
            app_server_lock_path(dir),
            dir.join("app-server.lock"),
            "desktop online marker path"
        );
        assert_eq!(tui_kanban_lease_path(dir), dir.join("tui-kanban.lease"));
        assert_eq!(
            tui_kanban_host_lock_path(dir),
            dir.join("tui-kanban-host.lock")
        );
        assert_eq!(
            session_driver_lock_path(dir),
            dir.join("session-driver.lock")
        );
    }

    /// API 兼容冒烟：`try_acquire_exclusive` 把 `Contended` 映射为 `Ok(None)`。
    /// 锁行为本身的回归在 `yi-agent-paths::flock` 的单元测试里。
    #[test]
    fn try_acquire_exclusive_maps_contended_to_none() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = app_server_lock_path(dir.path());

        assert!(!is_exclusive_held(&lock_path).unwrap());
        let first = try_acquire_exclusive(&lock_path)
            .unwrap()
            .expect("first acquire must succeed");
        assert!(try_acquire_exclusive(&lock_path).unwrap().is_none());

        drop(first);
        assert!(!is_exclusive_held(&lock_path).unwrap());
        assert!(try_acquire_exclusive(&lock_path).unwrap().is_some());
    }
}
