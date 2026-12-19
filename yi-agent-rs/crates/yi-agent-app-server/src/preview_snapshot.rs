//! 会话级增量文件快照：实时预览台的倒带回放与 LIVE 恢复。
//!
//! 设计对应 spec §3.2。每个 thread 一份独立目录：
//!
//! ```text
//! <storage_root>/<thread_id>/
//!   manifest.json        # 追踪文件集合、步骤列表、检出台账
//!   baseline/<rel>       # 会话首次工具改动前的原始内容
//!   steps/<n>/<rel>      # 第 n 步落盘后的内容（仅本步改动过的文件）
//!   live_head/<rel>      # 进入回放前 LIVE 磁盘内容的备份
//! ```
//!
//! # 基线表示
//!
//! 基线存在性用 manifest 的 `baseline_exists` 记录，不写 `.absent` 哨兵文件：
//! 哨兵会与合法的空文件/同名目录混淆，且每个查询点都要再判断“这是哨兵还是
//! 内容”；一张显式布尔表语义无歧义，`false` 直接对应“还原时删除该文件”。
//!
//! 同理，LIVE 备份也要记住“该文件当时不存在”（回到 LIVE 时要删掉它），因此
//! manifest 另有 `live_head_exists`。两者都用 `BTreeMap` 而非 `HashMap`，让
//! 落盘 JSON 的键顺序稳定，便于人读与测试比对。
//!
//! # 被删除的文件
//!
//! `write`/`edit` 成功落盘时文件必然存在，但记录与落盘之间有极小竞态。为了
//! 让回放结果仍然确定，`record_step` 对“记录时已不存在”的路径记入
//! `step_absent`（步号 → 路径列表），回放时据此删除，而不是错误地向前沿用
//! 更早的版本。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

const MANIFEST_FILE: &str = "manifest.json";
const BASELINE_DIR: &str = "baseline";
const STEPS_DIR: &str = "steps";
const LIVE_HEAD_DIR: &str = "live_head";

/// 单个 bash 步骤最多带多少个文件进入快照。超过时调用方应放弃录制该步，
/// 而不是写一个体积无上限的步骤目录。
pub const MAX_BASH_STEP_FILES: usize = 64;
/// 超过 2 MiB 的文件不参与扫描，也不预缓存内容。
const MAX_TRACKED_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// 单次扫描最多记录多少个普通文件；超出即视为工作区过大，放弃 diff。
const MAX_SCAN_FILES: usize = 4_000;
/// 只有文件总数不超过该值才预缓存内容，避免大仓库为一次 diff 做无谓 I/O。
const PRECACHE_MAX_FILES: usize = 200;
/// 单个文件可预缓存内容的上限。
const PRECACHE_MAX_FILE_BYTES: u64 = 256 * 1024;
/// 全部预缓存内容的累计上限；达到后停止读盘。
const PRECACHE_MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// 允许按内容哈希判定的单个文件上限（1 MiB）。超过它只在预缓存命中时才能
/// 识别「仅改 mtime」，否则一律按时间戳判定，避免为一次 diff 读入大文件。
const CONTENT_HASH_MAX_BYTES: u64 = 1_048_576;

/// 扫描时整棵剪掉的目录名。取**精确目录名匹配**，不做子串匹配：`dist` 会命中
/// `dist/`，但不会误伤 `src/distance.ts`。
const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".yi-agent",
    ".worktrees",
    ".qa",
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".cache",
    ".vite",
    ".parcel-cache",
    "__pycache__",
    ".venv",
    "venv",
    "vendor",
];

/// 供调用方在落盘后补录步骤时，提供该文件在本次改动前的基线线索。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaselineHint {
    /// `None` 表示改动前文件不存在；`Some(bytes)` 表示改动前的原始内容。
    pub pre_content: Option<Vec<u8>>,
}

/// 扫描到的文件元数据。`modified` 缺失（文件系统不提供）时退化为只看长度。
///
/// `content_hash` 对**所有**体积不超过 [`CONTENT_HASH_MAX_BYTES`] 的文件计算，
/// 与是否预缓存无关（`scan_files` 看不到预缓存预算，只按体积决定）：`touch`（或
/// 构建工具重写同内容）只改 mtime 时，靠它把「看起来变了」判回「没变」，避免
/// 误记一步。预缓存文件另有逐字节比对，哈希对它们只是冗余而非必要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub content_hash: Option<u64>,
}

/// bash 执行**前**的工作区快照。
#[derive(Clone, Debug)]
pub struct BashScanBefore {
    pub files: BTreeMap<PathBuf, FileStamp>,
    /// 仅在体积预算内缓存「改动前尚未入账」的已有文件内容，供首次 bash 修改准确抓基线。
    pub precached_baselines: BTreeMap<PathBuf, Vec<u8>>,
}

/// bash 执行**后**的差异：变更路径（升序）与对应的基线提示（仅预缓存命中时给出）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BashDiff {
    pub changed: Vec<PathBuf>,
    pub hints: BTreeMap<PathBuf, BaselineHint>,
    /// 「改动前存在、被修改、但内容未进预缓存」的路径（升序）。
    ///
    /// 这类文件在录制时无从得知改动前的原始内容：此刻磁盘上已经是改后版本，
    /// 再调用基线捕获只会把改后内容误存成基线。调用方应把它们交给
    /// [`PreviewSnapshotStore::record_step_with_hints`] 的 `unavailable` 参数，
    /// 由 store 记入 `baseline_unavailable`，回放时对这些文件保持不动。
    pub unprecached_modified: Vec<PathBuf>,
}

/// 扫描结果。`Truncated` 表示工作区超出预算，调用方应放弃录制该步。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanOutcome<T> {
    Ready(T),
    Truncated,
}

/// 时间轴上的一个步骤。字段名与顺序是与桌面端的线上契约，Task 4 会据此
/// `#[ts(export)]`，不要改动。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewStepRecord {
    pub step: u32,
    #[serde(default)]
    pub turn_id: Option<String>,
    pub timestamp_ms: u64,
    pub files: Vec<String>,
    pub summary: String,
    #[serde(default)]
    pub skipped: bool,
}

/// `preview/timeline` 的返回形状：全部步骤 + 当前检出点（`None` = LIVE）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewTimeline {
    pub steps: Vec<PreviewStepRecord>,
    #[serde(default)]
    pub checkout_step: Option<u32>,
}

/// `manifest.json` 的内容。仅本模块使用，不是线上契约。
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Manifest {
    workspace_root: String,
    #[serde(default)]
    tracked_files: Vec<String>,
    #[serde(default)]
    steps: Vec<PreviewStepRecord>,
    #[serde(default)]
    checkout_step: Option<u32>,
    /// 文件在会话首次改动前是否存在；`false` 表示还原时要删掉它。
    #[serde(default)]
    baseline_exists: BTreeMap<String, bool>,
    /// 进入回放时该文件在 LIVE 磁盘上是否存在；`false` 表示回到 LIVE 时删掉它。
    #[serde(default)]
    live_head_exists: BTreeMap<String, bool>,
    /// 步号（十进制字符串，JSON 的 map 键只能是字符串）→ 该步记录时已不存在的文件。
    #[serde(default)]
    step_absent: BTreeMap<String, Vec<String>>,
    /// 因超出预缓存预算、首次被修改前未能捕获原始基线的相对路径。
    ///
    /// 这些文件**不**写 `baseline_exists`：我们根本不知道它们改动前长什么样。
    /// 回放时若目标步之前没有快照覆盖，就跳过不动，而不是误删或还原成错误的
    /// 版本（`baseline_exists` 缺席代表「当时不存在」，语义完全不同）。
    #[serde(default)]
    baseline_unavailable: BTreeSet<String>,
}

impl Manifest {
    fn empty(workspace_root: &Path) -> Self {
        Self {
            workspace_root: path_to_wire(workspace_root),
            tracked_files: Vec::new(),
            steps: Vec::new(),
            checkout_step: None,
            baseline_exists: BTreeMap::new(),
            live_head_exists: BTreeMap::new(),
            step_absent: BTreeMap::new(),
            baseline_unavailable: BTreeSet::new(),
        }
    }

    fn track(&mut self, rel: &str) {
        if !self.tracked_files.iter().any(|f| f == rel) {
            self.tracked_files.push(rel.to_string());
            self.tracked_files.sort();
        }
    }

    fn is_absent_at(&self, step: u32, rel: &str) -> bool {
        self.step_absent
            .get(&step.to_string())
            .is_some_and(|files| files.iter().any(|f| f == rel))
    }
}

/// 一个 thread 的快照仓库。所有方法都取 `&self`，内部用互斥锁串行化
/// manifest 的读-改-写，避免同一轮内多个工具结果并发落盘时丢步骤。
pub struct PreviewSnapshotStore {
    root: PathBuf,
    workspace_root: PathBuf,
    lock: Mutex<()>,
}

impl PreviewSnapshotStore {
    /// `new` 不创建任何目录：只有真正发生录制/检出时才落盘，实验开关关闭时
    /// 磁盘上不会多出一个空快照目录。
    pub fn new(storage_root: PathBuf, thread_id: &str, workspace_root: PathBuf) -> Self {
        Self {
            root: storage_root.join(thread_id),
            workspace_root,
            lock: Mutex::new(()),
        }
    }

    /// 若该文件尚未入账，把工作区里的当前内容记为会话基线（不存在则记为缺席）。
    /// 已入账时是无副作用的幂等操作。
    pub fn capture_baseline_if_needed(&self, rel_path: &Path) -> anyhow::Result<()> {
        let rel = self.resolve(rel_path)?;
        let _guard = self.lock();
        let mut manifest = self.load_manifest()?;
        if self.capture_baseline_locked(&mut manifest, &rel)? {
            self.save_manifest(&manifest)?;
        }
        Ok(())
    }

    /// 工作区根目录。扫描器与调用方据此拼绝对路径。
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// 当前已入账（已有基线）的文件集合，路径为 `/` 分隔的工作区相对形式。
    pub fn tracked_files(&self) -> anyhow::Result<BTreeSet<String>> {
        let _guard = self.lock();
        let manifest = self.load_manifest()?;
        Ok(manifest.tracked_files.into_iter().collect())
    }

    /// 记录一步：先补齐基线，再把每个文件“落盘后”的内容存入 `steps/<n>/`。
    pub fn record_step(
        &self,
        turn_id: Option<String>,
        rel_paths: &[PathBuf],
        summary: String,
    ) -> anyhow::Result<PreviewStepRecord> {
        self.record_step_with_hints(turn_id, rel_paths, &BTreeMap::new(), &[], summary)
    }

    /// 同 [`Self::record_step`]，但允许调用方为「工具落盘后才发现」的文件补上
    /// 改动前的基线线索（典型场景：bash 一次性改了多个文件，事后才知道改了谁）。
    ///
    /// 提示只在首次入账时生效：文件一旦有基线，后续提示一律忽略，绝不覆盖
    /// 会话最早的原始内容。
    ///
    /// `unavailable` 是「改动前存在、被修改、但内容没来得及预缓存」的路径
    /// （见 [`BashDiff::unprecached_modified`]）。对它们**不**捕获基线：此刻
    /// 磁盘上已是改后内容，抄下来只会把错误内容当成原始版本。改记入
    /// `manifest.baseline_unavailable`，回放时跳过不动。
    pub fn record_step_with_hints(
        &self,
        turn_id: Option<String>,
        rel_paths: &[PathBuf],
        hints: &BTreeMap<PathBuf, BaselineHint>,
        unavailable: &[PathBuf],
        summary: String,
    ) -> anyhow::Result<PreviewStepRecord> {
        // 先把所有路径校验完再动手，避免半截写入。
        let rel_paths = rel_paths
            .iter()
            .map(|p| self.resolve(p))
            .collect::<anyhow::Result<Vec<_>>>()?;
        if rel_paths.is_empty() {
            bail!("record_step 需要至少一个文件路径");
        }
        // 提示的键同样归一化，才能与上面解析出的相对路径精确对上。
        let hints = hints
            .iter()
            .map(|(path, hint)| Ok((self.resolve(path)?, hint)))
            .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
        let unavailable = unavailable
            .iter()
            .map(|p| self.resolve(p))
            .collect::<anyhow::Result<BTreeSet<_>>>()?;

        let _guard = self.lock();
        let mut manifest = self.load_manifest()?;
        for rel in &rel_paths {
            let wire = path_to_wire(rel);
            // 已有基线：任何提示或不可得标记都不能覆盖会话最早的原始内容。
            if manifest.baseline_exists.contains_key(&wire) {
                continue;
            }
            // 无从得知改动前内容的文件：只登记「不可回放」，不抄当前内容当基线。
            if unavailable.contains(rel) {
                manifest.baseline_unavailable.insert(wire.clone());
                manifest.track(&wire);
                continue;
            }
            match hints.get(rel) {
                Some(hint) => {
                    self.apply_baseline_hint_locked(&mut manifest, rel, hint)?;
                }
                None => {
                    self.capture_baseline_locked(&mut manifest, rel)?;
                }
            }
        }

        let step = manifest.steps.last().map_or(1, |s| s.step + 1);
        let step_dir = self.root.join(STEPS_DIR).join(step.to_string());
        // 上一次同号步骤若中途失败，manifest 没有前进，步骤号会被复用；
        // 先整体清空，保证复用的目录绝不继承上次残留的孤儿文件。
        remove_dir_contents(&step_dir)?;
        let mut files = BTreeSet::new();
        let mut absent = Vec::new();
        for rel in &rel_paths {
            let wire = path_to_wire(rel);
            match fs::read(self.workspace_root.join(rel)) {
                Ok(bytes) => write_atomic(&step_dir.join(rel), &bytes)?,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => absent.push(wire.clone()),
                Err(err) => {
                    return Err(err).with_context(|| format!("读取 {} 失败", wire));
                }
            }
            files.insert(wire);
        }
        // 正常步骤不写空数组，保持 manifest 干净；重复步骤号也要清掉旧键。
        if absent.is_empty() {
            manifest.step_absent.remove(&step.to_string());
        } else {
            manifest.step_absent.insert(step.to_string(), absent);
        }
        let record = PreviewStepRecord {
            step,
            turn_id,
            timestamp_ms: now_ms(),
            files: files.into_iter().collect(),
            summary,
            skipped: false,
        };
        manifest.steps.push(record.clone());
        self.save_manifest(&manifest)?;
        Ok(record)
    }

    pub fn timeline(&self) -> anyhow::Result<PreviewTimeline> {
        let _guard = self.lock();
        let manifest = self.load_manifest()?;
        Ok(PreviewTimeline {
            steps: manifest.steps,
            checkout_step: manifest.checkout_step,
        })
    }

    /// `Some(step)`：把每个追踪文件还原到“不晚于该步的最近快照”，更早则回到
    /// 基线；首次从 LIVE 进入回放时先把 LIVE 内容备份到 `live_head/`。
    /// `None`：整体还原 `live_head/` 并回到 LIVE。
    ///
    /// 返回本次被写入或删除的文件（工作区相对路径，升序）。
    pub fn checkout(&self, target_step: Option<u32>) -> anyhow::Result<Vec<String>> {
        let _guard = self.lock();
        let mut manifest = self.load_manifest()?;
        match target_step {
            Some(step) => {
                if !manifest.steps.iter().any(|s| s.step == step) {
                    bail!("未知的预览步骤 {step}");
                }
                if manifest.checkout_step.is_none() {
                    self.backup_live_head(&mut manifest)?;
                }
                // 顺序很重要：先落盘「已进入回放」的意图，再改工作区文件。
                // 若 restore_to_step 中途失败，checkout_step 已非 None，重试时
                // 不会再执行 backup_live_head（那会把半还原的目录当成 LIVE 备份）。
                // 失败后保留 checkout_step 也是正确的：它如实反映回放意图。
                manifest.checkout_step = Some(step);
                self.save_manifest(&manifest)?;
                Ok(self.restore_to_step(&manifest, step)?)
            }
            // 已经是 LIVE：无操作，也不能创建 manifest / 快照目录。
            None if manifest.checkout_step.is_none() => Ok(Vec::new()),
            None => {
                let restored = self.restore_live_head(&mut manifest)?;
                manifest.checkout_step = None;
                self.save_manifest(&manifest)?;
                Ok(restored)
            }
        }
    }

    pub fn set_step_skipped(&self, step: u32, skipped: bool) -> anyhow::Result<()> {
        let _guard = self.lock();
        let mut manifest = self.load_manifest()?;
        let record = manifest
            .steps
            .iter_mut()
            .find(|s| s.step == step)
            .with_context(|| format!("未知的预览步骤 {step}"))?;
        record.skipped = skipped;
        self.save_manifest(&manifest)
    }

    /// 回放态下自动回到 LIVE：恢复 `live_head/` 并清空回放锁。返回是否发生过恢复。
    ///
    /// 无 `manifest.json` 时是一次零副作用探测（连空目录都不建）：`turn/start`
    /// 会无条件调用它，开关关闭且从未使用过的会话绝不能因此多出一个目录。
    pub fn ensure_live_head(&self) -> anyhow::Result<bool> {
        if !self.manifest_path().exists() {
            return Ok(false);
        }
        let _guard = self.lock();
        let mut manifest = self.load_manifest()?;
        if manifest.checkout_step.is_none() {
            return Ok(false);
        }
        self.restore_live_head(&mut manifest)?;
        manifest.checkout_step = None;
        self.save_manifest(&manifest)?;
        Ok(true)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        // 上一持有者 panic 不应让快照永久不可用：manifest 每次都是完整落盘，
        // 取回 poisoned 锁继续工作仍是安全的。
        self.lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // ---- manifest ----

    fn manifest_path(&self) -> PathBuf {
        self.root.join(MANIFEST_FILE)
    }

    fn load_manifest(&self) -> anyhow::Result<Manifest> {
        let path = self.manifest_path();
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("解析 {} 失败", path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(Manifest::empty(&self.workspace_root))
            }
            Err(err) => Err(err).with_context(|| format!("读取 {} 失败", path.display())),
        }
    }

    fn save_manifest(&self, manifest: &Manifest) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec_pretty(manifest).context("序列化预览 manifest 失败")?;
        write_atomic(&self.manifest_path(), &bytes)
    }

    // ---- 路径 ----

    /// 把调用方给的路径归一成**工作区相对**路径，越界一律拒绝。
    ///
    /// 接受工作区内的绝对路径（工具入参常是绝对路径），但工作区外的绝对路径、
    /// 以及向上跳出工作区的相对路径（`../outside.txt`）都会被拒绝。
    fn resolve(&self, rel_path: &Path) -> anyhow::Result<PathBuf> {
        if rel_path.as_os_str().is_empty() {
            bail!("文件路径为空");
        }
        let relative = if rel_path.is_absolute() {
            let workspace = lexical_normalize(&self.workspace_root);
            let absolute = lexical_normalize(rel_path);
            let inside = absolute.strip_prefix(&workspace).map_err(|_| {
                anyhow::anyhow!(
                    "文件路径 {} 不在 workspace {} 内",
                    rel_path.display(),
                    workspace.display()
                )
            })?;
            normalize_relative(inside).map_err(|_| {
                anyhow::anyhow!(
                    "文件路径 {} 越出 workspace {}",
                    rel_path.display(),
                    workspace.display()
                )
            })?
        } else {
            normalize_relative(rel_path).map_err(|_| {
                anyhow::anyhow!(
                    "文件路径 {} 越出 workspace {}",
                    rel_path.display(),
                    self.workspace_root.display()
                )
            })?
        };
        if relative.as_os_str().is_empty() {
            bail!(
                "文件路径 {} 指向 workspace 根目录，不是文件",
                rel_path.display()
            );
        }
        // 词法归一挡不住「工作区内的符号链接指向工作区外」：按词法看它仍在
        // workspace 内，实际读写却落到别处。这里再校验一次真实路径。
        ensure_no_escaping_symlink(&self.workspace_root, &relative)
            .with_context(|| format!("文件路径 {} 越出 workspace", rel_path.display()))?;
        Ok(relative)
    }

    /// 把路径显示成工作区相对形式（供步骤摘要使用）。
    ///
    /// 解析失败（越界、空路径）时回退到原样显示：摘要是给人看的旁注，不该
    /// 因为一个坏路径把整步录制搞失败。
    pub(crate) fn display_rel_path(&self, path: &Path) -> String {
        match self.resolve(path) {
            Ok(rel) => path_to_wire(&rel),
            Err(_) => path.to_string_lossy().into_owned(),
        }
    }

    // ---- 基线 ----

    fn capture_baseline_locked(&self, manifest: &mut Manifest, rel: &Path) -> anyhow::Result<bool> {
        let wire = path_to_wire(rel);
        // 已有基线，或已被判定「基线不可得」：两者都表示会话最早的原始内容
        // 已无从获取，绝不补记当前（多半已改后）的内容。
        if manifest.baseline_exists.contains_key(&wire)
            || manifest.baseline_unavailable.contains(&wire)
        {
            return Ok(false);
        }
        let destination = self.root.join(BASELINE_DIR).join(rel);
        let existed = match fs::read(self.workspace_root.join(rel)) {
            Ok(bytes) => {
                write_atomic(&destination, &bytes)?;
                true
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                remove_file_if_exists(&destination)?;
                false
            }
            Err(err) => {
                return Err(err).with_context(|| format!("读取基线文件 {wire} 失败"));
            }
        };
        manifest.baseline_exists.insert(wire.clone(), existed);
        manifest.track(&wire);
        Ok(true)
    }

    /// 用调用方给的线索建立基线。与 [`Self::capture_baseline_locked`] 共享同一个
    /// 幂等前提：已入账的文件直接返回 `Ok(false)`，提示再错也不会污染首次基线。
    fn apply_baseline_hint_locked(
        &self,
        manifest: &mut Manifest,
        rel: &Path,
        hint: &BaselineHint,
    ) -> anyhow::Result<bool> {
        let wire = path_to_wire(rel);
        // 与 `capture_baseline_locked` 同一互斥前提：已有基线或已判定不可得时，
        // 提示也不能改写台账（两个集合必须保持互斥）。
        if manifest.baseline_exists.contains_key(&wire)
            || manifest.baseline_unavailable.contains(&wire)
        {
            return Ok(false);
        }
        let destination = self.root.join(BASELINE_DIR).join(rel);
        match &hint.pre_content {
            Some(bytes) => write_atomic(&destination, bytes)?,
            None => remove_file_if_exists(&destination)?,
        }
        manifest
            .baseline_exists
            .insert(wire.clone(), hint.pre_content.is_some());
        manifest.track(&wire);
        Ok(true)
    }

    // ---- LIVE 备份 / 还原 ----

    /// 从 LIVE 进入回放前的备份。每次进入都整份重建 `live_head/`，避免残留。
    fn backup_live_head(&self, manifest: &mut Manifest) -> anyhow::Result<()> {
        let live_dir = self.root.join(LIVE_HEAD_DIR);
        remove_dir_contents(&live_dir)?;
        manifest.live_head_exists.clear();
        for wire in &manifest.tracked_files {
            let rel = Path::new(wire);
            let destination = live_dir.join(rel);
            let existed = match fs::read(self.workspace_root.join(rel)) {
                Ok(bytes) => {
                    write_atomic(&destination, &bytes)?;
                    true
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                Err(err) => {
                    return Err(err).with_context(|| format!("备份 LIVE 文件 {wire} 失败"));
                }
            };
            manifest.live_head_exists.insert(wire.clone(), existed);
        }
        Ok(())
    }

    fn restore_live_head(&self, manifest: &mut Manifest) -> anyhow::Result<Vec<String>> {
        let live_dir = self.root.join(LIVE_HEAD_DIR);
        let mut names: BTreeSet<String> = manifest.tracked_files.iter().cloned().collect();
        names.extend(manifest.live_head_exists.keys().cloned());
        let mut restored = Vec::new();
        for wire in names {
            let rel = Path::new(&wire);
            match manifest.live_head_exists.get(&wire) {
                Some(true) => {
                    let bytes = fs::read(live_dir.join(rel))
                        .with_context(|| format!("读取 LIVE 备份 {wire} 失败"))?;
                    write_atomic(&self.workspace_root.join(rel), &bytes)?;
                }
                // 记录为不存在 → 回到 LIVE 时也不该存在。
                Some(false) => remove_file_if_exists(&self.workspace_root.join(rel))?,
                // 没有台账（例如 manifest 来自更早版本）→ 无从判断，保持现状。
                // 宁可少动一个文件，也不要误删用户的代码；也不列为「已恢复」。
                None => continue,
            }
            restored.push(wire);
        }
        remove_dir_contents(&live_dir)?;
        manifest.live_head_exists.clear();
        Ok(restored)
    }

    // ---- 回放 ----

    fn restore_to_step(&self, manifest: &Manifest, step: u32) -> anyhow::Result<Vec<String>> {
        let mut restored = Vec::new();
        for wire in &manifest.tracked_files {
            let rel = Path::new(wire);
            let mut applied = false;
            for candidate in manifest.steps.iter().filter(|s| s.step <= step).rev() {
                // 该步没有声明过这个文件 → 目录里若有同名文件只能是残留
                // （例如上次同号步骤失败留下的孤儿），绝不能拿来还原。
                if !candidate.files.iter().any(|f| f == wire) {
                    continue;
                }
                let snapshot = self
                    .root
                    .join(STEPS_DIR)
                    .join(candidate.step.to_string())
                    .join(rel);
                if snapshot.exists() {
                    let bytes =
                        fs::read(&snapshot).with_context(|| format!("读取步骤快照 {wire} 失败"))?;
                    write_atomic(&self.workspace_root.join(rel), &bytes)?;
                    applied = true;
                    break;
                }
                if manifest.is_absent_at(candidate.step, wire) {
                    remove_file_if_exists(&self.workspace_root.join(rel))?;
                    applied = true;
                    break;
                }
            }
            if !applied {
                // 该步之前从未被改过：若原始基线根本不可得（超预算首次修改），
                // 我们对它改动前的内容一无所知——保持现状，既不删也不覆写。
                // 必须排在 baseline_exists 判定之前：它俩是互斥信号。
                if manifest.baseline_unavailable.contains(wire) {
                    continue;
                }
                // 该步之前从未被改过 → 基线；基线缺席表示当时不存在，删掉。
                if manifest.baseline_exists.get(wire).copied().unwrap_or(false) {
                    let bytes = fs::read(self.root.join(BASELINE_DIR).join(rel))
                        .with_context(|| format!("读取基线 {wire} 失败"))?;
                    write_atomic(&self.workspace_root.join(rel), &bytes)?;
                } else {
                    remove_file_if_exists(&self.workspace_root.join(rel))?;
                }
            }
            restored.push(wire.clone());
        }
        Ok(restored)
    }
}

/// 文件系统路径 → 线上/清单里的斜杠分隔相对路径。
fn path_to_wire(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 拒绝「工作区内路径经符号链接落到工作区外」。
///
/// 词法归一只能看字符串，看不见符号链接：`workspace/link -> /etc` 在词法上仍是
/// `workspace/link/passwd`，实际读写却在 `/etc`。这里用 `canonicalize` 校验两处：
///
/// 1. 目标自身是符号链接时，解引用后必须仍在工作区内（含悬空链接：解不出来就拒绝）。
/// 2. 目标最近一个已存在的祖先目录，解引用后必须仍在工作区内——这条覆盖
///    「父目录是符号链接」的穿越（`workspace/link/passwd` 的祖先 `link` 指向外部）。
///
/// 普通新建文件不受影响：目标尚不存在、父目录在工作区内，两条校验都通过。
fn ensure_no_escaping_symlink(workspace_root: &Path, relative: &Path) -> anyhow::Result<()> {
    // workspace 还不存在（例如首次录制前）时没有可比对的基准，直接放行。
    let Ok(canonical_root) = fs::canonicalize(workspace_root) else {
        return Ok(());
    };
    let target = workspace_root.join(relative);

    // (1) 目标自身是符号链接。
    if let Ok(meta) = fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        let canonical = fs::canonicalize(&target)
            .with_context(|| format!("符号链接 {} 无法解析", target.display()))?;
        if !canonical.starts_with(&canonical_root) {
            bail!("符号链接 {} 越出 workspace", target.display());
        }
    }

    // (2) 最近一个已存在的祖先目录（目标自身不存在时从父目录向上找）。
    let mut ancestor = target.as_path();
    loop {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => break,
            Err(_) => match ancestor.parent() {
                Some(parent) => ancestor = parent,
                None => return Ok(()),
            },
        }
    }
    // 祖先用 `symlink_metadata` 看是「存在」的，但这不代表能解析：祖先可能是
    // **悬空**符号链接（`workspace/link -> /outside/nonexistent`），此时
    // `canonicalize` 会失败。绝不能吞掉这个错误——吞掉就等于把越界路径放行。
    let canonical = fs::canonicalize(ancestor)
        .with_context(|| format!("路径祖先 {} 无法解析", ancestor.display()))?;
    if !canonical.starts_with(&canonical_root) {
        bail!("路径祖先 {} 经符号链接越出 workspace", ancestor.display());
    }
    Ok(())
}

/// 词法归一（不解引用符号链接）：消掉 `.` / `..` 与重复分隔符。
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// 归一相对路径；`..` 弹空栈即视为越界。
fn normalize_relative(path: &Path) -> anyhow::Result<PathBuf> {
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.pop().is_none() {
                    bail!("路径越出工作区");
                }
            }
            Component::RootDir | Component::Prefix(_) => bail!("路径不是相对路径"),
        }
    }
    if parts.is_empty() {
        bail!("路径为空");
    }
    let mut out = PathBuf::new();
    for part in parts {
        out.push(part);
    }
    Ok(out)
}

/// 临时文件 + rename，保证读者永远看不到半截内容。
fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("{} 没有父目录", path.display()))?;
    fs::create_dir_all(parent).with_context(|| format!("创建目录 {} 失败", parent.display()))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("在 {} 创建临时文件失败", parent.display()))?;
    temp.write_all(bytes)
        .with_context(|| format!("写入临时文件失败: {}", path.display()))?;
    temp.as_file()
        .sync_all()
        .with_context(|| format!("同步临时文件失败: {}", path.display()))?;
    temp.persist(path)
        .map_err(|err| err.error)
        .with_context(|| format!("替换 {} 失败", path.display()))?;
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> anyhow::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("删除 {} 失败", path.display())),
    }
}

fn remove_dir_contents(dir: &Path) -> anyhow::Result<()> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("清理 {} 失败", dir.display())),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

// ---- 轻量工作区扫描 ----

/// bash 执行前：记录工作区文件元数据，并在预算内预缓存尚未入账文件的内容。
pub fn scan_workspace_before(
    workspace_root: &Path,
    tracked_files: &BTreeSet<String>,
) -> ScanOutcome<BashScanBefore> {
    scan_workspace_with_limit(workspace_root, tracked_files, MAX_SCAN_FILES)
}

/// 与 [`scan_workspace_before`] 相同，但可指定文件数上限（测试与调用方按需收缩）。
pub(crate) fn scan_workspace_with_limit(
    workspace_root: &Path,
    tracked_files: &BTreeSet<String>,
    limit: usize,
) -> ScanOutcome<BashScanBefore> {
    let files = match scan_files(workspace_root, limit) {
        ScanOutcome::Ready(files) => files,
        ScanOutcome::Truncated => return ScanOutcome::Truncated,
    };
    let precached_baselines = precache_baselines(workspace_root, &files, tracked_files);
    ScanOutcome::Ready(BashScanBefore {
        files,
        precached_baselines,
    })
}

/// bash 执行后：与 `before` 对比，给出变更路径与可用的改动前内容。
pub fn diff_workspace_after(
    workspace_root: &Path,
    before: &BashScanBefore,
) -> ScanOutcome<BashDiff> {
    // 后扫描不需要预缓存内容：预算只服务于「改动前」那一侧。
    let after = match scan_files(workspace_root, MAX_SCAN_FILES) {
        ScanOutcome::Ready(files) => files,
        ScanOutcome::Truncated => return ScanOutcome::Truncated,
    };

    let mut changed = Vec::new();
    let mut hints = BTreeMap::new();
    let mut unprecached_modified = Vec::new();
    for (rel, after_stamp) in &after {
        match before.files.get(rel) {
            // 新建：改动前不存在。
            None => {
                changed.push(rel.clone());
                hints.insert(rel.clone(), BaselineHint { pre_content: None });
            }
            Some(before_stamp) if before_stamp != after_stamp => {
                let precached = before.precached_baselines.get(rel);
                // 只动了 mtime（典型是 `touch`）：磁盘内容与预缓存逐字节一致，
                // 视作无变更，既不进 changed 也不给提示。
                if precached.is_some_and(|bytes| {
                    fs::read(workspace_root.join(rel)).is_ok_and(|current| &current == bytes)
                }) {
                    continue;
                }
                // 未预缓存的文件靠内容哈希兜底：长度相同、只有 mtime 变化，但
                // 两侧哈希都存在且相等 → 内容其实没变（`touch` 或构建工具重写
                // 同内容）。任一侧缺哈希时退回按时间戳判定，宁可多记也不少记。
                if before_stamp.len == after_stamp.len
                    && before_stamp.modified != after_stamp.modified
                    && matches!(
                        (before_stamp.content_hash, after_stamp.content_hash),
                        (Some(before_hash), Some(after_hash)) if before_hash == after_hash
                    )
                {
                    continue;
                }
                changed.push(rel.clone());
                match precached {
                    Some(bytes) => {
                        hints.insert(
                            rel.clone(),
                            BaselineHint {
                                pre_content: Some(bytes.clone()),
                            },
                        );
                    }
                    // 改动前的内容没进预缓存：此刻磁盘已是改后版本，无从还原。
                    None => unprecached_modified.push(rel.clone()),
                }
            }
            Some(_) => {}
        }
    }
    // 删除：改动前存在、现在没了。遍历 before 的剩余项。
    for rel in before.files.keys() {
        if !after.contains_key(rel) {
            changed.push(rel.clone());
            if let Some(bytes) = before.precached_baselines.get(rel) {
                hints.insert(
                    rel.clone(),
                    BaselineHint {
                        pre_content: Some(bytes.clone()),
                    },
                );
            }
        }
    }
    changed.sort();
    unprecached_modified.sort();
    ScanOutcome::Ready(BashDiff {
        changed,
        hints,
        unprecached_modified,
    })
}

/// 变更摘要：单个文件直呼其名，多个文件给出首个与总数。
pub fn summarize_bash_changes(paths: &[PathBuf]) -> String {
    match paths.split_first() {
        None => "更新 0 个文件".to_string(),
        Some((first, [])) => format!("更新 {}", path_to_wire(first)),
        Some((first, rest)) => format!("更新 {} 等 {} 个文件", path_to_wire(first), rest.len() + 1),
    }
}

/// 未预缓存文件的轻量内容指纹（64 位 FNV-1a）。
///
/// 只用于抹掉「仅 mtime 变化」的假阳性，不承担任何安全职责：同等长度下撞哈希
/// 最坏只是少记一次 `touch`，不会误判成「内容变了」。超过
/// [`CONTENT_HASH_MAX_BYTES`] 的文件返回 `None`——为一次 diff 读大文件不划算，
/// 这类文件仍按时间戳判定。
fn content_hash_for(path: &Path, len: u64) -> Option<u64> {
    if len > CONTENT_HASH_MAX_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    Some(fnv1a_64(&bytes))
}

/// 64 位 FNV-1a（offset basis `0xcbf29ce484222325`，prime `0x100000001b3`）。
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 迭代式目录遍历（显式栈，不用递归，深目录不会撑爆调用栈）。
///
/// 每个条目先 `symlink_metadata` 判断类型：符号链接整条跳过（不跟随，也不
/// 记录），否则一个指向工作区外的链接会让扫描越界。单个条目读不出来时跳过
/// 该项而不是整体失败——签名没有错误通道，且预览快照宁可少记也不该中断会话。
fn scan_files(root: &Path, limit: usize) -> ScanOutcome<BTreeMap<PathBuf, FileStamp>> {
    let mut files = BTreeMap::new();
    // (绝对目录, 相对目录)；根目录的相对路径为空。
    let mut stack: Vec<(PathBuf, PathBuf)> = vec![(root.to_path_buf(), PathBuf::new())];

    while let Some((dir, rel_dir)) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            // manifest 的键是 UTF-8 线上路径；非 UTF-8 名称无法表示，跳过。
            let Some(name) = name.to_str() else {
                continue;
            };
            let meta = match fs::symlink_metadata(entry.path()) {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                continue;
            }
            let rel = rel_dir.join(name);
            if file_type.is_dir() {
                if IGNORED_DIRS.contains(&name) {
                    continue;
                }
                stack.push((entry.path(), rel));
                continue;
            }
            if !file_type.is_file() || name == ".DS_Store" {
                continue;
            }
            if meta.len() > MAX_TRACKED_FILE_BYTES {
                continue;
            }
            if files.len() >= limit {
                return ScanOutcome::Truncated;
            }
            files.insert(
                rel,
                FileStamp {
                    len: meta.len(),
                    modified: meta.modified().ok(),
                    content_hash: content_hash_for(&entry.path(), meta.len()),
                },
            );
        }
    }
    ScanOutcome::Ready(files)
}

/// 在预算内预缓存「尚未入账」的已有文件内容。
///
/// 三层预算：文件总数（超过就不值得为一次 diff 全读）、单文件体积、累计体积。
/// 任一命中即停手，宁可少一份基线线索，也不要让一次 bash 拖慢会话。
fn precache_baselines(
    root: &Path,
    files: &BTreeMap<PathBuf, FileStamp>,
    tracked_files: &BTreeSet<String>,
) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut precached = BTreeMap::new();
    if files.len() > PRECACHE_MAX_FILES {
        return precached;
    }
    let mut total = 0usize;
    for (rel, stamp) in files {
        if tracked_files.contains(&path_to_wire(rel)) {
            continue;
        }
        if stamp.len > PRECACHE_MAX_FILE_BYTES {
            continue;
        }
        // 用读取后的真实长度判断预算：元数据长度在读取间隙可能已变。
        let Ok(bytes) = fs::read(root.join(rel)) else {
            continue;
        };
        if bytes.len() as u64 > PRECACHE_MAX_FILE_BYTES {
            continue;
        }
        if total + bytes.len() > PRECACHE_MAX_TOTAL_BYTES {
            break;
        }
        total += bytes.len();
        precached.insert(rel.clone(), bytes);
    }
    precached
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        tmp: tempfile::TempDir,
        workspace: PathBuf,
        storage: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().expect("tempdir");
            let workspace = tmp.path().join("workspace");
            fs::create_dir_all(&workspace).expect("workspace");
            let storage = tmp.path().join("store");
            Self {
                tmp,
                workspace,
                storage,
            }
        }

        fn store(&self) -> PreviewSnapshotStore {
            PreviewSnapshotStore::new(self.storage.clone(), "thread-1", self.workspace.clone())
        }

        fn store_dir(&self) -> PathBuf {
            self.storage.join("thread-1")
        }

        fn rel(&self, rel: &str) -> PathBuf {
            PathBuf::from(rel)
        }

        fn write(&self, rel: &str, content: &str) {
            let path = self.workspace.join(rel);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(&path, content).expect("write");
        }

        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.workspace.join(rel)).expect("read")
        }

        fn exists(&self, rel: &str) -> bool {
            self.workspace.join(rel).exists()
        }
    }

    #[test]
    fn new_file_lifecycle_restores_and_removes_files() {
        let fx = Fixture::new();

        // 文件在本会话首次改动前不存在 → 基线为 None。
        let store = fx.store();
        let a = fx.rel("src/a.ts");
        store.capture_baseline_if_needed(&a).unwrap();

        fx.write("src/a.ts", "a-v1");
        let step1 = store
            .record_step(
                Some("turn-1".into()),
                std::slice::from_ref(&a),
                "create a".into(),
            )
            .unwrap();
        assert_eq!(step1.step, 1);
        assert_eq!(step1.files, vec!["src/a.ts".to_string()]);

        fx.write("src/a.ts", "a-v2");
        let b = fx.rel("src/b.ts");
        store.capture_baseline_if_needed(&b).unwrap();
        fx.write("src/b.ts", "b-v1");
        let step2 = store
            .record_step(
                Some("turn-1".into()),
                &[a.clone(), b.clone()],
                "modify a and add b".into(),
            )
            .unwrap();
        assert_eq!(step2.step, 2);

        // 回到第 1 步：a.ts 是 v1，b.ts 当时还不存在 → 删除。
        let restored = store.checkout(Some(1)).unwrap();
        assert_eq!(fx.read("src/a.ts"), "a-v1");
        assert!(!fx.exists("src/b.ts"));
        assert!(restored.contains(&"src/a.ts".to_string()));
        assert!(restored.contains(&"src/b.ts".to_string()));
        assert_eq!(store.timeline().unwrap().checkout_step, Some(1));

        // 回到 LIVE：两份文件都恢复成第 2 步后的内容。
        store.checkout(None).unwrap();
        assert_eq!(fx.read("src/a.ts"), "a-v2");
        assert_eq!(fx.read("src/b.ts"), "b-v1");
        assert_eq!(store.timeline().unwrap().checkout_step, None);
    }

    #[test]
    fn pre_existing_file_manual_live_edit_survives_round_trip() {
        let fx = Fixture::new();
        fx.write("index.html", "original");

        let store = fx.store();
        let page = fx.rel("index.html");
        store.capture_baseline_if_needed(&page).unwrap();

        fx.write("index.html", "step1");
        store
            .record_step(
                Some("t1".into()),
                std::slice::from_ref(&page),
                "edit".into(),
            )
            .unwrap();

        // 用户在 LIVE 态手工改了一版（未经过任何工具）。
        fx.write("index.html", "manual-live");

        store.checkout(Some(1)).unwrap();
        assert_eq!(fx.read("index.html"), "step1");

        // 回到 LIVE 必须保住用户的手工改动，而不是第 1 步的工具产物。
        store.checkout(None).unwrap();
        assert_eq!(fx.read("index.html"), "manual-live");
    }

    #[test]
    fn ensure_live_head_restores_replay_and_is_noop_when_live() {
        let fx = Fixture::new();
        fx.write("app.ts", "v1");
        let store = fx.store();
        let app = fx.rel("app.ts");
        store.capture_baseline_if_needed(&app).unwrap();

        fx.write("app.ts", "v2");
        store
            .record_step(Some("t1".into()), std::slice::from_ref(&app), "edit".into())
            .unwrap();
        fx.write("app.ts", "live-manual");

        store.checkout(Some(1)).unwrap();
        assert_eq!(fx.read("app.ts"), "v2");

        // 回放态下新一轮对话前调用：恢复到 LIVE 并报告 true。
        assert!(store.ensure_live_head().unwrap());
        assert_eq!(fx.read("app.ts"), "live-manual");
        assert_eq!(store.timeline().unwrap().checkout_step, None);

        // 已经是 LIVE：无操作、返回 false。
        assert!(!store.ensure_live_head().unwrap());
        assert_eq!(fx.read("app.ts"), "live-manual");
    }

    #[test]
    fn skipped_flag_persists_in_manifest_and_timeline() {
        let fx = Fixture::new();
        fx.write("src/one.ts", "one");
        let store = fx.store();
        let one = fx.rel("src/one.ts");
        store.capture_baseline_if_needed(&one).unwrap();
        fx.write("src/one.ts", "one-v2");
        store
            .record_step(None, std::slice::from_ref(&one), "one".into())
            .unwrap();

        fx.write("src/two.ts", "two");
        let two = fx.rel("src/two.ts");
        store.capture_baseline_if_needed(&two).unwrap();
        fx.write("src/two.ts", "two-v2");
        store.record_step(None, &[two], "two".into()).unwrap();

        store.set_step_skipped(2, true).unwrap();

        let manifest = fs::read_to_string(fx.store_dir().join("manifest.json")).expect("manifest");
        assert!(
            manifest.contains("\"skipped\": true"),
            "manifest 应持久化 skipped: {manifest}"
        );

        // 重新打开（新 store 实例）仍然读得到。
        let reopened = fx.store();
        let timeline = reopened.timeline().unwrap();
        assert_eq!(timeline.steps.len(), 2);
        assert!(!timeline.steps[0].skipped);
        assert!(timeline.steps[1].skipped);

        reopened.set_step_skipped(2, false).unwrap();
        assert!(!reopened.timeline().unwrap().steps[1].skipped);
    }

    #[test]
    fn live_restore_leaves_files_without_backup_ledger_alone() {
        let fx = Fixture::new();
        fx.write("keep.ts", "written-by-agent");
        let store = fx.store();
        let keep = fx.rel("keep.ts");
        store.capture_baseline_if_needed(&keep).unwrap();
        fx.write("keep.ts", "step1");
        store
            .record_step(None, std::slice::from_ref(&keep), "edit".into())
            .unwrap();

        // 模拟“还没有任何 LIVE 备份台账”的状态：直接写下回放锁。
        let manifest_path = fx.store_dir().join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["checkout_step"] = serde_json::json!(1);
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        assert!(store.ensure_live_head().unwrap());
        assert_eq!(fx.read("keep.ts"), "step1");
    }

    #[test]
    fn paths_escaping_workspace_are_rejected() {
        let fx = Fixture::new();
        let store = fx.store();

        let escape = Path::new("../outside.txt");
        let err = store.capture_baseline_if_needed(escape).unwrap_err();
        assert!(
            err.to_string().contains("workspace") || err.to_string().contains("工作区"),
            "错误信息应说明越出 workspace: {err}"
        );
        assert!(
            store
                .record_step(None, &[escape.to_path_buf()], "escape".into())
                .is_err()
        );

        // 工作区外的绝对路径同样拒绝。
        let outside = fx.tmp.path().join("outside.txt");
        assert!(store.capture_baseline_if_needed(&outside).is_err());

        // 工作区内的绝对路径被接受，但清单里仍存相对路径。
        let inside = fx.workspace.join("inside.txt");
        fx.write("inside.txt", "inside");
        store.capture_baseline_if_needed(&inside).unwrap();
        let manifest: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(fx.store_dir().join("manifest.json")).expect("manifest"),
        )
        .expect("manifest json");
        let tracked = manifest["tracked_files"].as_array().expect("tracked_files");
        assert_eq!(
            tracked,
            &vec![serde_json::json!("inside.txt")],
            "{manifest}"
        );
        assert_eq!(
            manifest["baseline_exists"]["inside.txt"],
            serde_json::json!(true)
        );

        // 越界路径不应在工作区外留下任何文件。
        assert!(!fx.tmp.path().join("outside.txt").exists());
    }

    // ---- Fix round 1: 孤儿步骤文件不得在回放中复活 ----

    #[test]
    fn orphaned_step_file_is_not_restored_by_checkout() {
        let fx = Fixture::new();
        let store = fx.store();

        // 模拟上半轮 `record_step` 失败后留下的孤儿：步骤 1 目录里有幽灵文件，
        // 但 manifest 里没有任何步骤记录。
        let step_dir = fx.store_dir().join("steps").join("1");
        fs::create_dir_all(step_dir.join("src")).unwrap();
        fs::write(step_dir.join("src/ghost.ts"), "ghost").unwrap();

        // 现在正常记录第 1 步：它只负责 a.ts，绝不该继承 src/ghost.ts。
        let a = fx.rel("src/a.ts");
        fx.write("src/a.ts", "a-v1");
        store.capture_baseline_if_needed(&a).unwrap();
        store
            .record_step(None, std::slice::from_ref(&a), "create a".into())
            .unwrap();

        assert!(
            !step_dir.join("src/ghost.ts").exists(),
            "复用的步骤目录必须先被清空"
        );

        store.checkout(Some(1)).unwrap();
        assert_eq!(fx.read("src/a.ts"), "a-v1");
        assert!(!fx.exists("src/ghost.ts"), "孤儿文件不得被 checkout 复活");
    }

    #[test]
    fn step_never_touching_a_file_does_not_restore_it_from_its_dir() {
        let fx = Fixture::new();
        let store = fx.store();

        let a = fx.rel("src/a.ts");
        let b = fx.rel("src/b.ts");
        fx.write("src/a.ts", "a-v1");
        fx.write("src/b.ts", "b-v1");
        store.capture_baseline_if_needed(&a).unwrap();
        store.capture_baseline_if_needed(&b).unwrap();

        // 步骤 1 只动 a.ts。
        store
            .record_step(None, std::slice::from_ref(&a), "edit a".into())
            .unwrap();

        // 人为制造“步骤 1 目录里也有 b.ts”的假象：若 restore_to_step 只做
        // exists() 探测而不校验步骤声明，b.ts 就会被错误地视为已声明。
        let step_dir = fx.store_dir().join("steps").join("1");
        fs::write(step_dir.join("src/b.ts"), "b-bogus").unwrap();

        store.checkout(Some(1)).unwrap();
        // 步骤 1 从未声称改过 b.ts → b.ts 应回到基线（b-v1），而不是 b-bogus。
        assert_eq!(fx.read("src/b.ts"), "b-v1");
    }

    // ---- Fix round 1: LIVE 无操作不得落盘 ----

    #[test]
    fn checkout_none_when_already_live_does_not_create_manifest() {
        let fx = Fixture::new();
        let store = fx.store();

        assert!(store.checkout(None).unwrap().is_empty());
        assert!(
            !fx.store_dir().join("manifest.json").exists(),
            "LIVE 态 checkout(None) 是无操作，不应创建快照目录"
        );
    }

    // ---- Fix round 1: 未被任何步骤触及的文件从基线恢复 ----

    #[test]
    fn untouched_file_restores_from_baseline_on_checkout() {
        let fx = Fixture::new();
        let store = fx.store();

        let page = fx.rel("index.html");
        let other = fx.rel("src/other.ts");
        fx.write("index.html", "original-page");
        fx.write("src/other.ts", "other-v1");
        store.capture_baseline_if_needed(&page).unwrap();
        store.capture_baseline_if_needed(&other).unwrap();

        // 步骤 1 只改 other.ts；index.html 从未被任何步骤触及。
        fx.write("src/other.ts", "other-v2");
        store
            .record_step(None, std::slice::from_ref(&other), "edit other".into())
            .unwrap();

        // 用户在 LIVE 手工改了 index.html，回放时应先回到它的基线。
        fx.write("index.html", "manual-live-page");
        store.checkout(Some(1)).unwrap();
        assert_eq!(fx.read("index.html"), "original-page");

        store.checkout(None).unwrap();
        assert_eq!(fx.read("index.html"), "manual-live-page");
    }

    // ---- Fix round 1: 回放 → 回放 → LIVE 不覆盖 LIVE 备份 ----

    #[test]
    fn replay_to_replay_keeps_live_head_intact() {
        let fx = Fixture::new();
        let store = fx.store();

        let a = fx.rel("src/a.ts");
        fx.write("src/a.ts", "a-v1");
        store.capture_baseline_if_needed(&a).unwrap();
        store
            .record_step(None, std::slice::from_ref(&a), "a1".into())
            .unwrap();

        fx.write("src/a.ts", "a-v2");
        store
            .record_step(None, std::slice::from_ref(&a), "a2".into())
            .unwrap();

        // LIVE 手工改动。
        fx.write("src/a.ts", "manual-live");

        store.checkout(Some(1)).unwrap();
        assert_eq!(fx.read("src/a.ts"), "a-v1");

        // 再切到第 2 步：仍然处于回放态，不得重新备份 LIVE（否则会存下 a-v1）。
        store.checkout(Some(2)).unwrap();
        assert_eq!(fx.read("src/a.ts"), "a-v2");

        store.checkout(None).unwrap();
        assert_eq!(
            fx.read("src/a.ts"),
            "manual-live",
            "第二次回放不得覆盖 live_head/，手工改动必须存活"
        );
    }

    // ---- Fix round 1: 步骤记录时已删除的文件 ----

    #[test]
    fn file_deleted_before_step_is_absent_at_that_step() {
        let fx = Fixture::new();
        let store = fx.store();

        let a = fx.rel("src/a.ts");
        fx.write("src/a.ts", "a-v1");
        store.capture_baseline_if_needed(&a).unwrap();
        store
            .record_step(None, std::slice::from_ref(&a), "keep a".into())
            .unwrap();

        // 步骤 2：文件在记录前就被删掉了。
        fs::remove_file(fx.workspace.join("src/a.ts")).unwrap();
        fx.write("src/b.ts", "b-v1");
        let b = fx.rel("src/b.ts");
        store.capture_baseline_if_needed(&b).unwrap();
        store
            .record_step(None, &[a.clone(), b], "delete a, add b".into())
            .unwrap();

        store.checkout(Some(2)).unwrap();
        assert!(!fx.exists("src/a.ts"), "步骤 2 记录时 a.ts 已不存在");

        store.checkout(Some(1)).unwrap();
        assert_eq!(fx.read("src/a.ts"), "a-v1", "回到步骤 1 应恢复 a.ts");
    }

    // ---- Fix round 1: 正常步骤不写空 step_absent 数组 ----

    #[test]
    fn normal_step_does_not_write_empty_absent_entries() {
        let fx = Fixture::new();
        let store = fx.store();
        let a = fx.rel("src/a.ts");
        fx.write("src/a.ts", "a-v1");
        store.capture_baseline_if_needed(&a).unwrap();
        store
            .record_step(None, std::slice::from_ref(&a), "edit a".into())
            .unwrap();

        let manifest: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(fx.store_dir().join("manifest.json")).unwrap(),
        )
        .unwrap();
        let absent = manifest["step_absent"].as_object().expect("step_absent");
        assert!(
            absent.is_empty(),
            "没有删除的步骤不应留下空数组: {manifest}"
        );
    }

    // ---- Task 3: 基线提示 + 轻量工作区扫描器 ----

    fn add_hint(
        hints: &mut BTreeMap<PathBuf, BaselineHint>,
        rel: &Path,
        pre_content: Option<&[u8]>,
    ) {
        hints.insert(
            rel.to_path_buf(),
            BaselineHint {
                pre_content: pre_content.map(<[u8]>::to_vec),
            },
        );
    }

    #[test]
    fn record_step_with_hints_marks_newly_created_files_absent_in_baseline() {
        // 场景一：第一次记录就该文件，提示说明它此前不存在。
        let fx = Fixture::new();
        let store = fx.store();
        let new_js = fx.rel("src/new.js");
        fx.write("src/new.js", "new-v1");
        let mut hints = BTreeMap::new();
        add_hint(&mut hints, &new_js, None);

        let step1 = store
            .record_step_with_hints(
                Some("t1".into()),
                std::slice::from_ref(&new_js),
                &hints,
                &[],
                "bash creates new.js".into(),
            )
            .unwrap();
        assert_eq!(step1.step, 1);
        assert_eq!(step1.files, vec!["src/new.js".to_string()]);

        let a = fx.rel("src/a.js");
        fx.write("src/a.js", "a-v1");
        store
            .record_step(Some("t1".into()), std::slice::from_ref(&a), "edit a".into())
            .unwrap();

        // 基线记为「不存在」，但第 1 步自身写了它，所以回放到第 1 步仍在。
        let manifest: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(fx.store_dir().join("manifest.json")).expect("manifest"),
        )
        .expect("manifest json");
        assert_eq!(
            manifest["baseline_exists"]["src/new.js"],
            serde_json::json!(false),
            "提示 pre_content: None 应把基线记为缺席: {manifest}"
        );
        store.checkout(Some(1)).unwrap();
        assert!(fx.exists("src/new.js"));
        assert_eq!(fx.read("src/new.js"), "new-v1");

        // 场景二：第 1 步时还不存在，第 2 步由 bash 新建。
        let fx2 = Fixture::new();
        let store2 = fx2.store();
        let a2 = fx2.rel("src/a.js");
        fx2.write("src/a.js", "a-v1");
        store2.capture_baseline_if_needed(&a2).unwrap();
        store2
            .record_step(None, std::slice::from_ref(&a2), "edit a".into())
            .unwrap();

        let new_js2 = fx2.rel("src/new.js");
        fx2.write("src/new.js", "created-by-bash");
        let mut hints2 = BTreeMap::new();
        add_hint(&mut hints2, &new_js2, None);
        store2
            .record_step_with_hints(
                None,
                std::slice::from_ref(&new_js2),
                &hints2,
                &[],
                "bash creates new.js".into(),
            )
            .unwrap();

        // 回到第 1 步：该文件当时不存在 → 删除。
        store2.checkout(Some(1)).unwrap();
        assert!(!fx2.exists("src/new.js"));
        // 回到 LIVE：LIVE 备份里存在 → 恢复。
        store2.checkout(None).unwrap();
        assert_eq!(fx2.read("src/new.js"), "created-by-bash");
    }

    #[test]
    fn record_step_with_hints_uses_pre_content_for_untracked_existing_file_and_never_overwrites_existing_baseline()
     {
        let fx = Fixture::new();
        let store = fx.store();
        let page = fx.rel("src/app.js");

        // 文件原有 v0，bash 在录制前已改成 v1。
        fx.write("src/app.js", "v1");
        let mut hints = BTreeMap::new();
        add_hint(&mut hints, &page, Some(b"v0"));
        store
            .record_step_with_hints(
                None,
                std::slice::from_ref(&page),
                &hints,
                &[],
                "bash edits app.js".into(),
            )
            .unwrap();
        assert_eq!(
            fs::read_to_string(fx.store_dir().join("baseline/src/app.js")).expect("baseline"),
            "v0",
            "未入账文件的基线应来自提示的 pre_content"
        );

        // 第二次提示给出错误内容：已有基线绝不能被覆盖。
        fx.write("src/app.js", "v2");
        let mut wrong = BTreeMap::new();
        add_hint(&mut wrong, &page, Some(b"WRONG"));
        store
            .record_step_with_hints(
                None,
                std::slice::from_ref(&page),
                &wrong,
                &[],
                "bash edits app.js again".into(),
            )
            .unwrap();
        assert_eq!(
            fs::read_to_string(fx.store_dir().join("baseline/src/app.js")).expect("baseline"),
            "v0",
            "基线只记录首次改动前的版本，后续提示不得覆盖它"
        );

        assert!(store.tracked_files().unwrap().contains("src/app.js"));
        store.checkout(Some(1)).unwrap();
        assert_eq!(fx.read("src/app.js"), "v1");
    }

    #[test]
    fn workspace_scanner_detects_create_modify_delete_and_ignores_noise() {
        let fx = Fixture::new();
        fx.write("src/a.js", "a-original");
        fx.write("src/del.js", "del-original");
        fx.write("node_modules/pkg/index.js", "nm-v1");
        fx.write("dist/bundle.js", "dist-v1");
        fx.write(".git/HEAD", "ref: main");
        fx.write(".DS_Store", "junk");

        let tracked = BTreeSet::new();
        let ScanOutcome::Ready(before) = scan_workspace_before(&fx.workspace, &tracked) else {
            panic!("小工作区不应截断");
        };
        assert!(before.files.contains_key(Path::new("src/a.js")));
        assert!(before.files.contains_key(Path::new("src/del.js")));
        for ignored in ["node_modules", "dist", ".git", ".DS_Store"] {
            assert!(
                !before
                    .files
                    .keys()
                    .any(|rel| rel.starts_with(ignored) || rel == Path::new(ignored)),
                "{ignored} 不应进入扫描结果: {:?}",
                before.files.keys().collect::<Vec<_>>()
            );
        }
        assert!(
            before
                .precached_baselines
                .contains_key(Path::new("src/a.js"))
        );

        // 模拟 bash：改一个、删一个、建一个，并改噪声目录里的文件。
        fx.write("src/a.js", "a-modified-longer");
        fs::remove_file(fx.workspace.join("src/del.js")).unwrap();
        fx.write("src/new.js", "created-by-bash");
        fx.write("node_modules/pkg/index.js", "nm-v2");
        fx.write("dist/bundle.js", "dist-v2");

        let ScanOutcome::Ready(diff) = diff_workspace_after(&fx.workspace, &before) else {
            panic!("小工作区不应截断");
        };
        assert_eq!(
            diff.changed,
            vec![
                PathBuf::from("src/a.js"),
                PathBuf::from("src/del.js"),
                PathBuf::from("src/new.js"),
            ],
            "changed 应恰好是被创建/修改/删除的已跟踪文件"
        );
        assert_eq!(diff.hints[Path::new("src/new.js")].pre_content, None);
        assert_eq!(
            diff.hints[Path::new("src/a.js")].pre_content,
            Some(b"a-original".to_vec()),
            "修改的文件应带上改动前的预缓存内容"
        );
        assert_eq!(
            diff.hints[Path::new("src/del.js")].pre_content,
            Some(b"del-original".to_vec()),
            "删除的文件应带上最后一版预缓存内容"
        );
    }

    #[test]
    fn workspace_scanner_filters_mtime_only_noop_when_precached() {
        let fx = Fixture::new();
        fx.write("src/a.js", "unchanged-bytes");
        let tracked = BTreeSet::new();
        let ScanOutcome::Ready(before) = scan_workspace_before(&fx.workspace, &tracked) else {
            panic!("小工作区不应截断");
        };
        assert!(
            before
                .precached_baselines
                .contains_key(Path::new("src/a.js")),
            "未入账的小文件应被预缓存"
        );

        // 只推后 mtime，内容一个字节都不改（等价于 `touch`）。
        let path = fx.workspace.join("src/a.js");
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() + std::time::Duration::from_secs(30))
            .unwrap();
        drop(file);
        assert_ne!(
            before.files[Path::new("src/a.js")].modified,
            fs::metadata(&path).unwrap().modified().ok(),
            "测试前提：mtime 必须真的变了"
        );

        let ScanOutcome::Ready(diff) = diff_workspace_after(&fx.workspace, &before) else {
            panic!("小工作区不应截断");
        };
        assert!(
            diff.changed.is_empty(),
            "仅 mtime 变化且内容与预缓存一致 → 不算改动: {:?}",
            diff.changed
        );
        assert!(diff.hints.is_empty());
    }

    #[test]
    fn workspace_scanner_truncates_when_file_count_exceeds_limit() {
        let fx = Fixture::new();
        for i in 0..6 {
            fx.write(&format!("src/f{i}.js"), "x");
        }
        let outcome = scan_workspace_with_limit(&fx.workspace, &BTreeSet::new(), 5);
        assert!(
            matches!(outcome, ScanOutcome::Truncated),
            "超过上限必须立即返回 Truncated"
        );

        // 恰好达到上限不算截断。
        let fx2 = Fixture::new();
        for i in 0..5 {
            fx2.write(&format!("src/f{i}.js"), "x");
        }
        let ScanOutcome::Ready(scan) =
            scan_workspace_with_limit(&fx2.workspace, &BTreeSet::new(), 5)
        else {
            panic!("恰好上限个文件不应截断");
        };
        assert_eq!(scan.files.len(), 5);
    }

    #[test]
    fn workspace_scanner_skips_symlinks_and_large_files() {
        let fx = Fixture::new();
        fx.write("src/real.js", "real");
        let large = vec![b'x'; MAX_TRACKED_FILE_BYTES as usize + 1];
        fs::write(fx.workspace.join("src/large.bin"), &large).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            fx.workspace.join("src/real.js"),
            fx.workspace.join("src/link.js"),
        )
        .unwrap();

        let ScanOutcome::Ready(before) = scan_workspace_before(&fx.workspace, &BTreeSet::new())
        else {
            panic!("小工作区不应截断");
        };
        assert!(before.files.contains_key(Path::new("src/real.js")));
        assert!(
            !before.files.contains_key(Path::new("src/large.bin")),
            "超过 MAX_TRACKED_FILE_BYTES 的文件应被跳过"
        );
        #[cfg(unix)]
        assert!(
            !before.files.contains_key(Path::new("src/link.js")),
            "符号链接本身不应进入扫描结果"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escaping_workspace_is_rejected_by_resolve_and_capture() {
        let fx = Fixture::new();
        let outside = fx.tmp.path().join("outside.txt");
        fs::write(&outside, "secret-outside").expect("outside file");
        std::os::unix::fs::symlink(&outside, fx.workspace.join("leak.txt")).expect("symlink");

        let store = fx.store();
        let leak = fx.rel("leak.txt");
        assert!(
            store.capture_baseline_if_needed(&leak).is_err(),
            "指向工作区外的符号链接必须被拒绝"
        );
        assert!(
            store
                .record_step(None, std::slice::from_ref(&leak), "leak".into())
                .is_err(),
            "录制同样必须拒绝越界符号链接"
        );
        assert!(
            !fx.store_dir().join("baseline").join("leak.txt").exists(),
            "工作区外文件内容不得进入快照目录"
        );
        assert!(!fx.store_dir().exists(), "被拒绝的路径不应创建任何快照目录");
    }

    /// 父目录本身是指向工作区外的符号链接时，穿过它的路径同样必须被拒绝。
    ///
    /// 这是 `ensure_no_escaping_symlink` 的第 2 条分支：目标自身可能是一个**存在**
    /// 的正常文件（`link/passwd`），只有解析祖先 `link` 才能发现它其实在外部。
    #[test]
    #[cfg(unix)]
    fn symlink_ancestor_directory_escaping_workspace_is_rejected() {
        let fx = Fixture::new();
        let outside_dir = fx.tmp.path().join("outside-dir");
        fs::create_dir_all(&outside_dir).expect("outside dir");
        fs::write(outside_dir.join("passwd"), "secret-outside").expect("outside file");
        std::os::unix::fs::symlink(&outside_dir, fx.workspace.join("link")).expect("symlink");

        let store = fx.store();
        let leak = fx.rel("link/passwd");
        assert!(
            store.capture_baseline_if_needed(&leak).is_err(),
            "祖先目录越界的路径必须被拒绝"
        );
        assert!(
            store
                .record_step(None, std::slice::from_ref(&leak), "leak".into())
                .is_err(),
            "录制同样必须拒绝祖先目录越界的路径"
        );
        assert!(
            !fx.store_dir()
                .join("baseline")
                .join("link")
                .join("passwd")
                .exists(),
            "工作区外文件内容不得进入快照目录"
        );
    }

    /// 祖先目录是指向工作区外的**悬空**符号链接时，同样必须被拒绝。
    ///
    /// 这是 `ensure_no_escaping_symlink` 的第 2 条分支最容易漏掉的一种：祖先用
    /// `symlink_metadata` 看是存在的（lstat 不解引用），但 `canonicalize` 会因目标
    /// 不存在而失败。若把该错误吞掉，越界路径会被放行。
    #[test]
    #[cfg(unix)]
    fn dangling_ancestor_symlink_is_rejected() {
        let fx = Fixture::new();
        let outside = fx.tmp.path().join("does-not-exist");
        std::os::unix::fs::symlink(&outside, fx.workspace.join("link")).expect("symlink");

        let store = fx.store();
        let leak = fx.rel("link/file.txt");
        assert!(
            store.capture_baseline_if_needed(&leak).is_err(),
            "悬空祖先符号链接必须被拒绝"
        );
        assert!(!fx.store_dir().exists(), "被拒绝的路径不应创建任何快照目录");
    }

    /// `baseline_unavailable` 与 `baseline_exists` 必须互斥：因超预算而无法得知
    /// 改动前内容的文件，即便之后又被 `write`/`edit` 触碰，也绝不能把「改后内容」
    /// 补记成基线——那会让回放还原出错误版本。
    #[test]
    fn baseline_unavailable_is_never_promoted_to_baseline_exists() {
        let fx = Fixture::new();
        fx.write("a.txt", "v1");
        let store = fx.store();
        let a = fx.rel("a.txt");

        // bash 首改：没有预缓存线索 → 只登记「基线不可得」。
        store
            .record_step_with_hints(
                None,
                std::slice::from_ref(&a),
                &BTreeMap::new(),
                std::slice::from_ref(&a),
                "bash".into(),
            )
            .unwrap();
        assert!(
            !fx.store_dir().join("baseline").join("a.txt").exists(),
            "超预算首改不得把内容写进 baseline/"
        );

        // 之后的 write 不应把它提升为正式基线。
        fx.write("a.txt", "v2");
        store.capture_baseline_if_needed(&a).unwrap();
        assert!(
            !fx.store_dir().join("baseline").join("a.txt").exists(),
            "记为 baseline_unavailable 的文件不得补记改后内容为基线"
        );
    }

    #[test]
    fn display_rel_path_normalizes_absolute_path_inside_workspace() {
        let fx = Fixture::new();
        let store = fx.store();
        let absolute = fx.workspace.join("src/App.tsx");
        assert_eq!(store.display_rel_path(&absolute), "src/App.tsx");
        // 相对路径走同一条归一逻辑。
        assert_eq!(
            store.display_rel_path(Path::new("src/App.tsx")),
            "src/App.tsx"
        );
    }

    #[test]
    fn ensure_live_head_returns_false_without_creating_dir_when_no_manifest() {
        let fx = Fixture::new();
        let store = fx.store();

        assert!(!store.ensure_live_head().unwrap());
        assert!(!fx.store_dir().exists(), "无 manifest 时不得创建快照目录");

        fx.write("app.ts", "v1");
        let app = fx.rel("app.ts");
        store.capture_baseline_if_needed(&app).unwrap();
        fx.write("app.ts", "v2");
        store
            .record_step(None, std::slice::from_ref(&app), "edit".into())
            .unwrap();
        store.checkout(Some(1)).unwrap();

        assert!(
            store.ensure_live_head().unwrap(),
            "回放态应还原 LIVE 并报 true"
        );
        assert!(!store.ensure_live_head().unwrap(), "已在 LIVE 应报 false");
    }

    #[test]
    fn unprecached_modified_file_does_not_corrupt_baseline() {
        let fx = Fixture::new();
        // 文件数超过 `PRECACHE_MAX_FILES`：整仓预缓存被预算否决。
        for i in 0..205 {
            fx.write(&format!("src/f{i:03}.txt"), &format!("old-{i}"));
        }
        let target = "src/f204.txt";
        let ScanOutcome::Ready(before) = scan_workspace_before(&fx.workspace, &BTreeSet::new())
        else {
            panic!("205 个文件不应截断");
        };
        assert!(
            before.precached_baselines.is_empty(),
            "超过 PRECACHE_MAX_FILES 时不应预缓存任何内容"
        );

        // 模拟 bash 修改：此时磁盘上已是改后内容。
        fx.write(target, "new-content");
        let ScanOutcome::Ready(diff) = diff_workspace_after(&fx.workspace, &before) else {
            panic!("205 个文件不应截断");
        };
        assert_eq!(diff.changed, vec![PathBuf::from(target)]);
        assert!(diff.hints.is_empty(), "未预缓存的文件没有基线提示");
        assert_eq!(diff.unprecached_modified, vec![PathBuf::from(target)]);

        let store = fx.store();
        // 先记一步“别的文件”，让目标文件在第 1 步没有被快照覆盖。
        let other = fx.rel("src/f000.txt");
        store.capture_baseline_if_needed(&other).unwrap();
        store
            .record_step(None, std::slice::from_ref(&other), "other".into())
            .unwrap();

        store
            .record_step_with_hints(
                None,
                &diff.changed,
                &diff.hints,
                &diff.unprecached_modified,
                "edited".into(),
            )
            .unwrap();

        let manifest = store.load_manifest().unwrap();
        assert!(
            manifest.baseline_unavailable.contains(target),
            "超预算修改必须记入 baseline_unavailable: {:?}",
            manifest.baseline_unavailable
        );
        assert!(
            !fx.store_dir().join("baseline").join(target).exists(),
            "不得把改后内容写进 baseline/"
        );
        assert!(
            !manifest.baseline_exists.contains_key(target),
            "baseline_unavailable 不应与 baseline_exists 混用"
        );

        // 回放到第 1 步：目标文件无快照覆盖且在 baseline_unavailable 中 → 跳过不动。
        store.checkout(Some(1)).unwrap();
        assert!(fx.exists(target), "回放不应删除无从还原的文件");
        assert_eq!(fx.read(target), "new-content");
    }

    #[test]
    fn unprecached_mtime_only_touch_is_filtered_by_content_hash() {
        let fx = Fixture::new();
        for i in 0..205 {
            fx.write(&format!("src/f{i:03}.txt"), &format!("same-{i}"));
        }
        let target = "src/f204.txt";
        let ScanOutcome::Ready(before) = scan_workspace_before(&fx.workspace, &BTreeSet::new())
        else {
            panic!("205 个文件不应截断");
        };
        assert!(
            before.precached_baselines.is_empty(),
            "超过 PRECACHE_MAX_FILES 时不应预缓存任何内容"
        );

        // 只推后 mtime，内容一个字节都不改（等价于 `touch`）。
        let path = fx.workspace.join(target);
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() + std::time::Duration::from_secs(30))
            .unwrap();
        drop(file);
        assert_ne!(
            before.files[Path::new(target)].modified,
            fs::metadata(&path).unwrap().modified().ok(),
            "测试前提：mtime 必须真的变了"
        );

        let ScanOutcome::Ready(diff) = diff_workspace_after(&fx.workspace, &before) else {
            panic!("205 个文件不应截断");
        };
        assert!(
            !diff.changed.contains(&PathBuf::from(target)),
            "仅改 mtime、内容哈希一致 → 不算改动: {:?}",
            diff.changed
        );
        assert!(diff.unprecached_modified.is_empty());
    }

    #[test]
    fn summarize_bash_changes_formats_single_and_multiple_files() {
        assert_eq!(
            summarize_bash_changes(&[PathBuf::from("src/a.js")]),
            "更新 src/a.js"
        );
        assert_eq!(
            summarize_bash_changes(&[
                PathBuf::from("src/a.js"),
                PathBuf::from("src/b.js"),
                PathBuf::from("src/c.js"),
            ]),
            "更新 src/a.js 等 3 个文件"
        );
        assert_eq!(summarize_bash_changes(&[]), "更新 0 个文件");
    }
}
