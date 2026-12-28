//! 全局「最近目录」索引:`~/.yi-agent/workspaces.json`。
//!
//! 与 thread 数据分离——移除目录只动本文件,不碰 `<dir>/.yi-agent/`。
//! 读-改-写用进程内 `Mutex` 串行化,写入用 temp 文件 + rename 原子替换。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct WorkspacesFile {
    #[serde(default)]
    dirs: Vec<String>,
    /// 主根 → 附属根（均为 canonical 绝对路径）。旧文件无此字段，默认空。
    ///
    /// `skip_serializing_if` 让「没有任何关联」时文件保持旧形状 `{"dirs": [...]}`，
    /// 与改动前逐字节一致；`default` 保证旧文件零迁移读入。
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    links: std::collections::BTreeMap<String, Vec<String>>,
}

/// 关联被拒绝的原因。文案直接面向用户（UI 原样显示），故写清“为什么”。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkError(pub String);

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub struct WorkspaceIndex {
    path: PathBuf,
    lock: Mutex<()>,
    /// 内存缓存：`(文件戳, 内容)`。文件不存在时戳为 `None`，同样缓存空态。
    cache: RwLock<Option<(Option<FileStamp>, WorkspacesFile)>>,
    /// 仅测试用：在 `read()` 缓存未命中路径的「读盘之后、复探文件戳之前」调用，
    /// 让测试能把一次并发写确定性地落进这个窗口。
    #[cfg(test)]
    after_read_from_disk_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

/// 判断磁盘文件是否变过的便宜指纹：修改时间 + 长度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    mtime: Option<SystemTime>,
    len: u64,
}

/// 取文件戳。文件不存在或不可 stat 时为 `None`。
fn file_stamp(path: &Path) -> Option<FileStamp> {
    match std::fs::metadata(path) {
        Ok(meta) => Some(FileStamp {
            mtime: meta.modified().ok(),
            len: meta.len(),
        }),
        Err(_) => None,
    }
}

/// 全局索引默认路径：`<instance_home>/workspaces.json`。
pub fn default_path() -> PathBuf {
    yi_agent_store::paths::home_join("workspaces.json")
        .unwrap_or_else(|| PathBuf::from(".yi-agent").join("workspaces.json"))
}

impl WorkspaceIndex {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
            cache: RwLock::new(None),
            #[cfg(test)]
            after_read_from_disk_hook: Mutex::new(None),
        }
    }

    /// 当前目录列表,最近的在前。
    ///
    /// **这是目录发现的权威全集**:`thread/listAll` 靠它找冷会话、`store_lookup`
    /// 靠它定位 thread、`collect_pinned` 靠它跨目录收置顶项。插件划出的 worktree
    /// 也必须在里面——卡片会话的 cwd 就是那儿,摘掉它会话会从侧栏消失。
    /// 例外只有一种:驱动 worktree 已确认从磁盘消失时会被摘掉;还活着的驱动
    /// worktree 一律保留。
    /// 只在展示层过滤的见 [`WorkspaceIndex::picker_list`]。
    pub fn list(&self) -> Vec<String> {
        self.read().dirs
    }

    /// 「New thread」下拉用的目录列表。
    ///
    /// 与 [`WorkspaceIndex::list`] 的唯一差别:**滤掉插件 worktree**
    /// (`.worktrees/<namespace>/<slug>`,如看板卡片与合并轮)。
    ///
    /// 那些目录是插件在建卡片会话时由 `thread/start` 顺带写进索引的,不是用户挑的
    /// 文件夹。真机上它们能占满整份索引(十几个 `2026-10-31-xxx-design-...`),
    /// 菜单里混着它们,用户就没法一眼找到自己的项目。
    ///
    /// 过滤放在**读**路径而不是**写**路径:写路径不能省(见 [`Self::list`] 的说明),
    /// 而历史索引里已经积下的那些条目也只能在这里挡住。
    pub fn picker_list(&self) -> Vec<String> {
        self.read()
            .dirs
            .into_iter()
            .filter(|dir| !crate::driver_worktree::is_driver_worktree(Path::new(dir)))
            .collect()
    }

    /// 加入并置顶(去重)。path 应为已 canonicalize 的绝对路径。
    pub fn add(&self, path: &Path) -> std::io::Result<()> {
        let entry = path.to_string_lossy().to_string();
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut file = self.read();
        file.dirs.retain(|d| d != &entry);
        file.dirs.insert(0, entry);
        self.write(&file)
    }

    /// 从索引移除;不存在则幂等成功。
    pub fn remove(&self, path: &Path) -> std::io::Result<()> {
        let entry = path.to_string_lossy().to_string();
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut file = self.read();
        file.dirs.retain(|d| d != &entry);
        self.write(&file)
    }

    /// 批量从索引移除已规范化的路径字符串；仅当确有条目被移除时才写盘。
    ///
    /// 返回本次实际移除的条目数。入参为空时不读不写，无命中时不写回
    /// `workspaces.json`，避免在 `thread/listAll` 这类高频读路径上制造无意义的写盘。
    pub fn remove_many(&self, paths: &[String]) -> std::io::Result<usize> {
        if paths.is_empty() {
            return Ok(0);
        }
        let targets: std::collections::HashSet<&str> = paths.iter().map(String::as_str).collect();
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut file = self.read();
        let before = file.dirs.len();
        file.dirs.retain(|d| !targets.contains(d.as_str()));
        let removed = before - file.dirs.len();
        if removed == 0 {
            return Ok(0);
        }
        self.write(&file)?;
        Ok(removed)
    }

    fn read(&self) -> WorkspacesFile {
        let stamp = file_stamp(&self.path);
        {
            let cache = self.cache.read().unwrap_or_else(|p| p.into_inner());
            if let Some((cached_stamp, cached_file)) = cache.as_ref()
                && *cached_stamp == stamp
            {
                return cached_file.clone();
            }
        }
        // 缓存未命中：在读盘与回填期间一直持有 cache 写锁。
        // 这把读 MISS 路径与 `write()` 的缓存回填串行化（`write()` 持有
        // `self.lock` 后也要拿 cache 写锁才回填），并配合下面的戳复探保证
        // 绝不给「读到的是旧内容」配上「新文件戳」。锁序严格为
        // `self.lock` -> `self.cache`；`read()` 不取 `self.lock`。
        let mut cache = self.cache.write().unwrap_or_else(|p| p.into_inner());
        // 等锁期间其他线程可能已回填缓存，按最新文件戳复检一次。
        let stamp_before = file_stamp(&self.path);
        if let Some((cached_stamp, cached_file)) = cache.as_ref()
            && *cached_stamp == stamp_before
        {
            return cached_file.clone();
        }
        let file = self.read_from_disk();
        #[cfg(test)]
        self.run_after_read_from_disk_hook();
        let stamp_after = file_stamp(&self.path);
        // 只有读盘前后文件戳未变才回填：戳变了说明期间有并发写（进程内或
        // 外部）落盘，`file` 属于另一个版本，按 `stamp_after` 缓存它会把旧
        // 内容永久钉在新戳上。损坏文件被挪成 `.bak` 时 `stamp_after` 为
        // `None`（与 `Some` 不等）→ 本次不回填，下一次读看到文件已不存在，
        // 再按 `(None, 空内容)` 回填；行为与容错语义不变。
        if stamp_after == stamp_before {
            *cache = Some((stamp_after, file.clone()));
        }
        file
    }

    /// 仅测试用：触发 MISS 路径里的确定性并发窗口钩子。
    #[cfg(test)]
    fn run_after_read_from_disk_hook(&self) {
        let hook = self
            .after_read_from_disk_hook
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(hook) = hook.as_ref() {
            hook();
        }
    }

    fn read_from_disk(&self) -> WorkspacesFile {
        let raw = match std::fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(e) => {
                // NotFound 是正常空态;其它 IO 错误无法补救,只记日志后按空处理。
                if e.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("[app-server] cannot read workspaces index: {e}");
                }
                return WorkspacesFile::default();
            }
        };
        serde_json::from_str(&raw).unwrap_or_else(|e| {
            eprintln!("[app-server] ignoring corrupt workspaces index: {e}");
            // 解析失败时把原文件挪到 .bak,避免随后的 add/remove 覆盖丢失内容。
            let mut bak = self.path.as_os_str().to_owned();
            bak.push(".bak");
            // 损坏文件挪到 `.bak`（源移动）：失败时保留原文件，不用会删源的 helper。
            let _ = std::fs::rename(&self.path, PathBuf::from(bak));
            WorkspacesFile::default()
        })
    }

    fn write(&self, file: &WorkspacesFile) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(file)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        crate::thread_store::write_atomic(&self.path, &bytes)?;
        // 取文件戳与回填在同一把 cache 写锁内完成（锁序 `self.lock` -> `self.cache`）。
        let mut cache = self.cache.write().unwrap_or_else(|p| p.into_inner());
        let stamp = file_stamp(&self.path);
        *cache = Some((stamp, file.clone()));
        Ok(())
    }

    /// 把 `child` 关联到 `primary` 之下。两边都必须是已存在的目录。
    ///
    /// 不变量：禁链式（主根不能是别人的附属根）、无环、一个附属根只属于一个主根、
    /// 主根 ≠ 附属根。`child` 若已有主根则改挂（重新父级），不报错。
    pub fn link(&self, primary: &Path, child: &Path) -> Result<(), LinkError> {
        let primary = canonical_dir(primary)?;
        let child = canonical_dir(child)?;
        if primary == child {
            return Err(LinkError("a folder cannot be linked to itself".into()));
        }
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut file = self.read();
        // 禁链式：primary 自己不能是别人的附属根。
        if file
            .links
            .values()
            .any(|kids| kids.iter().any(|k| k == &primary))
        {
            return Err(LinkError(format!(
                "{primary} is already linked into another project"
            )));
        }
        // 禁链式（另一半）：child 自己已经是主根（有附属根）时，不能再被挂到别人下面。
        if file.links.contains_key(&child) {
            return Err(LinkError(format!(
                "{child} is already a project root with linked folders"
            )));
        }
        // 环：child 已有附属根时，那个附属根不能是 primary 的后代。
        if let Some(existing) = file.links.get(&primary)
            && existing.iter().any(|k| k == &child)
        {
            return Ok(()); // 幂等
        }
        if child_is_primary_of(&file, &child, &primary) {
            return Err(LinkError(format!(
                "linking {child} under {primary} would create a cycle"
            )));
        }
        // 一个附属根只属于一个主根：先摘掉旧父级。
        for kids in file.links.values_mut() {
            kids.retain(|k| k != &child);
        }
        file.links.retain(|_, kids| !kids.is_empty());
        file.links.entry(primary).or_default().push(child);
        self.write(&file).map_err(|e| LinkError(e.to_string()))
    }

    /// 取消 `child` 的关联；不存在则幂等成功。
    pub fn unlink(&self, child: &Path) -> std::io::Result<()> {
        let entry = path_string(child);
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut file = self.read();
        let mut changed = false;
        for kids in file.links.values_mut() {
            let before = kids.len();
            kids.retain(|k| k != &entry);
            changed |= kids.len() != before;
        }
        if !changed {
            return Ok(());
        }
        file.links.retain(|_, kids| !kids.is_empty());
        self.write(&file)
    }

    /// `path` 的主根（若它是附属根）。
    pub fn linked_to(&self, path: &Path) -> Option<String> {
        let entry = path_string(path);
        self.read()
            .links
            .iter()
            .find(|(_, kids)| kids.iter().any(|k| k == &entry))
            .map(|(primary, _)| primary.clone())
    }

    /// `primary` 的附属根列表。
    pub fn children(&self, primary: &Path) -> Vec<String> {
        let entry = path_string(primary);
        self.read().links.get(&entry).cloned().unwrap_or_default()
    }
}

/// canonicalize 并确认是目录。失败时给出面向用户的文案。
fn canonical_dir(path: &Path) -> Result<String, LinkError> {
    match std::fs::canonicalize(path) {
        Ok(p) if p.is_dir() => Ok(path_string(&p)),
        _ => Err(LinkError(format!("not a folder: {}", path.display()))),
    }
}

/// 与 `add` / `remove` 同一口径：canonicalize 不成功时回退原始串。
fn path_string(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

/// `child` 是否是 `primary` 某个祖先的主根位置（即把 child 挂到 primary 下会成环）。
fn child_is_primary_of(file: &WorkspacesFile, child: &str, primary: &str) -> bool {
    let mut cursor = primary.to_string();
    // 只允许一层，但用循环防御畸形文件里的深链。
    let mut guard = 0;
    while guard < 64 {
        guard += 1;
        let Some(kids) = file.links.get(&cursor) else {
            return false;
        };
        if kids.iter().any(|k| k == child) {
            return true;
        }
        match kids.first() {
            Some(next) => cursor = next.clone(),
            None => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn index() -> (TempDir, WorkspaceIndex) {
        let dir = TempDir::new().unwrap();
        let idx = WorkspaceIndex::new(dir.path().join("workspaces.json"));
        (dir, idx)
    }

    /// 索引存的是 canonical 绝对路径（macOS 上 `/tmp` → `/private/tmp`），
    /// 断言时同口径比对，避免把平台符号链接差异当成逻辑差异。
    fn canon(p: &str) -> String {
        std::fs::canonicalize(p)
            .unwrap()
            .to_string_lossy()
            .to_string()
    }

    #[test]
    fn add_then_list_round_trips() {
        let (_d, idx) = index();
        idx.add(Path::new("/tmp/a")).unwrap();
        idx.add(Path::new("/tmp/b")).unwrap();
        assert_eq!(idx.list(), vec!["/tmp/b".to_string(), "/tmp/a".to_string()]);
    }

    #[test]
    fn add_dedupes_and_moves_to_front() {
        let (_d, idx) = index();
        idx.add(Path::new("/tmp/a")).unwrap();
        idx.add(Path::new("/tmp/b")).unwrap();
        idx.add(Path::new("/tmp/a")).unwrap();
        assert_eq!(idx.list(), vec!["/tmp/a".to_string(), "/tmp/b".to_string()]);
    }

    #[test]
    fn remove_deletes_entry() {
        let (_d, idx) = index();
        idx.add(Path::new("/tmp/a")).unwrap();
        idx.add(Path::new("/tmp/b")).unwrap();
        idx.remove(Path::new("/tmp/a")).unwrap();
        assert_eq!(idx.list(), vec!["/tmp/b".to_string()]);
    }

    #[test]
    fn remove_missing_is_ok() {
        let (_d, idx) = index();
        assert!(idx.remove(Path::new("/tmp/nope")).is_ok());
    }

    #[test]
    fn remove_many_prunes_matching_entries_and_returns_count() {
        let (_d, idx) = index();
        idx.add(Path::new("/tmp/a")).unwrap();
        idx.add(Path::new("/tmp/b")).unwrap();
        idx.add(Path::new("/tmp/c")).unwrap();

        let removed = idx
            .remove_many(&[
                "/tmp/a".to_string(),
                "/tmp/c".to_string(),
                "/tmp/nope".to_string(),
            ])
            .unwrap();
        assert_eq!(removed, 2);
        assert_eq!(idx.list(), vec!["/tmp/b".to_string()]);
    }

    #[test]
    fn remove_many_noop_when_nothing_matches() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("workspaces.json");
        let idx = WorkspaceIndex::new(path.clone());

        // 文件不存在时：空切片与无匹配均不建文件。
        assert_eq!(idx.remove_many(&[]).unwrap(), 0);
        assert!(!path.exists(), "empty remove_many must not create the file");

        assert_eq!(idx.remove_many(&["/tmp/nope".to_string()]).unwrap(), 0);
        assert!(
            !path.exists(),
            "unmatched remove_many must not write the file"
        );

        // 文件已存在且无匹配时：不重写磁盘文件，内容与原条目保持不变。
        idx.add(Path::new("/tmp/keep")).unwrap();
        let before_bytes = std::fs::read(&path).unwrap();
        #[cfg(unix)]
        let before_ino = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(&path).unwrap().ino()
        };

        assert_eq!(idx.remove_many(&["/tmp/nope".to_string()]).unwrap(), 0);
        assert_eq!(std::fs::read(&path).unwrap(), before_bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().ino(),
                before_ino,
                "unmatched remove_many must not atomically rewrite workspaces.json"
            );
        }
        assert_eq!(idx.list(), vec!["/tmp/keep".to_string()]);
    }

    #[test]
    fn list_missing_file_is_empty() {
        let (_d, idx) = index();
        assert!(idx.list().is_empty());
    }

    #[test]
    fn list_hits_memory_cache_and_refreshes_on_external_write() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("workspaces.json");
        let idx = WorkspaceIndex::new(path.clone());

        idx.add(Path::new("/tmp/a")).unwrap();
        // 写入后读回走内存缓存，内容与刚写的一致。
        assert_eq!(idx.list(), vec!["/tmp/a".to_string()]);

        // 外部直接覆写磁盘文件（内容与长度都变，不依赖 mtime 粒度）→ 缓存必须失效。
        let external = serde_json::json!({
            "dirs": ["/tmp/external", "/tmp/external-second-entry"]
        });
        std::fs::write(&path, serde_json::to_vec(&external).unwrap()).unwrap();
        assert_eq!(
            idx.list(),
            vec![
                "/tmp/external".to_string(),
                "/tmp/external-second-entry".to_string()
            ]
        );

        // 外部删文件 → 缓存同样失效，回到空列表。
        std::fs::remove_file(&path).unwrap();
        assert!(idx.list().is_empty());
    }

    #[test]
    fn cache_is_populated_on_read_and_updated_on_write() {
        let (_d, idx) = index();
        assert!(idx.read().dirs.is_empty());
        assert!(
            idx.cache.read().unwrap().is_some(),
            "read() must populate the in-memory cache even when the file is missing"
        );
        idx.add(Path::new("/tmp/a")).unwrap();
        let guard = idx.cache.read().unwrap();
        let (stamp, file) = guard.as_ref().expect("write() must update the cache");
        assert_eq!(file.dirs, vec!["/tmp/a".to_string()]);
        assert_eq!(*stamp, file_stamp(&idx.path));
    }

    /// 回归：缓存 MISS 路径在读盘与复探文件戳之间若发生了并发写（这里用测试钩子
    /// 在窗口里直接落盘新内容），绝不能把旧内容配上新文件戳写进缓存——否则后续
    /// `list()` 永久返回旧内容，再 `add()` 会把旧版本写回磁盘冲掉并发写的变更。
    #[test]
    fn cache_miss_does_not_poison_cache_when_file_changes_mid_read() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("workspaces.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({ "dirs": ["/tmp/old-entry"] })).unwrap(),
        )
        .unwrap();
        let idx = WorkspaceIndex::new(path.clone());

        // 在 read() 的「读盘完成 → 复探文件戳」窗口里模拟一次并发写：换成长度不同的新内容。
        {
            let mut hook = idx
                .after_read_from_disk_hook
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *hook = Some(Box::new({
                let path = path.clone();
                move || {
                    std::fs::write(
                        &path,
                        serde_json::to_vec(&serde_json::json!({
                            "dirs": ["/tmp/new-entry", "/tmp/new-entry-2"]
                        }))
                        .unwrap(),
                    )
                    .unwrap();
                }
            }));
        }

        // 这一次 MISS 返回的是窗口内读到的旧内容（并发写已定局，允许返回旧值），
        // 但不应缓存它：缓存必须留空。随后立刻摘掉钩子，再读必须看到新内容。
        let first = idx.read();
        assert_eq!(
            first.dirs,
            vec!["/tmp/old-entry".to_string()],
            "this read raced with the write"
        );
        assert!(
            idx.cache.read().unwrap().is_none(),
            "a raced cache miss must not store old content under the new file stamp"
        );

        *idx.after_read_from_disk_hook
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;

        assert_eq!(
            idx.list(),
            vec!["/tmp/new-entry".to_string(), "/tmp/new-entry-2".to_string()],
            "next read must see the concurrent write, not stale content"
        );

        // 之后的写入基于缓存中的新内容，不会把旧版本写回磁盘丢掉并发写。
        idx.add(Path::new("/tmp/added")).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let dirs: Vec<&str> = persisted["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(dirs.contains(&"/tmp/added"), "dirs: {dirs:?}");
        assert!(dirs.contains(&"/tmp/new-entry"), "dirs: {dirs:?}");
        assert!(dirs.contains(&"/tmp/new-entry-2"), "dirs: {dirs:?}");
        assert!(!dirs.contains(&"/tmp/old-entry"), "dirs: {dirs:?}");
    }

    #[test]
    fn corrupt_file_is_treated_as_empty() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("workspaces.json");
        std::fs::write(&path, b"{not json").unwrap();
        let idx = WorkspaceIndex::new(path);
        assert!(idx.list().is_empty());
    }

    #[test]
    fn persists_dirs_json_shape() {
        let (d, idx) = index();
        idx.add(Path::new("/tmp/a")).unwrap();
        let raw = std::fs::read_to_string(d.path().join("workspaces.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value, serde_json::json!({ "dirs": ["/tmp/a"] }));
    }

    #[test]
    fn creates_nested_parent_dir() {
        let dir = TempDir::new().unwrap();
        let idx = WorkspaceIndex::new(dir.path().join("nested/deep/workspaces.json"));
        idx.add(Path::new("/tmp/a")).unwrap();
        assert_eq!(idx.list(), vec!["/tmp/a".to_string()]);
    }

    #[test]
    fn corrupt_file_is_backed_up() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("workspaces.json");
        std::fs::write(&path, b"{not json").unwrap();
        let idx = WorkspaceIndex::new(path.clone());
        idx.add(Path::new("/tmp/a")).unwrap();
        assert_eq!(idx.list(), vec!["/tmp/a".to_string()]);
        let mut bak = path.as_os_str().to_owned();
        bak.push(".bak");
        assert!(PathBuf::from(bak).exists());
    }

    #[test]
    fn link_records_child_under_primary() {
        let (_d, idx) = index();
        std::fs::create_dir_all("/tmp/wsidx-a").unwrap();
        std::fs::create_dir_all("/tmp/wsidx-b").unwrap();
        idx.link(Path::new("/tmp/wsidx-a"), Path::new("/tmp/wsidx-b"))
            .unwrap();
        assert_eq!(
            idx.children(Path::new("/tmp/wsidx-a")),
            vec![canon("/tmp/wsidx-b")]
        );
        assert_eq!(
            idx.linked_to(Path::new("/tmp/wsidx-b")),
            Some(canon("/tmp/wsidx-a"))
        );
        assert_eq!(idx.linked_to(Path::new("/tmp/wsidx-a")), None);
    }

    #[test]
    fn link_rejects_self() {
        let (_d, idx) = index();
        std::fs::create_dir_all("/tmp/wsidx-self").unwrap();
        let err = idx
            .link(Path::new("/tmp/wsidx-self"), Path::new("/tmp/wsidx-self"))
            .unwrap_err();
        assert!(err.0.contains("itself"), "unexpected: {}", err.0);
    }

    #[test]
    fn link_rejects_chain() {
        let (_d, idx) = index();
        for d in ["/tmp/wsidx-p", "/tmp/wsidx-c", "/tmp/wsidx-g"] {
            std::fs::create_dir_all(d).unwrap();
        }
        idx.link(Path::new("/tmp/wsidx-p"), Path::new("/tmp/wsidx-c"))
            .unwrap();
        // c 已是附属根，不能再当 g 的主根（禁链式）。
        let err = idx
            .link(Path::new("/tmp/wsidx-c"), Path::new("/tmp/wsidx-g"))
            .unwrap_err();
        assert!(err.0.contains("linked"), "unexpected: {}", err.0);
    }

    #[test]
    fn link_rejects_making_a_primary_into_a_child() {
        let (_d, idx) = index();
        for d in ["/tmp/wsidx-root", "/tmp/wsidx-mid", "/tmp/wsidx-grand"] {
            std::fs::create_dir_all(d).unwrap();
        }
        // mid 已是主根（挂着 grand）。
        idx.link(Path::new("/tmp/wsidx-mid"), Path::new("/tmp/wsidx-grand"))
            .unwrap();
        // 再把 mid 挂到 root 下就成了两层链。
        let err = idx
            .link(Path::new("/tmp/wsidx-root"), Path::new("/tmp/wsidx-mid"))
            .unwrap_err();
        assert!(err.0.contains("already"), "unexpected: {}", err.0);
        // 拒绝必须是原子的：不该留下半个关联。
        assert!(idx.children(Path::new("/tmp/wsidx-root")).is_empty());
        assert_eq!(
            idx.children(Path::new("/tmp/wsidx-mid")),
            vec![canon("/tmp/wsidx-grand")]
        );
    }

    #[test]
    fn link_rejects_cycle() {
        let (_d, idx) = index();
        for d in ["/tmp/wsidx-x", "/tmp/wsidx-y"] {
            std::fs::create_dir_all(d).unwrap();
        }
        idx.link(Path::new("/tmp/wsidx-x"), Path::new("/tmp/wsidx-y"))
            .unwrap();
        // y 是附属根，当主根即链式；反过来 x 当 y 的附属根即环。
        let err = idx
            .link(Path::new("/tmp/wsidx-y"), Path::new("/tmp/wsidx-x"))
            .unwrap_err();
        assert!(
            err.0.contains("linked") || err.0.contains("already"),
            "unexpected: {}",
            err.0
        );
    }

    #[test]
    fn link_reparents_child_to_new_primary() {
        let (_d, idx) = index();
        for d in ["/tmp/wsidx-p1", "/tmp/wsidx-p2", "/tmp/wsidx-kid"] {
            std::fs::create_dir_all(d).unwrap();
        }
        idx.link(Path::new("/tmp/wsidx-p1"), Path::new("/tmp/wsidx-kid"))
            .unwrap();
        idx.link(Path::new("/tmp/wsidx-p2"), Path::new("/tmp/wsidx-kid"))
            .unwrap();
        assert!(idx.children(Path::new("/tmp/wsidx-p1")).is_empty());
        assert_eq!(
            idx.children(Path::new("/tmp/wsidx-p2")),
            vec![canon("/tmp/wsidx-kid")]
        );
    }

    #[test]
    fn unlink_is_idempotent() {
        let (_d, idx) = index();
        std::fs::create_dir_all("/tmp/wsidx-u").unwrap();
        idx.unlink(Path::new("/tmp/wsidx-u")).unwrap();
        idx.link(Path::new("/tmp/wsidx-u"), Path::new("/tmp/wsidx-u2"))
            .unwrap_err(); // u2 不存在
        idx.unlink(Path::new("/tmp/wsidx-u2")).unwrap();
    }

    /// 「New thread」菜单只看**用户亲手加过**的目录：插件划出的 worktree
    /// （`.worktrees/kanban/<slug>`）由卡片会话顺带写进索引，必须不进这一份视图。
    #[test]
    fn picker_list_hides_driver_worktrees() {
        let (_d, idx) = index();
        idx.add(Path::new("/tmp/project")).unwrap();
        idx.add(Path::new("/tmp/project/.worktrees/kanban/card-1"))
            .unwrap();
        idx.add(Path::new("/tmp/other")).unwrap();
        idx.add(Path::new("/tmp/project/.worktrees/kanban-merge/main"))
            .unwrap();

        assert_eq!(
            idx.picker_list(),
            vec!["/tmp/other".to_string(), "/tmp/project".to_string()],
            "card / merge worktrees are not user-chosen folders"
        );
        // 索引本身不动：`thread/listAll` 仍靠它发现卡片会话。
        assert_eq!(idx.list().len(), 4);
    }

    #[test]
    fn legacy_file_without_links_still_reads() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("workspaces.json");
        std::fs::write(&path, br#"{"dirs":["/tmp/legacy"]}"#).unwrap();
        let idx = WorkspaceIndex::new(path);
        assert_eq!(idx.list(), vec!["/tmp/legacy".to_string()]);
        assert_eq!(idx.linked_to(Path::new("/tmp/legacy")), None);
    }

    #[test]
    fn links_persist_json_shape() {
        let (d, idx) = index();
        std::fs::create_dir_all("/tmp/wsidx-ja").unwrap();
        std::fs::create_dir_all("/tmp/wsidx-jb").unwrap();
        idx.add(Path::new("/tmp/wsidx-ja")).unwrap();
        idx.link(Path::new("/tmp/wsidx-ja"), Path::new("/tmp/wsidx-jb"))
            .unwrap();
        let raw = std::fs::read_to_string(d.path().join("workspaces.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            v["links"][canon("/tmp/wsidx-ja")][0],
            canon("/tmp/wsidx-jb")
        );
    }
}
