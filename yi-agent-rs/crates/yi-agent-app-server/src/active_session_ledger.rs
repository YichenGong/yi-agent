//! app-server 重启自动续跑的实时运行态账本（`active-sessions.json`）。
//!
//! 每次 turn 的运行态变化（启动 / 等待审批 / 恢复运行 / 持久模式切换 / 收尾）都
//! 同步落到 `<resident_dir>/active-sessions.json`；进程崩溃或强杀时条目留在磁盘，
//! 重启后由启动自动续跑调度器读取并按 [`select_resumable_entries`] 过滤。
//!
//! 写盘不受 [`crate::auto_resume_gate::AutoResumeGate`] 门控：`active-sessions.json`
//! 是常开的轻量运行态索引，运行中开关是否开启都会记录；该门控只决定进程启动时
//! 是否真正执行自动续跑（由 `run_boot_auto_resume` 检查）。
//!
//! 所有操作在进程内 `Mutex` 下串行化，并在有盘模式下同时持有跨进程文件锁
//! `<resident_dir>/active-sessions.json.lock`（经 `yi_agent_paths::flock`），保证多进程
//! 各自读写账本时不互相覆盖条目；加锁失败只打印警告并降级为不加锁继续运行。
//! 写盘采用「同目录临时文件 + 原子替换」保证原子性（经共享的
//! `yi_agent_paths::fs_atomic::replace_file_atomic`，Windows 上会重试杀软/索引器
//! 造成的瞬时共享冲突）；磁盘损坏或 schema 版本不兼容时打印警告并回退为空表，
//! 绝不阻塞启动。
//!
//! 进程关停收尾前调用 [`ActiveSessionLedger::freeze_for_teardown`] 冻结账本：此后所有
//! 写/删操作成为 no-op，读操作（[`ActiveSessionLedger::load_from_disk`]）保持可用。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

/// 账本站盘文件名（位于 `resident_dir` 下）。
pub const LEDGER_FILE_NAME: &str = "active-sessions.json";
/// 账本跨进程互斥锁文件名（与账本同目录，永不 unlink）。
pub const LEDGER_LOCK_FILE_NAME: &str = "active-sessions.json.lock";
/// 账本 JSON schema 版本；版本不一致时按「不兼容」回退为空表。
pub const LEDGER_SCHEMA_VERSION: u32 = 1;
/// 默认 Stale TTL：24 小时（秒）。
pub const DEFAULT_STALE_TTL_SECS: i64 = 24 * 60 * 60;
/// 同一中断恢复链路允许的最大自动续跑次数（Crash-Loop 熔断阈值）。
pub const MAX_RECOVERY_ATTEMPTS: u32 = 3;
/// 覆盖 Stale TTL 的环境变量名（非负整数秒）。
pub const AUTO_RESUME_TTL_ENV: &str = "YI_AGENT_AUTO_RESUME_TTL_SECS";

/// 账本中记录的会话运行态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerSessionStatus {
    Running,
    AwaitingApproval,
}

/// 一条运行中会话的账本记录（字段与 Spec §3.2.2 逐字一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSessionEntry {
    pub thread_id: String,
    pub cwd: String,
    pub turn_id: String,
    /// 同一中断恢复链路的根 turn_id，用于 Crash-Loop 计数。
    pub root_turn_id: String,
    /// 当前链路已自动续跑的次数（0 = 原始 turn，1 = 第 1 次自动续跑，...）。
    pub recovery_attempts: u32,
    pub status: LedgerSessionStatus,
    pub started_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_ref: Option<String>,
    /// 看板实现卡等被驱动会话的运行时环境变量（如看板句柄）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_session_env: Vec<(String, String)>,
    #[serde(default)]
    pub persistent_mode: bool,
}

/// 账本文件的顶层结构。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ActiveSessionLedgerFile {
    pub version: u32,
    pub sessions: Vec<ActiveSessionEntry>,
}

/// 启动过滤阶段丢弃条目时记录的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    AwaitingApproval,
    StaleTtlExceeded,
    CrashLoopLimitReached,
    WorkdirMissing,
}

/// [`select_resumable_entries`] 的返回值：可续跑条目与带原因的丢弃条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumableSelection {
    pub resumable: Vec<ActiveSessionEntry>,
    pub dropped: Vec<(ActiveSessionEntry, DropReason)>,
}

/// 进程级临时文件名序号，保证并发写盘时临时文件不冲突。
static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// 实时运行态账本。`path` 在构造后不可变，`sessions` 与写盘由内部 `Mutex` 串行化。
pub struct ActiveSessionLedger {
    path: Option<PathBuf>,
    /// 内存镜像：无盘模式（`path == None`）下是唯一数据源；有盘模式下每次操作
    /// 以磁盘内容为准并同步回该镜像。
    sessions: Mutex<Vec<ActiveSessionEntry>>,
    /// 进程关停冻结标记：置位后所有写/删操作成为 no-op（读仍可用）。
    frozen: AtomicBool,
}

impl ActiveSessionLedger {
    /// 基于实例主目录创建账本。
    ///
    /// `resident_dir` 为空时进入无盘模式（`path()` 返回 `None`），只在内存工作，
    /// 不触碰宿主文件系统。
    pub fn new(resident_dir: &Path) -> Self {
        let path = if resident_dir.as_os_str().is_empty() {
            None
        } else {
            Some(resident_dir.join(LEDGER_FILE_NAME))
        };
        Self {
            path,
            sessions: Mutex::new(Vec::new()),
            frozen: AtomicBool::new(false),
        }
    }

    /// 进程进入关停收尾前调用：冻结账本写入与删除，确保 `teardown_threads`
    /// 取消在途 turn 时不会抹除重启待续跑的会话条目。
    pub fn freeze_for_teardown(&self) {
        self.frozen.store(true, Ordering::SeqCst);
    }

    /// 账本是否已因进程关停而冻结。
    pub fn is_frozen(&self) -> bool {
        self.frozen.load(Ordering::SeqCst)
    }

    /// 账本文件路径；无盘模式返回 `None`。
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// 从磁盘读取账本条目（无盘模式返回内存镜像）。
    ///
    /// 文件不存在返回空表；JSON 损坏或版本不兼容时打印警告并返回空表，不 panic。
    pub fn load_from_disk(&self) -> Vec<ActiveSessionEntry> {
        let mut guard = self.lock();
        let _file_lock = self.acquire_file_lock();
        match &self.path {
            Some(path) => {
                let entries = read_entries(path);
                *guard = entries.clone();
                entries
            }
            None => (*guard).clone(),
        }
    }

    /// 记录一条处于 `Running` 状态的会话（同 `thread_id` 覆盖）。
    pub fn record_running(&self, entry: ActiveSessionEntry) {
        if self.is_frozen() {
            return;
        }
        let mut guard = self.lock();
        let _file_lock = self.acquire_file_lock();
        if self.is_frozen() {
            return;
        }
        let mut entries = self.current(&guard);
        match entries
            .iter_mut()
            .find(|existing| existing.thread_id == entry.thread_id)
        {
            Some(existing) => *existing = entry,
            None => entries.push(entry),
        }
        self.persist(&mut guard, entries);
    }

    /// 更新已存在条目的状态与 `updated_at`。条目不存在时 no-op。
    pub fn update_status(&self, thread_id: &str, status: LedgerSessionStatus, now_epoch_secs: i64) {
        self.mutate_existing(|entries| {
            let Some(entry) = entries.iter_mut().find(|e| e.thread_id == thread_id) else {
                return false;
            };
            entry.status = status;
            entry.updated_at = now_epoch_secs;
            true
        });
    }

    /// 更新已存在条目的 `persistent_mode` 与 `updated_at`。条目不存在时 no-op。
    pub fn update_persistent_mode(&self, thread_id: &str, enabled: bool, now_epoch_secs: i64) {
        self.mutate_existing(|entries| {
            let Some(entry) = entries.iter_mut().find(|e| e.thread_id == thread_id) else {
                return false;
            };
            entry.persistent_mode = enabled;
            entry.updated_at = now_epoch_secs;
            true
        });
    }

    /// 移除一条会话记录；条目不存在时不写盘（不创建文件）。
    pub fn remove(&self, thread_id: &str) {
        if self.is_frozen() {
            return;
        }
        let mut guard = self.lock();
        let _file_lock = self.acquire_file_lock();
        if self.is_frozen() {
            return;
        }
        let mut entries = self.current(&guard);
        let before = entries.len();
        entries.retain(|entry| entry.thread_id != thread_id);
        if entries.len() == before {
            return;
        }
        self.persist(&mut guard, entries);
    }

    /// 批量移除会话记录，单次原子写盘；无匹配条目不写盘。
    pub fn remove_many(&self, thread_ids: &[String]) {
        if thread_ids.is_empty() || self.is_frozen() {
            return;
        }
        let mut guard = self.lock();
        let _file_lock = self.acquire_file_lock();
        if self.is_frozen() {
            return;
        }
        let mut entries = self.current(&guard);
        let before = entries.len();
        entries.retain(|entry| !thread_ids.contains(&entry.thread_id));
        if entries.len() == before {
            return;
        }
        self.persist(&mut guard, entries);
    }

    fn lock(&self) -> MutexGuard<'_, Vec<ActiveSessionEntry>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 获取账本跨进程文件锁；无盘模式返回 `None`，加锁失败打印警告并降级为不加锁运行。
    ///
    /// 调用方必须同时持有进程内 `Mutex`（保证同进程线程不争抢同一把文件锁）。
    fn acquire_file_lock(&self) -> Option<yi_agent_paths::flock::FileLock> {
        let path = self.path.as_ref()?;
        let lock_path = path.with_file_name(LEDGER_LOCK_FILE_NAME);
        match yi_agent_paths::flock::lock_blocking(&lock_path) {
            Ok(lock) => Some(lock),
            Err(error) => {
                eprintln!(
                    "[app-server] failed to lock active-session ledger {}: {error}",
                    lock_path.display()
                );
                None
            }
        }
    }

    /// 当前有效条目：有盘模式以磁盘为准，无盘模式用内存镜像。
    fn current(&self, guard: &MutexGuard<'_, Vec<ActiveSessionEntry>>) -> Vec<ActiveSessionEntry> {
        match &self.path {
            Some(path) => read_entries(path),
            None => (*guard).clone(),
        }
    }

    /// 在「读-改-写」形态下只对已存在的条目做修改；闭包返回是否发生变更。
    fn mutate_existing(&self, mutate: impl FnOnce(&mut Vec<ActiveSessionEntry>) -> bool) {
        if self.is_frozen() {
            return;
        }
        let mut guard = self.lock();
        let _file_lock = self.acquire_file_lock();
        if self.is_frozen() {
            return;
        }
        let mut entries = self.current(&guard);
        if !mutate(&mut entries) {
            return;
        }
        self.persist(&mut guard, entries);
    }

    /// 原子写盘（有盘模式）并同步内存镜像。
    fn persist(
        &self,
        guard: &mut MutexGuard<'_, Vec<ActiveSessionEntry>>,
        entries: Vec<ActiveSessionEntry>,
    ) {
        if let Some(path) = &self.path {
            let file = ActiveSessionLedgerFile {
                version: LEDGER_SCHEMA_VERSION,
                sessions: entries.clone(),
            };
            if let Err(error) = write_atomic(path, &file) {
                eprintln!(
                    "[app-server] failed to write active-session ledger {}: {error}",
                    path.display()
                );
            }
        }
        **guard = entries;
    }
}

/// 读取并校验账本文件；缺失、损坏或版本不兼容均回退为空表。
fn read_entries(path: &Path) -> Vec<ActiveSessionEntry> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            eprintln!(
                "[app-server] could not read active-session ledger {}: {error}",
                path.display()
            );
            return Vec::new();
        }
    };
    match serde_json::from_str::<ActiveSessionLedgerFile>(&raw) {
        Ok(file) if file.version == LEDGER_SCHEMA_VERSION => file.sessions,
        Ok(file) => {
            eprintln!(
                "[app-server] ignoring active-session ledger {} with unsupported version {} (expected {})",
                path.display(),
                file.version,
                LEDGER_SCHEMA_VERSION
            );
            Vec::new()
        }
        Err(error) => {
            eprintln!(
                "[app-server] ignoring corrupt active-session ledger {}: {error}",
                path.display()
            );
            Vec::new()
        }
    }
}

/// 原子写盘：同目录临时文件 `active-sessions.json.tmp.<pid>.<seq>` +
/// [`yi_agent_paths::fs_atomic::replace_file_atomic`] 原子替换（rename）覆盖。
///
/// `replace_file_atomic` 已在所有失败路径（非 Windows 的 rename 失败、Windows 的
/// 不可重试错误或重试耗尽）删除临时文件，因此这里无需再手动清理；只有临时文件
/// 写入本身失败时才由本函数清理可能留下的半成品。
fn write_atomic(path: &Path, file: &ActiveSessionLedgerFile) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let payload = serde_json::to_vec_pretty(file).map_err(std::io::Error::other)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(LEDGER_FILE_NAME);
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!("{file_name}.tmp.{}.{seq}", std::process::id()));
    if let Err(error) = std::fs::write(&tmp_path, &payload) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(error);
    }
    yi_agent_paths::fs_atomic::replace_file_atomic(&tmp_path, path)
}

/// 解析 Stale TTL：读 `YI_AGENT_AUTO_RESUME_TTL_SECS`，非法或负值回退默认 24 小时。
pub fn resolve_stale_ttl_secs() -> i64 {
    std::env::var(AUTO_RESUME_TTL_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|secs| *secs >= 0)
        .unwrap_or(DEFAULT_STALE_TTL_SECS)
}

/// 启动过滤：按 Spec §3.3.2 表格顺序判定每条账本记录，保持输入顺序。
pub fn select_resumable_entries(
    entries: Vec<ActiveSessionEntry>,
    now_epoch_secs: i64,
    ttl_secs: i64,
) -> ResumableSelection {
    let mut resumable = Vec::new();
    let mut dropped = Vec::new();
    for entry in entries {
        if entry.status != LedgerSessionStatus::Running {
            dropped.push((entry, DropReason::AwaitingApproval));
            continue;
        }
        if now_epoch_secs.saturating_sub(entry.updated_at) > ttl_secs {
            dropped.push((entry, DropReason::StaleTtlExceeded));
            continue;
        }
        if entry.recovery_attempts >= MAX_RECOVERY_ATTEMPTS {
            dropped.push((entry, DropReason::CrashLoopLimitReached));
            continue;
        }
        if !Path::new(&entry.cwd).is_dir() {
            dropped.push((entry, DropReason::WorkdirMissing));
            continue;
        }
        resumable.push(entry);
    }
    ResumableSelection { resumable, dropped }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(thread_id: &str, cwd: &str) -> ActiveSessionEntry {
        ActiveSessionEntry {
            thread_id: thread_id.to_string(),
            cwd: cwd.to_string(),
            turn_id: format!("turn-{thread_id}"),
            root_turn_id: format!("root-{thread_id}"),
            recovery_attempts: 0,
            status: LedgerSessionStatus::Running,
            started_at: 1_000,
            updated_at: 1_000,
            driver_project: Some("proj".to_string()),
            driver_ref: Some("card-7".to_string()),
            extra_session_env: vec![("KANBAN_HANDLE".to_string(), "h-1".to_string())],
            persistent_mode: false,
        }
    }

    fn disk_entries(dir: &Path) -> Vec<ActiveSessionEntry> {
        ActiveSessionLedger::new(dir).load_from_disk()
    }

    #[test]
    fn record_running_and_reload_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = ActiveSessionLedger::new(dir.path());
        let expected_path = dir.path().join(LEDGER_FILE_NAME);
        assert_eq!(ledger.path(), Some(expected_path.as_path()));

        let entry = sample_entry("thread-1", "/tmp/work");
        ledger.record_running(entry.clone());

        let reloaded = disk_entries(dir.path());
        assert_eq!(reloaded, vec![entry.clone()]);

        // 磁盘 JSON 形状：schema 版本正确、pairs 序列化为数组、可选字段省略。
        let raw = std::fs::read_to_string(dir.path().join(LEDGER_FILE_NAME)).unwrap();
        let file: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(file["version"], LEDGER_SCHEMA_VERSION);
        assert_eq!(
            file["sessions"][0]["extra_session_env"][0][0],
            "KANBAN_HANDLE"
        );
        assert_eq!(file["sessions"][0]["extra_session_env"][0][1], "h-1");
        assert_eq!(file["sessions"][0]["status"], "running");

        // 可选字段为 None / 空时不出现在 JSON 中。
        let mut bare = sample_entry("thread-2", "/tmp/work");
        bare.driver_project = None;
        bare.driver_ref = None;
        bare.extra_session_env = Vec::new();
        ledger.record_running(bare.clone());
        let raw = std::fs::read_to_string(dir.path().join(LEDGER_FILE_NAME)).unwrap();
        let file: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let bare_json = &file["sessions"][1];
        assert!(bare_json.get("driver_project").is_none());
        assert!(bare_json.get("driver_ref").is_none());
        assert!(bare_json.get("extra_session_env").is_none());

        // 同 thread_id 覆盖（upsert）而非追加。
        let mut updated = entry;
        updated.turn_id = "turn-1-restarted".to_string();
        ledger.record_running(updated);
        let reloaded = disk_entries(dir.path());
        assert_eq!(reloaded.len(), 2);
        assert_eq!(reloaded[0].turn_id, "turn-1-restarted");
    }

    #[test]
    fn writes_are_unconditional_and_remove_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = ActiveSessionLedger::new(dir.path());

        // 账本写盘不再受任何门控：三种写方法都直接落盘。
        ledger.record_running(sample_entry("thread-1", "/tmp/work"));
        assert!(dir.path().join(LEDGER_FILE_NAME).exists());
        assert_eq!(
            disk_entries(dir.path())[0].status,
            LedgerSessionStatus::Running
        );

        ledger.update_status("thread-1", LedgerSessionStatus::AwaitingApproval, 2_000);
        let entry = &disk_entries(dir.path())[0];
        assert_eq!(entry.status, LedgerSessionStatus::AwaitingApproval);
        assert_eq!(entry.updated_at, 2_000);

        ledger.update_persistent_mode("thread-1", true, 2_000);
        let entry = &disk_entries(dir.path())[0];
        assert!(entry.persistent_mode);
        assert_eq!(entry.updated_at, 2_000);

        ledger.remove("thread-1");
        assert!(disk_entries(dir.path()).is_empty());
        assert!(
            dir.path().join(LEDGER_FILE_NAME).exists(),
            "remove must clear the entry but keep the ledger file"
        );
    }

    #[test]
    fn status_transitions_and_remove_update_disk() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = ActiveSessionLedger::new(dir.path());
        ledger.record_running(sample_entry("thread-1", "/tmp/work"));
        assert_eq!(
            disk_entries(dir.path())[0].status,
            LedgerSessionStatus::Running
        );

        ledger.update_status("thread-1", LedgerSessionStatus::AwaitingApproval, 2_000);
        let entry = &disk_entries(dir.path())[0];
        assert_eq!(entry.status, LedgerSessionStatus::AwaitingApproval);
        assert_eq!(entry.updated_at, 2_000);

        ledger.update_status("thread-1", LedgerSessionStatus::Running, 2_100);
        let entry = &disk_entries(dir.path())[0];
        assert_eq!(entry.status, LedgerSessionStatus::Running);
        assert_eq!(entry.updated_at, 2_100);

        ledger.update_persistent_mode("thread-1", true, 2_200);
        let entry = &disk_entries(dir.path())[0];
        assert!(entry.persistent_mode);
        assert_eq!(entry.updated_at, 2_200);

        ledger.remove("thread-1");
        assert!(disk_entries(dir.path()).is_empty());
        assert!(dir.path().join(LEDGER_FILE_NAME).exists());

        // 另一实例按 thread_id 清理同一条目同样生效。
        ledger.record_running(sample_entry("thread-2", "/tmp/work"));
        let other = ActiveSessionLedger::new(dir.path());
        other.remove("thread-2");
        assert!(disk_entries(dir.path()).is_empty());

        // 不存在条目的 remove / update 不创建文件。
        let fresh = tempfile::tempdir().unwrap();
        let fresh_ledger = ActiveSessionLedger::new(fresh.path());
        fresh_ledger.remove("ghost");
        fresh_ledger.update_status("ghost", LedgerSessionStatus::Running, 3_000);
        fresh_ledger.update_persistent_mode("ghost", true, 3_000);
        fresh_ledger.remove_many(&["ghost-a".to_string(), "ghost-b".to_string()]);
        assert!(!fresh.path().join(LEDGER_FILE_NAME).exists());
    }

    #[test]
    fn corrupted_json_or_unknown_version_falls_back_to_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LEDGER_FILE_NAME);
        let ledger = ActiveSessionLedger::new(dir.path());

        std::fs::write(&path, "{ not valid json").unwrap();
        assert!(ledger.load_from_disk().is_empty());

        let unknown = ActiveSessionLedgerFile {
            version: 99,
            sessions: vec![sample_entry("thread-9", "/tmp/work")],
        };
        std::fs::write(&path, serde_json::to_string(&unknown).unwrap()).unwrap();
        assert!(ledger.load_from_disk().is_empty());

        // 损坏后仍可正常写入新条目（不会被损坏内容卡死）。
        ledger.record_running(sample_entry("thread-1", "/tmp/work"));
        let reloaded = disk_entries(dir.path());
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].thread_id, "thread-1");
    }

    #[test]
    fn empty_resident_dir_never_writes_to_disk() {
        let ledger = ActiveSessionLedger::new(Path::new(""));
        assert!(ledger.path().is_none());

        ledger.record_running(sample_entry("thread-1", "/tmp/work"));
        ledger.update_status("thread-1", LedgerSessionStatus::AwaitingApproval, 2_000);
        ledger.update_persistent_mode("thread-1", true, 2_100);

        let entries = ledger.load_from_disk();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].status, LedgerSessionStatus::AwaitingApproval);
        assert!(entries[0].persistent_mode);
        assert_eq!(entries[0].updated_at, 2_100);
        assert!(!Path::new(LEDGER_FILE_NAME).exists());

        ledger.remove("thread-1");
        assert!(ledger.load_from_disk().is_empty());
    }

    #[test]
    fn select_resumable_entries_filters_awaiting_approval_stale_crash_loop_and_missing_cwd() {
        let workdir = tempfile::tempdir().unwrap();
        let cwd = workdir.path().to_string_lossy().into_owned();
        let missing_cwd = workdir
            .path()
            .join("does-not-exist")
            .to_string_lossy()
            .into_owned();
        let now = 10_000;
        let ttl = 100;

        let mut valid = sample_entry("ok", &cwd);
        valid.updated_at = now;

        let mut awaiting = sample_entry("awaiting", &cwd);
        awaiting.updated_at = now;
        awaiting.status = LedgerSessionStatus::AwaitingApproval;

        let mut stale = sample_entry("stale", &cwd);
        stale.updated_at = now - ttl - 1;

        let mut crash_loop = sample_entry("crash", &cwd);
        crash_loop.updated_at = now;
        crash_loop.recovery_attempts = MAX_RECOVERY_ATTEMPTS;

        let mut missing = sample_entry("missing", &missing_cwd);
        missing.updated_at = now;

        let selection = select_resumable_entries(
            vec![
                valid.clone(),
                awaiting.clone(),
                stale.clone(),
                crash_loop.clone(),
                missing.clone(),
            ],
            now,
            ttl,
        );

        assert_eq!(selection.resumable, vec![valid]);
        assert_eq!(
            selection.dropped,
            vec![
                (awaiting, DropReason::AwaitingApproval),
                (stale, DropReason::StaleTtlExceeded),
                (crash_loop, DropReason::CrashLoopLimitReached),
                (missing.clone(), DropReason::WorkdirMissing),
            ]
        );

        // 边界：恰好等于 TTL 且 attempts 低于上限仍可续跑；cwd 为文件（非目录）视为缺失。
        let mut edge = sample_entry("edge", &cwd);
        edge.updated_at = now - ttl;
        edge.recovery_attempts = MAX_RECOVERY_ATTEMPTS - 1;
        let file_cwd = workdir.path().join("plain-file");
        std::fs::write(&file_cwd, "x").unwrap();
        missing.cwd = file_cwd.to_string_lossy().into_owned();
        let selection = select_resumable_entries(vec![edge.clone(), missing.clone()], now, ttl);
        assert_eq!(selection.resumable, vec![edge]);
        assert_eq!(
            selection.dropped,
            vec![(missing, DropReason::WorkdirMissing)]
        );
    }

    #[test]
    fn freeze_for_teardown_blocks_remove_and_mutations_while_allowing_reads() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = ActiveSessionLedger::new(dir.path());
        ledger.record_running(sample_entry("thread-keep", "/tmp/work"));
        assert!(!ledger.is_frozen());

        ledger.freeze_for_teardown();
        assert!(ledger.is_frozen());

        // 冻结后所有写/删操作均成为 no-op，不破坏关停快照。
        ledger.remove("thread-keep");
        ledger.remove_many(&["thread-keep".to_string()]);
        ledger.update_status("thread-keep", LedgerSessionStatus::AwaitingApproval, 200);
        ledger.update_persistent_mode("thread-keep", true, 200);
        ledger.record_running(sample_entry("thread-new", "/tmp/work"));

        let on_disk = ledger.load_from_disk();
        assert_eq!(on_disk.len(), 1);
        assert_eq!(on_disk[0].thread_id, "thread-keep");
        assert_eq!(on_disk[0].status, LedgerSessionStatus::Running);
        assert!(!on_disk[0].persistent_mode);
    }

    #[test]
    fn concurrent_ledger_instances_preserve_all_entries_via_file_lock() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let worker_count = 8usize;
        let per_worker = 10usize;

        std::thread::scope(|scope| {
            for worker in 0..worker_count {
                let path = base.clone();
                scope.spawn(move || {
                    // 模拟跨进程：每个线程使用独立的 ActiveSessionLedger 实例（不共享进程内 Mutex）。
                    let ledger = ActiveSessionLedger::new(&path);
                    for idx in 0..per_worker {
                        let id = format!("thread-w{worker}-i{idx}");
                        ledger.record_running(sample_entry(&id, "/tmp/work"));
                    }
                });
            }
        });

        let entries = ActiveSessionLedger::new(dir.path()).load_from_disk();
        assert_eq!(
            entries.len(),
            worker_count * per_worker,
            "independent ledger instances must not clobber each other's entries"
        );
        assert!(
            dir.path().join("active-sessions.json.lock").exists(),
            "file lock must be created beside active-sessions.json"
        );
    }
}
