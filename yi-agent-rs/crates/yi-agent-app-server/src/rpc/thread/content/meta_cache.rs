//! 进程级 `.meta.json` 解析缓存，给 `thread/listAll` 用。
//!
//! 为什么需要：`thread/listAll` 每次调用都要遍历每个工作区目录下的全部
//! `.meta.json` 并逐个反序列化。多项目多会话时，每次握手/前台刷新都在重复做
//! 同一批文件读取，而其中绝大多数文件根本没变。
//!
//! 为什么按 `(mtime, len)` 而不是靠写路径清缓存：`ThreadStore` 的每一处写 meta
//! 都走 `tempfile + rename` 原子替换，写入必然产生新 inode 与新的 `mtime`。
//! 因此「文件没变 ⇒ 缓存有效」是结构上成立的，不需要在 `rename` / `delete` /
//! `mark_read` / `set_tag` / `touch` 等十几处写路径手动失效——那种做法漏一处
//! 就是脏读，且没有任何手段能证明没漏。
//!
//! fail-safe：拿不到 `mtime`（极少数文件系统）时不使用缓存、直接读盘，且不写入
//! 缓存条目。宁可多读一次盘，也不serve 一份可能过期的数据。

use crate::thread_store::ThreadMeta;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// 一个已解析的 meta 及其用于判定的文件指纹。
struct CachedEntry {
    /// 写入时的 `mtime`。`None` 的条目永不命中（见模块注释的 fail-safe）。
    modified: Option<SystemTime>,
    len: u64,
    meta: ThreadMeta,
}

/// 按 `<threads_dir>` 索引的 meta 缓存：`dir_path -> (file_name -> entry)`。
///
/// 以目录为键而不是以 thread id 为键：同一个 thread 只存在于它自己那次
/// `read_dir` 里，按目录索引才能顺带完成「本次没出现 ⇒ 已删除」的清理。
pub(crate) struct ThreadMetaCache {
    dirs: Mutex<HashMap<PathBuf, HashMap<String, CachedEntry>>>,
    /// 累计真实读盘次数。仅供单测证明「第二次没读盘」，非测试构建中不存在。
    #[cfg(test)]
    reads: std::sync::atomic::AtomicUsize,
}

impl ThreadMetaCache {
    pub(crate) fn new() -> Self {
        Self {
            dirs: Mutex::new(HashMap::new()),
            #[cfg(test)]
            reads: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// 列出 `threads_dir` 下的全部 meta，语义与 `ThreadStore::list()` 逐字一致：
    /// 只认 `*.meta.json`、损坏文件打一行 stderr 后跳过、按
    /// `(updated_at desc, thread_id asc)` 排序。
    ///
    /// 与 `list()` 的唯一差别是：未变更的文件直接复用缓存里的 `ThreadMeta`，
    /// 不打开文件、不反序列化。
    pub(crate) fn list_dir(&self, threads_dir: &Path) -> io::Result<Vec<ThreadMeta>> {
        let mut guard = self.dirs.lock().unwrap_or_else(|p| p.into_inner());
        let entries = match std::fs::read_dir(threads_dir) {
            Ok(entries) => entries,
            // 目录不存在 ⇒ 空列表，并清掉它可能残留的缓存条目（目录可能被删了
            // 又重建，旧的条目对着的是另一批文件）。
            Err(ref e) if e.kind() == io::ErrorKind::NotFound => {
                guard.remove(threads_dir);
                return Ok(Vec::new());
            }
            Err(e) => return Err(e),
        };
        let cache = guard.entry(threads_dir.to_path_buf()).or_default();
        let mut out = Vec::new();
        // 本轮 `read_dir` 真的见到的文件名：没出现在这里的条目要被清出缓存。
        let mut seen: HashSet<String> = HashSet::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".meta.json") {
                continue;
            }
            seen.insert(name.clone());
            // 指纹取不到（stat 失败 / 无 mtime）时 `stats` 为 `None`，本轮该文件
            // 既不命中缓存、也不写入缓存——纯读盘，行为与改造前等价。
            let stats = entry.metadata().ok().map(|m| (m.modified().ok(), m.len()));
            if let Some((Some(modified), len)) = stats
                && let Some(cached) = cache.get(&name)
                && cached.modified == Some(modified)
                && cached.len == len
            {
                out.push(cached.meta.clone());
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
                    match stats {
                        // 只有「下次能用来比对的指纹」齐备时才缓存。
                        Some((Some(modified), len)) => {
                            cache.insert(
                                name,
                                CachedEntry {
                                    modified: Some(modified),
                                    len,
                                    meta: meta.clone(),
                                },
                            );
                        }
                        // 无 mtime / 无 stat：不缓存，并清掉旧条目，避免下次
                        // 拿着这个文件名误命中一份对不上当前文件的旧内容。
                        _ => {
                            cache.remove(&name);
                        }
                    }
                    out.push(meta);
                }
                None => {
                    // 与 `ThreadStore::list()` 同一行文案，运维看到的仍是同一条。
                    eprintln!("[app-server] skipping corrupt meta: {name}");
                    cache.remove(&name);
                }
            }
        }
        cache.retain(|name, _| seen.contains(name));
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
        Ok(out)
    }

    /// 累计真实读盘次数（测试专用，用来证明第二次调用没碰盘）。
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

    /// 写一份 meta 到 `dir`。`updated_at` 与标题由调用方决定，便于断言排序与
    /// 「内容确实换新了」。
    fn write_meta(dir: &Path, id: &str, updated_at: i64, title: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let meta = ThreadMeta {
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
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: None,
            content_epoch: 0,
            last_item_id: None,
            anchor_sha: None,
            last_read_at: 0,
            last_completed_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        };
        std::fs::write(
            dir.join(format!("{id}.meta.json")),
            serde_json::to_vec(&meta).unwrap(),
        )
        .unwrap();
    }

    fn ids(metas: &[ThreadMeta]) -> Vec<String> {
        metas.iter().map(|m| m.thread_id.clone()).collect()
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
}
