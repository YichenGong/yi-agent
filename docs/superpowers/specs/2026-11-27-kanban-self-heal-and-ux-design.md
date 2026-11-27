# 看板进程残留清理、受管模式按需自愈与前端体验优化

## 背景与问题

桌面端项目看板长时间展示：

> 看板不可用
> `/var/folders/.../T/plugin-b16a6326f33a64c5.sock: cannot connect to the query socket at /var/folders/.../T/plugin-b16a6326f33a64c5.sock: Connection refused (os error 61)`

根因由三条机制叠加形成（详记于 `docs/bug-list.md`）：

1. **停进程留死 socket**：`Supervisor::stop`（`yi-agent-supervisors/src/supervisor.rs:410`）用 `child.kill()`（`SIGKILL`）强制终止子进程，子进程无法执行退出清理，在 `$TMPDIR/plugin-<hash>.sock` 留下无监听者的陈旧 Unix socket 文件，后续连接报 `os error 61`（`ECONNREFUSED`）。同时 `kanban_rpc.rs:88` 二次拼接了 socket 路径，导致原始错误里路径重复出现两次。
2. **受管模式存在自愈死区**：项目停服后，应用内值守（`resident_watch.rs` → `watch.rs:138`）在受管前端（`embedded == false`）直接返回 `None`；宿主机 `resident_daemon_watchman_enabled` 为 `false`；`kanban/board` 又只是纯只读探测。在用户重新打开会话或重新添加看板前，看板会无限期停留在「不可用」。此外，`kanban/add` 现有的 `wake_project_daemon`（`rpc/kanban.rs:285`）直接调用了内嵌式 `daemon::ensure_running_until`，在受管模式下会绕过 guardian 拉起无监管 daemon。
3. **前端体验粗糙**：无论「正在冷启动」「暂时繁忙」「开关关闭」还是真故障，全部展示成大字报「看板不可用」+ 原始底层路径错误；固定 5 秒 `setInterval` 让冷启动平白多等数秒；看板已经渲染出来后，遇到单次重启或超时会整页闪烁清空；切换项目时也会短暂残留上一项目的卡片。

## 目标与非目标

### 目标

1. 监督器停掉子进程后，清理其声明的 `query_socket`，不再遗留陈旧 socket 文件。
2. 统一策略感知的项目 daemon 拉起入口：受管模式经 guardian 拉起 managed daemon，内嵌模式走现有 `daemon::ensure_running_until`，同时服务 `kanban/add` 与 `kanban/board`。
3. `kanban/board` 在满足严格安全与开关门禁时触发按需自愈，并具备项目级并发去重与指数退避冷却。
4. 保持线协议向后兼容，用细粒度 `reason` 取代单一模糊的 `unavailable`，移除重复路径拼接。
5. 前端实现无感冷启动（自适应 1s/5s 轮询）、抖动不闪屏、切换项目清屏、分层友好文案、可折叠诊断详情与手动「立即重试」。

### 非目标

- 不改动受管模式与内嵌模式的整体架构边界，不在应用内值守循环里跨模式拉起受管 daemon。
- 不扫描或批量清理 `$TMPDIR` 下历史遗留的其它 `plugin-*.sock` 文件（避免误删其它实例/项目的活跃 socket）。
- 不修改 `superpowers-kanban` 二进制本身或 `kanban-ipc` 协议。
- 不改变 `kanban/board` 对读请求的开放性（远端只读客户端仍可读取状态，只是不能触发自愈）。

---

## 详细设计

### 1. 监督器停进程时清理残留 `query_socket`

涉及文件：`yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs`

#### 数据结构变更
在 `RunningChild`（`supervisor.rs:59`）增加缓存字段：

```rust
struct RunningChild {
    child: std::process::Child,
    last_started: Instant,
    backoff: Duration,
    log: ChildLog,
    logged_exit: bool,
    /// 启动该子进程时按清单解析出的查询 socket 路径。
    ///
    /// 必须缓存在这里而不是在 `stop` 时重读清单：`reconcile` 在「清单被删除
    /// (`manifest removed`)」分支调用 `stop` 时，磁盘上的清单已经不存在了。
    query_socket: Option<PathBuf>,
}
```

#### 解析与清理时机
- 在 `spawn_and_track` 构造 `RunningChild` 时，调用 `manifest.query_socket_path(&self.layout.workdir, &self.layout.state_dir(&manifest.name), &self.layout.runtime_dir)`；仅在 `Some(Ok(path))` 时存入 `query_socket`。
- 在 `Supervisor::stop(&mut self, name: &str, reason: &str)` 中，先执行 `child.kill()` 与 `child.wait()` 确认进程退出，再对 `running.query_socket` 执行一次定向清理：
  - 仅当 `std::fs::symlink_metadata(&path)` 存在且 `file_type().is_socket()` 时才执行 `std::fs::remove_file(&path)`（防御误删非 socket 文件）；
  - 忽略 `ErrorKind::NotFound`；其它删除错误只记入 `running.log`，不 panic、不阻断 `stop_all`。
- 覆盖所有停进程路径：`switch off`、`manifest removed`、`supervisor shutting down`（`stop_all`）。

---

### 2. 线协议与错误分类（向后兼容）

涉及文件：`yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`、`yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`

#### 响应格式
保持顶层 `state` 仅为 `"ok" | "unavailable"`（旧版远端前端可无缝消费）。在 `state == "unavailable"` 时新增可选字符串字段 `reason`：

| `reason` | 含义 | 触发自愈？ |
|---|---|---|
| `"starting"` | 项目 daemon / 看板进程正在启动中（刚触发拉起或 `in_flight`） | 否（已在拉起） |
| `"not_running"` | socket 不存在或连接被拒绝，服务未运行（且未触发拉起，如处于冷却、远端只读、未登记等） | 视门禁决定 |
| `"busy"` | socket 可连但读超时（进程在忙或卡顿） | 否 |
| `"disabled"` | 全局开关 `superpowers_kanban` 为关 | 否 |
| `"not_added"` | 项目尚未添加看板（无清单且未记录 `added.json`） | 否 |
| `"error"` | 其它异常（socket 路径非法、清单缺 `query_socket`、传输层失败等） | 否 |

#### 请求参数扩展
`kanban/board` 保持向后兼容，新增可选布尔参数 `retry`（默认 `false`）：
```json
{ "project": "/abs/path", "retry": true }
```
当 `retry: true` 且满足自愈门禁时，允许绕过失败后的指数退避冷却，立即发起一次拉起尝试；但仍受 `in_flight` 防重入约束（已在拉起中则不重复起任务）。

#### 路径重复拼接修复
`query_client::query` 返回的 `QueryError` 已经自带完整的 socket 路径（`query_client.rs:62`）。`kanban_rpc.rs` 不再做 `format!("{}: {error}", socket.display())`，直接使用 `error.to_string()`，消除同一路径出现两次的噪音。

#### 结构化探针结果
在 `kanban_rpc.rs` 中抽取内部结构化函数 `board_outcome_for(workdir, project, timeout) -> BoardOutcome`：
- `Ok(Value)`：返回 `state: "ok", board`
- `Unavailable { reason: UnavailableReason, detail: String }`：复用与 `probe_board` 一致的分类逻辑（`ConnectRefused` / `NotFound` → `NotRunning`，`TimedOut` / `WouldBlock` → `Busy`，其它 → `Error`；清单缺失按 `is_added` 区分 `NotAdded` vs `Error`）。
- 若全局开关 `superpowers_kanban` 为关，优先返回 `Unavailable { reason: Disabled, detail: "superpowers_kanban switch is off" }`，不探测 socket、不触发自愈。

既有 `board_payload_for` 变为薄包装，把 `BoardOutcome` 序列化为 JSON（测试继续可用）。

---

### 3. 策略感知的按需自愈与并发/冷却治理

涉及文件：
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/`（`AppState` 构造点）

#### 3.1 统一策略感知的 `wake_project_daemon`
将 `rpc/kanban.rs` 中的 `wake_project_daemon` 改造为显式接收 `bringup: &BringUpChoice`：

- **`BringUpPolicy::Embedded`**：沿用现有 `yi_agent_supervisors::daemon::ensure_running_until(project, &Deadline::after(DAEMON_WAKE_BUDGET))`（预算 10s）。
- **`BringUpPolicy::Managed`**：
  - 从 `bringup.instance_home` 与 `bringup.expected` 校验前置条件（缺失则直接返回明确错误，绝不静默降级为 embedded）；
  - 构造 `RuntimeScope`（按项目 `runtime_dir = project.join(".yi-agent").join("runtime")` 与 `instance_home`，与 `attach.rs` 使用同一解析函数）；
  - 调用受管 bring-up 入口（`ensure_managed_with_business`，`BringUpIntent::Business`，预算 `MANAGED_START_BUDGET = 30s`），只负责拉起/确认 guardian + managed daemon（daemon 启动后经 `managed_runtime.rs:484` 自动运行 `supervise::serve` 监管看板子进程），不建立会话级业务 attach；
  - 生命周期确认：核查 `guardian.rs:2540-2553`，guardian 仅在有业务客户端释放并 `drained()` 或 `launcher_gone() && no_business_client()` 时退出。因此在 `app-server` 存活期间该 daemon 保持运行，当 `app-server` 退出且无其它客户端时自动退出，不留孤儿进程。

`kanban/add` 与 `kanban/board` 共用这一策略感知入口，一并消除 `kanban/add` 在受管模式下私自拉起 embedded daemon 的隐患。

#### 3.2 `KanbanWakeRegistry`（内存态去重与退避）
在 `AppState` 增加 `kanban_wakes: &'a KanbanWakeRegistry`（设计模式同 `AppState.probes: &ProbeRegistry`，进程内内存态，`Mutex<HashMap<PathBuf, WakeState>>`）：

```rust
struct WakeState {
    in_flight: bool,
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    last_error: Option<String>,
}
```

状态转移：
- **尝试认领（`try_claim(project, force_retry)`）**：
  - 若 `in_flight == true` → 返回 `AlreadyInFlight`（不重复 spawn，RPC 立即回 `reason: "starting"`）；
  - 若 `!force_retry` 且 `cooldown_until > now` → 返回 `CoolingDown { last_error }`（不 spawn，RPC 回 `reason: "not_running"`，detail 附带上次拉起失败原因便于诊断）；
  - 否则置 `in_flight = true`，返回 `Claimed`，由调用方在 `tokio::task::spawn_blocking` 中执行 `wake_project_daemon`；RPC **不等待** 30s 冷启动完成，直接返回 `reason: "starting"`。
- **后台任务结束回调**：
  - 拉起成功 → `in_flight = false`, `consecutive_failures = 0`, `cooldown_until = None`, `last_error = None`；
  - 拉起失败 → `in_flight = false`, `consecutive_failures += 1`, 指数退避 `15s * 2^(n-1)` 封顶 `300s`（15s → 30s → 60s → 120s → 240s → 300s），记录 `last_error`。
- **外部重置**：`kanban/board` 读到 `state: "ok"` 或用户执行 `kanban/add` 时，清除该项目的失败计数与冷却，避免刚修好还要等冷却。

#### 3.3 自愈的 5 项门禁
`kanban/board` 的探测本身仍放进 `tokio::task::spawn_blocking`（避免 3s 同步读超时阻塞主 RPC 循环）。当探测返回 `NotRunning` 时，**仅当以下 5 项全部满足**才调用 `kanban_wakes.try_claim` 触发自愈：

1. `!state.is_remote` 且 `state.client_scope >= Scope::Control`（远端只读客户端不触发进程拉起）；
2. `project` 已在 `state.workspaces` 登记且目录真实存在；
3. `crate::kanban_install::is_added(&project)` 为 `true`；
4. 全局开关 `superpowers_kanban` 为开；
5. 探测结果为 `NotRunning`（`Busy` / `Disabled` / `NotAdded` / `Error` 均不触发）。

---

### 4. 前端用户体验设计

涉及文件：`desktop/src/hooks/useKanbanBoard.ts`、`desktop/src/components/ProjectKanban.tsx`

#### 4.1 轮询机制升级（`useKanbanBoard.ts`）
- **类型扩展**：
  ```ts
  export type KanbanUnavailableReason =
    | "starting"
    | "not_running"
    | "busy"
    | "disabled"
    | "not_added"
    | "error";

  export type KanbanBoardPayload =
    | { state: "unavailable"; reason?: KanbanUnavailableReason; detail: string }
    | { state: "ok"; board: unknown };
  ```
- **链式 `setTimeout` 替代 `setInterval`**：本次 RPC 返回后再预约下一次，消除请求变慢时的并发堆叠。
- **自适应轮询间隔**：
  - 当返回 `reason === "starting"` 时，下次轮询缩短至 **1000ms**（`STARTING_INTERVAL_MS`），让冷启动在 1–2 秒内迅速出图；
  - 其它状态恢复常规 **5000ms**（`intervalMs`）。
- **防抖保底与防跨项目串图**：
  - 维护 `lastOkBoard`（按当前 `project` 绑定）；当 `project` 变化或 `enabled` 变 `false` 时，立即同时清空 `payload` 与 `lastOkBoard`，回到初始加载态，绝不闪旧项目卡片；
  - 记录连续不可用次数 `consecutiveUnavailable`：当已有 `lastOkBoard` 且遇到 `starting` 或单次 `busy`（`consecutiveUnavailable <= 2`）时，保持现有卡片渲染，仅通过 `syncNotice` 向组件提供轻量顶部提示，避免整页闪烁；达到连续阈值或遇到 `disabled` / `not_added` 时切回完整状态视图。
- **手动重试**：暴露 `retryNow()`，立即取消待定定时器并发起一次带 `{ project, retry: true }` 的 `kanban/board` 请求。

#### 4.2 分层文案与交互（`ProjectKanban.tsx`）
- **顶部栏右侧**：保留「N 张卡」，在保底展示旧卡且后台处于 `starting` / `busy` 时，旁注轻量状态文字（如「看板服务重启中…」「正在同步…」）。
- **整页状态分流**：
  - `paused || reason === "disabled"`：「看板已暂停」+ 现有开启指引（与侧栏文案一致）；
  - `payload === null`：「正在读看板…」；
  - `reason === "starting"`：「正在启动看板服务…」+「服务就绪后会自动刷新，通常只需几秒。」（中性提示，不使用「不可用」）；
  - `reason === "busy"`：「看板响应较慢」+「服务正在处理任务，正在自动重试…」；
  - `reason === "not_added"`：「该项目尚未启用看板」；
  - `reason === "not_running"` / `"error"` / 缺省（兼容旧后端）：「看板暂时不可用」+ 简明说明 + **「立即重试」按钮**（点击调用 `retryNow()`，点击期间置灰显示「重试中…」）；
- **诊断信息折叠**：所有不可用态的原始 `payload.detail` 收进 `<details><summary>查看诊断信息</summary>...</details>`，默认折叠，既保持界面干净又不丢失排障线索。

---

## 验收标准与测试计划

### 后端单测（Rust）
1. **`Supervisor::stop` 清残留 socket**：
   - `switch off` 停进程后，缓存的 `query_socket` 文件被删除；
   - `manifest removed`（清单文件已被删除后再 `reconcile`）停进程后，缓存的 `query_socket` 文件仍被准确删除；
   - 若路径对应普通文件而非 socket，拒绝误删。
2. **`kanban_rpc` 错误分类与去重**：
   - 无 socket / `ECONNREFUSED` → `reason: "not_running"`，且 `detail` 中 socket 路径只出现一次；
   - 超时 → `reason: "busy"`；
   - 开关关闭 → `reason: "disabled"`；
   - 未添加 → `reason: "not_added"`。
3. **`KanbanWakeRegistry` 与门禁**：
   - 并发请求仅认领一次，第二次返回 `AlreadyInFlight`；
   - 失败后进入指数退避，普通请求跳过，`force_retry: true` 可绕过冷却但仍受 `in_flight` 保护；
   - 成功后清空失败计数与冷却；
   - 远端/只读客户端、未登记项目、未添加项目、`Busy` 状态均不触发自愈。
4. **策略感知 `wake_project_daemon`**：
   - `Managed` 缺 `instance_home` / `expected` 时返回明确错误，不降级到 embedded。

### 前端单测（Vitest / React Testing Library）
1. **`useKanbanBoard`**：
   - `reason: "starting"` 时以 1000ms 重试，恢复 `ok` 后切回 5000ms；
   - 已有 `ok` 数据时遇到单次 `starting` / `busy` 保留旧卡片并给出 `syncNotice`，不清空板面；
   - 切换 `project` 时立即清空旧卡片；
   - `retryNow()` 发送 `{ project, retry: true }`。
2. **`ProjectKanban`**：
   - `starting` 显示中性启动文案，不出现「看板不可用」；
   - `not_running` / `error` 显示「立即重试」按钮，点击触发 `retry: true`，诊断 `detail` 默认折叠在 `<details>` 内；
   - 兼容不带 `reason` 的旧版 `unavailable` 响应。

### 端到端与回归验证
- Rust 侧：`just ci` 全绿（含 `fmt-check`、`lint`、`test` 等全部门禁）。
- 前端侧：`cd desktop && npm test` 与 `npm run build` 全绿。
- 隔离环境实测：在受管模式下人为停掉 `superpowers-kanban`（模拟 `switch off` 或 kill daemon），打开项目看板，确认 30s 内（通常 1–3s）自动恢复出卡片，且 `$TMPDIR` 下无残留死 socket。
- 同步更新 `docs/bug-list.md` 对应条目为 `[x]` 并补齐代码位置与验收命令。
