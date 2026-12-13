use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// 进程级建议性文件锁句柄。Drop 关闭 fd 时内核自动释放 `flock`，
/// 包括进程崩溃或 `kill -9`。锁文件本身保留不删除，避免与并发打开者发生 inode 竞态。
#[derive(Debug)]
pub struct FileLock {
    _file: File,
}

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

fn open_lock_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
}

fn flock_nonblocking(file: &File, flags: libc::c_int) -> io::Result<bool> {
    let outcome = unsafe { libc::flock(file.as_raw_fd(), flags | libc::LOCK_NB) };
    if outcome == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if matches!(
        error.raw_os_error(),
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
    ) {
        return Ok(false);
    }
    Err(error)
}

pub fn try_acquire_exclusive(path: &Path) -> io::Result<Option<FileLock>> {
    let file = open_lock_file(path)?;
    if flock_nonblocking(&file, libc::LOCK_EX)? {
        Ok(Some(FileLock { _file: file }))
    } else {
        Ok(None)
    }
}

pub fn acquire_shared(path: &Path) -> io::Result<FileLock> {
    let file = open_lock_file(path)?;
    let outcome = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) };
    if outcome == 0 {
        Ok(FileLock { _file: file })
    } else {
        Err(io::Error::last_os_error())
    }
}

/// 非阻塞探测 `path` 上是否已有其他句柄持锁。文件不存在时直接返回 `Ok(false)`，
/// 不产生磁盘副作用。
pub fn is_exclusive_held(path: &Path) -> io::Result<bool> {
    let file = match OpenOptions::new().write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let acquired = flock_nonblocking(&file, libc::LOCK_EX)?;
    Ok(!acquired)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_lock_blocks_second_holder_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = app_server_lock_path(dir.path());

        assert!(!is_exclusive_held(&lock_path).unwrap());

        let first = try_acquire_exclusive(&lock_path)
            .unwrap()
            .expect("first acquire must succeed");
        assert!(is_exclusive_held(&lock_path).unwrap());
        assert!(try_acquire_exclusive(&lock_path).unwrap().is_none());

        drop(first);
        assert!(!is_exclusive_held(&lock_path).unwrap());
        assert!(try_acquire_exclusive(&lock_path).unwrap().is_some());
    }

    #[test]
    fn shared_leases_block_exclusive_until_last_holder_drops() {
        let dir = tempfile::tempdir().unwrap();
        let lease_path = tui_kanban_lease_path(dir.path());

        let lease_1 = acquire_shared(&lease_path).unwrap();
        let lease_2 = acquire_shared(&lease_path).unwrap();
        assert!(try_acquire_exclusive(&lease_path).unwrap().is_none());

        drop(lease_1);
        assert!(
            try_acquire_exclusive(&lease_path).unwrap().is_none(),
            "one shared lease still held"
        );

        drop(lease_2);
        assert!(
            try_acquire_exclusive(&lease_path).unwrap().is_some(),
            "all shared leases released"
        );
    }

    #[test]
    fn is_exclusive_held_returns_false_when_lock_file_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir
            .path()
            .join("nonexistent-subdir")
            .join("app-server.lock");
        assert!(!is_exclusive_held(&missing).unwrap());
        assert!(!missing.exists(), "probing must not create missing files");
    }
}
