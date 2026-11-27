# 看板进程残留清理、受管模式按需自愈与前端体验优化 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 彻底消除看板进程被停掉后残留死 socket 导致的 `os error 61` 长期不可用问题，打通受管/内嵌双模式下的项目看板按需自愈，并全面升级前端轮询与状态反馈体验。

**Architecture:** 四块独立且解耦的改动按自底向上顺序协同落地：(1) `yi-agent-supervisors` 在 `RunningChild` 缓存已解析 `query_socket` 并在 `Supervisor::stop` 后定向删除；(2) `yi-agent-app-server` 的 `kanban_rpc` 输出向后兼容的 `reason` 分类并消除重复路径拼接；(3) `rpc/kanban` 引入内存态 `KanbanWakeRegistry`（去重 + 指数退避）与策略感知的 `wake_project_daemon`（受管走 `ensure_managed`、内嵌走 `daemon::ensure_running_until`），同时服务 `kanban/add` 与 `kanban/board`；(4) `desktop` 前端升级链式自适应轮询、抖动保底防闪屏、切换项目清屏、分层中文提示与折叠诊断详情 + 「立即重试」。

**Tech Stack:** Rust (`yi-agent-supervisors`, `yi-agent-app-server`, `yi-agent-subagent`, `yi-agent-lifecycle`, `tokio`), TypeScript / React / Vitest (`desktop`).

## Global Constraints

- 所有代码改动必须在 worktree `.worktrees/fix-kanban-self-heal-ux`（分支 `fix/kanban-self-heal-ux`）中完成，严禁在 `main` 上修改。
- 线协议必须向后兼容：`kanban/board` 顶层 `state` 保持 `"ok" | "unavailable"`，仅新增可选字段 `reason` 与可选请求参数 `retry`。
- `Supervisor::stop` 只能定向删除 `RunningChild` 缓存的单个 `query_socket`（且必须 `is_socket()`），绝不扫描 `$TMPDIR`。
- 受管模式缺失 `instance_home` / `expected` 时必须返回明确错误，严禁静默降级为 embedded。
- 每次提交前须在 `yi-agent-rs/` 下执行 `cargo fmt --all`，最终合入前须保证 `just ci` 与 `desktop` 测试/构建全绿。
- 不在 commit message 中写 `Co-Authored-By`。

---

### Task 1: `Supervisor::stop` 缓存并清理残留 `query_socket`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs:59-80,345-425`

**Interfaces:**
- Consumes: `SupervisorManifest::query_socket_path(&workdir, &state_dir, &runtime_dir) -> Option<Result<PathBuf, _>>`
- Produces: `Supervisor::stop` 在 `child.kill() + child.wait()` 后定向清理 `RunningChild.query_socket`（仅当 `file_type().is_socket()`）。

- [ ] **Step 1: 在 `supervisor.rs` 的 `#[cfg(test)] mod tests` 中编写三条失败单测**

覆盖：
1. `stop_removes_cached_query_socket_on_switch_off`：起一个创建 unix socket 的子进程（如 `python3` 或测试内直接 bind `UnixListener` 到清单声明的 socket 路径并 drop listener 留死文件，再由 supervisor 启动长驻 `/bin/sh -c "sleep 60"`），`stop` 后断言 socket 文件已被删除；
2. `stop_removes_cached_query_socket_when_manifest_removed`：启动子进程并在对应路径建好 socket 文件后，删除磁盘上的清单文件再调 `reconcile()`，断言子进程被停且 socket 文件被删；
3. `stop_does_not_remove_regular_file_at_query_socket_path`：在 `query_socket` 路径放一个普通文件，停进程后断言该普通文件未被删除。

- [ ] **Step 2: 运行单测确认当前失败**

Run: `cd .worktrees/fix-kanban-self-heal-ux/yi-agent-rs && cargo test -p yi-agent-supervisors --lib supervisor::tests::stop_removes`
Expected: FAIL（`RunningChild` 尚未缓存并删除 socket）。

- [ ] **Step 3: 实现 `RunningChild.query_socket` 缓存与 `stop` 定向清理**

在 `RunningChild` 增加 `query_socket: Option<PathBuf>`；在 `spawn_and_track` 中用 `manifest.query_socket_path(...)` 计算并缓存（仅 `Some(Ok(path))`）；在 `stop` 里 `child.kill(); child.wait();` 之后检查 `std::fs::symlink_metadata(&path)`，在 `#[cfg(unix)]` 下通过 `std::os::unix::fs::FileTypeExt::is_socket` 确认是 socket 文件后再 `std::fs::remove_file(&path)`，忽略 `NotFound`，其余错误写入 `running.log`。

- [ ] **Step 4: 运行 `yi-agent-supervisors` 单元测试并格式化**

Run: `cd .worktrees/fix-kanban-self-heal-ux/yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-supervisors --lib supervisor::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd .worktrees/fix-kanban-self-heal-ux && git add yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs && git commit -m "fix(supervisors): 停进程后定向清理缓存的 query_socket"
```

---

### Task 2: `kanban_rpc` 结构化错误分类（`reason`）与去除路径重复拼接

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs:31-140`

**Interfaces:**
- Consumes: `yi_agent_supervisors::query_client::{query, QueryError}`、`crate::kanban_install::is_added`、`yi_agent_flags::store`
- Produces:
  - `pub(crate) enum UnavailableReason { Starting, NotRunning, Busy, Disabled, NotAdded, Error }` 及其 `as_str(&self) -> &'static str`
  - `pub(crate) enum BoardOutcome { Ok(Value), Unavailable { reason: UnavailableReason, detail: String } }`
  - `pub(crate) fn board_outcome_for(workdir: &Path, project: Option<&Path>, switch_on: bool, timeout: Duration) -> BoardOutcome`
  - `pub(crate) fn unavailable_payload(reason: UnavailableReason, detail: impl Into<String>) -> Value`
  - `pub(crate) fn board_payload_for(workdir: &Path, project: Option<&Path>, timeout: Duration) -> Value`（保持签名不变，返回带 `reason` 的 JSON）

- [ ] **Step 1: 在 `kanban_rpc.rs` 测试模块中编写失败单测**

覆盖：
1. `board_outcome_classifies_connect_error_as_not_running_without_duplicate_path`：存在清单但无 listener（含死 socket 文件）→ `UnavailableReason::NotRunning`，且 `detail.matches(socket_str).count() == 1`；
2. `board_outcome_classifies_timeout_as_busy`：listener accept 但不回包，短超时 → `UnavailableReason::Busy`；
3. `board_outcome_returns_disabled_when_switch_off`：`switch_on = false` → `UnavailableReason::Disabled`（不连 socket）；
4. `board_outcome_returns_not_added_when_manifest_missing_and_not_added`：空项目目录 → `UnavailableReason::NotAdded`。

- [ ] **Step 2: 运行单测确认当前失败**

Run: `cd .worktrees/fix-kanban-self-heal-ux/yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban_rpc::tests::board_outcome`
Expected: FAIL

- [ ] **Step 3: 实现 `UnavailableReason`、`BoardOutcome`、`board_outcome_for`、`unavailable_payload` 并更新 `board_payload_for`**

- `QueryError::Connect { .. }` → `UnavailableReason::NotRunning`
- `QueryError::Io { source, .. }` 且 `source.kind() == TimedOut | WouldBlock` → `UnavailableReason::Busy`
- 其它 `QueryError` → `UnavailableReason::Error`
- 清单不存在时，若 `!crate::kanban_install::is_added(root)` → `NotAdded`，否则 → `Error`
- `detail` 直接使用 `error.to_string()`，不再拼接 `format!("{}: {error}", socket.display())`。
- 同步清理 `probe_board` 里 `Busy` 的重复路径拼接。

- [ ] **Step 4: 运行 `kanban_rpc` 全量单测并格式化**

Run: `cd .worktrees/fix-kanban-self-heal-ux/yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-app-server --lib kanban_rpc::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd .worktrees/fix-kanban-self-heal-ux && git add yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs && git commit -m "fix(app-server): 看板探测补充 reason 分类并去除路径重复拼接"
```

---

### Task 3: `KanbanWakeRegistry`、策略感知 `wake_project_daemon` 与 `kanban/board` 按需自愈

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_wake.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`（注册 `mod kanban_wake;`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`（`AppState` 新增 `pub(crate) kanban_wakes: &'a crate::kanban_wake::KanbanWakeRegistry`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`、`yi-agent-rs/crates/yi-agent-app-server/src/server/tests/process.rs`（及任何构造 `AppState` 的位置）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`

**Interfaces:**
- Consumes: Task 2 的 `BoardOutcome` / `UnavailableReason` / `board_outcome_for` / `unavailable_payload`；`yi_agent_subagent::binding::BringUpChoice`；`yi_agent_supervisors::lifecycle::bringup::{BringUpIntent, BringUpResult, ensure_managed, scope_for_existing}`；`yi_agent_supervisors::daemon::ensure_running_until`
- Produces:
  - `KanbanWakeRegistry::{new, try_claim, finish_ok, finish_err, reset}` 及 `ClaimOutcome::{Claimed, AlreadyInFlight, CoolingDown { last_error }}`
  - `wake_project_daemon_with_policy(bringup: &BringUpChoice, project: &Path, budget: Duration) -> Result<bool, String>`
  - `kanban/board` 支持可选参数 `retry: bool`、异步 `spawn_blocking` 探测与 5 项门禁自愈；`kanban/add` 同步切到策略感知拉起并在成功安装时 `kanban_wakes.reset(project)`。

- [ ] **Step 1: 编写 `kanban_wake.rs` 单元测试与 `rpc/kanban.rs` 门禁/策略单测**

覆盖：
1. `KanbanWakeRegistry`：首次 `Claimed` → 并发二次 `AlreadyInFlight`；`finish_err` 后进入 15s→30s→60s…→300s 退避，普通请求 `CoolingDown`，`force_retry = true` 绕过冷却返回 `Claimed`（但 `in_flight` 仍返回 `AlreadyInFlight`）；`finish_ok` / `reset` 清除失败计数与冷却。
2. `wake_project_daemon_with_policy`：`BringUpPolicy::Managed` 缺 `instance_home` 或 `expected` 时返回 `Err`，不降级到 embedded。
3. `should_auto_wake` 门禁纯函数：逐条验证远端、低权限 `Observe`、未登记项目、未添加看板、开关关、`Busy` 状态均返回 `false`，全部满足返回 `true`。

- [ ] **Step 2: 运行单测确认编译/断言失败**

Run: `cd .worktrees/fix-kanban-self-heal-ux/yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban_wake::`
Expected: FAIL

- [ ] **Step 3: 实现 `kanban_wake.rs`、接入 `AppState`、改造 `rpc/kanban.rs`**

关键实现细节：
- `KanbanWakeRegistry` 内部支持可注入 `now: Instant` 的 `_at` 方法以便单测确定性验证退避窗口，无需 `sleep`。
- `wake_project_daemon_with_policy`：
  - `Embedded` → `yi_agent_supervisors::daemon::ensure_running_until(project, &Deadline::after(budget))`
  - `Managed` → 校验 `bringup.instance_home` 和 `bringup.expected`，构造 `runtime_dir = project.join(".yi-agent").join("runtime")`，调用 `scope_for_existing(&runtime_dir, project, instance_home)` + `ensure_managed(&scope, expected, BringUpIntent::Business, Deadline::after(budget))`（预算 `MANAGED_START_BUDGET = 30s`），`Connected` 返回 `Ok(true)`，其它返回明确 `Err(...)`。
- `kanban/board` handler：
  1. 解析 `project` 与 `retry: bool`（默认 `false`）；
  2. 先把 `board_outcome_for(workdir, project, switch_on, BOARD_TIMEOUT)` 放入 `tokio::task::spawn_blocking` 执行；
  3. 若结果为 `BoardOutcome::Ok(board)`：若存在 `project`，调 `state.kanban_wakes.reset(&project)`，返回 `state: "ok", board`；
  4. 若为 `BoardOutcome::Unavailable { reason: UnavailableReason::NotRunning, detail }` 且满足 5 项门禁（`!state.is_remote`、`state.client_scope >= Scope::Control`、`workspaces.list()` 包含且目录存在、`kanban_install::is_added(&project)`、`switch_on`）：
     - 调 `state.kanban_wakes.try_claim(&project, retry)`：
       - `Claimed` → `spawn_blocking` 执行 `wake_project_daemon_with_policy(&bringup, &project, budget)`，完成后调用 `wakes.finish_ok` / `wakes.finish_err`，RPC 立即返回 `unavailable_payload(UnavailableReason::Starting, detail)`；
       - `AlreadyInFlight` → 立即返回 `unavailable_payload(UnavailableReason::Starting, detail)`；
       - `CoolingDown { last_error }` → 返回 `unavailable_payload(UnavailableReason::NotRunning, ...)`（detail 保留诊断信息）。
  5. 其它 `Unavailable` 原样返回 `unavailable_payload(reason, detail)`。
- `kanban/add` 同步切到 `wake_project_daemon_with_policy` 并在装配成功后调用 `state.kanban_wakes.reset(Path::new(project))`。

- [ ] **Step 4: 运行 `yi-agent-app-server` 相关测试并格式化**

Run: `cd .worktrees/fix-kanban-self-heal-ux/yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-app-server --lib kanban`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd .worktrees/fix-kanban-self-heal-ux && git add yi-agent-rs/crates/yi-agent-app-server/src/ && git commit -m "feat(app-server): 统一策略感知看板拉起并增加按需自愈与退避治理"
```

---

### Task 4: 前端自适应轮询、防闪屏与分层体验升级

**Files:**
- Modify: `desktop/src/hooks/useKanbanBoard.ts`
- Modify: `desktop/src/hooks/useKanbanBoard.test.tsx`
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Consumes: 后端 `kanban/board` 响应 `{ state: "ok", board } | { state: "unavailable", reason?: KanbanUnavailableReason, detail: string }` 及可选参数 `{ project, retry?: boolean }`
- Produces:
  - `useKanbanBoard` 返回 `{ payload, displayBoard, syncNotice, retrying, retryNow }`
  - `ProjectKanban` 渲染分层友好提示、保底旧卡片顶部轻量提示、折叠诊断详情与「立即重试」按钮

- [ ] **Step 1: 在 `useKanbanBoard.test.tsx` 与 `ProjectKanban.test.tsx` 中补充失败用例**

覆盖：
- `useKanbanBoard`：
  1. `reason: "starting"` 时 1000ms 后再次轮询，恢复 `ok` 后切回 `intervalMs`；
  2. 已有 `ok` 板面时遇到单次 `starting` / `busy`：`displayBoard` 保持旧板面不清空，`syncNotice` 给出对应提示；连续超过 2 次不可用或收到 `disabled` 时退出保底态；
  3. 切换 `project` 时立即清空 `payload` 与 `displayBoard`；
  4. `retryNow()` 发送 `kanban/board` 带 `{ project, retry: true }`。
- `ProjectKanban`：
  1. `reason: "starting"` 展示「正在启动看板服务…」，不显示「看板不可用」；
  2. `reason: "busy"` 展示「看板响应较慢」；
  3. `reason: "disabled"` 展示「看板已暂停」；
  4. `reason: "not_running"` / `"error"` / 缺省 `reason` 展示「看板暂时不可用」+「立即重试」按钮（点击触发 `{ project, retry: true }`）+ 折叠在 `<details>` 里的 `detail`；
  5. 已有卡片时遇到单次 `starting` / `busy` 卡片不消失且顶部出现轻量提示。

- [ ] **Step 2: 运行 Vitest 确认新用例失败**

Run: `cd .worktrees/fix-kanban-self-heal-ux/desktop && npx vitest run src/hooks/useKanbanBoard.test.tsx src/components/ProjectKanban.test.tsx`
Expected: FAIL

- [ ] **Step 3: 实现 `useKanbanBoard.ts` 与 `ProjectKanban.tsx`**

按设计文档第 4 节实现：
- 链式 `setTimeout` + `STARTING_INTERVAL_MS = 1000` / `DEFAULT_INTERVAL_MS = 5000`
- `lastOkBoard` + `consecutiveUnavailable` 保底防闪烁（`<= 2` 次 `starting`/`busy` 保留旧卡片）
- `project` 变化或 `enabled === false` 立即重置状态
- `retryNow()` 立即触发带 `retry: true` 的请求并管理 `retrying` 状态
- `ProjectKanban` 按 `reason` 分流文案，原始 `detail` 放进 `<details><summary>查看诊断信息</summary>...</details>`

- [ ] **Step 4: 运行前端测试与构建**

Run: `cd .worktrees/fix-kanban-self-heal-ux/desktop && npx vitest run src/hooks/useKanbanBoard.test.tsx src/components/ProjectKanban.test.tsx src/App.test.tsx && npm run build`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd .worktrees/fix-kanban-self-heal-ux && git add desktop/src/hooks/useKanbanBoard.ts desktop/src/hooks/useKanbanBoard.test.tsx desktop/src/components/ProjectKanban.tsx desktop/src/components/ProjectKanban.test.tsx && git commit -m "feat(desktop): 优化看板冷启动轮询、防闪屏与分层状态提示"
```

---

### Task 5: 端到端验证、文档回填与全量门禁

**Files:**
- Modify: `docs/bug-list.md`

- [ ] **Step 1: 更新 `docs/bug-list.md` 对应条目为 `[x]` 并补齐代码位置与验证命令**
- [ ] **Step 2: 在 worktree 运行后端全量门禁 `just ci` 与前端 `npm test`**
- [ ] **Step 3: 提交文档更新并准备合入 `main`（合并后在 `main` 上复跑 `just ci`）**
