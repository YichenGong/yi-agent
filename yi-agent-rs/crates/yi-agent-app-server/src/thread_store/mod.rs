//! thread 会话持久化:SQLite(`threads.db`)承载 items 与 LLM 上下文,`.meta.json`
//! 承载会话身份,`.partial.json` 承载崩溃残留的进行中 turn。
//!
//! 目录布局 `<workdir>/.yi-agent/threads/`:
//! - `threads.db`            WAL 模式 SQLite:`thread_items`(可分页的展示行)+
//!   `thread_context`(最新一份 `messages` / `usage` / 累计 `totals`)
//! - `<thread_id>.jsonl`     旧版只追加日志;首次访问时懒迁移进 `threads.db` 并改名为
//!   `<thread_id>.jsonl.migrated`(保留原文件便于排查,不再读写)
//! - `<thread_id>.meta.json` 可变,整体原子重写
//! - `<thread_id>.partial.json` 进行中 turn 的 checkpoint

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod db;
mod fork;
mod lock;
mod meta;
mod policy;
#[cfg(any(test, feature = "test-support"))]
mod test_support;
#[cfg(test)]
mod tests;
mod turn_commit;
mod turns;

pub(crate) use db::TranscriptScan;
pub use lock::{
    ThreadBusy, ThreadLockError, ThreadWriterLock, acquire_thread_lock, thread_lock_path,
};
pub use meta::{ThreadMeta, ThreadMode, TurnFinishMeta, TurnFinishMetaResult};
pub use policy::{
    AVATAR_MAX_BYTES, AVATAR_MAX_SCALARS, LEAD_ROLE, TAG_IDS, is_lead_meta, is_valid_tag,
    normalize_avatar,
};
pub(crate) use policy::{assign_pin_seqs, title_from};
pub use turn_commit::{
    ClearHistoryMetaReport, OpeningUserPrompt, PreparedTurnRecord, TurnRecordInput,
    prepare_turn_record,
};
pub use turns::{
    LoadedThread, PartialTurn, ReadItemLookup, ReadItemsPage, ReadItemsQuery, TurnLine,
    TurnTimingRecord, TurnUsage, UsageTotals,
};
// 只在 `turns` 内部使用，但历史上是模块级 `pub(crate)` 路径，保留以免下游路径失效。
#[allow(unused_imports)]
pub(crate) use turns::{DEFAULT_BEFORE_PAGE_LIMIT, MAX_READ_ITEMS_LIMIT};

/// 纯存储层:不依赖协议/agent 之外的状态。
pub struct ThreadStore {
    root: PathBuf,
    /// 串行化 meta 的读-改-写:driver 的 `touch` 与主循环的 `rename` 会并发写同一文件。
    meta_lock: std::sync::Mutex<()>,
    /// 串行化懒迁移的冷路径。`ThreadStore` 经 `Arc` 跨 `spawn_blocking` 共享,
    /// 同一时刻只允许一个线程把某个 `<id>.jsonl` 搬进 SQLite。
    migrate_lock: std::sync::Mutex<()>,
    /// 已经检查/完成过迁移的 thread id。热路径只锁它 + `contains`,**不**做任何
    /// 文件 stat 或 SQL——这是 `ensure_migrated` 的开销上限。
    migrated_checked: std::sync::Mutex<std::collections::HashSet<String>>,
    /// 实时预览台开关。每请求/每事件现调一次（与 `lead_gate` 同形），故用户在
    /// 运行中拨开关立即生效。挂在 store 上而不是 `AppState`/`ThreadSession`：store
    /// 的 `Arc` 同时被 driver（工具录制钩子、`turn/start` 自动回正）与 RPC 层
    /// （`preview/*`）持有，是唯一一处两条路径都能零参数触达的共享状态。
    preview_gate: crate::feature_gates::FeatureGate,
    /// 每个 thread 一份、跨 RPC 与 driver **共享**的快照仓库（内部已串行化）。
    ///
    /// 必须共享同一实例：旧流程里 RPC 与 driver 各 `new` 一个，两个 `Mutex`
    /// 各守一张 manifest，于是「录制步号」与「checkout 读取」会各看各的缓存、
    /// 互相丢更新。这里按 thread id 缓存成 `Arc`，让两条路径拿到同一把锁。
    /// 仅在 `preview_gate` 为真时才会真正落盘（`PreviewSnapshotStore::new` 不建目录）。
    preview_stores: std::sync::Mutex<
        std::collections::HashMap<String, Arc<crate::preview_snapshot::PreviewSnapshotStore>>,
    >,
}

impl ThreadStore {
    pub fn new(workdir: &Path) -> Self {
        Self {
            root: workdir.join(".yi-agent").join("threads"),
            meta_lock: std::sync::Mutex::new(()),
            migrate_lock: std::sync::Mutex::new(()),
            migrated_checked: std::sync::Mutex::new(std::collections::HashSet::new()),
            // 生产入口读进程级 `live_preview` 闸门（`preferences.json` 的
            // `live_stage_enabled` 经 `ui/settings/write` 热切换）。
            preview_gate: crate::feature_gates::live_preview_gate(),
            preview_stores: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// 替换实时预览台的开关判定（测试注入，或将来做运行期热切换入口）。
    ///
    /// 生产不调它——`new` 已装好 `feature_gates::live_preview_gate()`（进程级
    /// `AtomicBool`，由启动载入与 `ui/settings/write` 热切换）。测试用它把开关钉成
    /// 固定值，避免依赖其他测试对进程级 `preferences.json` / 原子闸门的改动。
    #[must_use]
    pub fn with_preview_gate(mut self, gate: crate::feature_gates::FeatureGate) -> Self {
        self.preview_gate = gate;
        self
    }

    /// 实时预览开关此刻是否开启。
    pub(crate) fn preview_enabled(&self) -> bool {
        (self.preview_gate)()
    }

    /// 本 thread 的快照仓库（同一 store 内按 thread id 缓存，故 RPC 与 driver
    /// 拿到同一 `Arc`）。`storage_root` 为实验数据根（`~/.yi-agent`）。
    ///
    /// 构造 `PreviewSnapshotStore` 不建目录：只有真正 `record_step` / `checkout`
    /// 时才落盘，开关关闭时磁盘上不会多出空快照目录。
    pub(crate) fn preview_store(
        &self,
        thread_id: &str,
        storage_root: &Path,
    ) -> Arc<crate::preview_snapshot::PreviewSnapshotStore> {
        let mut map = self
            .preview_stores
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(store) = map.get(thread_id) {
            return Arc::clone(store);
        }
        let store = Arc::new(crate::preview_snapshot::PreviewSnapshotStore::new(
            storage_root.join("preview-snapshots"),
            thread_id,
            self.workdir().to_path_buf(),
        ));
        map.insert(thread_id.to_string(), Arc::clone(&store));
        store
    }

    /// 本 store 已缓存的所有 thread 快照仓库。
    ///
    /// 关掉实验开关时要把**每一个**已加载会话从回放态还原到 LIVE（spec §3.3）：
    /// 面板卸载后用户再也没有「回到 LIVE」按钮，只有服务端能统一收口。这里只返回
    /// 已缓存的实例——从未碰过预览的会话根本没有条目，也就不需要还原。
    pub(crate) fn cached_preview_stores(
        &self,
    ) -> Vec<Arc<crate::preview_snapshot::PreviewSnapshotStore>> {
        let map = self
            .preview_stores
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.values().map(Arc::clone).collect()
    }

    /// 清掉一个会话的快照缓存与磁盘目录（`thread/delete` 成功后调用，spec §3.10）。
    ///
    /// 顺序是先摘缓存再删目录：缓存里的旧 `Arc` 一旦被 RPC/driver 继续复用，就会
    /// 在目录已删后把所有步号与基线内存态带进下一个同 id 会话。删除失败只告警，
    /// 不阻断会话删除——残留目录是可清理的垃圾，删会话失败却是用户操作失败。
    pub(crate) fn purge_preview_store(&self, thread_id: &str, storage_root: &Path) {
        {
            let mut map = self
                .preview_stores
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.remove(thread_id);
        }
        let dir = storage_root.join("preview-snapshots").join(thread_id);
        if !dir.exists() {
            return;
        }
        if let Err(error) = std::fs::remove_dir_all(&dir) {
            tracing::warn!(
                thread_id,
                path = %dir.display(),
                %error,
                "failed to remove preview snapshot directory"
            );
        }
    }

    /// 存储根(`<cwd>/.yi-agent/threads`)。
    ///
    /// 供调用方从 root 反推会话工作区——`thread/delete` 分支拿不到 cwd(`server.rs`
    /// 的 `detach_unused_runtimes` 注释明确警告不要为此改 `store_lookup` 签名),
    /// 附件清理需要它(见设计 §6(d))。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 该 store 所属的工作区（`root()` 是它下面的 `.yi-agent/threads`）。
    ///
    /// 测试与调用方要构造一份「cwd 与 store 对得上」的 meta：直接由 store 反推，
    /// 比再传一遍路径更不容易写错（写错的表现是冷读报「没有可继承的历史」）。
    /// Where this workspace keeps the per-conversation resume credentials.
    ///
    /// Kept beside `threads/` rather than inside a thread directory: a fork copies
    /// a thread wholesale, and a copied credential would let two conversations
    /// claim one daemon container. `fork_thread` therefore never touches it, and a
    /// forked conversation mints its own secret on first use.
    pub fn session_identity_directory(&self) -> PathBuf {
        self.workdir().join(".session-identities")
    }

    pub fn workdir(&self) -> &Path {
        self.root
            .parent()
            .and_then(|p| p.parent())
            .unwrap_or(&self.root)
    }

    pub(crate) fn meta_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.meta.json"))
    }

    pub(crate) fn log_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.jsonl"))
    }

    /// 已懒迁移过的旧日志。迁移成功后 `<id>.jsonl` 原子改名到这里,不再读写。
    pub(super) fn migrated_log_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.jsonl.migrated"))
    }

    pub(crate) fn partial_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.partial.json"))
    }

    /// 本 store 的 SQLite 句柄。每次调用都很轻(只存一个 `PathBuf`,连接按需打开)。
    pub(in crate::thread_store) fn db(&self) -> db::ThreadDb {
        db::ThreadDb::new(self.root.join("threads.db"))
    }

    /// 组长只读视野的统一入口：一次有界扫描，**零磁盘副作用**。
    ///
    /// 判定顺序（与旧 `lead_index::scan_transcript` 一致，但存在性判定不经过
    /// [`ThreadStore::exists`]——那会落到 `log_exists` 的 live 只读打开并留下
    /// `-shm`/`-wal`）：
    /// 1. id 非法 ⇒ `Ok(None)`（与 [`ThreadStore::exists`] 同口径）；
    /// 2. `<id>.jsonl` 还在 ⇒ [`db::scan_legacy_log`] 流式读，**不迁移**；
    /// 3. 否则只读打开 `threads.db`（[`db::open_read_only`]）：
    ///    - 库不存在 ⇒ 有 `.meta.json`（只剩 meta 的极老空会话）给空
    ///      `TranscriptScan`，否则 `Ok(None)`；
    ///    - 库存在且无 `.meta.json` ⇒ 先确认库里确有该 thread 的行
    ///      （[`db::has_thread_data_on_readonly`]），没有 ⇒ `Ok(None)`；
    /// 4. 确认存在 ⇒ [`db::scan`]。
    ///
    /// 这条路径**绝不**调用 `ensure_migrated` 或 `self.db()`：不创建
    /// `threads.db` / `-wal` / `-shm`，不把 legacy `.jsonl` 搬进 SQLite。
    pub(crate) fn scan_transcript_readonly(
        &self,
        thread_id: &str,
        keep_tail: usize,
    ) -> io::Result<Option<TranscriptScan>> {
        if !valid_id(thread_id) {
            return Ok(None);
        }

        let legacy = self.log_path(thread_id);
        if legacy.exists() {
            return db::scan_legacy_log(&legacy, keep_tail).map(Some);
        }

        let has_meta = self.meta_path(thread_id).exists();
        let Some(conn) = db::open_read_only(&self.root.join("threads.db"))? else {
            return Ok(has_meta.then(TranscriptScan::default));
        };
        if !has_meta && !db::has_thread_data_on_readonly(&conn, thread_id)? {
            return Ok(None);
        }
        db::scan(&conn, thread_id, keep_tail).map(Some)
    }

    /// 确保 `<id>.jsonl`(若存在)已经搬进 SQLite。
    ///
    /// 热路径只锁 `migrated_checked` 并 `contains`:零 stat、零 SQL。冷路径持
    /// `migrate_lock` 后**再查一次**,避免两个线程同时为同一 id 白跑迁移。
    ///
    /// 事务先提交、再改名为 `.migrated`:
    /// - 提交前崩溃 ⇒ SQLite 自动回滚,`.jsonl` 原样保留,下次重新迁移;
    /// - 提交后、改名(删旧文件)前崩溃 ⇒ `migrate_if_empty` 见到已有行返回
    ///   `false`(幂等),仍会走到改名,不会重复插入。
    pub(super) fn ensure_migrated(&self, id: &str) -> io::Result<()> {
        {
            let checked = self
                .migrated_checked
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if checked.contains(id) {
                return Ok(());
            }
        }

        let _guard = self
            .migrate_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let checked = self
                .migrated_checked
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if checked.contains(id) {
                return Ok(());
            }
        }

        let log = self.log_path(id);
        if log.exists() {
            // 宽松读(损坏行跳过并记 stderr),与旧 `load` 的容错一致。
            let (items, messages, usage, totals) = self.read_log(id);
            self.db()
                .migrate_if_empty(id, &items, &messages, usage.as_ref(), &totals)?;
            // 源文件迁移（`.jsonl` → `.jsonl.migrated`）：失败要保留源日志，
            // 不用会在失败时删源的 `replace_file_atomic`。
            match std::fs::rename(&log, self.migrated_log_path(id)) {
                Ok(()) => {}
                // 并发进程/线程已先迁移并改名:不是错误。
                Err(ref e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }

        self.migrated_checked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id.to_string());
        Ok(())
    }

    /// thread 是否已知:meta、未迁移的旧日志、或 SQLite 里已有它的行,任一成立即算。
    ///
    /// 这是 `load` / `read_items_page` 判定「unknown thread」的唯一入口,`None`
    /// 由调用方映射成 `unknown_thread`。
    pub(super) fn thread_known(&self, id: &str) -> io::Result<bool> {
        if self.meta_path(id).exists() || self.log_path(id).exists() {
            return Ok(true);
        }
        self.db().has_thread_data(id)
    }

    pub fn create(&self, meta: &ThreadMeta) -> io::Result<()> {
        if !valid_id(&meta.thread_id) {
            return Err(invalid_id(&meta.thread_id));
        }
        std::fs::create_dir_all(&self.root)?;
        let bytes = serde_json::to_vec_pretty(meta).map_err(io_err)?;
        write_atomic(&self.meta_path(&meta.thread_id), &bytes)
    }

    /// thread 是否已知(meta、未迁移的旧日志、或 SQLite 里的行任一存在)。
    pub fn exists(&self, id: &str) -> bool {
        if !valid_id(id) {
            return false;
        }
        self.meta_path(id).exists() || self.log_exists(id)
    }

    /// 该 thread 的 `.meta.json` 是否存在。纯一次 `stat`：不打开 SQLite、不读 JSON。
    ///
    /// 供「只关心是否已落盘」的调用方（`thread/start` 防覆盖检查、反向索引校验）
    /// 使用，避免为一个新 UUID 开出空的 `threads.db`。
    pub fn meta_exists(&self, id: &str) -> bool {
        valid_id(id) && self.meta_path(id).exists()
    }

    /// 该 thread 是否有不需要开 SQLite 就能看到的痕迹（`.meta.json` 或未迁移的
    /// `.jsonl`）。纯 `stat`，**绝不创建 `threads.db`**。
    ///
    /// 用于冷会话两阶段探测的第一遍：绝大多数会话都有 `.meta.json`，这一遍就能
    /// 定位；只有极老的「只有 SQLite 行、无 meta」会话才会落到第二遍 `exists`。
    pub(crate) fn exists_without_db(&self, id: &str) -> bool {
        valid_id(id) && (self.meta_path(id).exists() || self.log_path(id).exists())
    }

    /// 删除该 thread 的全部痕迹;缺失不算错误。返回删除前是否存在。
    ///
    /// 删 `.meta.json` / `.jsonl` / `.jsonl.migrated` / `.partial.json` 四个文件
    /// 加 SQLite 里的行。持 `meta_lock`,与 `update_meta` 串行:否则并发的 `touch`
    /// 可能在删除后把已读到的 meta 重新写回,留下一个无日志的幽灵 thread。
    ///
    /// 必须从 `migrated_checked` 移除 id:否则同 id 重建的 thread 会因「已检查过
    /// 迁移」而永远跳过迁移(它的新 `.jsonl` 不会被搬进库)。
    pub fn delete(&self, id: &str) -> io::Result<bool> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        let _guard = self
            .meta_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let meta = self.meta_path(id);
        let log = self.log_path(id);
        let migrated = self.migrated_log_path(id);
        let partial = self.partial_path(id);
        let existed = meta.exists()
            || log.exists()
            || migrated.exists()
            || partial.exists()
            || self.db().has_thread_data(id).unwrap_or(false);
        self.db().delete_thread(id)?;
        for p in [meta, log, migrated, partial] {
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(ref e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        self.migrated_checked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(id);
        Ok(existed)
    }

    /// 清空一个 thread 的**对话记录**，保留它的身份。
    ///
    /// 只删 `.jsonl`，保留 `.meta.json`：thread 仍在 `list()` 里、仍能 `resume`
    /// （回放为空），标题 / cwd / 权限模式不变。这是 `/clear` 的持久化语义——
    /// 若只清内存而不删日志，`resume` 会把旧消息回放回来，用户以为清空了实则没有。
    pub fn truncate(&self, id: &str) -> io::Result<bool> {
        if !valid_id(id) {
            return Err(invalid_id(id));
        }
        // 与 `delete` 一样持锁：避免与并发 `update_meta` 交错。
        let _guard = self
            .meta_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let log = self.log_path(id);
        let migrated = self.migrated_log_path(id);
        let existed =
            log.exists() || migrated.exists() || self.db().has_thread_data(id).unwrap_or(false);
        // 迁移后的内容躺在 SQLite 里,不清库就只是清了几张已经空了的旧文件。
        self.db().delete_thread(id)?;
        for p in [&log, &migrated] {
            match std::fs::remove_file(p) {
                Ok(()) => {}
                Err(ref e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        // `/clear` 语义：连进行中的 checkpoint 一起丢弃，否则重启后它会
        // 把已清空的上下文又拼回来。
        if let Err(e) = self.clear_partial(id) {
            eprintln!("[app-server] failed to clear partial turn ({id}): {e}");
        }
        Ok(existed)
    }
}

/// 读一个可选文件：只有 `NotFound` 是「没有」，其余 I/O 错误一律上抛。
///
/// 宽松入口（`read_partial` / `read_log`）用 `.ok()` 把读错压成「没有」；恢复
/// 原会话不能这样——「读不了」和「不存在」在恢复语义下是相反的结论。
pub(crate) fn read_optional_text(path: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// canonical 比较用：路径不存在或不可 canonical 时退回原样，好让比较仍然确定。
pub(crate) fn canonical_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn io_err(e: serde_json::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

/// 该串是否可能是一个 thread id。
///
/// 驱动侧在校验 `resume_append` 的绑定时要用它:一个明显不是 id 的串该报
/// `ThreadNotFound`(插件的绑定坏了),而不是等到严格读才以 I/O 错误出现,
/// 那样插件只能按「不确定」处理。
pub(crate) fn is_valid_thread_id(id: &str) -> bool {
    valid_id(id)
}

/// Generated ids look like `thread-<uuid>`; allow only a conservative charset so
/// an id can never name a path outside the store root or a nested file.
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn invalid_id(id: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("invalid thread id: {id:?}"),
    )
}

/// epoch 毫秒。
pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 用临时文件 + rename 原子替换,避免半写状态。
///
/// 临时名带 pid + 进程内递增序号:同一文件可能有多个写者(driver 的 touch 与
/// 主循环的 rename),固定名会互相截断。
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(format!(".tmp.{}.{}", std::process::id(), seq));
    let tmp = PathBuf::from(tmp_name);
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(e) = yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}
