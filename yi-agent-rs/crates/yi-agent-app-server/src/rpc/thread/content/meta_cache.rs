//! 进程级 `.meta.json` 解析缓存，给 `thread/listAll` 用。
//!
//! 为什么需要：`thread/listAll` 每次调用都要遍历每个工作区目录下的全部
//! `.meta.json` 并逐个反序列化。多项目多会话时，每次握手/前台刷新都在重复做
//! 同一批文件读取，而其中绝大多数文件根本没变。
//!
//! 为什么按文件指纹而不是靠写路径清缓存：`ThreadStore` 的每一处写 meta
//! 都走 `tempfile + rename` 原子替换，写入必然产生新 inode 与新的 `mtime`。
//! 指纹还计入 Unix 的 `(dev, ino)`：即使 `mtime` 与字节长度都没变（粗粒度
//! 时钟下等长字段重写），新 inode 也能让缓存立即失效。
//! 因此「文件没变 ⇒ 缓存有效」是结构上成立的，不需要在 `rename` / `delete` /
//! `mark_read` / `set_tag` / `touch` 等十几处写路径手动失效——那种做法漏一处
//! 就是脏读，且没有任何手段能证明没漏。
//!
//! fail-safe：拿不到 `mtime`（极少数文件系统）时不使用缓存、直接读盘，且不写入
//! 缓存条目。宁可多读一次盘，也不serve 一份可能过期的数据。
//!
//! 锁的范围：全局 `Mutex` **只在两次短暂的内存操作里持有**（开始时拍快照、
//! 结束时合并结果），`read_dir` / `stat` / `read_to_string` 全程不持锁。这不是
//! 微优化：`thread/listAll` 会扫多个目录，且历史上就有「某个 `.meta.json` 读不动
//! （FIFO）⇒ 这一次列表卡住」的真实场景（`server/tests/thread_index.rs` 里有对应
//! 测试）。若把文件读放在锁内，那一次卡住会连带把**所有**连接的列表请求一起卡死。

use crate::thread_store::ThreadMeta;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// 单测用的扫描阶段钩子：拿到 `threads_dir`，在锁外、读盘前调用。
#[cfg(test)]
type ScanHook = Box<dyn Fn(&Path) + Send>;

/// 文件指纹：命中缓存的唯一凭据。
///
/// 在 Unix 上同时比对 `(mtime, len, dev, ino)`：`write_atomic` 每次 `tempfile +
/// rename` 必然产生新 inode，即使在粗粒度时钟（如 Linux 4ms/秒级 mtime）下更新
/// 等长字段（例如 13 位 `last_input_at`），也能零额外 syscall 立即失效缓存。
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileFingerprint {
    fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?;
        let len = meta.len();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Some(Self {
                modified,
                len,
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self { modified, len })
        }
    }
}

/// 一个已解析的 meta 及其用于判定的文件指纹。
///
/// `meta` 用 `Arc` 装：扫描前要按目录整体快照一份旧条目，克隆 `Arc` 只是加一次
/// 引用计数，不必把每条 meta 的字符串都复制一遍。
#[derive(Clone)]
struct CachedEntry {
    fingerprint: FileFingerprint,
    meta: Arc<ThreadMeta>,
}

impl CachedEntry {
    /// 指纹相同 ⇒ 磁盘上还是这份内容，缓存条目可直接复用。
    fn same_fingerprint(&self, other: &CachedEntry) -> bool {
        self.fingerprint == other.fingerprint
    }
}

/// 按 `<threads_dir>` 索引的 meta 缓存：`dir_path -> (file_name -> entry)`。
///
/// 以目录为键而不是以 thread id 为键：同一个 thread 只存在于它自己那次
/// `read_dir` 里，按目录索引才能顺带完成「本次没出现 ⇒ 已删除」的清理。
pub(crate) struct ThreadMetaCache {
    dirs: Mutex<HashMap<PathBuf, HashMap<String, CachedEntry>>>,
    /// 累计读盘尝试次数。仅供单测证明「第二次没读盘」，非测试构建中不存在。
    #[cfg(test)]
    reads: std::sync::atomic::AtomicUsize,
    /// 测试钩子：在**快照锁已释放、读盘尚未开始**时调用。单测用它证明扫描阶段
    /// 确实不持锁（钩子阻塞时，另一个目录的扫描仍须能完成）。只取用一次。
    #[cfg(test)]
    scan_hook: Mutex<Option<ScanHook>>,
}

impl ThreadMetaCache {
    pub(crate) fn new() -> Self {
        Self {
            dirs: Mutex::new(HashMap::new()),
            #[cfg(test)]
            reads: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            scan_hook: Mutex::new(None),
        }
    }

    /// 列出 `threads_dir` 下的全部 meta，语义与 `ThreadStore::list()` 逐字一致：
    /// 只认 `*.meta.json`、损坏文件打一行 stderr 后跳过、按
    /// `(sort_key desc, thread_id asc)` 排序。
    ///
    /// 与 `list()` 的唯一差别是：未变更的文件直接复用缓存里的 `ThreadMeta`，
    /// 不打开文件、不反序列化。
    pub(crate) fn list_dir(&self, threads_dir: &Path) -> io::Result<Vec<ThreadMeta>> {
        // ① 持锁拍快照（纯内存）。
        //
        // 快照就是「本次扫描开始时缓存认为的样子」，后面合并时用它做乐观校验：
        // 只有当我们看到的旧状态仍未被别人改过，才允许写入本轮结果。
        let snapshot: HashMap<String, CachedEntry> = {
            let guard = self.dirs.lock().unwrap_or_else(|p| p.into_inner());
            guard.get(threads_dir).cloned().unwrap_or_default()
        };
        // 锁已释放。从这里到 ③ 之间**不碰 `self.dirs`**，所有 IO 都在锁外。

        #[cfg(test)]
        {
            let hook = self
                .scan_hook
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some(hook) = hook {
                hook(threads_dir);
            }
        }

        // ② 无锁读盘。
        let entries = match std::fs::read_dir(threads_dir) {
            Ok(entries) => entries,
            // 目录不存在 ⇒ 空列表，并清掉它可能残留的缓存条目（目录可能被删了
            // 又重建，旧的条目对着的是另一批文件）。
            Err(ref e) if e.kind() == io::ErrorKind::NotFound => {
                self.dirs
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(threads_dir);
                return Ok(Vec::new());
            }
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        // 本轮 `read_dir` 真的见到的文件名：没出现在这里的条目要被清出缓存。
        let mut seen: HashSet<String> = HashSet::new();
        // 本轮要提交给缓存的动作：`Some` = 写入/刷新指纹，`None` = 驱逐。
        let mut updates: HashMap<String, Option<CachedEntry>> = HashMap::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".meta.json") {
                continue;
            }
            seen.insert(name.clone());
            // 指纹取不到（stat 失败 / 无 mtime）时 `fingerprint` 为 `None`，本轮该文件
            // 既不命中缓存、也不写入缓存——纯读盘，行为与改造前等价。
            let fingerprint = entry
                .metadata()
                .ok()
                .and_then(|m| FileFingerprint::from_metadata(&m));
            if let Some(fp) = fingerprint
                && let Some(cached) = snapshot.get(&name)
                && cached.fingerprint == fp
            {
                out.push((*cached.meta).clone());
                continue;
            }
            #[cfg(test)]
            self.reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let parsed = std::fs::read_to_string(entry.path())
                .ok()
                .and_then(|text| serde_json::from_str::<ThreadMeta>(&text).ok());
            match parsed {
                Some(meta) => {
                    match fingerprint {
                        // 只有「下次能用来比对的指纹」齐备时才缓存。
                        Some(fp) => {
                            updates.insert(
                                name,
                                Some(CachedEntry {
                                    fingerprint: fp,
                                    meta: Arc::new(meta.clone()),
                                }),
                            );
                        }
                        // 无 mtime / 无 stat：不缓存，并清掉旧条目，避免下次
                        // 拿着这个文件名误命中一份对不上当前文件的旧内容。
                        None => {
                            updates.insert(name, None);
                        }
                    }
                    out.push(meta);
                }
                None => {
                    // 与 `ThreadStore::list()` 同一行文案，运维看到的仍是同一条。
                    eprintln!("[app-server] skipping corrupt meta: {name}");
                    updates.insert(name, None);
                }
            }
        }

        // ③ 持锁合并（纯内存）。
        {
            let mut guard = self.dirs.lock().unwrap_or_else(|p| p.into_inner());
            let cache = guard.entry(threads_dir.to_path_buf()).or_default();
            merge(cache, &snapshot, &seen, updates);
        }

        out.sort_by(|a, b| {
            b.sort_key()
                .cmp(&a.sort_key())
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
        Ok(out)
    }

    /// 移除某个目录的缓存条目（例如工作区目录已被删除，外层跳过 `list_dir` 时）。
    pub(crate) fn evict_dir(&self, threads_dir: &Path) {
        self.dirs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(threads_dir);
    }

    /// 累计读盘尝试次数（测试专用，用来证明第二次调用没碰盘）。
    #[cfg(test)]
    pub(crate) fn disk_reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 该目录当前缓存了多少个文件条目（测试专用，用来证明删除/目录消失确实
    /// 清掉了缓存，而不只是结果里看不见）。
    #[cfg(test)]
    pub(crate) fn cached_files(&self, threads_dir: &Path) -> usize {
        let guard = self.dirs.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(threads_dir).map_or(0, HashMap::len)
    }
}

/// 把本轮无锁扫描的结果合并进该目录的缓存。调用方**必须**持有 `self.dirs` 锁。
///
/// 为什么需要乐观校验而不是直接覆盖：扫描阶段不持锁，同一目录可能被并发扫了两次。
/// 设 A（较早开始）与 B（较晚开始）都在扫：
///
/// 1. **A 的结果覆盖 B 已提交的新条目**（文件在 A 的 stat 与 B 的 stat 之间被改写）
///    —— 若直接 `insert`，A 会把缓存的指纹倒退回旧值。单独的「旧指纹永远不会命中」
///    虽然保证不会serve 过期内容（每次读都按指纹校验），但会让缓存无谓失效。
///    这里用 CAS：只有「缓存里该名字仍与 A 的快照一致」时才允许 A 写入，于是
///    B 的较新条目得以保留。
/// 2. **A 复活一个 B 已判定删除的条目** —— 若 A 结束时无条件 `retain(seen)` 之外还
///    无条件 `insert`，A（较早的 sweep，见过该文件）会把 B 已删掉的条目写回去。
///    CAS 同样挡住：该名字在缓存里已不存在或已对不上 A 的快照 ⇒ A 不写。
/// 3. **A 清掉 B 刚新建的条目** —— `retain` 只清「本轮没见到 **且** 缓存里仍等于
///    A 快照」的名字；A 快照里没有的名字（B 期间新建的）一律保留。
///
/// 因此任何并发交错最多留下一个「指纹对得上文件、内容却是上一版」的条目吗？不会：
/// 条目只可能由「读到过该指纹对应字节」的调用写入，而指纹校验在读取时再做一次，
/// 最坏结果只是一次多余的重读，不会返回过期内容。
fn merge(
    cache: &mut HashMap<String, CachedEntry>,
    snapshot: &HashMap<String, CachedEntry>,
    seen: &HashSet<String>,
    updates: HashMap<String, Option<CachedEntry>>,
) {
    for (name, update) in updates {
        let untouched_since_snapshot = match (snapshot.get(&name), cache.get(&name)) {
            // 快照里没有、缓存里也没有：这个名字是本轮新出现的，直接落盘结果。
            (None, None) => true,
            // 缓存里仍是快照看到的那一份 ⇒ 期间没人改过，本轮结果说了算。
            (Some(snap), Some(current)) => snap.same_fingerprint(current),
            // 快照里没有但缓存里有了：别的调用在本轮扫描期间新建了它，别覆盖。
            // 快照里有但缓存里没了：别的调用删了它，别复活。
            _ => false,
        };
        if !untouched_since_snapshot {
            continue;
        }
        match update {
            Some(entry) => {
                cache.insert(name, entry);
            }
            None => {
                cache.remove(&name);
            }
        }
    }
    cache.retain(|name, current| {
        if seen.contains(name) {
            return true;
        }
        match snapshot.get(name) {
            // 本轮没见到：只有「缓存里仍是快照那一份」才判定为已删除并清掉。
            // 若期间被别人改过，那份改动观察到的文件状态至少不比我们旧，留给他们收尾。
            Some(snap) => !snap.same_fingerprint(current),
            // 快照里没有 ⇒ 是别的调用在本轮期间新建的，不能因为本轮没见到就删。
            None => true,
        }
    });
}

/// 进程级唯一实例。
///
/// 进程级而不是挂在 `ThreadStore` 上：`thread/listAll` 每轮都为每个目录临时
/// 构造一个 `ThreadStore`（`ThreadStore::new(path)`），缓存挂在 store 上会随
/// 构造一起丢掉，等于没缓存。
pub(crate) fn global_meta_cache() -> &'static ThreadMetaCache {
    static GLOBAL: std::sync::OnceLock<ThreadMetaCache> = std::sync::OnceLock::new();
    GLOBAL.get_or_init(ThreadMetaCache::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(id: &str, updated_at: i64, title: &str) -> ThreadMeta {
        ThreadMeta {
            thread_id: id.to_string(),
            cwd: "/tmp".into(),
            model: "m".into(),
            created_at: 1,
            updated_at,
            title: Some(title.to_string()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        }
    }

    /// 写一份 meta 到 `dir`。`updated_at` 与标题由调用方决定，便于断言排序与
    /// 「内容确实换新了」。
    fn write_meta(dir: &Path, id: &str, updated_at: i64, title: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(format!("{id}.meta.json")),
            serde_json::to_vec(&meta(id, updated_at, title)).unwrap(),
        )
        .unwrap();
    }

    fn ids(metas: &[ThreadMeta]) -> Vec<String> {
        metas.iter().map(|m| m.thread_id.clone()).collect()
    }

    /// 造一个指纹固定的缓存条目，供合并逻辑的单测使用。
    fn entry(secs: u64, len: u64, id: &str, title: &str) -> CachedEntry {
        CachedEntry {
            fingerprint: FileFingerprint {
                modified: std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs),
                len,
                #[cfg(unix)]
                dev: 1,
                #[cfg(unix)]
                ino: secs,
            },
            meta: Arc::new(meta(id, 10, title)),
        }
    }

    #[test]
    fn first_list_reads_disk_and_sorts_by_updated_at_desc_then_id_asc() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path();
        write_meta(threads, "b-old", 10, "old");
        write_meta(threads, "c-tie", 20, "tie-c");
        write_meta(threads, "a-tie", 20, "tie-a");
        // 非 meta 文件必须被忽略。
        std::fs::write(threads.join("ignored.jsonl"), b"{}").unwrap();

        let cache = ThreadMetaCache::new();
        let metas = cache.list_dir(threads).unwrap();

        // 新 → 旧；同一时间戳按 thread_id 升序。
        assert_eq!(ids(&metas), vec!["a-tie", "c-tie", "b-old"]);
        assert_eq!(metas[0].title.as_deref(), Some("tie-a"));
        assert_eq!(cache.disk_reads(), 3, "each meta file must be read once");
    }

    /// 写一份带 `last_input_at` 的 meta。复用 `meta()` 夹具，只覆盖该字段——
    /// 不另造一份完整字面量，否则以后每加一个字段都要改两处。
    fn write_meta_with_input(dir: &Path, id: &str, updated_at: i64, last_input_at: i64) {
        std::fs::create_dir_all(dir).unwrap();
        let mut m = meta(id, updated_at, id);
        m.last_input_at = last_input_at;
        std::fs::write(
            dir.join(format!("{id}.meta.json")),
            serde_json::to_vec(&m).unwrap(),
        )
        .unwrap();
    }

    /// `thread/listAll` 走这里，不走 `ThreadStore::list()`。
    ///
    /// 只改 `list()` 不改这里时，主列表顺序完全不变——这正是本设计要求
    /// 三处排序收敛的原因。回退 `list_dir` 的 `sort_key()` 即红。
    #[test]
    fn list_dir_orders_by_last_input_at() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path();
        // a: updated_at 很新、输入很早；b: updated_at 很旧、输入很新。
        write_meta_with_input(threads, "thread-a", 9_000, 1_000);
        write_meta_with_input(threads, "thread-b", 5_000, 8_000);

        let cache = ThreadMetaCache::new();
        let metas = cache.list_dir(threads).unwrap();
        assert_eq!(
            ids(&metas),
            vec!["thread-b", "thread-a"],
            "the cached listing must use the same order as ThreadStore::list"
        );
    }

    #[test]
    fn second_list_serves_cache_without_disk_reads() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path();
        write_meta(threads, "thread-1", 10, "first");
        write_meta(threads, "thread-2", 20, "second");

        let cache = ThreadMetaCache::new();
        let first = cache.list_dir(threads).unwrap();
        let reads_after_first = cache.disk_reads();
        assert_eq!(reads_after_first, 2);

        let second = cache.list_dir(threads).unwrap();

        assert_eq!(ids(&second), ids(&first));
        assert_eq!(
            cache.disk_reads(),
            reads_after_first,
            "an unchanged file must not be read from disk again"
        );
    }

    #[test]
    fn modified_meta_is_reread_and_returns_new_content() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path();
        write_meta(threads, "thread-1", 10, "before");
        write_meta(threads, "thread-2", 20, "untouched");

        let cache = ThreadMetaCache::new();
        let _ = cache.list_dir(threads).unwrap();
        let reads_after_first = cache.disk_reads();

        write_meta(threads, "thread-1", 10, "after-with-a-longer-title");
        let metas = cache.list_dir(threads).unwrap();
        let reads_after_second = cache.disk_reads();

        let changed = metas.iter().find(|m| m.thread_id == "thread-1").unwrap();
        assert_eq!(changed.title.as_deref(), Some("after-with-a-longer-title"));
        assert_eq!(
            reads_after_second - reads_after_first,
            1,
            "only the changed file may be re-read"
        );
    }

    #[test]
    fn deleted_meta_is_dropped_from_result_and_cache() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path();
        write_meta(threads, "keep", 10, "keep");
        write_meta(threads, "gone", 20, "gone");

        let cache = ThreadMetaCache::new();
        assert_eq!(cache.list_dir(threads).unwrap().len(), 2);
        assert_eq!(cache.cached_files(threads), 2);

        std::fs::remove_file(threads.join("gone.meta.json")).unwrap();
        let metas = cache.list_dir(threads).unwrap();

        assert_eq!(ids(&metas), vec!["keep"]);
        assert_eq!(
            cache.cached_files(threads),
            1,
            "the deleted file's entry must leave the cache, not just the result"
        );
    }

    #[test]
    fn missing_dir_returns_empty_and_clears_old_cache() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path().join(".yi-agent").join("threads");
        write_meta(&threads, "thread-1", 10, "first");

        let cache = ThreadMetaCache::new();
        assert_eq!(cache.list_dir(&threads).unwrap().len(), 1);
        assert_eq!(cache.cached_files(&threads), 1);

        std::fs::remove_dir_all(&threads).unwrap();
        assert!(cache.list_dir(&threads).unwrap().is_empty());
        assert_eq!(
            cache.cached_files(&threads),
            0,
            "a vanished directory must drop its cache entries"
        );

        // 目录重建后必须重新读盘，而不是复用指向已消失文件的旧条目。
        write_meta(&threads, "thread-1", 10, "first");
        let reads_before = cache.disk_reads();
        let metas = cache.list_dir(&threads).unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(
            cache.disk_reads() - reads_before,
            1,
            "after the cache was cleared the rebuilt file must be read again"
        );
    }

    #[test]
    fn corrupt_meta_is_skipped_and_evicted_like_list() {
        let dir = tempfile::tempdir().unwrap();
        let threads = dir.path();
        write_meta(threads, "good", 10, "good");

        let cache = ThreadMetaCache::new();
        assert_eq!(cache.list_dir(threads).unwrap().len(), 1);

        // 先用合法内容占住缓存，再把它换成损坏内容：坏文件既不出现在结果里，
        // 也不能继续留在缓存中被下一次误命中。
        std::fs::write(threads.join("good.meta.json"), b"not json").unwrap();
        let metas = cache.list_dir(threads).unwrap();
        assert!(metas.is_empty(), "a corrupt meta must not be listed");
        assert_eq!(cache.cached_files(threads), 0);
    }

    /// 锁的作用域回归测试：扫描阶段（读目录、stat、读文件）不持有全局锁。
    ///
    /// 做法：用 `scan_hook` 在「快照锁已放开、尚未读盘」处卡住第一个扫描，然后在
    /// 主线程对**另一个目录**发起扫描。若读盘仍发生在锁内，这次扫描会拿不到锁，
    /// 只能等第一个扫描结束——本测试会以超时失败，而不是永远挂住。
    ///
    /// 这正是修复前的真实危害：一个读不动的 `.meta.json`（FIFO）会让所有连接的
    /// `thread/listAll` 一起卡死，而不只是卡住那一次列表。
    #[test]
    fn scanning_files_never_holds_the_global_lock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let slow = dir.path().join("slow");
        let other = dir.path().join("other");
        write_meta(&slow, "s1", 10, "slow");
        write_meta(&other, "o1", 10, "other");

        let cache = Arc::new(ThreadMetaCache::new());
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        // 钩子在无锁阶段通知测试并阻塞，把第一个扫描钉在「正在读盘」的位置。
        *cache.scan_hook.lock().unwrap() = Some(Box::new(move |_dir: &Path| {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        }));

        let slow_cache = Arc::clone(&cache);
        let slow_dir = slow.clone();
        let slow_scan = std::thread::spawn(move || slow_cache.list_dir(&slow_dir).unwrap());

        // 等第一个扫描进入无锁阶段。
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the first scan never reached its file-reading phase");

        // 此时另一个目录的扫描必须能完成。
        let other_cache = Arc::clone(&cache);
        let other_dir = other.clone();
        let (done_tx, done_rx) = mpsc::channel::<Vec<String>>();
        std::thread::spawn(move || {
            let ids = other_cache
                .list_dir(&other_dir)
                .map(|metas| ids(&metas))
                .unwrap_or_default();
            let _ = done_tx.send(ids);
        });
        let other_ids = done_rx.recv_timeout(Duration::from_secs(10)).expect(
            "a scan must not hold the global lock while reading files: a concurrent scan of \
             another directory was blocked (this is the bug where one unreadable .meta.json \
             stalls every thread/listAll in the process)",
        );
        assert_eq!(other_ids, vec!["o1"]);

        // 放开第一个扫描，确认它自己也能正常完成。
        release_tx.send(()).unwrap();
        assert_eq!(ids(&slow_scan.join().unwrap()), vec!["s1"]);
    }

    /// 合并阶段的并发安全（确定性单测，不起线程）：较早开始的那轮扫描不能把
    /// 较新提交的条目覆盖回旧指纹。对应「A 的 stat 早于 B 的 stat」这个交错。
    #[test]
    fn merge_keeps_a_newer_entry_committed_after_our_snapshot() {
        let mut cache: HashMap<String, CachedEntry> = HashMap::new();
        // 缓存里已经是 B 提交的新版本。
        cache.insert("x".into(), entry(200, 20, "x", "newer"));
        // A 快照时看到的是旧版本，A 读到的也是旧版本。
        let old = entry(100, 10, "x", "older");
        let snapshot = HashMap::from([("x".to_string(), old.clone())]);
        let mut updates = HashMap::new();
        updates.insert("x".to_string(), Some(old));

        merge(
            &mut cache,
            &snapshot,
            &HashSet::from(["x".to_string()]),
            updates,
        );

        assert_eq!(
            cache["x"].meta.title.as_deref(),
            Some("newer"),
            "a stale scan must not roll back an entry another scan already refreshed"
        );
        assert_eq!(cache["x"].fingerprint.len, 20);
    }

    /// 合并阶段的并发安全：较早的扫描不能复活一个较新扫描已判定删除的条目。
    #[test]
    fn merge_does_not_resurrect_an_entry_deleted_after_our_snapshot() {
        let mut cache: HashMap<String, CachedEntry> = HashMap::new();
        let gone = entry(100, 10, "gone", "gone");
        // A 快照里见过它，A 的 sweep 也见过它（所以有 update）。
        let snapshot = HashMap::from([("gone".to_string(), gone.clone())]);
        let mut updates = HashMap::new();
        updates.insert("gone".to_string(), Some(gone));

        // 但缓存里已被 B 清掉。
        merge(
            &mut cache,
            &snapshot,
            &HashSet::from(["gone".to_string()]),
            updates,
        );

        assert!(
            !cache.contains_key("gone"),
            "a stale scan must not write back an entry a newer scan removed"
        );
    }

    /// 合并阶段的并发安全：本轮没见到的名字，若是别的扫描期间新建的，不能被清掉。
    #[test]
    fn merge_keeps_a_file_created_after_our_snapshot() {
        let mut cache: HashMap<String, CachedEntry> = HashMap::new();
        cache.insert("fresh".into(), entry(300, 30, "fresh", "fresh"));
        let snapshot: HashMap<String, CachedEntry> = HashMap::new();

        // A 的快照与 sweep 都没有它（A 开始得早，那时它还不存在）。
        merge(&mut cache, &snapshot, &HashSet::new(), HashMap::new());

        assert!(
            cache.contains_key("fresh"),
            "a scan must not evict a file another scan discovered after our snapshot"
        );
    }

    #[test]
    fn evict_dir_removes_cached_entries_for_a_deleted_workspace() {
        let dir = tempfile::tempdir().unwrap();
        write_meta(dir.path(), "t1", 10, "first");
        let cache = ThreadMetaCache::new();

        assert_eq!(ids(&cache.list_dir(dir.path()).unwrap()), vec!["t1"]);
        assert_eq!(cache.cached_files(dir.path()), 1);

        cache.evict_dir(dir.path());
        assert_eq!(cache.cached_files(dir.path()), 0);
    }

    /// 原子替换后即便 `mtime` 与字节长度都与旧文件完全一致，新 inode 也必须
    /// 使缓存失效并读出更新后的 `last_input_at`（模拟 Linux 粗粒度时钟下同槽
    /// 写入 13 位毫秒戳：字节数不变、`mtime` 不变）。
    #[cfg(unix)]
    #[test]
    fn atomic_replace_with_same_mtime_and_len_invalidates_cache_via_inode() {
        use std::fs::FileTimes;

        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::thread_store::ThreadStore::new(dir.path());
        let mut m1 = meta("t1", 1_700_000_000_001, "t1");
        m1.last_input_at = 1_700_000_000_001;
        store.create(&m1).unwrap();

        let mut m2 = meta("t2", 1_700_000_000_500, "t2");
        m2.last_input_at = 1_700_000_000_500;
        store.create(&m2).unwrap();

        let cache = ThreadMetaCache::new();
        let first = cache.list_dir(store.root()).unwrap();
        assert_eq!(first[0].thread_id, "t2");
        assert_eq!(cache.disk_reads(), 2);

        // 记录 t1 旧文件的 mtime 与字节长度。
        let t1_path = store.root().join("t1.meta.json");
        let old_stat = std::fs::metadata(&t1_path).unwrap();
        let old_mtime = old_stat.modified().unwrap();
        let old_len = old_stat.len();

        // 构造同长度的新 13 位毫秒戳，经原子替换写入新 inode，再强制把 mtime
        // 设回与旧文件完全一致，模拟 Linux 粗粒度时钟同槽写入。
        let mut updated = m1.clone();
        updated.last_input_at = 1_700_000_000_999;
        let bytes = serde_json::to_vec_pretty(&updated).unwrap();
        assert_eq!(
            bytes.len() as u64,
            old_len,
            "payload length must stay identical"
        );
        let tmp_path = store.root().join("t1.meta.json.tmp.test");
        std::fs::write(&tmp_path, &bytes).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&tmp_path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(old_mtime))
            .unwrap();
        std::fs::rename(&tmp_path, &t1_path).unwrap();

        let second = cache.list_dir(store.root()).unwrap();
        assert_eq!(
            second[0].thread_id, "t1",
            "new inode must invalidate cache even when mtime and len match"
        );
        assert_eq!(second[0].last_input_at, 1_700_000_000_999);
        assert_eq!(cache.disk_reads(), 3, "only t1 should be re-read from disk");
    }
}
