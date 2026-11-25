# 会话委派的停止证明缺口：让证明可产生，而不是猜它存在

日期：2026-11-25（v2，v1 的判据已被实测证伪）
状态：设计（待评审）
关联：
[前台 root 生命周期设计](./2026-11-03-foreground-root-lifecycle-design.md)、
[会话永远可委派](./2026-11-22-session-spawn-always-available-design.md)

## 0. v1 判据被证伪（本版的前提）

v1 提出的核心判据是 `HostGone`：宿主进程的 `pid + start_micros` 已不存在，
就认为旧回合的工具进程组也已停止，可以核销。

**这条判据不成立。** 实测（macOS，复刻生产拓扑）：

```
A(host)=13233  B(bash)=13238 pgid=13238  C(background)=13240
before kill  group_members = ['13238', '13240']
after kill A: A alive = False
after kill A: B alive = True  C alive = True
after kill A: group_members = ['13238', '13240']
```

原因在代码里：`shell/bash.rs` 用 `process_group(0)` 让每个 shell 自成进程组
（`pgid == 子进程 pid`），与宿主**刻意隔离**。宿主被 `SIGKILL` / panic 后，
这些组变成孤儿，**继续运行、继续写**。所以"宿主已死"完全不能推出
"工具已停"——而这正是 `joined && tools_stopped` 里 `tools_stopped` 要防的事。

同时，第二个候选证据也不成立：guardian 的 `reclaim-*.json` 里 `stopped: true`
看着像跨进程证明，但 `reclaim_owner` 的 `stopped` 只等于 `failures.is_empty()`，
而 `is_stopped(owner)` 对一个**从未登记过任何进程**的 client 恒为真。交叉核对
本机 16 条未结算行：8 条命中 `stopped: true`，但这 8 个 client 在
`processes.json` 里**零登记进程**——是空证明，不是"组已清空"。

结论：**本机现有 16 条未结算行，用任何现存信号都无法证明其工具组已停。**
它们只能靠一次显式的、留痕的人工判定解封（见 §5）。

## 1. 问题

用户实际遇到（且在持续产生）：

```
delegation rejected spawn request: 1 execution(s) of the previous driver are not
proven stopped; a missing record is not a stop proof (stop_unproven)
```

之后该会话**永久**失去 `spawn_agent`，没有任何路径会自己打开。

### 1.1 现场证据（本机项目库，2026-11-25 22:05）

- `session_host_executions`：`stopped` 259 条，**`starting` 15 → 16 条**，
  `running` / `unknown` 0 条；未结算行的 `evidence_json` 全为 `NULL`。
- 观察窗口 22:01 → 22:05 内从 15 涨到 16，新增那条属于**当时存活的守护进程**
  （`daemon-95421-…`）：泄漏**正在实时产生**。
- `processes.json` 840 条：839 `reclaimed`、1 `running`（守护进程自身），
  且其中**只有 `tui:` 前缀的 frontend**（7 个），**没有任何 `app-server:`**。

最后一条是决定性的：桌面 app-server 的会话**从不把工具进程登记给 guardian**。

## 2. 根因（两段，缺一不可）

### 2.1 闸门：`settle_replaced_driver` 只认 `joined && tools_stopped`

`prepare_session` 换 driver 时调用 `settle_replaced_driver`，把
`phase IN ('starting','running','unknown')` 的行视为未结算；只有当行里
（或 `foreground_stop_evidence` 里）存有一份 `joined && tools_stopped`
的 `StopEvidence` 才退役。

这份证明有两条产生路径，**都会随宿主进程一起消失**：

1. 宿主自报（`record_host_execution_stop`）：回合末异步执行，进程被强杀、
   panic、超时、IPC 应答丢失都会留下"登记了执行但没人补证明"的行。
   失败只有一行 `tracing::warn!`。
2. guardian quiescence：只覆盖**登记过的**进程组。

### 2.2 为什么桌面会话两条路都走不通

`run_app_server` → `server/assembly.rs` 调用
`build_tool_setup_with_controller`，其 `managed` 参数恒为 `None`。
于是桌面会话的工具进程走 `shell/bash.rs` 的 `Local` 分支：
`process_group(0)` 成型、**不登记**、`kill_on_drop(true)` 只在宿主**存活**
时有用。

对比：TUI 走 `run_frontend` → `build_tool_setup_owned(managed = Some(...))`，
工具进程经 `ManagedSpawner` 登记进 guardian，client 消失后 lease 过期 →
`expire_leases` → `reclaim_owner` 真的杀组并留下 `stopped: true` 的记录。
**桌面缺的正是这条链。**

所以根因不是"忘了核销"，而是：**桌面会话的停止证明从设计上就不会被持有。**

## 3. 目标与非目标

### 目标

1. **不再产生不可证明的行**：桌面会话的工具进程必须有跨进程可核验的归属，
   宿主消失后由 guardian 收掉，并留下**非空**的停止证明。
2. 守护进程能接受这类证明核销旧行（`RetirementBasis` 新增一种），判据只看
   第三方观察，不看客户端自报。
3. 收尾失败**可见**，且在下一次 `prepare` 前自动重发一次。
4. 存量 16 条给出**显式、留痕**的解封手段（它们本身无法被证明）。

### 非目标

- **不**用"宿主进程已死"当停止证明（已证伪，见 §0）。
- **不**用"guardian 说 stopped"直接当证明——必须先排除空证明（零登记）。
- 不改 `joined && tools_stopped` 对宿主自报路径的要求。
- 不动 `spawn_agent` 之外的委派语义。
- 不为会话容器新建平行恢复协议（`PrepareApplicationRootRecovery` 仍只服务前台 root）。

## 4. 设计

### 4.1 让桌面工具进程进入 guardian 管理（根因修复）

**先排除两条走不通的路（已核实）：**

- 复用桌面壳的租约：`LeaseTable::admits` 要求 `lease.mode == LeaseMode::Business`
  （`leases.rs:356`），而 `mode_for(ClientKind::App)` 是 `LeaseOnly`
  （`frontend_lease.rs:275`），注释写明"外壳不跑任务"。所以外壳的凭据
  **永远**打不开托管通道。
- 复用 root 的 `managed_root_authorization()`：桌面会话根本没有这个值——
  `run_app_server` 走 `build_tool_setup_with_controller`（`managed = None`），
  `SessionIdentity` 是 `Embedded`，因此 `host_run_id` 是 `host-<uuid>`。

**采用的做法：给 app-server 自己一张业务租约。**

1. `ClientKind` 新增 `AppServer` 变体；`mode_for(AppServer) = Business`。
   这不是把外壳改成业务客户端——外壳仍然是 `LeaseOnly` 观察者，新增的是
   **真正跑任务的那个进程**。
2. app-server 启动时用 `FrontendLeaseHandle::register_required(runtime_dir,
   ClientKind::AppServer, new_client_run_id("app-server"))` 注册，并启动心跳。
3. 用该租约的 `managed_owner()` 拿到 `(policy, spawner)`，经
   `build_tool_setup_owned` 接进工具集；`ManagedProcessPolicy::Frontend` 的
   `client_run_id` 就是这张租约的 id。

**为什么不会变成"窗口关了还在续签"**：app-server 的生命周期本来就绑定桌面壳。
`scoped.rs` 里 stdio EOF 会让主循环 `break`，`serve` 返回后整个进程退出
（合并模式下还显式 abort 前端与中继任务）；桌面 `kill_sidecar` / `kill_all_slots`
另有一道显式回收。租约随进程消失而停止续签，guardian 到期回收。

效果：桌面会话的 shell / process 子进程与 TUI 同源，全部登记进
`processes.json`；宿主被强杀后 guardian 的 lease 过期回收会**真的** `killpg`，
并写下非空的 `stopped: true, failures: []`。

> 这一步同时修掉一个现有泄漏：今天桌面宿主崩溃后，它的工具组是没人收的孤儿。

### 4.2 核销判据：只接受非空的 guardian 证明

`RetirementBasis` 增加一种，与既有 `Stopped(StopEvidence)` **并列**：

```
GuardianReclaimed {
    client_run_id: String,
    operation: String,        // reclaim-<generation>-<seq>
    consulted_at_micros: u64, // 读取时刻，便于审计
}
```

成立条件（全部满足，缺一不可）：

1. `reclaim-*.json` 里该 `client_run_id` 的 `result.stopped == true`
   且 `result.failures` 为空；
2. 该 client 在**本次回收所在的那个 generation** 下确实登记过至少一个进程
   （`processes.json` 中 `owner.frontend == client_run_id` 且
   `generation == <该 reclaim 文件的 generation>`）；
3. 未结算行的 **`tool_owner_run_id` == `client_run_id`**；
4. 该行 `generation != self.generation`（当前进程的行永不动）。

第 3 条需要新事实：行的 `owner_run_id` 是**会话身份**（桌面端为
`host-<uuid>`），与工具归属者不是同一个 id。因此 schema 20 增加
`session_host_executions.tool_owner_run_id TEXT`，由宿主在
`SessionHostControlRequest::Register` 时一并上报——宿主手里就有
`ManagedProcessPolicy::client_run_id()`，不是新造的推断。

**为什么这次是安全的（与 §0 的 HostGone 不同）**：`reclaim_owner` 只有在
lease 过期或显式 release 后才运行，而它此前已 `close_client_admission`，
所以该 client 不会再登记新进程；`stopped: true` 意味着
`owner_is_stopped` 确认它名下**每一个非 Reclaimed 记录**的组都已清空。

但**"该 client 在那次回收里登记过进程"不能只看 `processes.json` 的总数**：
这个 journal 是单一文件，实测含 **112 个 generation** 的记录，`owner_is_stopped`
也只是对"owner 相等且未 Reclaimed"的记录做判断。因此必须把"有登记"限定在
**该 reclaim 文件自己声明的 generation**。否则一个历史上同名、早已回收的 client
会让一次空回收被误判为非空。这条约束进验收（R12）。

**残余风险（明确接受）**：心跳线程死掉但进程仍活着的宿主，会在回收后被认为是
已停。这与今天已上线的 guardian quiescence 路径是同一个窗口，本设计不扩大它。

任一不满足：保持阻断，返回 `StopUnproven`，**不降级为放行**。

读取位置放在 store 层不易（依赖方向：store 不依赖 supervisors），因此
解析与判定放在 `yi-agent` crate 的启动路径，把结果作为
`Vec<RetiredExecution>` 交给 store 的核销入口。store 只接收结构化结果，
不自己读文件。

### 4.3 核销时机：启动时 + 独占锁下

插入点：`Daemon::start_with_factory*` 中 `InstanceLock::acquire` 成功之后、
`RuntimeCoordinator::open_*` 之前，与既有启动清扫并列。此刻持有
`runtime.lock` 排他 `flock`，"这个库只有我在服务"是可证明的。

不在 `prepare` 热路径里做：那里没有"无其他守护进程"的证明，且每回合都要付成本。

### 4.4 收尾失败可见 + 自动重试一次

- `record_stopped` 失败时把该 root 记入**进程内**待重试集合；下一次
  `prepare` 前重发一次（`record_session_host_stop` 的条件更新对已 `stopped`
  行无副作用，幂等）。
- 重试仍失败时，`spawn_agent` 的错误文案要带上"上一轮停止未上报，可能阻塞委派"。
- `thread/delegationStatus/updated` 通知已存在但桌面零消费（已核实），
  本设计只要求桌面在 `ready: false` 时给一条可见提示；完整 UI 不在范围内。

## 5. 存量 16 条：显式解封，不做自动推断

§0 已证明这 16 条所属的工具组**没有**任何现存记录可用于证明（既无登记、
也无回收记录，且不能靠宿主死亡推断）。因此**不可能**安全地自动核销。

提供一次性命令（留痕优先）：

```
yi-agent runtime retire-execution --root <task_id> --reason "<text>"
```

行为：

1. 打印该执行的全部事实（generation / turn_id / owner_run_id / 有无登记进程）；
2. 若发现已登记进程组仍存活，**拒绝**并列出 pgid；
3. 否则写入一条 `StopEvidence`，`source` 用新变体 `Operator`，
   `joined` / `tools_stopped` 按实际观察填，`evidence_id` 带 reason 与时间戳；
4. 审计日志一行：谁、何时、因为什么退役了哪个执行。

这条命令不进入任何自动路径，必须人执行。

## 6. 安全边界（逐条重述）

- 不再存在"宿主死了就放行"的推断。
- guardian 证明必须**非空**（该 client 至少登记过一个进程），排掉 `stopped: true` 的空证明。
- 当前 generation 的行永不被自动核销。
- 无 owner / 无登记 / 回收记录缺失 → 保持阻断（与今天一致，不更松）。
- 现有 `may_replace_driver(joined, tools_stopped)` 语义不变。
- 不新增 `SessionFailureCode`；`StopUnproven` 的既有错误码不变。

## 6.1 与 plugin 系统无关（已核实）

这条缺口不经过 plugin 系统的任何一层，改它也不该动 plugin：

- `yi-agent-plugins` 的 Cargo 说明写明"刻意不依赖 store / app-server / Tauri / 看板"，
  实际依赖只有 serde / thiserror / ed25519 / tar / libc 一类基础库。
- 该 crate 里 `grep session_delegation|StopEvidence|SessionHostControl|delegationStatus`
  零命中；没有工具注册或调用拦截的介入点（唯一的 `spawn` 是注释里描述 flock 的子进程）。
- 交叉引用也是零：`yi-agent-store` 的 `runtime/session_delegation.rs`、
  `repository/session_container.rs`，以及 `yi-agent-supervisors` 的
  `lifecycle/guardian.rs`、`lifecycle/reclaim.rs`，都不出现 `plugins::`。

依赖方向是 plugin → 被宿主使用，而本缺口所在的链路是
`host → subagent → store`（+ `supervisors` 的 guardian 证明），两者只在
`yi-agent`（二进制装配层）汇合，但没有任何调用关系。因此本设计的两个阶段
（托管改造、存量解封）都不需要 plugin 参与，也不会改变 plugin 的契约。

## 7. 验收矩阵

前缀 `session_stop_reconcile`。

| 编号 | 可验证结果 | 层级 |
|---|---|---|
| R1 | 老 generation + owner 有真实登记进程 + `stopped:true` → 启动 sweep 后该行 `stopped`，evidence 为 `GuardianReclaimed` | store/IPC |
| R2 | 老 generation + `stopped:true` 但该 client **零登记进程** → **不核销**，`prepare` 仍 `StopUnproven`（专打 §0 的空证明） | store/IPC |
| R3 | `stopped:false` 或 `failures` 非空 → 不核销 | store/IPC |
| R4 | 当前 generation 的行 → 任何回收记录都不核销 | store/IPC |
| R5 | 桌面会话的工具子进程出现在 `processes.json`，`owner.frontend == root.client_run_id` | integration |
| R6 | 桌面宿主被 `SIGKILL` → guardian 回收后该组 `ps -g` 为空（杀得掉），且写出非空证明 | integration |
| R7 | 收尾失败后，下一次 `prepare` 前重发一次 `record_stopped`；成功则不阻断 | subagent |
| R8 | 重试仍失败 → 错误文案含"上一轮停止未上报" | subagent |
| R9 | `retire-execution` 遇到仍存活的登记组 → 拒绝并列出 pgid | cli |
| R10 | `retire-execution` 成功 → 行变 `stopped`，evidence 为 `Operator`，审计日志含 reason | cli |
| R11 | 老库升级后既有行 `tool_owner_run_id` 为 NULL → 无法匹配任何非空证明，行为与今天一致（仍阻断） | store |
| R12 | 同名 client 在**别的 generation** 有登记、本次回收 generation 无登记 → 判为空证明，不核销 | store/IPC |
| R13 | schema 20 迁移后既有行 `tool_owner_run_id` 全为 NULL，无障碍启动 | store |

## 8. 迁移与兼容

- §4.1 只改装配路径，不改表结构；无需 schema 迁移。
- 若 §4.1 需要新列（记录 client 归属），再单独评估迁移；当前设计
  `session_containers.owner_run_id` 已可用。
- §5 新增 CLI 子命令，不改变既有命令行为。

## 9. 已知限制

- 存量 16 条只能人工解封（§5），因为它们的证明从未被持有。
- §4.1 的可行性依赖 guardian 允许无 lease 的 client 持有进程归属；
  若不允许，需退回复用 shell `client_run_id`，回收时机变为"窗口关闭"，
  需要单独确认可接受性。
- 刻意 `setsid` 的后台作业（`nohup … &`）按既有语义不属于"本回合工具组"，
  本设计不改变这一点。
