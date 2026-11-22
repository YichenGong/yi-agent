# 会话永远可委派：工具常驻与调用时自愈

日期：2026-11-22
状态：设计（待评审）
关联：[会话级 subagent 能力设计](./2026-11-05-session-subagent-capability-design.md)

## 1. 问题

用户报告的最终形态是两句要求：

1. 会话不应因为历史执行 stall 而永远失去 subagent；
2. `spawn_agent` 应该一直在会话的工具里。

前一轮工作已经完成角色分离（`SessionContainer` 与 `Execution` 分流），spawn、prepare、
写准入、mailbox、watchdog 都改成按角色判定。但仍有两个缺口：

- **激活路径还在读历史状态。** 会话容器的 activation 只接受 `queued -> running` 或
  `running` / `paused`；历史 `stalled`、`completed`、`failed`、`recovery_required`
  直接报错。TUI 因此丢弃当前 prompt，headless 直接让整个 run 失败。真实库中存在
  143 条 `stalled` 且 `closed = 0` 的容器，这些会话事实上被永久禁用委派。
- **委派工具由“本回合准备是否成功”决定存在与否。** 准备失败时五个工具被整体移除，
  于是一次瞬时故障（daemon 重启、身份换代、激活失败）升级为整场会话没有 subagent，
  模型连“为什么不能派”都看不到。

第二个缺口是本次要修的主线：**工具常驻 + 调用时自愈**。第一个缺口是它的前提，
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

会话（application root 会话：desktop/app-server、TUI、headless `run`、Kanban 卡片）
的工具集在装配时就包含五个委派工具，且**不因任何运行时状态被移除**：

```
spawn_agent, send_message, wait_agent, inspect_agent, cancel_agent
```

装配点沿用现有入口：`register_attached_root_tools*` / `register_application_subagent_tools*`，
但注册的工具实例改为**持有一个 turn slot 的句柄**（见 3.2），而不是持有一个已经准备好的
`SessionTurnClient`。因此：

- `delegation::install_turn_tools` 不再 `remove(DELEGATION_TOOL_NAMES)`；
  它退化为“把本回合准备结果填进 slot”，返回的 `Result` 只用于上报状态，不再决定工具去留。
- `DELEGATION_TOOL_NAMES` 仍保留，用于“旧装配残留清理”和 worker 工具名枚举，
  不再表示“失败时摘除”。

常驻不等于常有效。工具存在只说明“这个会话被允许发起委派请求”，不说明请求一定被接受。
授权、回合栅栏、关闭状态仍由 daemon 在每次写入时判定。

### 3.2 调用时自愈

每个回合的委派上下文放进一个**本回合独占**的惰性单元（turn slot）：

- 回合开始时创建，携带本回合的 turn id 和该会话的委派驱动（`ThreadDelegation`）；
- 不预先绑定某个“当前 turn”的共享槽位，避免旧调用借到新回合的秘密；
- 回合结束时关闭（本地先封），之后任何调用只能得到 `StaleTurn`。

`spawn_agent` 等工具持有该 slot 的句柄，调用时按需建立：

1. slot 已有可用 turn → 直接使用；
2. slot 尚未建立 → 单飞（single-flight）地执行 attach → prepare → begin turn → 注册执行，
   成功后缓存结果，同一回合的并发调用共享同一次建立；
3. 建立失败且**证明请求未到达 daemon**（daemon 不在、连接失败）→ 走既有修复路径
   （`ThreadRoot::binding().repair()`，必要时重建 runtime），再试一次，且仅一次；
4. 建立失败但结果不确定（应答丢失、超时）→ 直接报告，不重放。spawn 有副作用，
   重放会造出第二个 child。

回合开始时仍做一次**尽力而为**的预先准备，目的只是让 `DelegationStatusUpdated`
继续能报 `ready`。预先准备失败不再移除工具，只是把 slot 留空并标记“调用时将重试”。

这条设计的关键在于：把“瞬时故障”从永久状态降级为一次调用内的重试。

### 3.3 容器不看历史

会话容器的 activation 改为角色感知：

- 容器被显式关闭（`session_containers.closed = 1`）→ 拒绝，`SessionClosed`；
- 容器未关闭 → 无论历史 `state_json` 是 `stalled` / `completed` /
  `completed_no_changes` / `blocked` / `timed_out` / `budget_exhausted` / `failed` /
  `cancelled` / `recovery_required`，activation 成功；
- 成功只表示“本回合的委派上下文可用”：更新内存中的 objective，
  **不写** `tasks.state_json`、**不写** `delivery_json`、**不追加或重开 attempt**；
- `queued` 容器保留现有行为（写 objective 并走容器准入）。

`sync_foreground_root_running` 的终态分支按角色分流：容器终态返回成功，`Execution`
终态保持原有错误。`execution_is_settled` 与 `ParentSettled` 不改。

### 3.4 宿主不再因委派失败而丢工作

- TUI：activation 失败不再 `continue`。上报 `SubagentRuntimeUnavailable` 事件后继续
  执行当前 prompt，`root_activated` 保持未激活以便下轮重试。
- headless：activation 失败不再 `?` 中止整个 run。告警后继续，委派不可用由工具调用
  自身报告。
- app-server：保持“对话继续 + `DelegationStatusUpdated` 报失败”的现有方向，
  但不再摘除工具。

理由：既有 spec 已要求“能打开历史会话”与“委派上下文已就绪”是两个独立结果。
把前者失败变成后者不可用、甚至整轮丢失，是把诊断信息换成了功能缺失。

### 3.5 显式禁用与无运行时

- 用户在偏好里显式禁用委派（`RuntimePreference::Never`）：工具**仍然存在**，
  调用返回结构化错误 `delegation_disabled`，提示用 `/runtime` 开启，并注明
  本轮不要重试。不自启 runtime——用户的选择优先于“任何情况下都能派”。
- 运行时不可用但用户未禁用：调用触发既有修复路径（`binding().repair()`），
  失败则返回 `unavailable` 与可操作原因。
- 不新增“从工具调用里凭空拉起一个用户没预期的 daemon”的行为。修复已配置的运行时
  与新建运行时是两件事，后者不在本设计内。

关于“任何情况下”的边界，本设计明确区分两类：

- **运行时状态**（daemon 是否活着、身份是否换代、激活是否成功、历史是否 stalled）：
  一律不再阻止会话持有 `spawn_agent`，由调用时自愈与结构化错误承担。
- **装配决定**（用户显式选择 `--naked`，或 headless 不带 `--subagents`）：
  该会话在装配层就没有委派上下文，工具不安装。这不是“某次失败导致工具消失”，
  而是用户从启动参数上就声明了不要委派工具，与“工具因故障消失”是两种不同的事。

后一类保持现状，不做改动；本设计不把启动参数改写成“装一个必然失败的 `spawn_agent`”。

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

宿主侧另有三类，不来自 daemon，属于本地判定，必须在错误文案里显式标注来源：

| 情形 | 稳定原因 | 来源 | 是否建议本轮重试 |
|---|---|---|---|
| 回合已结束 | `StaleTurn` | daemon / slot 本地 | 否（下一回合自然可用） |
| 会话被显式关闭 | `SessionClosed` | daemon | 否 |
| 用户显式禁用 | `delegation_disabled` | 宿主本地 | 否，提示 `/runtime` |
| guardian 拒绝授权 | `AuthorityDenied` | daemon | 否 |
| 旧执行停止未证明 | `StopUnproven` | daemon | 否，需走显式恢复 |
| daemon 不可达且修复失败 | `unavailable` | 宿主本地 | 是（下一回合） |
| 应答丢失等不确定结果 | 原错误 + “未重放” | daemon / 传输 | 否，先 `inspect_agent` 确认 |

`delegation_disabled` 是宿主本地码，不写进 `SessionFailureCode`：它表达的是用户偏好，
不是 daemon 对会话的判断。客户端若只认 daemon 码，应把它归入“已解释的不可用”，
而不是未知错误。

`spawn_agent` 的后置失败必须说明“未自动重放”，避免模型连点造成重复子树。

## 6. 验收矩阵

统一测试名前缀 `session_spawn_always_available`。每行都要能非零命中。

| 编号 | 可验证结果 | 层级 |
|---|---|---|
| S1 | 历史 `stalled` 容器 activation 成功，且 `(state_json, active_attempt_id, terminal_json)` 逐字不变；随后 prepare → turn → spawn 成功 | store/IPC |
| S2 | `closed = 1` 容器 activation 仍被拒，spawn 仍被拒 | store/IPC |
| S3 | `Execution` root 终态 activation 仍报错；`Execution` 终态 spawn 仍 `ParentSettled` | store/core |
| S4 | 会话工具集在“准备未就绪”时仍包含五个委派工具 | subagent/app-server |
| S5 | 首轮准备失败后，同一回合内调用 `spawn_agent` 自愈成功（单飞只建立一次） | subagent |
| S6 | 已结束回合的工具调用返回 `StaleTurn`，且不会借到新回合的 turn | subagent |
| S7 | 确定未到达 daemon 的失败重试一次；不确定失败不重放，且不产生第二个 child | subagent/store |
| S8 | TUI activation 失败不丢弃当前 prompt；headless activation 失败不终止 run | yi-agent |
| S9 | 显式禁用委派时工具仍在，调用返回 `delegation_disabled` 且提示 `/runtime` | yi-agent |
| S10 | desktop/app-server、TUI、headless 三端装配路径都使用同一常驻工具集 | 各入口 |

测试使用临时数据库/socket/工作目录；不依赖真实 LLM，不真睡预算窗口。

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
