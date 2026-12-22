# 普通会话间异步互聊设计（Session Messaging）

日期：2026-12-21
状态：待审阅
模块：`yi-agent-flags`、`yi-agent-app-server`、`desktop`

---

## 1. 背景与目标

当前 `yi-agent` 的跨会话通信仅存在一条路径：在开启 `lead_agent` 实验开关后，同项目内的普通会话只能通过项目组长（`ask_lead` / `lead_send_message`）中转，普通会话之间无法直接沟通，且严格限制在同一项目目录内。

在实际多仓协作场景（例如一个会话在前端仓库修改界面，另一个会话在后端仓库调整接口）中，用户希望两个普通会话能够**跨项目直接互相发消息**，而不必通过人肉复制粘贴或项目内组长中转。

### 1.1 目标

1. **跨项目全局发现与异步通信**：同一 `app-server` 实例下，不同项目的普通会话可通过 `list_sessions` 互相发现，并通过 `send_to_session` 直接异步互发消息。
2. **上下文边界清晰**：仅提供「发现 + 发消息」，不提供直接读取对方聊天记录的工具；想知道对方上下文时通过发消息询问。
3. **复用既有投递底座**：底层投递直接复用 `ServeLauncher::deliver_prompt_to_thread(..., is_lead_target = false)`，天然继承运行中插话（mid-turn interjection）、竞态兜底开新轮、热空闲唤醒与冷启动恢复历史。
4. **独立实验功能门控**：整个功能纳入 `yi-agent-flags` 独立实验开关 `session_messaging`（默认关闭、仅 dev 构建可开），与 `lead_agent` 完全解耦。
5. **双向防循环熔断**：对任意会话对提供连续自动交互上限保护，防止两个会话陷入无人值守乒乓循环。

### 1.2 非目标

- 不提供阻塞等待对方回复的同步调用模式（避免长 turn 阻塞与 A↔B 互等死锁）。
- 不提供跨会话直接读聊天记录的工具（`read_session` 等）。
- 不改变 subagent daemon 的隔离不变量（`two_conversation_roots_do_not_share_children_or_reach_across` 保持不变）。
- 不将看板卡片会话或项目组长会话纳入本通道收发范围。
- 不在 TUI/CLI 中提供跨会话互聊（本能力依赖 `app-server` 持有跨项目 `WorkspaceIndex` 与主循环会话表）。

---

## 2. 实验开关门控

### 2.1 Flag 注册（`yi-agent-flags/src/registry.rs`）

新增独立实验开关常量与注册项：

```rust
pub const SESSION_MESSAGING_FLAG: &str = "session_messaging";
```

| 字段 | 值 |
|---|---|
| `name` | `"session_messaging"` |
| `summary` | `"会话互聊：允许不同项目的普通会话互相发现并异步发送消息"` |
| `owner` | `"yichen"` |
| `expires_on` | `"2027-06-30"` |
| `default` | `false` |

遵循 `yi-agent-flags` 既有约束：
- `release` 构建下由 `Source::BuildKind` 硬闸强制返回 `false`。
- `dev` 构建下可通过 Desktop「设置 -> 实验功能」页、`yi-agent flags set session_messaging on`、修改 `$YI_AGENT_HOME/flags.json` 或环境变量 `YI_AGENT_FLAG_SESSION_MESSAGING=1` 开启。

### 2.2 实时门控闭包 `PeerMessagingGate`

在 `yi-agent-app-server/src/peer_messaging.rs`（或独立小模块 `peer_gate.rs`）定义与 `LeadGate` 同构的实时判定闭包：

```rust
pub type PeerMessagingGate = Arc<dyn Fn() -> bool + Send + Sync>;
```

- 生产入口 `from_process_environment()` 每次调用实时读取 `yi_agent_flags::is_enabled(SESSION_MESSAGING_FLAG)`。
- 测试入口支持注入固定布尔或 `Arc<AtomicBool>` 模拟运行中热切换。
- **双点门控**：
  1. **工具装配点**（`server/assembly.rs::build_runtime_tooling`）：仅当 `is_session_messaging_enabled(peer_gate)` 为 `true`，且当前会话是普通会话（`!is_lead && !is_driver_worktree(session_cwd)`）时，才注册 `list_sessions` 与 `send_to_session`。
  2. **执行消费点**（`list_sessions` 调用时 + 主循环 `PeerInbox` 分支处理 `send_to_session` 时）：实时复查开关；若老会话在开关关闭前已装配工具，调用时直接返回可读错误「会话互聊实验功能未开启。」。

---

## 3. 模型工具契约

仅在 `app-server` 的普通会话中注册以下两个工具（均不修改 `yi-agent-subagent` 的 `send_message`）：

### 3.1 `list_sessions`

- **用途**：发现当前 `app-server` 下所有可对话的普通会话元信息（不含聊天正文）。
- **元数据**：`read_only: true`、`requires_confirmation: false`。
- **入参 Schema**：
  ```json
  {
    "type": "object",
    "properties": {
      "project": {
        "type": "string",
        "description": "Optional case-insensitive substring filter matched against project path or directory name."
      },
      "limit": {
        "type": "integer",
        "minimum": 1,
        "maximum": 100,
        "description": "Maximum number of sessions to return (default 30, max 100)."
      }
    },
    "additionalProperties": false
  }
  ```
- **扫描范围与过滤**：
  - 扫描 `WorkspaceIndex::picker_list()` 中的全部项目目录（已自动排除 `.worktrees/<namespace>/<slug>` 驱动/看板 worktree）。
  - 过滤排除：当前会话自身（`thread_id == self_thread_id`）、组长会话（`is_lead_meta`）、以及任何落在驱动 worktree 下的会话。
  - 状态判定：查询只读的活跃会话状态视图（或 `LiveSessions` + `active_turn_id` 快照），标记为 `"running"` / `"idle"` / `"cold"`。
  - 按 `updated_at` 倒序排列并截断至 `limit`。
- **返回格式**（JSON 字符串）：
  ```json
  {
    "sessions": [
      {
        "thread_id": "thread-...",
        "title": "后端 API 调整",
        "cwd": "/path/to/backend",
        "project": "backend",
        "status": "idle",
        "updated_at": 1766300000
      }
    ]
  }
  ```

### 3.2 `send_to_session`

- **用途**：向指定普通会话发送一条异步消息，等待主循环确认入队/唤醒后立即返回，不等待对方回复。
- **元数据**：`read_only: false`、`requires_confirmation: false`。
- **入参 Schema**：
  ```json
  {
    "type": "object",
    "properties": {
      "thread_id": {
        "type": "string",
        "description": "Target session thread_id (obtain via list_sessions)."
      },
      "message": {
        "type": "string",
        "description": "Non-empty message body to deliver asynchronously."
      }
    },
    "required": ["thread_id", "message"],
    "additionalProperties": false
  }
  ```
- **投递回执与超时**：
  - 通过 `PeerInbox` 向主循环投递并等待 `oneshot` 回执，超时上限 **15 秒**（`PEER_ACTION_TIMEOUT`）。
  - 回执仅确认「消息已成功进入目标会话（已插话 / 已唤醒 / 已启动）」或给出明确失败原因。
- **对方收到的消息格式**：
  ```text
  [来自会话 <from_thread_id> | <from_title> @ <from_project>] <message>
  ```
  其中 `<from_title>` 优先取发送方当前会话标题，缺失时省略 ` | <from_title>`；`<from_project>` 取发送方 `cwd` 的末段目录名。该前缀让接收方模型明确知道来信者 ID，便于直接用 `send_to_session` 回复。

---

## 4. 后端架构与数据流

### 4.1 独立通道 `PeerInbox`（`yi-agent-app-server/src/peer_messaging.rs`）

设计为与 `LeadActionInbox` 同构但完全解耦的独立模块：

```rust
pub struct PeerMessageRequest {
    pub from_thread_id: String,
    pub from_cwd: PathBuf,
    pub to_thread_id: String,
    pub message: String,
    pub reply: oneshot::Sender<Result<String, String>>,
}

#[derive(Clone)]
pub struct PeerInbox {
    tx: mpsc::Sender<PeerMessageRequest>,
    rx: Arc<std::sync::Mutex<Option<mpsc::Receiver<PeerMessageRequest>>>>,
}
```

- 通道容量 **64**；工具侧使用 `try_send`，队列满时立即返回错误「会话消息队列已满，请稍后重试。」，绝不在 turn 内无限等待，也不阻塞主循环。
- `take_receiver()` 在 `server/transport/mod.rs` 主循环启动时取出唯一接收端。

### 4.2 主循环路由与目标校验

在 `server/transport/mod.rs` 的主 `select!` 中新增 `Some(req) = peer_rx.recv()` 分支，由独立处理函数 `handle_peer_message` 串行执行（保持「主循环独占 `&mut threads`」不变量）：

1. **实时开关检查**：`!is_session_messaging_enabled(peer_gate)` → 回错「会话互聊实验功能未开启。」。
2. **参数与自发校验**：
   - `message.trim().is_empty()` → 回错「消息内容不能为空。」。
   - `from_thread_id == to_thread_id` → 回错「不能向当前会话自身发送消息。」。
3. **目标会话定位（跨项目）**：
   - 优先查内存 `threads.get(&to_thread_id)`（热会话），取出其 `cwd` 与角色。
   - 内存未命中时，遍历 `workspaces.picker_list()` 调用 `ThreadStore::read_meta(&to_thread_id)` 定位冷会话所属 `cwd` 与 `ThreadMeta`。
   - 均未命中 → 回错「未找到目标会话 `<id>`。」。
4. **目标类型边界校验**：
   - 目标 `cwd` 命中 `is_driver_worktree` → 回错「目标会话是看板卡片会话，禁止直接发送消息。」。
   - 目标 `is_lead_meta` → 回错「目标会话是项目组长会话，请勿通过普通会话互聊通道发送。」。
5. **熔断检查**：调用 `peer_exchange_guard.check(&from_thread_id, &to_thread_id)`，超限直接拒绝。
6. **拼装来源前缀并复用投递原语**：
   - 读取发送方当前标题与项目名，构造 `[来自会话 ...] <message>`。
   - 调用 `ServeLauncher::deliver_prompt_to_thread(build_agent, target_cwd, &to_thread_id, false, formatted_text)`：
     - **热 + 运行中**：走 `interject_hot_running`（mid-turn 插话，广播 `turn/interjectionQueued`，背压上限 16，竞态未消费自动通过 `FallbackPrompt` 开新轮）；
     - **热 + 空闲**：走 `dispatch_prepared_turn(announce = true)`，占位并广播 `TurnStarted`、`ThreadStatusUpdated(Running)`、`ItemStarted(UserMessage)`；
     - **冷会话**：从磁盘载入历史与 `extra_roots`，启动 driver 并开启新轮。
7. **成功才计数**：投递返回 `Ok(_)` 后调用 `peer_exchange_guard.increment(&from_thread_id, &to_thread_id)`，并通过 `req.reply` 回传成功说明。

---

## 5. 双向防循环熔断 `PeerExchangeGuard`

在 `yi-agent-app-server/src/peer_messaging.rs` 实现内存态双向熔断器：

- **键空间**：无序会话对 `PeerPair(String, String)`，构造时规范化为 `(min(a, b), max(a, b))`，保证 `A -> B` 与 `B -> A` 共享同一计数。
- **默认上限**：`PEER_MAX_AUTO_EXCHANGES: u32 = 6`（与组长默认值一致）。
- **计数规则**：
  - 投递前 `check(a, b)`：若当前计数 `>= 6`，返回错误：
    「已达到与会话 `<target>` 的连续自动交互上限（6 次），为防止循环已暂停自动投递，请等待用户介入。」
  - 仅在 `deliver_prompt_to_thread` 返回成功后调用 `increment(a, b)`（`saturating_add(1)`），投递失败不消耗配额。
- **重置规则**：
  - 用户在任意会话 `thread_id` 发起新一轮对话时（`rpc/turn.rs`），调用 `peer_exchange_guard.reset_thread(thread_id)`，清除所有包含该 `thread_id` 的会话对计数。
  - 会话被删除时（`rpc/thread/lifecycle/delete.rs` 与 `lead_actions.rs::delete_thread`），同步调用 `reset_thread(thread_id)` 避免残留条目。
- **生命周期**：仅存活于主循环内存，进程重启自然清零。

---

## 6. 前端与 UI 呈现

1. **零新增通信协议**：因底层完全复用 `deliver_prompt_to_thread(..., false)`，目标会话收到消息时自动触发既有 `turn/started`、`turn/interjectionQueued`、`thread/status/updated` 与 `item/started(userMessage)`，侧栏状态、气泡渲染与未读提示零额外改动。
2. **实验功能设置页**：`SettingsFlagsTab.tsx` 通过 `flags/list` 动态渲染注册表，新增 `session_messaging` 后在 dev 构建的「设置 -> 实验功能」页自动出现开关项。
3. **工具调用卡片摘要**：在 `desktop/src/lib/toolSummary.ts` 与 i18n 文案中为 `list_sessions` 与 `send_to_session` 补充简洁的一行摘要（例如展示目标会话 ID 或项目过滤词）。

---

## 7. 测试与验收计划

1. **Flag 与门控单测**（`yi-agent-flags` + `yi-agent-app-server`）：
   - `session_messaging` 已注册、默认 `false`、非 dev 构建恒关。
   - 开关关闭时普通会话不注册 `list_sessions` / `send_to_session`；开启时普通会话注册，组长会话与看板卡片会话不注册。
   - 运行中热关闭开关，既有工具调用立即返回未开启错误。
2. **跨项目发现单测**（`list_sessions`）：
   - 在 2 个不同项目目录创建普通会话、组长会话、看板卡片会话；验证 `list_sessions` 跨项目返回全部普通会话，排除自身、组长与看板卡片，且 `project` 过滤与 `limit` 生效。
3. **三态投递集成测试**（`send_to_session`）：
   - **热空闲**：跨项目投递唤醒目标并广播 `TurnStarted` + `Running` + 带来源前缀的 `UserMessage`。
   - **热运行中**：跨项目投递走 mid-turn 插话，广播 `turn/interjectionQueued`；验证竞态回退开新轮不丢消息。
   - **冷会话**：目标未在内存时恢复磁盘历史后唤醒运行，不丢失此前对话上下文。
   - **目标拒绝**：自发、目标不存在、目标是组长、目标是看板卡片均返回明确错误且不触发投递。
4. **熔断与重置测试**：
   - A→B 与 B→A 交替累计 6 次均成功，第 7 次被拒；
   - 用户在 A 或 B 任一侧发起一轮后，计数清零，可重新互发；
   - 删除会话后对应会话对计数被清理。
5. **不变量回归**：
   - 既有 `two_conversation_roots_do_not_share_children_or_reach_across` 与 `lead` 测试全绿。
