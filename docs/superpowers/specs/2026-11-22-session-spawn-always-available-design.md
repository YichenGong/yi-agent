# 会话永远可委派：工具常驻与调用时自愈

日期：2026-11-22
状态：设计（待评审）
关联：[会话级 subagent 能力设计](./2026-11-05-session-subagent-capability-design.md)

## 1. 问题

用户报告的最终形态是两句要求：

1. 会话不应因为历史执行 stall 而永远失去 subagent；
2. `spawn_agent` 应该一直在会话的工具里。

前一轮工作已经完成角色分离（`SessionContainer` 与 `Execution` 分流），spawn、prepare、
写准入、mailbox、watchdog 都改成按角色判定。但仍有三处缺口：

- **激活路径还在读历史状态。** 会话容器的 activation 只接受 `queued -> running` 或
  `running` / `paused`；历史 `stalled`、`completed`、`failed`、`recovery_required`、
  `cancelled`、`timed_out` 直接报错。TUI 因此丢弃当前 prompt，headless 直接让整个
  run 失败。项目库 `./.yi-agent/runtime/runtime.sqlite` 里 `closed = 0` 的容器中，
  `stalled` 有 143 条、`recovery_required` 108 条、`cancelled` 198 条——这些会话
  事实上都被永久禁用了委派，不只是“stall 的那一批”。
- **委派工具由“本回合准备是否成功”决定存在与否。** 准备失败时五个工具被整体移除，
  于是一次瞬时故障（daemon 重启、身份换代、激活失败）升级为整场会话没有 subagent，
  模型连“为什么不能派”都看不到。
- **`unconfirmed_turn` 是一个永不清除的进程级闸门。** 某回合本地关闭后 daemon 没确认，
  该 turn id 会被记住，此后 `prepare_turn` 对**所有**后续回合直接 `NotReady`
  （`delegation.rs:287`），只有在 `finish_turn` 成功时才会归零。这条与 activation
  的历史状态无关，改 activation 治不到，但表现完全一样：会话再也派不出去。

第二条与第三条是本次要修的主线：**工具常驻 + 调用时自愈**。第一条是它的前提，
因为“调用时自愈”若仍被 activation 的历史门禁挡住，自愈也会失败。

## 2. 设计原则

**会话是容器，任务是执行；历史是证据，不是门禁。**

在这个原则下新增两条：

- **能力常驻，授权即时判定。** 会话的工具集不表达“能不能派”，只表达“这个会话可以派”。
  能不能派由调用那一刻的授权事实决定。
- **失败要可见且可操作。** 委派不可用时，模型和一个真实的人都能读到结构化原因、
  下一步动作，以及“本轮不要再试”这类明确指示。

## 3. 设计

### 3.1 工具常驻

会话（application root 会话：desktop/app-server、TUI、headless `run`）的工具集
在**每一个回合都包含**五个委派工具，且不因运行时状态被移除：

```
spawn_agent, send_message, wait_agent, inspect_agent, cancel_agent
```

与今天的差别只有一处：**准备失败时不再把工具删掉。**

今天三端（app-server `turn_driver.rs`、TUI 与 headless 同属 `main.rs` 的两个回合循环）
都是同一个形状：克隆注册表 → `install_turn_tools` 先 `remove` 五个名字 →
**准备成功才**重新注册。失败时注册表里就没有委派工具，模型连“为什么不能派”都看不到。

改为：**`remove` 照旧，但 `remove` 之后无条件重新注册。** 具体是：

1. 装配期（attach 时）注册的五个实例是**会话级**的“未绑定回合”形态：
   `register_attached_root_tools*` → `DaemonApplicationSpawnAgentTool` 等，持有
   root/controller/thread_id/caller，但**不带 turn**。TUI 的 `build_tui_root_tools`
   就在这一步装它们。它们今天之所以没成为漏洞，是因为第一个回合的 `remove` 把它们摘掉了；
   一旦准备失败本身不再摘工具，把这类“无 turn 也能调”的实例留在注册表里就会直接踩到
   `admit_session_write` 的 `SessionIdentityRequired`。所以下面的规则必须成对出现。
2. 每个回合：`registry.clone()` → `install_turn_tools` 先 `remove` 五个名字
   （这一步必须保留：clone 来的旧实例绑的是上一回合的 slot，留着就是跨回合泄漏），
   然后**无论 `PreparedTurn` 是 `Ready` 还是 `NotReady`**，都注册五个绑定到
   “本回合新建 slot”的实例。
3. `NotReady` 只是让这个 slot 初始为“空 + 已知失败原因”，工具照样在列表里，
   调用时返回结构化原因。

这样修的关键是：**工具的“在不在”与“本回合准备成不成功”彻底解耦，而“工具绑哪个回合”
仍然由每回合的新实例决定。** 现有的 `remove → 条件注册` 只需把“条件”去掉；
不需要把工具改成跨回合共享的可变句柄——那样做会引入新的泄漏面（见 3.2）。

“无条件”有一个前提：**本会话存在委派驱动**。三端里驱动本身是 `Option`
（app-server 的 `delegation`、TUI/headless 的 `delegation` 与 `foreground_root`）。
驱动存在但准备失败 → 照常注册（本回合 slot 初始为空 + 已知原因）；
驱动不存在（用户禁用、没有 attach 到运行时）→ 不注册，这就是 3.5 说的装配决定，
也是 S9 要锁定的现有行为。不要为了“任何情况都装”而给没有驱动的会话凭空造一个 slot。

`install_turn_tools` 保留函数名与两个调用点，语义从“装或摘”变为“先摘再无条件装”，
返回值仍然上报 `PreparedTurn` 的失败，但不再决定注册与否。
`DELEGATION_TOOL_NAMES` 照旧用于那一步 `remove`，**继续保留**。

**这一节只适用于会话根（`SessionContainer`）。** 子 agent（`Execution`）的委派工具
保持现状：仍是装配期注册的 `DaemonSpawnAgentTool` 等实例，行为不变，不属于本设计范围。
理由是 Execution 已经受 `ParentSettled` 与终态规则约束，没有“历史 stall 导致永久不可派”
这个问题。

常驻不等于常有效。工具存在只说明“这个会话被允许发起委派请求”，不说明请求一定被接受。
授权、回合栅栏、关闭状态仍由 daemon 在每次写入时判定。

### 3.2 调用时自愈

每个回合新建一个**本回合独占**的惰性单元（turn slot）。注意它与驱动
（`ThreadDelegation`）生命周期不同，这是本设计最容易写错的地方：

| | 生命周期 | 理由 |
|---|---|---|
| `ThreadDelegation` | **跨回合**，会话级一份 | 承载 resume secret、host、guardian 授权。每回合重建会让每次都是新驱动，白白触发停止证明 |
| turn slot | **每回合新建** | 绑定本回合 turn id。跨回合共享就是让慢调用读到下一回合的秘密 |

slot 的内容与行为：

- 回合开始时新建，携带本回合的 turn id，以及指向**共享**驱动的句柄；
- 回合结束时关闭（本地先封），之后任何调用只能得到 `StaleTurn`。

`spawn_agent` 等工具持有**本回合那个** slot 的句柄，调用时按需建立：

1. slot 已有可用 turn → 直接使用；
2. slot 尚未建立 → 单飞（single-flight）地执行 attach → prepare → begin turn → 注册执行，
   成功后缓存结果，同一回合的并发调用共享同一次建立；
3. 建立失败且**证明请求未到达 daemon** → 走既有修复路径（`ThreadRoot::binding().repair()`），
   再试一次，且仅一次。判据与重试**已经实现**，不要重写：`SessionClientError::never_reached_a_daemon()`
   只在 `Connect` 变体上返回 true（冷路径在 connect 阶段就失败，一个字节都没写），
   `ThreadDelegation::prepare_turn`（`delegation.rs:336-346`）已经在
   `Err(error) if error.never_reached_a_daemon()` 分支里 `forget_session_container()` →
   `repair()` → 重试一次。本设计只是把这条既有能力接到“调用时”而不是“回合开始时”。
4. 建立失败但结果不确定（应答丢失、超时）→ 直接报告，不重放。spawn 有副作用，
   重放会造出第二个 child。`SessionClientError::Transport` 与 `Timeout` 都属于这一类。

回合开始时仍做一次**尽力而为**的预先准备（就是今天 `install_turn_tools` 那一步），
但它的结果只决定 slot 是“就绪”还是“留空 + 待重试”，不再决定工具是否存在。
app-server 的 `DelegationStatusUpdated.ready` 语义不变；TUI/headless 仍用
`AgentEvent::Notice` 把同一个 `DelegationFailure` 报给用户。

**必须同时处理 `unconfirmed_turn`，否则“任何情况”是假的。**
`ThreadDelegation` 在本地关闭后若 daemon 没确认，会把 turn id 记进 `unconfirmed_turn`
（`delegation.rs:482`），而 `prepare_turn` 开头只要看到它就无条件 `NotReady`
（`delegation.rs:287-294`）。这个字段**没有清除路径**，只在 `finish_turn` 成功时归零。

关键在于 `ThreadDelegation` 本身是**跨回合存活**的：TUI 与 app-server 都把它声明在
回合 `loop` 之外（`main.rs:3816`、`turn_driver.rs` 在 `loop` 前声明），注释也写明
“Re-decided every turn on purpose”。所以一次未确认的关闭会污染该进程内**所有**后续回合。
这正是“stall 之后再也派不出去”的另一半原因，而且它与 activation 的历史状态无关，
改 activation 治不到。

注意：每个回合新建的是 slot（3.2 开头），不是 `ThreadDelegation`——后者承载 resume
secret、host、guardian 授权，每回合重建会让每次都是“新驱动”，白白触发停止证明。
两者生命周期不同，不要合并。

修法不是简单清空该字段，而是把“上一回合未确认关闭”从**永久阻断**降级为**一次调用内的
一次确认机会**：

- slot 建立时若发现 `unconfirmed_turn` 存在，先按该 turn 的 id 发一次 `EndSessionTurn`
  （`finish_turn` 是幂等的：daemon 侧 `end_session_turn` 对已经关闭或已不存在的回合
  都返回 `Ok`，见 `runtime/session_delegation.rs:463-480`）；
- 确认成功 → 清空 `unconfirmed_turn`，本回合继续建立；
- 仍不确认 → 本次调用返回结构化失败（“上一回合未确认关闭”），但工具仍在，
  下一回合再试一次。

#### 实现约束：`ThreadDelegation` 的所有权

`prepare_turn` / `finish_turn` 都取 `&mut ThreadDelegation`，而回合循环本身也要用它
（`main.rs:3057`、`turn_driver.rs:453` 都在回合末取 `delegation.as_mut()` 去收尾）。
工具在回合内、循环在回合末，两者不能同时持有 `&mut`，所以**不能只把 `Arc` 塞进 slot**。

做法：把 `Option<ThreadDelegation>` 提升为 `Arc<std::sync::Mutex<ThreadDelegation>>`
（会话级，跨回合同一份），回合循环与 slot 都通过它访问：

- slot 内用 `std::sync::OnceLock<Result<(Arc<SessionTurnClient>, ExecutionIdentity), DelegationFailure>>`
  做单飞。**不用 `get_or_try_init`**：它失败不留值，同一回合的第二次调用会再发一次
  `prepare`/`begin`，而 `begin_session_turn` 是写操作，重发就等于重放一次“结果不确定的写”，
  与本设计「不确定的写不重放」自相矛盾。每回合只尝试一次，失败作为结论缓存到回合结束；
- 建立路径在 `OnceLock::get_or_init`（同步）里 `lock()` → `prepare_turn` → 释放，
  **绝不跨 `.await` 持锁**（这也是选 `std::sync::Mutex` 而非 `tokio::sync::Mutex` 的原因：
  一旦有人不小心跨 await 持锁，编译期就会因为 `MutexGuard: !Send` 报错，而不是运行时死锁）；
- 回合末的 `finish_turn` 同样经这把锁。

这把锁只序列化“同一会话的委派驱动操作”，不保护 turn 秘密本身——turn 秘密仍由
`SessionTurnClient` 的 fence 与 daemon 的 `validate_turn` 把关。两个并发调用被串行化
之后，`OnceLock` 保证只 `prepare_turn` 一次，第二个调用拿到同一份结果（成功则同一个
`Arc<SessionTurnClient>`，失败则同一条失败，不再写第二次）。

安全性依据：即使旧 turn 真的还开着，daemon 在 `begin_session_turn` 里会
**整条覆盖** `state.turns[root]`（`runtime/session_delegation.rs:451-457`），
旧 turn 的 `turn_id` 随即不匹配，`validate_turn` 报 `StaleTurn`。也就是说
“两个回合同时可写”这个风险本来就不存在，旧注释担心的场景由 daemon 的覆盖语义兜住了。
这一步不放松任何判定，只是删掉一条客户端自己加的、永不清除的阻塞。

**不能只保留旧工具、不做 slot。** daemon 在 `admit_session_write` 里对容器写要求
必须携带本回合的 turn（缺失即 `SessionIdentityRequired`，已关闭即 `AdmissionClosed`，
换了回合即 `StaleTurn`）。所以“留着装配期那个不带 turn 的 `DaemonApplicationSpawnAgentTool`”
只会让每次调用都被拒，既不满足“能派”，也会给模型一个必然失败的入口。

这条设计的关键在于：把“瞬时故障”从永久状态降级为一次调用内的重试。

### 3.3 容器不看历史

会话容器的 activation 改为角色感知。当前实现（`activate_application_root`）只做
`authorize_application_root`（校验 capability），既不查容器角色也不查 `closed`，
因此这里要同时补两点：

**实现参照：`prepare_session` 已经是对的，照着它写即可。**
`runtime/session_delegation.rs:156-190` 的做法是：读 `session_prepare_facts` 拿到
`(role, record)` → 角色不是 `SessionContainer` 就 `AuthorityDenied` →
`record.closed` 就 `SessionClosed` → 其余一律放行，**完全不看 `state_json`**。
容器历史的 `stalled`/`completed`/`failed` 在 prepare 路径上从来没有成为门禁，
这也是 C4 测试（`session_delegation_lifecycle_historical_root_rebind_preserves_evidence`）
里四个历史状态都能 rebind + spawn 的原因。activation 缺的就是这一段。

- 容器被显式关闭（`session_containers.closed = 1`）→ 拒绝，用现成的错误通道表达，
  不新增错误类型：`RuntimeCoordinatorError::SessionDelegation { code: SessionClosed, .. }`
  （变体在 `runtime.rs:146`，码在 `yi-agent-lifecycle`）。检查点放在 capability 校验之后、
  任何状态写入之前，读 `repository.session_container(root_task)`——既有方法，返回 `closed`。
- 容器未关闭 → 无论历史 `state_json` 是 `stalled` / `completed` /
  `completed_no_changes` / `blocked` / `timed_out` / `budget_exhausted` / `failed` /
  `cancelled` / `recovery_required`，activation 成功。
- 成功只表示“本回合的委派上下文可用”：更新内存中的 objective，
  **不写** `tasks.state_json`、**不写** `delivery_json`、**不追加或重开 attempt**。

两个非终态走原路，不改：

- `queued` 容器：保留现有 `activate_application_root_once`（SQL 只匹配
  `state_json = 'queued'`，写 `running` 并追加 `TaskStarted`），再
  `admit_session_container`。
- `paused` 容器：保留现有分支——`transition_task_and_attempt(.., "running", TaskStarted)`
  然后 `admit_session_container`。注意它**不是**走 supervisor 的 `resume_task`，
  而是直接写库；这条路径不受 `TaskState::can_transition_to` 约束。

`sync_foreground_root_running` 的终态分支按角色分流：容器终态返回成功（只设 objective，
不改状态），`Execution` 终态保持原有错误 `terminal application root cannot be activated`。
`execution_is_settled` 与 `ParentSettled` 不改。

注意 `Stalled -> Running` 在 `TaskState::can_transition_to` 里是非法转换
（`task.rs:168-219`），并且 `admit_session_container` 内部就是
`reduce_task(TaskEvent::AdmissionGranted)` → `transition(task, Running)`
（`task.rs:1011`、`supervisor.rs:1998-2010`）。所以容器终态 activation 成功
**不能**通过 `admit_session_container` 或任何 `Running` 转换来实现。
新逻辑不能直接复用现有 `sync_foreground_root_running`：需要为容器终态单独一条
“只设 objective、不做状态转换”的分支，否则会在 `other if other.is_terminal()` 处报错。

`set_objective` 本身不检查任务状态（`supervisor.rs:699-709`），只要求任务存在且
objective 非空，所以那条分支可以直接用它。

### 3.4 宿主不再因委派失败而丢工作

先分清两种失败，它们的修法不同：

- **attach 失败**（根本没有 `TuiRuntimeSession::Attached`）：发生在启动阶段的
  `RuntimeChoice` 分支，本会话没有 `foreground_root`，因此没有委派驱动。
  这属于 3.5 的“装配决定”边界——用户在启动时的选择（`ContinueWithoutDelegation`）
  与本设计不改的既有行为。本设计**不**在回合中重新 attach：那等于替用户启动一个
  他没预期的运行时。
- **activation 失败**（已 Attached，只是 `activate_root` 报错）：会话**有** root、
  有驱动，只是历史状态门禁挡住了。这是本设计要修的。

| 入口 | 今天 | 改后 |
|---|---|---|
| TUI（`main.rs` 回合循环） | `foreground_root` 已赋值（`4404`），`activate_root` 失败 → 发 `SubagentRuntimeUnavailable` 后 `continue`，**当前 prompt 被丢弃** | 发事件、`root_activated` 保持 false 以便下轮重试，但**继续执行这条 prompt**；驱动已存在，工具照常注册 |
| headless（`yi-agent run`） | `activate_headless_runtime_root(...)?`（`2830`）在任何 `root`/驱动构建之前就 `?` → **整个 run 中止** | 改成告警到 stderr 后继续；`root` 与驱动照常构建，委派不可用由工具调用自身报告 |
| app-server（`turn_driver.rs`） | `foreground_root` 在 activation **之前**就已赋值（`283`），但 `delegation` 建在 `283` 之后的 `347-356`；所以 activation 失败**不影响**驱动存在 | 无需改这一处顺序；工具按 3.1 的无条件注册即可 |

`root_activated` 不能被置真：它决定“这轮之后是否还需要重试 activation”。
把它提前置真，就是既有代码注释里说的“一次启动竞态变成永久状态”那个 bug。

**唯一需要动顺序的是 headless。** 它今天在 `2830` 就 `?` 返回，`root` 与 `delegation`
根本没机会创建，因此“工具还在”无从谈起。改成“告警 + 继续”之后，`root` 与驱动的构建
（`2948` 起）照常执行，slot 可以按需建立，activation 由 3.3 改成不看历史后通常直接成功。
app-server 与 TUI 已经是“root 先赋值、activation 只决定 `activation_attempted`”的形状，
不需要挪动顺序。

理由：既有 spec 已要求“能打开历史会话”与“委派上下文已就绪”是两个独立结果。
把前者失败变成后者不可用、甚至整轮丢失，等于用功能缺失换掉了一条诊断信息。

### 3.5 “任何情况”的边界

“任何情况下都能派”指的是：**运行时的任何状态**都不再让会话失去 `spawn_agent`。
具体包括 daemon 未启动、daemon 重启换代、身份换代、activation 历史失败、
历史 `stalled`/`failed`/`recovery_required`、首个回合准备失败、
上一回合未确认关闭（`unconfirmed_turn`，见 3.2）。

有一类**看似同类、但必须保留为阻断**的状态，实现时不要顺手清掉：

- `ThreadDelegation.refused`（`delegation.rs:298`）：guardian **明确拒绝**了这个宿主
  的委派授权。它被缓存是为了“不让一个瞬时拒绝被重试成一个不同答案”，且降级到
  resume secret 会把“否”答成“是”。这是授权决定，不是故障；它仍然让 `spawn_agent`
  在列表里，调用时返回 `AuthorityDenied` 与原因，下一回合也不重试。
  要恢复必须是 guardian 侧改变决定（换授权/重新 bind），不是客户端重试。

不属于本设计范围的是**用户在启动时的显式选择**：

- TUI 偏好设为 `RuntimePreference::Never`：`startup_intent_for` 返回
  `RuntimeStartupIntent::DisabledNotice`，TUI 只显示一条说明，既不启动也不连接运行时，
  会话在装配层就没有委派上下文，工具不安装。这是用户声明“我不要子 agent”，不是故障；
  改用 `/runtime` 改变这个选择是正规入口。
- headless 不带 `--subagents`（`build_headless_setup` 走 `headless_runtime = None`
  那条分支），或显式 `--naked`（返回零工具）：同理，装配层不装委派工具。

这两类保持现有行为，不做改动。区别在于：**故障导致工具消失是 bug，用户显式关掉是契约。**
本设计不把启动参数改写成“装一个必然失败的 `spawn_agent`”，因为那会让模型白跑一个回合。

不新增“从工具调用里凭空拉起一个用户没预期的 daemon”的行为。修复已配置的运行时
（`binding().repair()`）与新建运行时是两件事，后者不在本设计内。

## 4. 安全边界（不放松）

- 已终结的 **Execution** 仍不能 spawn：`ParentSettled` 与 `classify_terminal` 保持原样。
  理由不变——它的结果通道已关闭，新子树会无人认领。
- 显式关闭的会话（持久 tombstone）仍不能写、不能派。
- 身份、capability、generation、binding/driver epoch、回合栅栏、停止证明、配额、
  递归深度、Git 前置条件、sandbox 与工作目录规则一律不变。
- 旧回合的工具调用不能借到新回合的 turn 秘密：slot 按回合隔离，回合结束即封。
- 不把历史 `stalled` 改写成 `running`，不重开旧 attempt，不重跑旧 child。

## 5. 错误契约

工具返回的错误必须结构化、可分支、可操作。

daemon 侧拒绝沿用既有 `SessionFailureCode`，不新增枚举变体，也不改协议版本：
`SessionClosed` / `AuthorityDenied` / `StaleTurn` / `StaleGeneration` / `StaleBinding` /
`StopUnproven` / `OwnerConflict` / `AdmissionClosed` / `SessionIdentityRequired` /
`CorruptAttachment` / `ProtocolMismatch`。

宿主侧的两类本地判定不来自 daemon，必须在错误文案里标注来源，避免和 daemon 的
判断混为一谈：

| 情形 | 稳定原因 | 来源 | 是否建议本轮重试 |
|---|---|---|---|
| 回合已结束 | `StaleTurn` | slot 本地（daemon 复核同码） | 否（下一回合自然可用） |
| 会话被显式关闭 | `SessionClosed` | daemon | 否 |
| 容器写缺少回合栅栏 | `SessionIdentityRequired` | daemon | 否 |
| guardian 拒绝授权 | `AuthorityDenied` | daemon | 否 |
| 旧执行停止未证明 | `StopUnproven` | daemon | 否，需走显式恢复 |
| daemon 不可达且修复失败 | `unavailable` | 宿主本地 | 是（下一回合） |
| 应答丢失等不确定结果 | 原错误 + “未重放” | daemon / 传输 | 否，先 `inspect_agent` 确认 |

注意：`delegation_disabled` **不引入**。用户显式禁用时工具根本不装配（见 3.5），
所以不存在“工具存在但被用户关掉”这个状态，也就不需要一个新错误码。
不新增枚举变体是为了不让协议版本和客户端分支同时变动。

`spawn_agent` 的后置失败必须说明“未自动重放”，避免模型连点造成重复子树。

## 6. 验收矩阵

统一测试名前缀 `session_spawn_always_available`。每行都要能非零命中。

| 编号 | 可验证结果 | 层级 |
|---|---|---|
| S1 | 历史 `stalled` 容器 activation 成功，且 `(state_json, active_attempt_id, terminal_json)` 逐字不变；随后 prepare → turn → spawn 成功 | store/IPC || S2 | `closed = 1` 容器 activation 被拒（`SessionClosed`），spawn 仍被拒 | store/IPC |
| S3 | `Execution` root 终态 activation 仍报错；`Execution` 终态 spawn 仍 `ParentSettled` | store/core |
| S4 | 会话工具集在“准备未就绪”时仍包含五个委派工具 | subagent/app-server |
| S5 | 首轮准备失败后，同一回合内调用 `spawn_agent` 自愈成功（单飞只建立一次） | subagent |
| S6 | 已结束回合的工具调用返回 `StaleTurn`，且不会借到新回合的 turn | subagent |
| S7 | 确定未到达 daemon 的失败重试一次；不确定失败不重放，且不产生第二个 child | subagent/store |
| S8 | TUI activation 失败不丢弃当前 prompt；headless activation 失败不终止 run | yi-agent |
| S9 | 用户显式禁用（`RuntimePreference::Never`、headless 无 `--subagents`、`--naked`）时工具不装配，且行为与今天一致 | yi-agent |
| S10 | desktop/app-server、TUI、headless 三端装配路径都使用同一常驻工具集 | 各入口 |
| S11 | 子 agent（Execution）的委派工具装配未变，且终态仍不能 spawn | subagent/core |
| S12 | `unconfirmed_turn` 存在时，下一次 slot 建立先发一次 `EndSessionTurn`；确认后清空并成功建立；仍不确认则返回结构化失败且工具仍在 | subagent |
| S13 | guardian `refused` 仍为阻断：工具在，调用返回 `AuthorityDenied`，且不重试 | subagent |

测试使用临时数据库/socket/工作目录；不依赖真实 LLM，不真睡预算窗口。

落点建议（复用既有夹具，不新造脚手架）：

- S1 / S2 / S3 放在 `yi-agent-rs/crates/yi-agent-store/tests/session_delegation_lifecycle.rs`，
  复用 `Fixture::{attach, write_history, history_of, prepare, open_turn, spawn}`。
  S1 的“逐字不变”断言与既有 `session_delegation_lifecycle_historical_root_rebind_preserves_evidence`
  的 `assert_eq!(after, before)` 同构；区别是 S1 还要覆盖 **activation**，
  今天这个测试只覆盖 prepare/spawn。
- S4 / S5 / S6 / S7 / S12 / S13 放在 `yi-agent-rs/crates/yi-agent-subagent/tests/`，
  用 `registry.names()`（`tool.rs:155`）断言五个工具名仍在，用 wiremock/临时 socket
  覆盖建立失败的两类分支。
- S8 / S9 / S10 放在 `yi-agent-rs/crates/yi-agent/tests/`，S8 可沿用既有
  `source = include_str!("main.rs")` 的源码断言风格（`main.rs:5720` 已有先例），
  或直接用 `session_delegation_lifecycle_headless_entry_uses_container_context`
  那套真实 headless 二进制 + mock SSE gateway。
- S11 用既有 Execution 工具装配测试扩展，不新增入口。

## 7. 被否决的替代方案

- **只改 activation，不动工具。** 能治“历史 stall”，但一次 daemon 重启仍会让整场
  会话失去 subagent，不满足“任何情况下都能派”。
- **把历史 `stalled` 改写成 `running`。** 抹掉排障证据，违反既有 spec §4.3。
- **工具常驻但调用不做自愈。** 模型会看到一个必然失败的 `spawn_agent`，把一次瞬时
  故障变成每个回合都失败一次。
- **所有失败都自动重试。** spawn 有副作用，重放会造成重复子树。
- **删掉 `ParentSettled`。** 会让已结算执行继续长子树，结果无处投递。

## 8. 非目标

- 不改变 Execution 的终态语义与级联规则。
- 不引入新的授权来源，不绕过 guardian。
- 不在用户显式禁用时自启运行时。
- 不改 UI 的展示契约；只保证失败原因可见。
