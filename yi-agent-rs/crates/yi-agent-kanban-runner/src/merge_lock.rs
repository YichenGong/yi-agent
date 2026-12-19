//! 每项目一把合并闸：同一项目任意时刻至多一个合并在执行。
//!
//! 与 `plugin.lock` 同理由：flock 由内核在持有进程退出（含 SIGKILL）时释放，
//! PID 文件做不到。锁文件在释放时**不 unlink**，否则会出现两个 inode 各持锁。
//! 锁本身统一走 [`crate::file_lock`]——crate 内唯一调用 `flock` 的地方，它负责
//! 打开方式与「永不 unlink」这两条硬不变量。

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub struct MergeLock {
    /// 关闭这个描述符就是全部释放协议，所以它从不被读——只为把锁按住而保活。
    _lock: crate::file_lock::FileLock,
    path: PathBuf,
}

impl std::fmt::Debug for MergeLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MergeLock")
            .field("path", &self.path)
            .finish()
    }
}

impl MergeLock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// 谁拿着合并名额。`flock` 的 fd 不能跨进程读内容，故另落一个小文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub card_id: String,
    pub pid: u32,
    pub since: String,
}

/// 一次取名额的结局。`Reclaimed` 表示上一位持有者已经死了、记录被接管。
#[derive(Debug)]
pub enum MergeAttempt {
    Granted(MergeLock),
    /// 有人正拿着：带上它的卡号，好让人知道在等谁。
    Busy {
        card_id: String,
        pid: u32,
    },
    Reclaimed(MergeLock),
}

fn holder_path(state_dir: &Path) -> PathBuf {
    state_dir.join("merge.lock.holder")
}

/// 读 holder 记录。文件缺失或写坏了都回 `None`——记录只是**说明**，
/// 真实性由 `flock` 本身保证。
pub fn read_holder(state_dir: &Path) -> Option<Holder> {
    let text = std::fs::read_to_string(holder_path(state_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 严格读 holder 记录:只有文件**不存在**才回 `None`。
///
/// 决策路径(启动恢复、调度、离线恢复)必须用这个:一份写坏的 holder 代表的
/// 可能是「有东西正在合并」,把它读成「没有」就等于放行第二个合并。宽松的
/// [`read_holder`] 只留给**只做显示**的地方(CLI 状态输出),它吞错是因为
/// 一行说明文字不该让命令失败。
pub fn read_holder_strict(state_dir: &Path) -> Result<Option<Holder>, String> {
    let path = holder_path(state_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "could not read the merge holder record {}: {error}",
                path.display()
            ));
        }
    };
    let holder: Holder = serde_json::from_str(&text).map_err(|error| {
        format!(
            "the merge holder record {} is corrupt: {error}; \
             refusing to treat it as unheld",
            path.display()
        )
    })?;
    Ok(Some(holder))
}

/// 原子地发布 holder 记录：写临时文件、`sync_all`、再 rename。
///
/// `sync_all` 与 `persist.rs` / `operations.rs` / `merge_attempt.rs` 对齐：没有
/// 它，rename 可能先于内容落盘被别的进程看到——记录存在但内容为空/半截，
/// 严格读法会把它判成「写坏了」，等于让一场正在进行的合并报错。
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
    replace_file_atomic(&tmp, &path)
        .map_err(|error| format!("could not publish {}: {error}", path.display()))
}

/// 原子替换：Unix 直接 `fs::rename`；Windows 上杀软/索引器可能短暂占用目标文件，
/// `rename` 会瞬时返回 `PermissionDenied` / `AlreadyExists`，按 10/20/30/40/50 ms
/// 退避重试。
fn replace_file_atomic(tmp: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(not(windows))]
    {
        std::fs::rename(tmp, dst)
    }
    #[cfg(windows)]
    {
        const BACKOFF_MS: [u64; 5] = [10, 20, 30, 40, 50];
        let mut attempt = 0;
        loop {
            match std::fs::rename(tmp, dst) {
                Ok(()) => return Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::AlreadyExists
                    ) && attempt < BACKOFF_MS.len() =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(BACKOFF_MS[attempt]));
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// 只有当记录**确实是这张卡、且 pid 是本进程**时才删。
///
/// 为什么需要 pid:同一张卡可能先后被两个进程登记。只按卡号比较,后一个进程
/// 就会把前一个仍在持有的记录删掉,留下一把"没人认领的锁"——显示上看不出谁在
/// 合并,旧版恢复逻辑也无从判断。带上 pid,删除就只可能是"我自己的记录"。
pub fn clear_holder_if_matches(state_dir: &Path, card_id: &str, pid: u32) -> bool {
    match read_holder(state_dir) {
        Some(holder) if holder.card_id == card_id && holder.pid == pid => {
            clear_holder(state_dir);
            true
        }
        _ => false,
    }
}

/// 删掉 holder 记录。文件本就不在也算成功。
pub fn clear_holder(state_dir: &Path) {
    let _ = std::fs::remove_file(holder_path(state_dir));
}

/// `pid` 还活着吗。`ESRCH` 才算消失；`EPERM` 视为存在（别人的进程也是活的）。
#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let outcome = unsafe { libc::kill(pid as i32, 0) };
    if outcome == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// `pid` 还活着吗。Windows 上没有信号 0，改用打开进程句柄后零超时等待：
/// 句柄能打开且尚未被打上 signaled（即 `WaitForSingleObject` 超时）说明进程
/// 仍在运行；`OpenProcess` 因权限（`ERROR_ACCESS_DENIED`，例如更高完整性级别或
/// 其他用户的进程）打不开时视为存在，对齐 Unix 的 `EPERM` 语义；其余打不开
/// （已退出、pid 为 0）一律按不存在处理。
#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    if pid == 0 {
        return false;
    }
    // `WaitForSingleObject` 要求句柄带 `SYNCHRONIZE` 权限；只给
    // `PROCESS_QUERY_LIMITED_INFORMATION` 会让等待返回 `WAIT_FAILED`（拒绝访问），
    // 把活进程误判成死的。
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: `OpenProcess` 只读内核状态；返回的句柄非空时由本函数
    // `CloseHandle` 关闭，`WaitForSingleObject` 对合法句柄只做零超时查询。
    unsafe {
        let handle = OpenProcess(access, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let alive = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        alive
    }
}

/// holder 记录里的进程还活着吗。给「记录在、但没人真持有」的残留判定用。
pub fn holder_alive(holder: &Holder) -> bool {
    pid_alive(holder.pid)
}

/// 取名额并记下持有者。
///
/// 拿到 `flock` 说明没有活着的进程在合并；此时若 holder 记录里的 pid 已经消失，
/// 说明上一位持有者崩在两次写之间——记录被接管，回 `Reclaimed`。
pub fn acquire_with_holder(state_dir: &Path, card_id: &str) -> Result<MergeAttempt, String> {
    // 先读记录再取锁:锁一旦拿到,记录就只可能是上一任留下的。
    let previous = read_holder_strict(state_dir)?;
    let lock = match acquire(state_dir) {
        Some(lock) => lock,
        None => {
            // 有活着的持有者。记录写坏时我们已经在上一步报错了;这里记录缺失
            // 说明对方还没写完 holder,卡片号未知就是未知,不编造。
            let holder = previous.unwrap_or(Holder {
                card_id: String::new(),
                pid: 0,
                since: String::new(),
            });
            return Ok(MergeAttempt::Busy {
                card_id: holder.card_id,
                pid: holder.pid,
            });
        }
    };
    let reclaimed = previous
        .as_ref()
        .is_some_and(|holder| !pid_alive(holder.pid));
    // 写不进 holder 就不能说「我拿到了」:调用方会据此认为门的归属已经记下,
    // 而显示/旧版恢复全靠这条记录。fatal 一下把锁一起还回去,让上层当失败处理。
    write_holder(
        state_dir,
        &Holder {
            card_id: card_id.to_string(),
            pid: std::process::id(),
            since: chrono::Local::now().to_rfc3339(),
        },
    )
    .map_err(|error| {
        format!(
            "could not record the merge holder for card {card_id}: {error}; \
             the gate was not taken"
        )
    })?;
    Ok(if reclaimed {
        MergeAttempt::Reclaimed(lock)
    } else {
        MergeAttempt::Granted(lock)
    })
}

/// 取 `<state_dir>/merge.lock` 的独占锁；已被占用返回 `None`。
///
/// 锁随 fd 关闭由内核释放（含 `SIGKILL`），所以**不在 drop 时 unlink**：删除
/// 文件会让另一个进程在旧 inode 上持锁、在新 inode 上再取到锁，等于没锁。
/// 父目录由 [`crate::file_lock::FileLock::try_lock`] 负责创建。
pub fn acquire(state_dir: &Path) -> Option<MergeLock> {
    let path = state_dir.join("merge.lock");
    match crate::file_lock::FileLock::try_lock(&path) {
        Ok(crate::file_lock::TryLockOutcome::Acquired(lock)) => {
            Some(MergeLock { _lock: lock, path })
        }
        Ok(crate::file_lock::TryLockOutcome::Contended) | Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_alive_recognizes_self_and_rejects_zero() {
        assert!(
            pid_alive(std::process::id()),
            "the calling process is alive"
        );
        assert!(!pid_alive(0), "pid 0 is never a live holder");
    }

    #[test]
    fn a_dead_holder_is_reclaimed_instead_of_blocking() {
        let dir = tempfile::tempdir().unwrap();
        // pid 0 永远不会被当作存活进程。
        std::fs::write(
            holder_path(dir.path()),
            r#"{"card_id":"old","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
        )
        .unwrap();
        match acquire_with_holder(dir.path(), "new") {
            Ok(MergeAttempt::Reclaimed(_)) | Ok(MergeAttempt::Granted(_)) => {}
            other => panic!("a dead holder must not block: {other:?}"),
        }
        let holder = read_holder(dir.path()).unwrap();
        assert_eq!(holder.card_id, "new");
    }

    #[test]
    fn a_live_holder_reports_busy_with_its_card() {
        let dir = tempfile::tempdir().unwrap();
        let held = match acquire_with_holder(dir.path(), "card-a") {
            Ok(MergeAttempt::Granted(lock)) => lock,
            other => panic!("expected the first grant, got {other:?}"),
        };
        match acquire_with_holder(dir.path(), "card-b") {
            Ok(MergeAttempt::Busy { card_id, .. }) => assert_eq!(card_id, "card-a"),
            other => panic!("expected busy, got {other:?}"),
        }
        drop(held);
    }

    #[test]
    fn a_corrupt_holder_record_is_not_read_as_unheld() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(holder_path(dir.path()), b"{ not json").unwrap();
        // 显示用的宽松读法保持原样:一行状态文字不该因为坏记录就失败。
        assert!(read_holder(dir.path()).is_none());
        // 但决策路径必须看得见它——否则等于「没人合并」,放行第二个。
        assert!(
            read_holder_strict(dir.path()).is_err(),
            "a corrupt holder must block the decision path"
        );
        assert!(
            acquire_with_holder(dir.path(), "new").is_err(),
            "taking the gate must not silently step over a corrupt record"
        );
    }

    #[test]
    fn a_missing_holder_record_is_the_only_unheld_case() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_holder_strict(dir.path()).unwrap(), None);
    }

    #[test]
    fn a_holder_that_cannot_be_written_is_not_a_grant() {
        let dir = tempfile::tempdir().unwrap();
        // 把 holder 的临时文件位置占成目录:写记录必然失败。
        std::fs::create_dir(holder_path(dir.path()).with_extension("holder.tmp")).unwrap();
        let outcome = acquire_with_holder(dir.path(), "card-a");
        assert!(
            outcome.is_err(),
            "granting without a record leaves the gate unattributable: {outcome:?}"
        );
        // 失败必须把 flock 一起还回去,否则项目此后再也合不了。
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut reopened = false;
        while std::time::Instant::now() < deadline {
            if let Some(lock) = acquire(dir.path()) {
                drop(lock);
                reopened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(reopened, "a failed holder write must not keep the gate");
    }

    #[test]
    fn clearing_the_holder_record_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        clear_holder(dir.path());
        assert!(read_holder(dir.path()).is_none());
    }

    #[test]
    fn one_project_admits_a_single_merger() {
        let dir = tempfile::tempdir().unwrap();
        let held = acquire(dir.path()).expect("first merger takes the gate");
        assert!(held.path().ends_with("merge.lock"));
        assert!(acquire(dir.path()).is_none(), "a second merger must wait");
        drop(held);
        // drop 释放经内核解 flock；有界轮询即可。
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut released = false;
        while std::time::Instant::now() < deadline {
            if let Some(lock) = acquire(dir.path()) {
                drop(lock);
                released = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(released, "the gate reopens after the holder drops it");
    }
}
