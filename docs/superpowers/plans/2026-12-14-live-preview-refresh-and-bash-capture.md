# 实时预览台自动刷新、回放竞态修复与命令行改动录制 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让实时预览台在不自带 HMR 的本地服务（如 `esbuild`/`http.server`）下也能自动看到 LIVE 增量变化与回放每一步的真实画面，修复停在尾部点击「自动回放」立即自停的竞态，并补齐通过 `bash` 工具改动工作区文件时的快照录制。

**Architecture:**
- **前端（`desktop`）**：在 `usePreviewState.ts` 中新增 `180ms` 防抖刷新调度 `scheduleReload()`（所有 `preview/checkout` 成功后必触发；LIVE 态收到 `preview/snapshotAdded` 且 `autoReload === true` 时触发），按 `threadId` 持久化 `autoReload` 到 `sessionStorage`；用 `restartFromStartRef` 消除 `play()` 尾部重放的异步竞态；在 `LivePreviewPanel.tsx` 顶栏新增「自动刷新」开关与中英文 i18n。
- **后端（`yi-agent-app-server`）**：在 `preview_snapshot.rs` 中新增 `BaselineHint` / `record_step_with_hints` 与轻量只读工作区扫描器（`scan_workspace_before` / `diff_workspace_after` / `summarize_bash_changes`），带忽略目录表、符号链接/2MiB 跳过、4000 文件扫描硬上限与小仓基线预缓存预算；在 `turn_driver.rs` 的只读旁观函数 `observe_preview_event` 中接入 `bash` 工具调用的前后扫描与快照广播。

**Tech Stack:** TypeScript / React / Vitest (`desktop`), Rust / Tokio / tempfile (`yi-agent-app-server`), `npm test`, `cargo nextest`, `just ci`.

## Global Constraints

- **前置依赖**：本计划假设 `2026-12-14-preview-hook-non-consuming` 已合入 `main`（`turn_driver.rs` 中已存在 `observe_preview_event` 旁观函数）。
- 严禁在 `main` 分支直接修改或提交代码；所有变更必须在独立 worktree 分支上完成并验证后再 `--no-ff` 合并回 `main`。
- 不修改 `preview/*` JSON-RPC 协议形状与 `manifest.json` 既有字段，保持完全向后兼容。
- `preview_active == false` 时后端预览旁观逻辑保持短路，零磁盘扫描或副作用。
- 提交前必须验证：
  - `cd desktop && npm test` 全绿；
  - `cd yi-agent-rs && cargo fmt --all && just ci` 全绿。
- Commit message 使用 conventional commits 风格，首行 `<= 72` 字符，不写 `Co-Authored-By` 行。

---

### Task 1: 前端 `usePreviewState` 防抖刷新、`autoReload` 开关与尾部重放竞态修复

**Files:**
- Modify: `desktop/src/hooks/usePreviewState.ts`
- Modify: `desktop/src/hooks/usePreviewState.test.ts`

**Interfaces:**
- Consumes: `activeSteps`, `nextPlayableStep` (`desktop/src/lib/preview.ts`), `rpc.previewCheckout`, `rpc.previewTimeline`, `subscribePreviewSnapshots`
- Produces: `PreviewState.autoReload: boolean`, `PreviewState.toggleAutoReload: () => void`, 180ms 防抖自动刷新行为，无竞态的 `play()` 尾部重放

- [ ] **Step 1: 在 `usePreviewState.test.ts` 中编写失败测试（TDD Red）**

在 `desktop/src/hooks/usePreviewState.test.ts` 中追加以下测试（先导入 `notifyPreviewSnapshotAdded` 来自 `../lib/previewBus`，并在 `afterEach` 中确保 `vi.useRealTimers()` 与 `sessionStorage.clear()`）：

```ts
import { notifyPreviewSnapshotAdded } from "../lib/previewBus";
```

新增测试用例：
1. `reloads the iframe after checkout with 180ms debounce`：开启 `vi.useFakeTimers()`，调用 `result.current.checkout(1)`，立即检查 `reloadNonce === 0`，前进 `180ms` 后 `reloadNonce === 1`；180ms 内连续调用 `checkout(1)` 和 `checkout(2)`，前进 `180ms` 后仅再递增 1 次（总计 `reloadNonce === 2`）；`checkout(null)` 回到 LIVE 同样递增 1 次。
2. `auto-reloads on snapshotAdded in LIVE mode when autoReload is on, and skips when off or in replay`：
   - 默认 `autoReload === true`；LIVE 态（`checkoutStep === null`）收到 `notifyPreviewSnapshotAdded` 后 `180ms` 递增 `reloadNonce`。
   - 处于回放态（`checkoutStep === 1`）收到 `notifyPreviewSnapshotAdded` 时不递增 `reloadNonce`。
   - 调用 `toggleAutoReload()` 关闭后（`autoReload === false`），LIVE 态收到 `notifyPreviewSnapshotAdded` 不再递增 `reloadNonce`，但 `checkout(1)` 仍会递增 `reloadNonce`。
   - 同一 `threadId` 重新挂载 hook 时从 `sessionStorage` 恢复 `autoReload === false`。
3. `restarts playback from the first active step without racing when play() is clicked at the tail`：
   - 初始时间轴为 `[step(1), step(2)]`，`checkout_step: 2`（已停在最后一步），且 `previewCheckout` 返回受控延迟 Promise（模拟真实 RPC 耗时）。
   - 调用 `result.current.play()` 后，断言 `playing === true`，且发出的第一条 `previewCheckout` 是 `(threadId, 1)`（而不是先发 `null` 又立刻 `playing === false`），resolve 后经过 `intervalMs` 再发出 `(threadId, 2)`。
4. `does not enter playing state when all steps are skipped`：
   - 初始时间轴所有步骤 `skipped: true`，调用 `play()` 后 `playing` 保持 `false` 且不发 `previewCheckout`。

- [ ] **Step 2: 运行前端单测确认新增用例失败**

Run:
```bash
cd desktop && npx vitest run src/hooks/usePreviewState.test.ts
```
Expected: FAIL — 缺少 `autoReload` / `toggleAutoReload`，`checkout` 后 `reloadNonce` 未递增，尾部 `play()` 竞态失败。

- [ ] **Step 3: 实现 `usePreviewState.ts` 改动**

修改 `desktop/src/hooks/usePreviewState.ts`：
1. 从 `../lib/preview` 补导入 `activeSteps`：
   ```ts
   import {
     activeSteps,
     nextPlayableStep,
     type PreviewStep,
     type PreviewViewport,
   } from "../lib/preview";
   ```
2. 在 `PreviewState` 接口新增：
   ```ts
   /** LIVE 态收到新快照后是否自动刷新 iframe（回放 checkout 始终刷新）。 */
   autoReload: boolean;
   toggleAutoReload: () => void;
   ```
3. 新增常量与 `sessionStorage` 辅助函数：
   ```ts
   const AUTO_RELOAD_STORAGE_PREFIX = "yi-agent.preview.autoReload.";
   /** 落盘/还原后等待本地打包器重新产物的防抖延迟（ms）。 */
   const AUTO_RELOAD_DELAY_MS = 180;

   function readStoredAutoReload(threadId: string | null): boolean {
     if (!threadId) return true;
     try {
       const raw = window.sessionStorage.getItem(`${AUTO_RELOAD_STORAGE_PREFIX}${threadId}`);
       if (raw === "0") return false;
       if (raw === "1") return true;
       return true;
     } catch {
       return true;
     }
   }

   function writeStoredAutoReload(threadId: string | null, enabled: boolean): void {
     if (!threadId) return;
     try {
       window.sessionStorage.setItem(
         `${AUTO_RELOAD_STORAGE_PREFIX}${threadId}`,
         enabled ? "1" : "0",
       );
     } catch {
       // 隐私模式或存储满时静默忽略。
     }
   }
   ```
4. 在 `usePreviewState` 内新增状态、ref 与 `scheduleReload`：
   ```ts
   const [autoReload, setAutoReload] = useState<boolean>(() => readStoredAutoReload(threadId));
   const autoReloadRef = useRef(autoReload);
   autoReloadRef.current = autoReload;
   const reloadTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
   const restartFromStartRef = useRef(false);

   const clearScheduledReload = useCallback(() => {
     if (reloadTimerRef.current !== null) {
       clearTimeout(reloadTimerRef.current);
       reloadTimerRef.current = null;
     }
   }, []);

   const scheduleReload = useCallback(() => {
     clearScheduledReload();
     reloadTimerRef.current = setTimeout(() => {
       reloadTimerRef.current = null;
       setReloadNonce((n) => n + 1);
     }, AUTO_RELOAD_DELAY_MS);
   }, [clearScheduledReload]);

   const toggleAutoReload = useCallback(() => {
     setAutoReload((prev) => {
       const next = !prev;
       writeStoredAutoReload(threadIdRef.current, next);
       return next;
     });
   }, []);
   ```
5. 在切换 `threadId` 的 `useEffect` 与卸载清理中：
   - 切换 `threadId` 时：`setAutoReload(readStoredAutoReload(threadId))`、`clearScheduledReload()`、`restartFromStartRef.current = false`。
   - 卸载清理 `useEffect`：`return () => { clearScheduledReload(); ... }`。
6. 在 `runCheckout` 成功分支末尾调用 `scheduleReload()`：
   ```ts
   setCheckoutStep(res.checkout_step ?? null);
   checkoutRef.current = res.checkout_step ?? null;
   scheduleReload();
   ```
7. 在 `onSnapshotAdded` 中，当 `autoReloadRef.current && checkoutRef.current === null` 时调用 `scheduleReload()`。
8. 修复 `play`、`pause` 与播放 `useEffect`：
   ```ts
   const play = useCallback(() => {
     if (!enabledRef.current || stepsRef.current.length === 0) return;
     if (activeSteps(stepsRef.current).length === 0) return;
     if (nextPlayableStep(stepsRef.current, checkoutRef.current) === null) {
       restartFromStartRef.current = true;
     }
     setPlaying(true);
   }, []);

   const pause = useCallback(() => {
     restartFromStartRef.current = false;
     setPlaying(false);
   }, []);
   ```
   在 `useEffect([playing, runCheckout])` 的 `tick` 中：
   ```ts
   const current = restartFromStartRef.current ? null : checkoutRef.current;
   restartFromStartRef.current = false;
   const next = nextPlayableStep(stepsRef.current, current);
   ```
9. 在返回对象中导出 `autoReload` 与 `toggleAutoReload`。

- [ ] **Step 4: 运行测试验证通过（TDD Green）**

Run:
```bash
cd desktop && npx vitest run src/hooks/usePreviewState.test.ts
```
Expected: PASS，全部用例通过。

- [ ] **Step 5: 提交 Task 1**

```bash
git add desktop/src/hooks/usePreviewState.ts desktop/src/hooks/usePreviewState.test.ts
git commit -m "feat(desktop): auto-reload preview on checkout/snapshot and fix tail replay race"
```

---

### Task 2: 前端 `LivePreviewPanel`「自动刷新」开关与中英文 i18n

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/components/LivePreviewPanel.tsx`
- Modify: `desktop/src/components/LivePreviewPanel.test.tsx`

**Interfaces:**
- Consumes: `PreviewState.autoReload`, `PreviewState.toggleAutoReload`
- Produces: 按钮 `data-testid="preview-auto-reload"` 与 i18n 键 `"app.preview.autoReload"`、`"app.preview.autoReloadTitle"`

- [ ] **Step 1: 补充 `LivePreviewPanel.test.tsx` 测试（TDD Red）**

1. 在 `makeState` 中补齐默认值：
   ```ts
   autoReload: true,
   toggleAutoReload: vi.fn(),
   ```
2. 新增测试 `renders the auto-reload toggle and forwards clicks`：
   - 默认 `autoReload: true` 时，`screen.getByTestId("preview-auto-reload")` 的 `aria-pressed` 为 `"true"`，点击调用 `state.toggleAutoReload`。
   - `autoReload: false` 时，`aria-pressed` 为 `"false"`。

- [ ] **Step 2: 运行测试确认失败**

Run:
```bash
cd desktop && npx vitest run src/components/LivePreviewPanel.test.tsx
```
Expected: FAIL — 找不到 `preview-auto-reload` 元素。

- [ ] **Step 3: 新增中英文 i18n 文案与 `LivePreviewPanel.tsx` 开关按钮**

1. 在 `desktop/src/lib/i18n/messages/zh/shell.ts` 的预览文案区添加：
   ```ts
   "app.preview.autoReload": "自动刷新",
   "app.preview.autoReloadTitle":
     "文件落盘后自动刷新预览画面（使用自带 HMR 的服务可关闭）",
   ```
2. 在 `desktop/src/lib/i18n/messages/en/shell.ts` 的预览文案区添加：
   ```ts
   "app.preview.autoReload": "Auto reload",
   "app.preview.autoReloadTitle":
     "Automatically reload preview after file changes (turn off for HMR dev servers)",
   ```
3. 在 `desktop/src/components/LivePreviewPanel.tsx` 顶栏第二行中，将右侧开关组包在 `<div className="ml-auto flex items-center gap-1">` 内，把 `preview-auto-reload` 放在 `preview-demo-width` 左侧：
   ```tsx
   <div className="ml-auto flex items-center gap-1">
     <button
       type="button"
       data-testid="preview-auto-reload"
       aria-pressed={state.autoReload}
       title={t("app.preview.autoReloadTitle")}
       onClick={state.toggleAutoReload}
       className={`rounded px-2 py-0.5 text-[11px] transition-colors ${
         state.autoReload
           ? "bg-raised text-fg"
           : "text-fg-subtle hover:text-fg-muted"
       }`}
     >
       {t("app.preview.autoReload")}
     </button>
     <button
       type="button"
       data-testid="preview-demo-width"
       aria-pressed={state.demoWide}
       onClick={state.toggleDemoWide}
       className={`rounded px-2 py-0.5 text-[11px] transition-colors ${
         state.demoWide
           ? "bg-raised text-fg"
           : "text-fg-subtle hover:text-fg-muted"
       }`}
     >
       {t("app.preview.demoWidth")}
     </button>
   </div>
   ```

- [ ] **Step 4: 运行全部前端测试验证通过（TDD Green）**

Run:
```bash
cd desktop && npm test
```
Expected: PASS，全部前端测试通过，无 TypeScript 类型报错。

- [ ] **Step 5: 提交 Task 2**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts desktop/src/components/LivePreviewPanel.tsx desktop/src/components/LivePreviewPanel.test.tsx
git commit -m "feat(desktop): add auto-reload toggle to live preview toolbar"
```

---

### Task 3: 后端 `preview_snapshot.rs` 基线提示与轻量工作区扫描器

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/preview_snapshot.rs`

**Interfaces:**
- Consumes: `PreviewSnapshotStore`, `Manifest`, `write_atomic`, `remove_file_if_exists`, `path_to_wire`
- Produces:
  - `pub struct BaselineHint { pub pre_content: Option<Vec<u8>> }`
  - `PreviewSnapshotStore::workspace_root(&self) -> &Path`
  - `PreviewSnapshotStore::tracked_files(&self) -> anyhow::Result<BTreeSet<String>>`
  - `PreviewSnapshotStore::record_step_with_hints(&self, turn_id: Option<String>, rel_paths: &[PathBuf], hints: &BTreeMap<PathBuf, BaselineHint>, summary: String) -> anyhow::Result<PreviewStepRecord>`
  - `pub struct FileStamp`, `pub struct BashScanBefore`, `pub struct BashDiff`, `pub enum ScanOutcome<T>`
  - `pub const MAX_BASH_STEP_FILES: usize = 64;`
  - `pub fn scan_workspace_before(workspace_root: &Path, tracked_files: &BTreeSet<String>) -> ScanOutcome<BashScanBefore>`
  - `pub fn diff_workspace_after(workspace_root: &Path, before: &BashScanBefore) -> ScanOutcome<BashDiff>`
  - `pub fn summarize_bash_changes(paths: &[PathBuf]) -> String`

- [ ] **Step 1: 在 `preview_snapshot.rs` 单元测试区添加失败测试（TDD Red）**

在 `yi-agent-rs/crates/yi-agent-app-server/src/preview_snapshot.rs` 的 `#[cfg(test)] mod tests` 中新增以下测试：
1. `record_step_with_hints_marks_newly_created_files_absent_in_baseline`：先写入 `src/new.js`（模拟 `bash` 新建），传入 `hints` 含 `("src/new.js", BaselineHint { pre_content: None })`，再写 `src/a.js` 为第 2 步；验证 `checkout(Some(1))` 有 `src/new.js`，而在另一条先有第 1 步（未建 `src/new.js`）、第 2 步以 `pre_content: None` 新建 `src/new.js` 的场景下，`checkout(Some(1))` 会删除 `src/new.js`、`checkout(None)` 恢复它。
2. `record_step_with_hints_uses_pre_content_for_untracked_existing_file_and_never_overwrites_existing_baseline`：文件原内容为 `"v0"`，被 `bash` 改成 `"v1"`，传入 `pre_content: Some(b"v0".to_vec())`，再被改成 `"v2"` 且传入 `pre_content: Some(b"WRONG".to_vec())`；确认基线仍是 `"v0"`，不被覆盖。
3. `workspace_scanner_detects_create_modify_delete_and_ignores_noise`：
   - 构造工作区含 `src/a.js`（已有）、`src/del.js`（已有）、`node_modules/pkg/index.js`、`dist/bundle.js`、`.git/HEAD`、`.DS_Store`；
   - 调 `scan_workspace_before`；
   - 修改 `src/a.js`、删除 `src/del.js`、新建 `src/new.js`、修改 `node_modules/pkg/index.js` 与 `dist/bundle.js`；
   - 调 `diff_workspace_after`；
   - 断言 `changed` 恰好为 `["src/a.js", "src/del.js", "src/new.js"]`，`hints["src/new.js"].pre_content == None`，`hints["src/a.js"].pre_content == Some(原字节)`，`hints["src/del.js"].pre_content == Some(原字节)`。
4. `workspace_scanner_filters_mtime_only_noop_when_precached`：仅更新文件 mtime 不改内容（重写相同字节并推后 mtime 或通过 `fs::File::set_modified`），`diff_workspace_after` 剔除该路径，返回空 `changed`。
5. `workspace_scanner_truncates_when_file_count_exceeds_limit`：使用带可配上限的内部辅助 `scan_workspace_with_limit(root, tracked, 5)` 放 6 个文件，断言返回 `ScanOutcome::Truncated`。
6. `workspace_scanner_skips_symlinks_and_large_files`（Unix 下测 symlink，跨平台测 >2MiB 文件）：断言二者都不出现在 `files` 映射中。

- [ ] **Step 2: 运行单测确认编译失败（TDD Red）**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(workspace_scanner) | test(record_step_with_hints)'
```
Expected: 编译失败（新增类型与方法尚未定义）。

- [ ] **Step 3: 实现 `record_step_with_hints` 与工作区扫描器**

在 `yi-agent-rs/crates/yi-agent-app-server/src/preview_snapshot.rs` 中实现：

1. 基线提示与存储扩展：
```rust
/// 供调用方在落盘后补录步骤时，提供该文件在本次改动前的基线线索。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaselineHint {
    /// `None` 表示改动前文件不存在；`Some(bytes)` 表示改动前的原始内容。
    pub pre_content: Option<Vec<u8>>,
}
```

在 `impl PreviewSnapshotStore` 中新增：
- `pub fn workspace_root(&self) -> &Path { &self.workspace_root }`
- `pub fn tracked_files(&self) -> anyhow::Result<BTreeSet<String>>`（加锁读取 manifest，返回 `manifest.tracked_files.into_iter().collect()`）
- `pub fn record_step(...)` 委托给 `self.record_step_with_hints(turn_id, rel_paths, &BTreeMap::new(), summary)`
- `pub fn record_step_with_hints(...)`：解析并归一化所有 `rel_paths`（同样归一化 `hints` 的键以便精确查找），对每个未入账文件优先按 `hints` 写入 `baseline/` 或记 `baseline_exists = false`，未命中则走 `capture_baseline_locked`。

2. 轻量扫描常量与类型：
```rust
pub const MAX_BASH_STEP_FILES: usize = 64;
const MAX_TRACKED_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SCAN_FILES: usize = 4_000;
const PRECACHE_MAX_FILES: usize = 200;
const PRECACHE_MAX_FILE_BYTES: u64 = 256 * 1024;
const PRECACHE_MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Debug)]
pub struct BashScanBefore {
    pub files: BTreeMap<PathBuf, FileStamp>,
    /// 仅在体积预算内缓存「改动前尚未入账」的已有文件内容，供首次 bash 修改准确抓基线。
    pub precached_baselines: BTreeMap<PathBuf, Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BashDiff {
    pub changed: Vec<PathBuf>,
    pub hints: BTreeMap<PathBuf, BaselineHint>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanOutcome<T> {
    Ready(T),
    Truncated,
}
```

3. 实现 `scan_workspace_before`、`diff_workspace_after`、`summarize_bash_changes`：
- 遍历使用显式栈（迭代式，避免深目录栈溢出），`fs::symlink_metadata` 检查每个目录项：
  - 若 `file_type().is_symlink()` 直接跳过；
  - 若是目录且名称在 `IGNORED_DIRS` 中直接跳过；
  - 若是普通文件，跳过 `.DS_Store` 与 `meta.len() > MAX_TRACKED_FILE_BYTES`；
  - 每记录一个普通文件自增计数，超过 `limit` 立即返回 `ScanOutcome::Truncated`。
- `scan_workspace_before`：完成元数据扫描后，仅当 `files.len() <= PRECACHE_MAX_FILES` 时遍历 `files`，对不在 `tracked_files` 中且 `stamp.len <= PRECACHE_MAX_FILE_BYTES` 的文件读入字节，直到累计字节达到 `PRECACHE_MAX_TOTAL_BYTES` 停止。
- `diff_workspace_after`：执行同参数扫描得到 `after`；对比 `before.files` 与 `after`：
  - `after` 有、`before` 无 → 加入 `changed`，`hints.insert(rel, BaselineHint { pre_content: None })`；
  - 两边都有且 `stamp_before != stamp_after` → 若 `before.precached_baselines.get(&rel)` 存在且与磁盘当前字节完全一致（例如 `touch`），则跳过；否则加入 `changed`，若预缓存命中则写入 `BaselineHint { pre_content: Some(bytes.clone()) }`；
  - `before` 有、`after` 无 → 加入 `changed`，若预缓存命中则写入 `BaselineHint { pre_content: Some(bytes.clone()) }`。
- `summarize_bash_changes`：
  - 1 个文件：`format!("更新 {}", path_to_wire(&paths[0]))`
  - 多个文件：`format!("更新 {} 等 {} 个文件", path_to_wire(&paths[0]), paths.len())`

- [ ] **Step 4: 运行 `preview_snapshot` 全部单元测试（TDD Green）**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(preview_snapshot)'
```
Expected: PASS，原有与新增单元测试全部通过。

- [ ] **Step 5: 提交 Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/preview_snapshot.rs
git commit -m "feat(app-server): add baseline hints and lightweight workspace scanner for preview snapshots"
```

---

### Task 4: 在 `turn_driver.rs` 旁观钩子接入 `bash` 扫描与端到端回归测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`

**Interfaces:**
- Consumes: `PreviewSnapshotStore::{workspace_root, tracked_files, record_step_with_hints}`, `scan_workspace_before`, `diff_workspace_after`, `summarize_bash_changes`, `MAX_BASH_STEP_FILES`, `ScanOutcome`
- Produces: 扩展后的 `PreviewPending` 与 `observe_preview_event`（支持 `bash` 工具改动补录）；端到端测试 `driver_records_preview_snapshot_for_bash_file_changes`

- [ ] **Step 1: 在 `server/tests/turn.rs` 新增 `bash` 补录端到端失败测试（TDD Red）**

参照 `driver_preserves_tool_events_and_records_preview_when_live_preview_enabled` 的写法，在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` 末尾添加测试 `driver_records_preview_snapshot_for_bash_file_changes`：
- 临时工作区预置 `existing.js`（内容 `"v0"`）。
- 注册一个 `FakeBashTool`（`name() == "bash"`），按 `args["command"]` 模拟 3 次调用：
  1. `"readonly"`：只读，返回 `ToolResult::text("ok")`，不改文件；
  2. `"mutate"`：修改 `existing.js` 为 `"v1"` 并新建 `created.js` 为 `"new"`，同时写入 `node_modules/ignored.js`，返回 `ToolResult::text("mutated")`；
  3. `"fail"`：写入 `should_not_record.js` 后返回 `ToolResult::error("exit 1")`。
- 断言：
  - 客户端恰好收到 1 条 `preview/snapshotAdded`（对应 `"mutate"`）；
  - 该条通知的 `step.files` 为 `["created.js", "existing.js"]`（不含 `node_modules/ignored.js`）；
  - 所有 3 次 `bash` 工具调用本身都有完整的 `item/started` 和 `item/completed`（`"readonly"` 和 `"mutate"` 为 `"completed"`，`"fail"` 为 `"failed"`）；
  - 再调用 `store.preview_store(&thread_id, &preview_root)`：
    - 先额外手动把 `existing.js` 改成 `"v2"`（模拟后续 LIVE 改动），验证 `checkout(Some(1))` 能还原到 `"v1"` 且 `created.js == "new"`；
    - 确认 `baseline/existing.js` 内容是 `"v0"`，`created.js` 在基线里为不存在（`baseline/created.js` 不存在）。

- [ ] **Step 2: 运行测试确认失败（TDD Red）**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(driver_records_preview_snapshot_for_bash_file_changes)'
```
Expected: FAIL — `preview/snapshotAdded` 数量为 0。

- [ ] **Step 3: 扩展 `turn_driver.rs` 中的 `PreviewPending` 与 `observe_preview_event`**

1. 在 `turn_driver.rs` 新增私有结构体：
```rust
#[derive(Default)]
struct PreviewPending {
    write_edit: HashMap<String, std::path::PathBuf>,
    bash: HashMap<String, crate::preview_snapshot::BashScanBefore>,
}
```
在 `run_thread_driver` 中把 `let mut preview_pending: HashMap<String, std::path::PathBuf> = HashMap::new();` 改为 `let mut preview_pending = PreviewPending::default();`（turn 结束清理改为 `preview_pending.write_edit.clear(); preview_pending.bash.clear();`）。

2. 更新 `observe_preview_event` 签名与匹配分支：
- `ToolCall { id, name, input }`：
  - `write` / `edit`：写入 `preview_pending.write_edit`（逻辑不变）。
  - `bash`：
    ```rust
    yi_agent_core::AgentEvent::ToolCall { id, name, .. } if name == "bash" => {
        let store_handle = store.preview_store(thread_id, preview_storage_root);
        let workspace_root = store_handle.workspace_root().to_path_buf();
        let tracked = store_handle.tracked_files().unwrap_or_default();
        match tokio::task::spawn_blocking(move || {
            crate::preview_snapshot::scan_workspace_before(&workspace_root, &tracked)
        })
        .await
        {
            Ok(crate::preview_snapshot::ScanOutcome::Ready(before)) => {
                preview_pending.bash.insert(id.clone(), before);
            }
            Ok(crate::preview_snapshot::ScanOutcome::Truncated) => {
                tracing::debug!(%thread_id, "preview bash scan skipped: workspace exceeds file limit");
            }
            Err(err) => {
                tracing::warn!(%thread_id, %err, "preview bash before-scan task failed");
            }
        }
    }
    ```
- `ToolResult { id, result }`：
  - 先处理 `preview_pending.write_edit.remove(id)`（逻辑不变）。
  - 再处理 `if let Some(before) = preview_pending.bash.remove(id)`：
    - 若 `result.is_error` 直接返回。
    - 经 `tokio::task::spawn_blocking` 调用 `diff_workspace_after(&workspace_root, &before)`：
      - `ScanOutcome::Truncated` → `tracing::debug!` 并跳过；
      - `ScanOutcome::Ready(diff)`：
        - 若 `diff.changed.is_empty()` 直接返回；
        - 若 `diff.changed.len() > crate::preview_snapshot::MAX_BASH_STEP_FILES` → `tracing::debug!` 并跳过；
        - 否则生成 `summary = crate::preview_snapshot::summarize_bash_changes(&diff.changed)`，调用 `store_handle.record_step_with_hints(Some(turn_id.to_string()), &diff.changed, &diff.hints, summary)`，成功后广播 `Notification::PreviewSnapshotAdded { thread_id, step }`。

- [ ] **Step 4: 运行端到端回归测试确认通过（TDD Green）**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(driver_records_preview_snapshot_for_bash_file_changes) | test(driver_preserves_tool_events_and_records_preview_when_live_preview_enabled)'
```
Expected: PASS，两条端到端测试均绿。

- [ ] **Step 5: 提交 Task 4**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs
git commit -m "feat(app-server): capture bash workspace file changes as live preview snapshots"
```

---

### Task 5: 格式化、全量门禁与项目进度同步

**Files:**
- Modify: `docs/project-management/` 中对应模块文件（若有登记 `live_preview` / `preview_snapshot` 项）

- [ ] **Step 1: 跑前端测试与后端完整 CI 门禁**

Run:
```bash
cd desktop && npm test
cd ../yi-agent-rs && cargo fmt --all && just ci
```
Expected: 全部通过，0 warning / 0 error。

- [ ] **Step 2: 清理临时状态并按 worktree 规范合并回 `main`**

确认 `git status` 干净，按 `finishing-a-development-branch` 流程合并回 `main` 并在 `main` 上复跑一次 `just ci` 与 `cd desktop && npm test`。
