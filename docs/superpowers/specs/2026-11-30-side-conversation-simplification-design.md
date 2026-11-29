# `/side` 旁问架构瘦身与缺陷修复设计

日期：2026-11-30
状态：待审阅

## 1. 背景与目标

2026-11-09 定案的一次性快照旁问产品语义已经非常收敛：

- 同一宿主、同一父会话同时最多开启一个旁问；
- 基于进入时的对话快照连续问答，注册表零外部工具，不修改父会话；
- 退出即销毁，不保留后台可恢复会话，不提供 Observe 多端旁观或跨端共享。

但当前实现仍背负早期“带附件副本、后台保留 30 分钟、可切换恢复、多端持久同步”的底层架构，累计约 19,000 行代码（生产代码 13,000+ 行），并在多层接线中积累了一批严重缺陷：

1. **Desktop 跨功能回归**：`sideSync.reconcile` 调用 `thread/subscribe({ threadIds: [parentId] })` 覆写全局订阅，导致桌面 stdio 下其他线程的实时流被永久丢弃。
2. **Desktop 退出永久卡死**：运行中退出返回 `closing` 后 `SideExitCoordinator` 滞留在 `pending` 且无自动推进机制，`hostReplaced` 零调用，父会话永久无法再开 `/side`。
3. **Desktop 流式 5 秒失步**：`pollTail` 用 `view.summary.last_seq` 与服务端比对，而 `side/itemUpdated` 不更新 `summary.last_seq`，导致流式回答每 5 秒触发一次全量重拉并拒绝发送。
4. **App-Server 关键机制未接线**：`begin_parent_change` 与 `LiveSideParents::remove` 生产零调用；`Phase::Failed` 分支被 `begin_closing()` 提前覆盖不可达；`retry_cleanup` 零调用导致一次清理失败永久占槽；`SIDE_IDLE_TIMEOUT` 仅展示不执行；冷父读取在 Tokio worker 同步读盘高达 256 MiB+；`LiveParentSource::refresh` 持父 session 锁做全量序列化。
5. **TUI 状态机竞态与数据丢失**：`creation_outcome` 在 `await` 前 `take()` receiver 导致与 `Leave` 竞态时永久锁死创建态；`ledger.accept` 先于 `start_turn` 导致失败后永久污染去重表；`close()` 失败仍派发 `SideClosed`；运行中提交新问题直接丢草稿。
6. **大面积死代码与协议漂移**：`yi-agent-tools/src/side_read/`（~2,400 行）、磁盘临时目录/文件锁/异步删除池（~1,140 行）、三阶段票据机与游标分页（~1,350 行）均为无用或过重基础设施；快照末尾追加 `Role::User` 边界消息与首问形成连续两条 `Role::User`，存在 Anthropic 400 风险。

**本设计目标**：直接打破 dev-only 的旧 `side/*` 协议，将架构从 ~19,000 行瘦身至约 **3,000–4,000 行**，把公共状态机收口到 `yi-agent-runtime::SideManager`，App-Server 与 TUI 退化为薄适配层，Desktop 收敛为单活 `useSideSession` hook，并在瘦身过程中一次性根治上述全部缺陷。

## 2. 规格覆盖关系

本规格在 [2026-11-09 一次性对话快照旁问设计](2026-11-09-side-snapshot-lifecycle-design.md) 基础上做以下**显式收窄与覆盖**：

- **纯单端会话**：取消同宿主多端共享同一旁问以及 Observe 只读设备旁观入口。旁问归属于发起它的连接（`ClientId`），通知仅定向发给该连接，连接断开即自动销毁。
- **打破旧 `side/*` 协议**：`side_conversation` 处于实验开关后且仅 dev 可用，不保留旧协议兼容层。删除 `side/prepare`、`side/exit`、`side/list`、`side/readItems`、条件 `side/close`（`expectedActiveTurnId`）、票据表与 `ReplayStore` 游标分页；能力位收敛为单一 `capabilities.side_conversation_v2`。
- **冷父读取复用 `ThreadStore`**：删除独立的 `side_cold.rs` JSONL 解析器，冷父统一在 `spawn_blocking` 中调用 SQLite `ThreadStore::load_for_activation` 做只读加载。

保留不变的产品边界：

- 同一宿主内每个父会话最多一个旁问，全局活跃配额上限 `8`；
- 只读快照 + 注册表零外部工具 + 不修改父会话 + 退出即销毁；
- `side_conversation` 实验开关默认关闭、仅 dev 可启用的门控语义。

## 3. 架构总览与删除清单

### 3.1 目标分层

```
┌─────────────────────────────────────────────────────────────┐
│                   yi-agent-runtime                          │
│  SideManager (唯一状态机：单父唯一 / 内存8槽 / 父屏障 /      │
│               30m空闲扫尾 / 单in_flight幂等 / 有界排空)      │
│  SideConversationRunner (独立Session / 零工具 / 安全快照)    │
│  SideTranscript (50ms合并 / 128 KiB单条截断保护)             │
└──────────────────┬────────────────────────┬─────────────────┘
                   │                        │
     ┌─────────────▼─────────────┐   ┌──────▼──────────────┐
     │   yi-agent-app-server     │   │    yi-agent (TUI)   │
     │  SideAppBridge (~350行)   │   │  side_driver (~350行)│
     │  - 4个RPC + 3个定向通知    │   │  - 命令/事件薄桥接   │
     │  - LiveSideParents + 冷父  │   │  - /clear 父屏障     │
     │  - clear/delete/断连/flag  │   │  - 动态读实验开关    │
     └─────────────┬─────────────┘   └─────────────────────┘
                   │ JSON-RPC (定向 BroadcastHub::reply)
     ┌─────────────▼─────────────┐
     │         desktop           │
     │  useSideSession (~400行)  │
     │  - 单活状态，零subscribe   │
     │  - 零pollTail，零exit屏障  │
     │  - sideCommands/sideItems │
     └───────────────────────────┘
```

### 3.2 明确删除的模块与代码

| 路径 | 删除原因 |
|---|---|
| `yi-agent-rs/crates/yi-agent-tools/src/side_read/`（全目录及测试） | 零生产调用的句柄级只读文件工具栈 |
| `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/cleanup.rs` | 不再写磁盘，不再需要异步删除收据状态机 |
| `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/policy.rs` 中的 `SideToolPolicy` / `SideToolSetupFactory` | 永远返回空 `ToolRegistry::default()`，无需三层抽象 |
| `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/resources.rs` 中全部磁盘逻辑 | 删除目录创建、`flock`、`reclaim_dead_hosts`、`SideBlockingPool`、`SideCleanupReceipt`、`retry_cleanup`、`binary_bytes` 死计数 |
| `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/ledger.rs` 中 256 条 SHA-256 账本 | 改为单字段 `in_flight_request_id` 判重 |
| `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/source.rs` 中的 `SideAttachmentCatalog` / `SideFileAlias` / `StaticSideRoots` | 附件读取能力已取消，注释与现行规格矛盾 |
| `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/{tickets,replay,lifecycle}.rs` 及对应测试目录 | 取消票据机、游标分页与重复生命周期封装 |
| `yi-agent-rs/crates/yi-agent-app-server/src/side_cold.rs` 与 `side_cold/` | 冷父改为 `spawn_blocking` 调用 `ThreadStore::load_for_activation` |
| `desktop/src/lib/{sideConversation,sideSync,sideExit}.ts`、`desktop/src/hooks/useSideConversation.ts`、`useSideConversationController.ts` 及对应旧测试 | 合并为单活 `useSideSession.ts` |

## 4. Runtime 统一核心设计（`yi-agent-runtime`）

### 4.1 `SideManager` 状态机与内存配额

`SideManager` 是 App-Server 与 TUI 唯一共用的旁问生命周期管理器，内部结构：

- **内存配额**：`quota: Arc<tokio::sync::Semaphore>`，初始许可 `SIDE_MAX_ACTIVE = 8`。
  - 进入 `Creating` 时先 `try_acquire_owned()`；不足立即返回 `SideErrorReason::SideLimit`。
  - 许可归 `ParentSlot` 持有；仅在排空完全确认并移出 `parents` 表后 Drop 自动归还，彻底消除磁盘清理失败导致的槽位永久泄漏。
- **单父唯一表**：`parents: Mutex<HashMap<ParentKey, ParentSlot>>`，每父仅处于四种状态之一：
  - `Creating { side_id, owner, request_id, cancel: CancellationToken, permit }`
  - `Open(Arc<OpenSide>)`（持有 `side_id`, `owner`, `open_request_id`, `runner`, `transcript`, `active_turn`, `last_activity`, `permit`）
  - `Closing { side_id, owner, done: watch::Receiver<CloseOutcome> }`
  - `ParentChanging { reason }`
- **创建超时保护**：`open()` 整体受 `SIDE_OPEN_TIMEOUT = 30s` 约束（通过 `tokio::time::timeout` 包裹来源解析与 runner 构造）。超时或收到 `close()` 触发 `cancel.cancel()`，构造完成后检查槽位仍为同一 `side_id` 才转 `Open`，否则立刻丢弃 runner 并释放许可。
- **单活权限校验**：每个槽位记录 `owner: SideOwner`（App-Server 为 `ClientId`，TUI 为固定本地 owner）。非 owner 调用 `turn_start` / `turn_interrupt` / `close` 一律拒绝 `SideErrorReason::NotOwner`；宿主内部操作（父变更、断连、关开关、空闲超时、shutdown）走内部方法绕过 owner 检查。

### 4.2 单轮幂等与防污染

`OpenSide` 内部维护 `active_turn: Option<ActiveTurn>`（字段：`request_id: String, turn_id: String`），取代 256 条 SHA-256 账本：

1. 收到 `start_turn(side_id, owner, request_id, text)`：
   - 校验非 `Closing`、校验 `owner`、校验文本非空且 `<= 32 KiB`。
   - 若 `active_turn` 已存在：
     - `request_id` 相同 → 幂等返回原 `turn_id`（不重发模型请求）；
     - `request_id` 不同 → 立即返回 `SideErrorReason::TurnInProgress`，**不写入任何状态**。
2. 校验通过后生成 `turn_id`，先调 `runner.start_turn(turn_id, text).await?`；**仅在 `start_turn` 成功返回后**写入 `active_turn = Some(...)` 并更新 `last_activity`。失败时直接返回错误，绝不污染下一次重试。
3. 回合结束（`wait_quiescent()` 完成后）清空 `active_turn` 并更新 `last_activity`。

### 4.3 统一关闭与诚实排空

提供唯一关闭路径 `SideManager::close_internal(target, reason) -> CloseOutcome`（`CloseOutcome::Closed` 或 `CloseOutcome::Failed(String)`）：

1. 原子切入 `Closing` 状态（若原本在 `Creating`，取消 `cancel` token 并等待构造退出；若原本在 `Open`，取出 `OpenSide` 切为 `Closing`；若已不在表中，幂等返回 `Closed`；若已在 `Closing`，等待同一个 `done` channel）。
2. 调用 `runner.close()` 在 `SIDE_STOP_GRACE = 5s` 内取消模型流并 join core 任务。
3. **诚实终态**：
   - 只有 `runner.close()` 确认排空成功，才从 `parents` 表移除该父槽位（同时 Drop `OwnedSemaphorePermit` 释放配额），广播 `CloseOutcome::Closed`，并向 `event_sink` 派发 `SideClosed`；
   - 若 `runner.close()` 超时返回 `core_join_unconfirmed`，保留隔离占位、广播 `CloseOutcome::Failed`，**不派发 `SideClosed`**，允许后续 `close` / 空闲扫尾 / `shutdown` 再次尝试排空。

### 4.4 统一空闲回收兜底与父变更屏障

- **30 分钟空闲扫尾**：`SideManager::new` 启动一个受 `shutdown` token 控制的轻量后台任务，每 60 秒扫描 `parents` 中处于 `Open` 且 `active_turn.is_none()` 且 `last_activity.elapsed() >= 30 min` 的条目，调用同一个 `close_internal(..., CloseReason::IdleTimeout)`。App-Server 与 TUI 自动共享此兜底。
- **父变更屏障**：`SideManager::begin_parent_change(parent_id, reason) -> ParentChangeGuard`：
  - 若该父存在 `Creating` 或 `Open` 旁问，先调用 `close_internal` 排空销毁；
  - 将父槽位原子置为 `ParentChanging`，阻断操作期间的任何并发 `open()`；
  - 调用 `guard.commit()` 清除 `ParentChanging` 槽位；若父操作失败未调用 `commit()`，`Drop` 时通过同步锁安全移出 `ParentChanging`（恢复可开状态，绝不用易丢锁的 `try_lock`）。

### 4.5 无工具快照与 Anthropic 角色交替兼容

- `SideConversationRunner` 构造时直接传入空的 `ToolRegistry::default()`，不再经过 `SideToolPolicy` / `SideToolSetupFactory`。
- 保留 `snapshot_for_side` 的安全过滤：裁剪尾部未配对工具调用、`ImageSource::Url` 替换为“图片内容未包含在快照中”的文本、`ImageSource::Base64` 清除 `path` 元数据、原父 `Session` 零写操作。
- **修复连续 `Role::User` 问题**：不再往快照消息列表末尾 push 一条额外的 `Role::User` 边界消息；改为将旁问边界声明（“以上为父对话只读快照，以下是用户针对快照的提问，禁止调用工具或臆测快照之后进展”）幂等追加到 `AgentConfig.system_prompt` 末尾。这样首问 push 的 `Role::User` 与父快照最后一条消息（通常为 `Role::Assistant`）自然衔接；若父快照本身以 `Role::User` 结尾（例如主任务正在等待模型首包），则在构建快照时将该尾部未回答的 `Role::User` 标注合并或截断到安全边界，确保提交给 provider 的消息序列严格满足角色交替约束（并新增 Anthropic 转换单元测试验证）。
- **单条 item 超限降级**：`SideTranscript` 单条序列化超过 `128 KiB` 时截断正文并附加“（内容过长已截断）”后缀，不再整体报错锁死视图。

## 5. 精简 RPC 协议与 App-Server 接线（`yi-agent-app-server`）

### 5.1 能力位与权限门控

- `initialize` 返回单一能力位：`capabilities.side_conversation_v2: bool`（与 `side_gate()` 一致，移除旧 `side_conversation_v1` 与 `side_snapshot_lifecycle_v1`）。
- 所有 `side/*` RPC 必须先过实验开关（关闭返 `-32601 method_not_found`），再过认证与 `Scope::Control` 校验（Observe 设备统一返回权限拒绝）。

### 5.2 RPC 契约（4 个方法 + 3 个定向通知）

所有请求参数 `camelCase` + `#[serde(deny_unknown_fields)]`，响应字段保持 `snake_case`（与现有协议一致），并同步生成 TypeScript 类型。

1. **`side/open`**
   - 入参：`{ parentThreadId: string, requestId: string }`
   - 出参：`{ side_id: string, parent_thread_id: string, status: "idle" | "running", model: string, usage: UsageWire }`
   - 行为：绑定当前连接 `ClientId` 为 `owner`；同 `owner` + 同 `requestId` 幂等返回；其余冲突返回 `side_busy` / `side_closing` / `side_limit` / `parent_changing`。
2. **`side/turnStart`**
   - 入参：`{ sideId: string, requestId: string, text: string }`
   - 出参：`{ side_id: string, turn_id: string }`
   - 行为：仅 `owner` 可调；委托 `SideManager::start_turn`。
3. **`side/turnInterrupt`**
   - 入参：`{ sideId: string, turnId?: string }`
   - 出参：`{ ok: true }`
   - 行为：仅 `owner` 可调；过 `Closing` 检查；停止本轮不销毁旁问。
4. **`side/close`**
   - 入参：`{ sideId?: string, parentThreadId?: string }`（至少提供其一）
   - 出参：`{ state: "closed" | "failed", message?: string }`
   - 行为：仅 `owner` 可调；按 `sideId` 或 `parentThreadId` 关闭活旁问或取消创建中旁问；不存在时幂等返回 `closed`。

**3 个定向通知**（均通过 `BroadcastHub::reply(&owner, frame)` 定向发给创建连接，**不经过 `broadcast_for` / `Feed::Only` / `thread/subscribe`**）：
- `side/itemUpdated`：`{ side_id, seq, item }`（50ms 合并推送全量当前 item）
- `side/turnCompleted`：`{ side_id, seq, turn_id, status, usage, error? }`
- `side/closed`：`{ side_id, parent_thread_id, reason }`（投递套 `SIDE_CLOSED_NOTIFY_BUDGET = 1s` 超时，超时不阻塞资源释放）

### 5.3 App-Server 接线点

1. **`SideAppBridge`**：持有 `Arc<SideManager>`、`BroadcastHub`、`LiveSideParents` 与 `ThreadStore`，实现 `SideEventSink` 将 runtime 事件转为上述 3 个定向通知。
2. **冷热父来源解析**：
   - 活跃父：从 `LiveSideParents` 获取句柄；修复 `LiveParentSource::refresh` 在 `std::sync::Mutex` 内克隆消息后**在锁外**完成统计与快照准备。
   - 冷父：在 `tokio::task::spawn_blocking` 中调用 `ThreadStore::load_for_activation(parent_id)` 读取历史与配置，不 resume、不写盘、不扫项目规则/skills。
3. **父生命周期接线**：
   - `rpc/thread/lifecycle/delete.rs` 中 `thread/clear`（传 `CloseReason::ParentCleared`）与 `thread/delete`（传 `CloseReason::ParentDeleted`）均获取 `ParentChangeGuard`，并在 `live_parents.remove(parent_id)` 清理活跃父句柄；操作成功 `commit()`，失败自动回滚。
4. **连接断开与宿主关闭**：
   - `BroadcastHub` 客户端注销（WS/stdio 断连）时触发 `side_manager.close_for_owner(&client_id, CloseReason::ClientDisconnected)`；
   - `flags/set` 关闭 `side_conversation` 时触发 `side_manager.close_all(CloseReason::FeatureDisabled)`；
   - 传输层 shutdown 时先取消在途 RPC task，再 `side_manager.shutdown().await`。

## 6. 客户端设计（Desktop & CLI/TUI）

### 6.1 Desktop 单活 `useSideSession` Hook

用单个 `desktop/src/hooks/useSideSession.ts`（~400 行）替代原有的 `sideConversation.ts` + `sideSync.ts` + `sideExit.ts` + `useSideConversation.ts` + `useSideConversationController.ts`：

- **单活状态**：只维护当前这一个旁问：`phase: "idle" | "opening" | "open"`、`hostKey`、`parentId`、`sideId`、`items`、`running`、`lastSeq`、`usage`、`error`、`notice`、`closingWarning`。
- **零订阅副作用**：**绝不调用 `thread/subscribe`**，彻底消除对其他线程实时流的覆写；**移除 5 秒 `pollTail`** 与分页逻辑。
- **进入与首问**：
  - 仅在 `capabilities.side_conversation_v2 === true` 且具备 Control 权限时开放入口（去掉 Observe 旁观入口）；
  - 记录 `navRev` 与 `parentId`，发送 `side/open({ parentThreadId, requestId })`；若期间发生导航切换（`navRev` 变化），收到迟到回包后立即静默发 `side/close({ sideId })` 并丢弃结果；
  - 若带首问，在 `side/open` 成功后立即发 `side/turnStart`；若失败，把问题文本回填到输入框草稿并展示错误，不吞问题。
- **退出即销毁**：
  - `/back`、返回按钮、`/side-close`、侧栏切换会话、切换项目/宿主、组件真正卸载（保留 StrictMode 延迟终结判断）全部走唯一的 `closeSide()`；
  - `closeSide()` 立即递增 `navRev`、清空本地旁问状态并返回主视图，同时异步发送 `side/close({ sideId | parentThreadId })`；若返回 `failed` 仅展示可关闭的提示，**不再设置阻塞重入的永久屏障**。
- **交互与边界修复**：
  - 旁问视图的 `SessionErrorBanner` 接通 `onDismiss`（允许用户清除失败轮次红条）；
  - `MessageInput` 的 slash 弹窗点选与回车提交统一先过 `sideInputPolicy`（禁止在旁问里通过弹窗触发 `/compact`、`/clear`、`/fork`）；
  - 收到 `side/itemUpdated` / `side/turnCompleted` 时按 `side_id` 匹配当前活旁问且 `seq > lastSeq` 才应用；收到 `side/closed` 时若匹配当前 `side_id` 则立刻退回主视图并提示原因。

### 6.2 CLI / TUI 薄桥接（`yi-agent`）

- `side_driver.rs` 重写为 `SideManager` 的薄驱动（~350 行），直接复用 `SideManager` 的创建取消、排空、30 分钟空闲扫尾、`ParentChangeGuard` 与 `active_turn` 幂等：
  - 彻底移除 `creation_outcome` 提前 `take()` 竞态、`ledger.accept` 先于 `start_turn` 的污染问题以及 `close()` 失败仍派发 `SideClosed` 的问题。
- **运行中提交保留草稿**：`tui/app.rs` 在提交旁问输入前先检查 `side.running`，运行中直接提示并保留输入框原草稿，不再先清空再被后端拒绝。
- **通道背压诚实提示**：runtime 事件发送遇到 TUI channel 满时，标记截断并在恢复/回合结束时给出显式提示，不再静默落回 `Idle`。
- **实验开关动态生效**：进入 `/side` 时实时检查 `yi_agent_flags::is_enabled`，不再仅在进程启动时读一次。

## 7. 顺带修复缺陷验收清单

| 编号 | 原缺陷 | 本设计修复方式 | 验证方式 |
|---|---|---|---|
| D-P0-1 | Desktop `reconcile` 调 `thread/subscribe` 覆写全局流 | 服务端改定向 `BroadcastHub::reply`，前端删 `subscribeParent` | Desktop vitest 断言整个 side 周期零 `thread/subscribe` 调用 |
| D-P0-2 | Desktop 退出卡死 `closing` 永久锁死父会话 | 删 `SideExitCoordinator` 与 `closing` 屏障，`side/close` 有界排空直返终态 | vitest 模拟运行中 `/back` 后立即重开 `/side` 成功 |
| D-P0-3 | Desktop 5s `pollTail` 误判失步并拒发 | 删 `pollTail` 与 `ReplayStore` | vitest 覆盖连续 `side/itemUpdated` 流式帧不触发重拉 |
| D-P0-4 | Desktop 失败轮次红条不可关闭 | 旁问 `SessionErrorBanner` 接通 `onDismiss` | vitest 断言点击 dismiss 清除 `error` |
| D-P1-1 | Desktop 弹窗选 slash 绕过 `sideInputPolicy` | `MessageInput` 弹窗分支统一走 `sideInputPolicy` | vitest 断言旁问内弹窗无法执行 `/compact`/`/clear` |
| A-P0-1 | `begin_parent_change` 与 `LiveSideParents::remove` 未接线 | 在 `thread/clear`、`thread/delete` 接入 `ParentChangeGuard` 与 `remove` | App-Server 集成测试：活旁问期间 `thread/clear` & `thread/delete` 收到 `side/closed` |
| A-P0-2 | `Phase::Failed` 不可达 + `retry_cleanup` 零调用永久占槽 | 删磁盘清理与收据机，改内存 `Semaphore(8)`；失败保持隔离可重试 | Runtime 单元测试：模拟 `runner.close()` 超时不放槽，重试成功后放槽 |
| A-P0-3 | App-Server 从未执行空闲超时回收 | `SideManager` 统一后台 30m 空闲 sweep | Runtime 单元测试（tokio pause clock）：空闲超时自动销毁并释放配额 |
| A-P0-4 | 冷父在 Tokio worker 同步读 256 MiB+ | 删 `side_cold.rs`，`spawn_blocking` 调 `ThreadStore::load_for_activation` | App-Server 集成测试：冷父 open 成功且未阻塞异步任务 |
| A-P1-1 | `interrupt` 绕过 closing、`LiveParentSource::refresh` 持锁计算、单条 >128 KiB 锁死 | `SideManager` 统一查状态；`refresh` 锁外计算；transcript 超限截断 | 对应单元测试 |
| R-P1-1 | 快照尾 `Role::User` 与首问形成连续 `Role::User` | 边界提示并入 system prompt，确保角色交替 | 单元测试：跑真实 Anthropic 请求转换器不产生连续 `user` |
| T-P0-1 | TUI `creation_outcome` 竞态、ledger 污染、`close()` 谎报、运行中丢草稿 | TUI 切 `SideManager` + 提交前 running 预检 | TUI 单元测试覆盖全部 4 个场景 |

## 8. 实施分阶段与门禁

按依赖自底向上分 5 个阶段，确保每阶段可独立编译验证：

1. **阶段 1：删除死代码与 `yi-agent-tools/src/side_read/`**
2. **阶段 2：重构 `yi-agent-runtime::side_conversation`（引入 `SideManager`、内存配额、system prompt 边界、transcript 截断）**
3. **阶段 3：重构 `yi-agent-app-server`（删 `tickets`/`replay`/`lifecycle`/`side_cold`，落地 `SideAppBridge`、4 RPC + 3 定向通知、接入 `clear`/`delete`/断连/flag）**
4. **阶段 4：重构 `yi-agent` TUI（`side_driver.rs` 切 `SideManager`、修草稿/背压/动态 flag）**
5. **阶段 5：重构 `desktop`（落地 `useSideSession`、清旧文件、更新 TS bindings、修红条/弹窗策略）并跑全量 `just ci` + `desktop` 测试构建**

每个阶段完成后，同步更新 `docs/project-management/` 下对应模块进度，并在最终合并前完成 `cargo fmt --all`、`just ci`、`desktop` 的 `npm test && npm run build` 验证。
