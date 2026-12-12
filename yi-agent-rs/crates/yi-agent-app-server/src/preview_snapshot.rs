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

// 本模块先于消费方落地：`preview/*` RPC 与工具钩子在 Task 4 接线，在那之前
// 类型与常量的“未使用”是预期的，不是死代码。CI 的 lint 是 `-D warnings`，
// 故在此显式豁免；Task 4 接入后应复查是否还能删掉这行。
#![allow(dead_code)]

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

    /// 记录一步：先补齐基线，再把每个文件“落盘后”的内容存入 `steps/<n>/`。
    pub fn record_step(
        &self,
        turn_id: Option<String>,
        rel_paths: &[PathBuf],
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

        let _guard = self.lock();
        let mut manifest = self.load_manifest()?;
        for rel in &rel_paths {
            self.capture_baseline_locked(&mut manifest, rel)?;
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
    pub fn ensure_live_head(&self) -> anyhow::Result<bool> {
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
        Ok(relative)
    }

    // ---- 基线 ----

    fn capture_baseline_locked(&self, manifest: &mut Manifest, rel: &Path) -> anyhow::Result<bool> {
        let wire = path_to_wire(rel);
        if manifest.baseline_exists.contains_key(&wire) {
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
}
