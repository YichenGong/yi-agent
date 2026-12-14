# 实时预览台自动刷新、回放竞态修复与命令行改动录制设计

- **日期**：2026-12-14
- **状态**：Approved
- **前置依赖**：`2026-12-14-preview-hook-non-consuming-design`（先将 `turn_driver.rs` 的预览钩子改为只读旁观函数 `observe_preview_event`）
- **涉及模块**：
  - `desktop`（`usePreviewState.ts`、`LivePreviewPanel.tsx`、`i18n/messages/{zh,en}/shell.ts`）
  - `yi-agent-app-server`（`preview_snapshot.rs`、`server/driver/turn_driver.rs`）

---

## 1. 背景与根因

在真实项目会话（`scratch-proj` /「Three.js 便利店微缩场景离线构建」）的实测中，开启实验开关 `live_preview` 后，用户主观感受为「LIVE 一直开着没变化、回放看不出回放的东西」。逐层排查确认了三个叠加根因：

1. **预览画布从未主动刷新（主因）**
   - 原设计（`2026-12-12-live-preview-studio-design.md`）假定目标本地服务均自带 HMR（如 Vite / Next.js），因此前端 `usePreviewState` 在 `onSnapshotAdded` 和 `runCheckout` 成功后只弹了 700ms 的 `Hot Reload` 提示胶囊，**从不递增 `reloadNonce` 重新加载 `<iframe>`**。
   - 当目标项目使用 `esbuild`（`ctx.watch()` + `ctx.serve()`）、`python3 -m http.server` 或其它不向 HTML 注入刷新脚本的本地服务时，磁盘文件确实被更新/还原，打包产物也重新生成了，但 `<iframe>` 永远停在最初打开的那一帧。
2. **尾部点击「自动回放」存在时序竞态（次因）**
   - `usePreviewState.ts` 的 `play()` 在当前已停在最后一步（`nextPlayableStep(steps, checkoutStep) === null`）时，调用 `void runCheckout(null)`（未 `await`）后立即 `setPlaying(true)`。
   - `useEffect([playing])` 立刻 `setTimeout(tick, 0)`，在 `runCheckout(null)` 的 RPC 回包更新 `checkoutRef.current` 之前就读到了旧值（仍是最后一步），`nextPlayableStep` 返回 `null` 后立刻 `setPlaying(false)`，导致点击「自动回放」瞬间停止。
3. **命令行（`bash`）修改的文件未被录进快照时间轴（次因）**
   - `turn_driver.rs` 的预览录制钩子只监听 `write` 和 `edit` 工具。
   - 当模型通过 `bash`（如 `python3 - <<'EOF'`、`cat > ...`、`sed -i`、`cp` 等）批量修改源码时，这些改动完全不进入时间轴，导致大量实质视觉迭代被漏录，回放节奏断裂。

---

## 2. 目标与非目标

### 目标

1. **回放必刷新**：任意 `preview/checkout`（倒带到历史步骤、自动回放步进、回到 LIVE）成功后，前端防抖延迟 `180ms` 自动递增 `reloadNonce` 刷新 `<iframe>`，让无 HMR 的本地服务也能立即看到每一步的真实变化。
2. **尾部重放零竞态**：当停在最后一步（或任意无后续可播节点的步号）点击「自动回放」时，稳定从第一个未跳过节点开始完整串行播放，不出现「点一下立刻自停」。
3. **LIVE 模式可控自动刷新**：新增按会话记忆的「自动刷新」开关（`autoReload`，默认开启）。开启时，处于 LIVE 态收到 `preview/snapshotAdded` 后同样防抖 `180ms` 自动刷新 `<iframe>`；使用 Vite/Next.js 且希望保留页面内交互状态时，用户可在预览顶栏一键关闭，仅影响 LIVE 态，不影响回放刷新。
4. **补齐 `bash` 工具的文件改动录制**：当 `preview_active == true` 且 `bash` 工具执行成功（`!result.is_error`）时，通过执行前/后轻量工作区扫描识别新增、修改、删除的源码文件，正确维护基线（新建文件记为 `baseline_exists = false`；首次被 `bash` 修改的已有文件在体积预算内保留修改前基线），并录制成单条合并步骤广播 `preview/snapshotAdded`。

### 非目标

- 不引入文件系统守护监听线程（如 `notify` / `FSEvents`）；`bash` 改动捕捉限定在 `bash` 工具调用的前后边界，零常驻后台开销。
- 不改变 `preview/*` JSON-RPC 协议形状与 `manifest.json` 既有字段语义（保持完全向后兼容）。
- 不尝试识别目标 dev server 是否内置 HMR（跨源 `<iframe>` 无法探测）；通过默认开启的「自动刷新」开关把控制权交给用户。
- 不改动 `live_preview` 实验开关的默认策略（仍为 `dev` 构建默认关、`release` 构建 fail-closed）。

---

## 3. 设计方案

### 3.1 前端：防抖自动刷新与「自动刷新」开关（`usePreviewState.ts` + `LivePreviewPanel.tsx`）

#### 1. 防抖刷新调度（`scheduleReload`）

- 在 `usePreviewState` 内引入常量 `AUTO_RELOAD_DELAY_MS = 180` 与内部定时器 `reloadTimerRef`。
- `scheduleReload()` 先清除未触发的 `reloadTimerRef`，再延迟 `180ms` 调用 `setReloadNonce((n) => n + 1)`。
  - **为什么需要 180ms 延迟**：工作区文件落盘（或 `checkout` 写回）后，`esbuild` / `tsc` / 静态打包器需要几十毫秒重新产出 bundle；延迟 180ms 可显著降低刷新撞到旧产物或半写产物的概率，同时合并同一轮连续快速落盘的多次通知为一次刷新。
  - **清理时机**：组件卸载或切换 `threadId` 时清除 `reloadTimerRef`，避免把上个会话的延迟刷新串到新会话。
- 触发点：
  1. `runCheckout(step)` 成功返回后，**无条件**调用 `scheduleReload()`（无论 `autoReload` 开或关，且无论 `step` 是历史步号还是 `null` 回到 LIVE）。
  2. `onSnapshotAdded(step)` 收到新节点后，若 `autoReloadRef.current === true` 且当前处于 LIVE 态（`checkoutRef.current === null`），调用 `scheduleReload()`。若当前处于回放态，新快照只追加到时间轴胶囊，不打断用户正在看的历史画面。

#### 2. `autoReload` 状态与 UI 控件

- 在 `PreviewState` 接口新增：
  - `autoReload: boolean`（默认值 `true`）
  - `toggleAutoReload: () => void`
- 按会话持久化到 `sessionStorage`，键名为 `yi-agent.preview.autoReload.<threadId>`（值 `"1"` / `"0"`，缺失时默认 `true`，读写异常静默降级）。切换 `threadId` 时重新读取该会话的偏好。
- 在 `LivePreviewPanel` 顶栏第二行（视口预设与「演示加宽」之间）新增切换按钮：
  - `data-testid="preview-auto-reload"`
  - `aria-pressed={state.autoReload}`
  - 样式与 `preview-demo-width` 保持一致（开启 `bg-raised text-fg`，关闭 `text-fg-subtle hover:text-fg-muted`）。
- i18n 文案（`zh/shell.ts` 与 `en/shell.ts`）：
  - `"app.preview.autoReload"`: `"自动刷新"` / `"Auto reload"`
  - `"app.preview.autoReloadTitle"`: `"文件落盘后自动刷新预览画面（使用自带 HMR 的服务可关闭）"` / `"Automatically reload preview after file changes (turn off for HMR dev servers)"`

### 3.2 前端：修复尾部点击「自动回放」的竞态（`usePreviewState.ts`）

原实现的问题在于 `play()` 并发发出 `void runCheckout(null)`，与 `useEffect([playing])` 里的 `tick` 竞跑 `checkoutRef.current`。

修复方案：

- 新增 `restartFromStartRef = useRef(false)`。
- `play()` 改为纯同步决策，**不再**在 `play()` 里私自调用 `runCheckout(null)`：
  ```ts
  const play = useCallback(() => {
    if (!enabledRef.current || stepsRef.current.length === 0) return;
    if (activeSteps(stepsRef.current).length === 0) return;
    if (nextPlayableStep(stepsRef.current, checkoutRef.current) === null) {
      restartFromStartRef.current = true;
    }
    setPlaying(true);
  }, []);
  ```
- 在 `useEffect([playing, runCheckout])` 的 `tick` 中：
  ```ts
  const current = restartFromStartRef.current ? null : checkoutRef.current;
  restartFromStartRef.current = false;
  const next = nextPlayableStep(stepsRef.current, current);
  ```
  - 当处于尾部（例如第 14/14 步）点「自动回放」时，`tick` 直接计算 `nextPlayableStep(steps, null)` 得到第一个未跳过步号（如第 1 步），直接 `runCheckout(1)`，不再多发一次无意义的 `checkout(null)` RPC，也不存在任何竞态。
  - 当全部步骤均被标记为 `skipped` 时，`activeSteps(steps).length === 0`，`play()` 直接返回，不进入空转的 `playing = true` 状态。
  - 切换会话或 `pause()` 时将 `restartFromStartRef.current = false`。

### 3.3 后端：`bash` 工具文件改动补录快照（`preview_snapshot.rs` + `turn_driver.rs`）

#### 1. 工作区轻量扫描器（`WorkspaceScanner`）

在 `yi-agent-app-server/src/preview_snapshot.rs` 中新增纯只读、无外部依赖的扫描工具：

- **忽略目录名**（精确匹配目录组件名，遇到即剪枝不递归）：
  `.git`, `.yi-agent`, `.worktrees`, `.qa`, `node_modules`, `target`, `dist`, `build`, `out`, `.next`, `.nuxt`, `.svelte-kit`, `.cache`, `.vite`, `.parcel-cache`, `__pycache__`, `.venv`, `venv`, `vendor`
- **忽略文件规则**：
  - 固定跳过 `.DS_Store` 与符号链接（不跳过其它以 `.` 开头的配置文件，避免漏录 `.env` / `.eslintrc` 等）。
  - 跳过符号链接（避免循环与越界逃逸出 `workspace_root`）。
  - 跳过单文件大于 `MAX_TRACKED_FILE_BYTES = 2 * 1024 * 1024`（2 MiB）的二进制大文件。
- **扫描硬上限（防大仓卡顿）**：
  - 单次遍历最多访问 `MAX_SCAN_FILES = 4000` 个普通文件；若超过上限，扫描返回 `ScanOutcome::Truncated`，本次 `bash` 跳过补录并打一条 `tracing::debug!` 日志，绝不阻塞或失败。
- **文件元数据指纹**：
  - `FileStamp { len: u64, modified: Option<SystemTime> }`。
  - 对比 `before` 与 `after` 两张 `BTreeMap<PathBuf, FileStamp>`：
    - **新增文件**：`after` 有、`before` 无 → 归入 `newly_created` 且归入 `changed`。
    - **修改文件**：两边都有但 `len` 或 `modified` 不同 → 归入 `changed`。
    - **删除文件**：`before` 有、`after` 无 → 归入 `changed`（`record_step` 会发现磁盘不存在并记入 `step_absent`）。
- **首次 `bash` 修改已有文件的基线预缓存（受预算约束）**：
  - 仅在 `before` 扫描总文件数 `<= 200` 且单文件 `<= 256 KiB`、累计缓存字节 `<= 8 MiB` 时，把**尚未在 `PreviewSnapshotStore` 中入账**的已有文件内容暂存到内存 `HashMap<PathBuf, Vec<u8>>`（绑定到本次 `bash` 的 `call_id`，`ToolResult` 处理完毕立即释放）。
  - `bash` 执行完成后，若某个原本存在、未入账的文件被修改或删除：
    - 若预缓存命中，直接把修改前的原始字节写入 `baseline/`；
    - 若超出预算未预缓存，则退化为沿用现有 `capture_baseline_locked` 行为（不影响流程、不报错）。
  - 对于 `newly_created`（`before` 中不存在）的文件，**无论是否在预算内**，其基线均精确记为 `baseline_exists = false`（不写入 `baseline/` 文件），确保倒带回更早步骤时该新建文件会被准确删除。

#### 2. `PreviewSnapshotStore` 扩展接口

新增方法（原有 `record_step` 保持签名不变，内部委托给新方法）：

```rust
pub struct BaselineHint {
    /// `None` 表示文件在本次改动前不存在；`Some(bytes)` 表示改动前的原始内容。
    pub pre_content: Option<Vec<u8>>,
}

pub fn record_step_with_hints(
    &self,
    turn_id: Option<String>,
    rel_paths: &[PathBuf],
    hints: &BTreeMap<PathBuf, BaselineHint>,
    summary: String,
) -> anyhow::Result<PreviewStepRecord>
```

语义：
- 对 `rel_paths` 中每个文件，若 `manifest.baseline_exists` 尚未记录该路径：
  - 若 `hints` 中有 `Some(bytes)`：将 `bytes` 原子写入 `baseline/<rel>` 并记 `baseline_exists[wire] = true`。
  - 若 `hints` 中有 `None`：删除可能残留的 `baseline/<rel>` 并记 `baseline_exists[wire] = false`。
  - 若 `hints` 中无条目：走原有 `capture_baseline_locked`（从当前磁盘读取）。
- 已入账的文件（`baseline_exists.contains_key`）一律幂等跳过，绝不覆盖首次基线。
- 其余步骤目录写入、`step_absent` 记录与 `manifest.json` 保存逻辑与 `record_step` 完全一致。

#### 3. `turn_driver.rs` 旁观钩子接线

基于前置卡 `2026-12-14-preview-hook-non-consuming` 引入的只读旁观函数 `observe_preview_event` 扩展：

- 状态结构从 `HashMap<String, PathBuf>` 扩展为 `PreviewPending`（或两个 map）：
  - `write_edit: HashMap<String, PathBuf>`（保留现有 `write`/`edit` 路径）
  - `bash: HashMap<String, BashScanBefore>`（记录 `bash` 调用前的 `BTreeMap<PathBuf, FileStamp>` 与预算内的未入账文件基线预缓存）
- `AgentEvent::ToolCall { id, name, .. }`：
  - `write` / `edit`：保持原逻辑。
  - `bash`：若 `preview_active`，调用 `scan_workspace_before(&workspace_root, &tracked_files)`（经 `tokio::task::spawn_blocking` 或快速同步执行——预算上限 4000 个 stat 通常 < 5ms，为不阻塞 tokio worker 使用 `spawn_blocking`），将结果存入 `preview_pending.bash`。
- `AgentEvent::ToolResult { id, result }`：
  - 先检查 `write_edit.remove(id)`（保持原逻辑）。
  - 再检查 `bash.remove(id)`：
    - 若 `result.is_error` 为真，直接丢弃 `before` 状态返回。
    - 若 `!result.is_error`，扫描 `after` 并计算 `diff(before, after)`；若 `changed` 非空（且过滤掉与 `before` 预缓存内容完全相同的误报文件，例如 `touch` 仅改了 `mtime`）：
      - 构造 `hints`（新增文件 → `BaselineHint { pre_content: None }`；修改/删除且命中预缓存 → `BaselineHint { pre_content: Some(bytes) }`）。
      - 生成简短摘要：单文件用 `更新 <rel>`，多文件用 `更新 <first> 等 N 个文件`。
      - 调用 `store_handle.record_step_with_hints(...)` 并广播 `Notification::PreviewSnapshotAdded`。
- **单次 `bash` 改动文件数保护**：若一次 `bash` 改动超过 `MAX_BASH_STEP_FILES = 64` 个文件（例如用户运行了代码格式化全仓或解压大包），跳过本次自动补录并打 `tracing::debug!` 日志，防止快照目录膨胀。

---

## 4. 边界情况与错误处理

| 场景 | 处理方式 |
|---|---|
| 用户快速拖动回放进度条 | `scheduleReload()` 每次重置 180ms 定时器，只对最后停住的步骤触发一次 iframe 刷新。 |
| 用户切换会话或关闭预览面板 | `useEffect` cleanup 清除 `reloadTimerRef` 并重置 `restartFromStartRef`，不串会话。 |
| 全部步骤都被标记跳过后点播放 | `play()` 检测到 `activeSteps.length === 0` 直接返回，不进入空转。 |
| `bash` 只读命令（`ls`、`grep`、`node tools/check.mjs`） | `diff` 为空，不产生任何快照步骤。 |
| `bash` 执行 `touch` 改了 `mtime` 但内容没变 | 若预缓存命中且字节相同则剔除，不产生空步。 |
| `bash` 处于超大仓库（> 4000 文件） | 扫描触达硬上限立即返回 `Truncated`，静默降级跳过补录，不影响 `write`/`edit` 录制与主流程。 |
| `bash` 执行 `npm install` | `node_modules` 在忽略列表内，不触发误录（若改了 `package-lock.json` 等少量文件则正常记录）。 |
| `bash` 执行失败（非零退出） | `result.is_error == true`，清掉 `pending` 缓存，不录制快照。 |

---

## 5. 测试与验收策略

1. **前端单元测试（`desktop/src/hooks/usePreviewState.test.ts`、`desktop/src/components/LivePreviewPanel.test.tsx`）**
   - `checkout(step)` 与 `checkout(null)` 成功后，经过 180ms（假定时器）`reloadNonce` 递增 1；180ms 内连续两次 `checkout` 合并为 1 次刷新。
   - `autoReload` 默认 `true`：LIVE 态收到 `preview/snapshotAdded` 后 180ms 递增 `reloadNonce`；回放态收到 `preview/snapshotAdded` 不触发刷新。
   - 关闭 `autoReload` 后：LIVE 态收到 `preview/snapshotAdded` 不再递增 `reloadNonce`；但 `checkout(step)` 仍然触发刷新。
   - `autoReload` 按 `threadId` 记忆于 `sessionStorage`。
   - 尾部重放竞态回归：当 `checkoutStep` 已在最后一步（或等于 `lastStep`）且 `preview/checkout` 为异步延迟 Promise 时，调用 `play()` 不会自停，而是直接按序发出第一步 → 第二步的 `preview/checkout` 请求；全部步骤跳过时调用 `play()` 不进入 `playing`。
   - `LivePreviewPanel` 渲染 `preview-auto-reload` 开关按钮，点击触发 `toggleAutoReload` 并正确反映 `aria-pressed`。
2. **后端单元测试（`yi-agent-app-server`）**
   - `preview_snapshot.rs`：
     - `record_step_with_hints` 对新建文件（`pre_content: None`）准确记为 `baseline_exists = false`，倒带/还原正确删除；
     - 对已有未入账文件（`pre_content: Some(old)`）准确保存修改前内容为基线，倒带可还原回 `old`；
     - 对已入账文件不覆盖原始基线。
     - `WorkspaceScanner` 忽略 `node_modules`/`dist`/`.git`/`.qa`、跳过符号链接与 >2MiB 文件、超过文件数上限返回 `Truncated`、准确检出新增/修改/删除三类变更、过滤仅改 `mtime` 内容未变的误报。
   - `server/tests/turn.rs`：
     - 开启 `preview_gate = true`，执行一次通过 `bash` 创建新文件与修改已有文件的工具调用，断言产生 1 条 `preview/snapshotAdded` 且快照基线与回放均正确；执行一次只读 `bash` 命令不产生快照；执行一次失败 `bash` 命令不产生快照。
3. **门禁验证**
   - `cd desktop && npm test` 全绿；
   - `cd yi-agent-rs && cargo fmt --all && just ci` 全绿。
