# 实验功能：可折叠的 Agent 执行过程与耗时展示设计文档

- **日期**：2026-12-27
- **状态**：待实现（已规划实现计划并投递看板）
- **Feature Flag**：`collapsible_turn_process`（`yi-agent-flags`，`default: false`，dev-only，绝不直接进主线）

---

## 1. 背景与目标

在长链路 Agent 开发任务中，用户发出一条请求后，Agent 往往会经历多轮思考（`thinking` / `reasoning`）、多次工具调用（`toolCall`）以及若干中间进度播报（`agentMessage`），最后才给出完整的总结报告。

当前主线对话流会将上述全部中间条目平铺展示，导致：
1. 对话界面冗长，用户很难一眼定位「我提了什么需求」和「Agent 最终交付了什么报告」；
2. 用户难以直观感知 Agent 为这次任务实际投入了多少开发工作时间。

本设计将「可折叠的 Agent 执行过程与耗时展示」作为 `yi-agent-flags` 中的**实验功能（`collapsible_turn_process`）**引入，**严禁直接进入主线**。

### 1.1 核心目标

1. **严格实验开关门控**：在 `yi-agent-flags` 中注册 `collapsible_turn_process`（`default: false`，`expires_on: "2027-06-30"`，dev-only）。release/nogit 构建下恒为关闭；dev 构建下默认关闭，仅在「设置 -> 实验功能」中手动开启后生效。开关关闭时，`ChatView` 走原有渲染分支，DOM 结构与主线逐字节一致、零行为变更。
2. **最干净的交互界面（用户请求 -> 可折叠过程 -> 最终报告）**：
   - **执行中**：紧跟用户请求下方展示可折叠的执行过程区域，**默认展开**，实时完整呈现 Agent 的全部执行过程（思考、工具调用、中间说明文本、过程提示等），标题栏实时递增显示已耗时（如「正在执行 · 18 秒」）。
   - **执行完毕**：一旦该回合结束，折叠区域**自动收起**。用户主视野里只保留「用户发出的请求」、「一行简洁的耗时折叠标题栏」和「Agent 的最终报告」。用户随时可点击标题栏展开回看完整执行过程，或再次收起。
3. **标题体现工作量（全场景准确耗时）**：
   - 折叠区标题直接展示本回合实际开发耗时（如「已用时 2 分 34 秒」/「Worked for 2m 34s」），直观体现工作量。
   - **实时执行中**、**刚执行完**、**刷新/重开历史会话后**三种场景下耗时均准确可靠，不依赖纯前端猜测。
   - 对于功能上线前的旧历史会话（无耗时落盘记录），优雅降级为不显示伪造时长（如「查看执行过程 · N 步」）。
4. **不破坏既有对话流基础设施**：兼容 `ChatView` 的虚拟窗口化（`useTranscriptWindow`）、高度账本（`heightBook`）、滚动锚点恢复（`useTranscriptScroll`）与 `Cmd+F` 会话内搜索（命中被折叠的过程项时自动展开该回合）。

### 1.2 非目标（Out of Scope）

- 不修改主线默认渲染行为（不进 `preferences.json` /「特色功能」Tab，待实验验证后再评估毕业）。
- 不更改 TUI 或移动端（iOS/Android）的对话流渲染（但后端协议新增字段均为可选，保证全端 100% 向后兼容）。
- 不在旁支对话（side conversation）中启用折叠分组（仅作用于主对话流 `ChatView`）。
- 不回溯伪造旧历史会话中未记录的每轮耗时。

---

## 2. 总体架构

```text
yi-agent-flags (REGISTRY: collapsible_turn_process, default=false, dev-only)
       │
       └──► Desktop 前端 (本机槽位 flags/list 读取 + flags/set 写后热回灌)
                 └──► App.tsx -> MainLayout -> ChatView(collapsibleTurnProcessEnabled)

后端耗时采集与持久化（协议与存储 100% 向后兼容，所有新字段可选）：
  server/turn/mod.rs (记录 started_at + Instant)
       ├──► Notification::TurnStarted { ..., started_at?: i64 }
       ├──► PartialTurn { ..., started_at?: i64 } (.partial.json)
       ├──► Translator::finish_turn -> Notification::TurnCompleted { ..., started_at?: i64, duration_ms?: u64 }
       └──► persist_and_finish_turn -> SQLite thread_turn_timings(thread_id, turn_id, started_at, completed_at, duration_ms)
                 └──► thread/readItems -> { ..., turnTimings?: TurnTimingWire[] }

前端纯函数投影与折叠展示（flag 关闭时零调用）：
  Session (新增 turnTimings: Map<string, TurnTiming> 与 activeTurnId/activeTurnStartedAt)
       └──► desktop/src/lib/turnProcessGroup.ts (纯函数按 userMessage 划分回合 -> processItems + finalReport)
                 └──► desktop/src/components/TurnProcessFold.tsx (可折叠容器 + 实时/静态耗时标题栏)
                           └──► ChatView.tsx (仅 flag=true 时启用分组包装；flag=false 走原样路径)
```

---

## 3. 详细设计

### 3.1 实验功能 Flag 门控

#### 3.1.1 后端注册（`yi-agent-flags`）

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 新增：

```rust
/// 对话流中将每轮 Agent 执行过程收进可折叠区域并展示耗时的实验开关。dev-only，默认关闭。
pub const COLLAPSIBLE_TURN_PROCESS_FLAG: &str = "collapsible_turn_process";
```

在 `REGISTRY` 中追加：

```rust
FlagDef {
    name: COLLAPSIBLE_TURN_PROCESS_FLAG,
    summary: "折叠执行过程：执行中展开完整过程，完成后自动折叠并展示本轮开发耗时，仅保留用户输入与最终报告",
    owner: "yichen",
    expires_on: "2027-06-30",
    default: false,
},
```

- 严格遵守 `every_flag_defaults_to_off`、`names_are_unique_and_snake_case`、`no_flag_is_past_its_expiry_date` 约束。
- `flags/list`、`flags/set`、`SettingsFlagsTab` 和 `yi-agent flags` CLI 会自动暴露该开关，无需额外后端 gate。

#### 3.1.2 前端读取与热切换（本机槽位）

由于「折叠执行过程」属于纯本机 UI 呈现实验，按 `clientRegistry.forGlobalReads()`（本机槽位）语义读取：

1. **握手加载（`desktop/src/hooks/useHandshakeRecovery.ts`）**：
   - 在 `useHandshakeRecovery` 中从 `globalReader` 读取 `flags/list`（若 `globalReader === client`，直接复用既有 `flags/list` 结果，不重复发 RPC；若当前活动槽位是远端，则单独向 `globalReader` 读一次 `flags/list` 获取本机 UI 实验开关）。
   - 解析 `collapsible_turn_process`：`=== true` 才启用；缺失、失败或 `-32601`（release 构建）一律 fail-closed 为 `false`。
   - 用 `collapsibleTurnProcessTouchedRef` 防止迟到的握手响应覆盖用户在「设置 -> 实验功能」中刚手动拨动的开关。
2. **热切换（`desktop/src/App.tsx`）**：
   - 在 `App.tsx` 新增 `collapsibleTurnProcessEnabled` 状态（初值 `false`）及 `collapsibleTurnProcessTouchedRef`。
   - 在 `flagsCall`（`App.tsx`）执行 `flags/set` 并重读本机 `flags/list` 后，同步 `setCollapsibleTurnProcessEnabled(read("collapsible_turn_process"))` 并置 `touchedRef = true`，实现设置页拨动后立即生效、无需重启。
3. **向下透传**：`App.tsx` -> `MainLayout` -> 主对话 `ChatView`（prop `collapsibleTurnProcess?: boolean`，默认 `false`）。旁支对话 `ChatView` 不传该 prop（恒为 `false`）。

---

### 3.2 每回合耗时采集、协议与持久化（Rust 后端）

#### 3.2.1 持久化表（SQLite `thread_db.rs`）

在 `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs` 的 `open_conn` 幂等建表语句中新增：

```sql
CREATE TABLE IF NOT EXISTS thread_turn_timings (
    thread_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    completed_at INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    PRIMARY KEY (thread_id, turn_id)
);
```

同步维护生命周期：
- `ThreadDb::append_turn`：在同一 SQLite 事务内，当 `TurnLine::Turn` 携带 `turn_id` 与有效 timing（`started_at`、`completed_at`、`duration_ms`）时，`INSERT OR REPLACE INTO thread_turn_timings`。
- `ThreadDb::read_turn_timings(thread_id)`：查询该会话所有已落盘的 `TurnTimingRecord`，按 `started_at ASC` 排序返回。
- `ThreadDb::delete_thread`：同步 `DELETE FROM thread_turn_timings WHERE thread_id = ?1`。
- `ThreadDb::fork_thread` / `thread_store/fork.rs`：分叉会话时按新 `thread_id` 复制对应的 `thread_turn_timings` 记录（或随 `TurnLine` 写入）。

#### 3.2.2 存储结构兼容扩展（`thread_store/turns.rs`）

新增结构体 `TurnTimingRecord`（实现 `Serialize, Deserialize, Clone, Debug, PartialEq, Eq`）：

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTimingRecord {
    pub turn_id: String,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}
```

- `TurnLine::Turn` 增加 4 个向后兼容的可选字段（均带 `#[serde(default, skip_serializing_if = "Option::is_none")]`）：
  `turn_id: Option<String>`、`started_at: Option<i64>`、`completed_at: Option<i64>`、`duration_ms: Option<u64>`。
- `PartialTurn` 增加 `#[serde(default, skip_serializing_if = "Option::is_none")] pub started_at: Option<i64>`。
- `ReadItemsPage` 与 `LoadedThread` 增加 `pub turn_timings: Vec<TurnTimingRecord>`。`read_items_page` 返回已提交的 `thread_turn_timings`，若存在未提交的 `.partial.json` 且带有 `started_at`，也追加一条 `completed_at: None, duration_ms: None` 的进行中记录。

#### 3.2.3 Turn 生命周期与单调时钟计算

1. **起轮记录**：在 `server/turn/mod.rs`（`prepare_turn_core`）及 `launcher.rs` / `lead_actions.rs` 起轮时捕获：
   - `started_at: i64 = now_millis()`（墙钟 epoch 毫秒，供展示与落盘）；
   - `started_instant: Instant = Instant::now()`（单调时钟，防墙钟回拨导致负耗时）。
   - 通过 `PreparedTurn` 和 `TurnPrompt` 传递给 `turn_driver.rs` 与 `Translator`。
2. **`Translator` 修复与扩展（`translate.rs`）**：
   - `Translator` 新增 `started_at: Option<i64>`、`started_instant: Option<Instant>`、`duration_ms: Option<u64>`。
   - `set_turn` 接收 `started_at` 与 `started_instant`，并**显式重置 `completed_at = 0` 与 `duration_ms = None`**（顺带消除复用 `Translator` 时读到上一轮 `completed_at` 的既有隐患）。
   - `finish_turn` 计算 `duration_ms`：优先用 `started_instant.elapsed().as_millis() as u64`，若无 `Instant` 则用 `completed_at.saturating_sub(started_at).max(0) as u64`。
3. **协议通知与 RPC（`protocol.rs`、`rpc/thread/content/mod.rs`）**：
   - `Notification::TurnStarted` 增加可选字段：
     ```rust
     #[serde(default, skip_serializing_if = "Option::is_none")]
     #[ts(optional)]
     started_at: Option<i64>,
     ```
   - `Notification::TurnCompleted` 增加可选字段：
     ```rust
     #[serde(default, skip_serializing_if = "Option::is_none")]
     #[ts(optional)]
     started_at: Option<i64>,
     #[serde(default, skip_serializing_if = "Option::is_none")]
     #[ts(optional)]
     duration_ms: Option<u64>,
     ```
   - `thread/readItems` 响应（`read_items_result`）新增可选键 `turnTimings`：当列表为空时**不输出该键**（`skip_serializing_if` / 条件插入），保证旧历史与老测试的 JSON 响应逐字节不变。
   - 同步通过 `ts-rs` 导出更新 `desktop/src/lib/generated/Notification.ts`（及新增 `TurnTimingWire.ts` 若适用）。

---

### 3.3 前端状态管理（`Session`）

在 `desktop/src/lib/session.ts` 的 `Session` 类中扩展轻量耗时表（不改变 `items` 数组结构与 `structuralVersion` 语义）：

```ts
export interface TurnTiming {
  turnId: string;
  startedAt: number;
  completedAt?: number;
  durationMs?: number;
}
```

- `Session` 维护：
  - `turnTimings: Map<string, TurnTiming> = new Map()`
  - `activeTurnId: string | null = null`
- 更新规则：
  - `apply(turn/started)`：记录 `activeTurnId = params.turn_id`，写入 `turnTimings.set(turn_id, { turnId, startedAt: params.started_at ?? Date.now() })`。
  - `apply(turn/completed)`：将对应 `turn_id` 的记录补全 `completedAt` 与 `durationMs`（优先使用服务端 `params.duration_ms`；若老服务端未下发，则按 `Math.max(0, (params.completed_at ?? Date.now()) - existing.startedAt)` 兜底）；清空 `activeTurnId = null`。
  - `adoptTurnTimings(timings: TurnTiming[])`：在 `thread/readItems` 回包后合入历史与进行中的 timing 记录（已有 live 终态记录时不被旧快照覆盖）。
  - `reset()` / `evictTranscript()`：清空 `turnTimings` 与 `activeTurnId`。

---

### 3.4 Turn 归组与最终报告判定（纯函数投影）

新建纯函数模块 `desktop/src/lib/turnProcessGroup.ts`，**不修改 `Session.items`**，只在 `collapsibleTurnProcess === true` 时被调用。

#### 3.4.1 回合切分规则

扫描 `items`：
- 遇到 `item.type === "userMessage"` 开启一个新回合（`TurnSegment`）：
  - **特殊情况：连续插话（interjection）或连续用户消息**：若上一回合处于同一执行流中且后面没有新的 `agentMessage` 之前又出现 `userMessage`，该 `userMessage` 作为独立气泡留在其原位置，开启新的分段，保证用户的每一条输入都清晰可见、永不被折叠。
  - 从 `userMessage.id` 提取 `turnId`：若匹配 `/^user-(.+)$/`，则 `turnId = match[1]`（与后端 `opening_user_item` 的 `format!("user-{turn_id}")` 精确对齐）；若是本地乐观气泡 `local-*` 且为最后一个活跃回合，则回退绑定 `session.activeTurnId`。
- 位于 `items` 开头、第一个 `userMessage` 之前的条目（如系统提示、历史分页截断的残余前半段）：作为顶层 `standalone` 条目原样渲染，不强行包进折叠区。

#### 3.4.2 过程项 vs 最终报告判定

对每个回合内紧跟在 `userMessage` 之后的条目列表 `bodyItems`：

1. **回合进行中（`isActive === true`，即最后一个回合且 `turnActive === true`）**：
   - 执行尚未结束，还不能确定哪条 `agentMessage` 是最终报告。
   - **全部 `bodyItems` 都归入 `processItems`**，`finalReportIndex = null`。
   - 折叠区处于**展开态**，用户实时看到完整的思考、工具调用和输出流。
2. **回合已完成（`isActive === false`）**：
   - 从 `bodyItems` 末尾向前找最后一条 `type === "agentMessage"` 的条目：
     - **若存在且前面还有至少 1 条其他过程项**（`thinking` / `reasoning` / `toolCall` / 更早的 `agentMessage` / `notice`）：
       - 该最后一条 `agentMessage` 成为 `finalReport`（展示在折叠区下方，始终可见）；
       - 它之前的全部条目归入 `processItems`（收进折叠区）；
       - 它之后的 `notice`（例如 `/compact` 或系统提示）作为 `trailingItems` 原样展示在最终报告下方。
     - **若只有 1 条 `agentMessage` 且没有任何过程项**（简单一问一答，没有思考也没有工具调用）：
       - 不渲染多余的空折叠区！直接渲染用户输入 + 该 `agentMessage`（最干净，零视觉噪音）。
     - **若没有 `agentMessage` 但有过程项**（例如回合被用户中断或出错，只跑了几个工具调用）：
       - 所有过程项归入 `processItems`，`finalReport = null`，折叠区默认收起（若回合以 `failed` 结束，错误横幅依然在外部清晰可见）。

---

### 3.5 折叠区 UI 与交互规范（`TurnProcessFold.tsx`）

新建组件 `desktop/src/components/TurnProcessFold.tsx` 与耗时格式化工具 `desktop/src/lib/formatDuration.ts`。

#### 3.5.1 自动展开 / 自动折叠状态机

每个回合的折叠区以 `groupKey`（该回合 `userMessage.id`）为稳定标识：
- **默认状态**：
  - 进行中回合（`isActive === true`）：**展开**（`expanded = true`）。
  - 已完成回合（`isActive === false`）：**折叠**（`expanded = false`）。
- **状态转换**：
  - 当某回合从 `isActive: true` 变为 `isActive: false`（收到 `turn/completed`）时，若用户**未在执行完毕前显式固定展开**，则**自动折叠**。
  - 用户点击标题栏切换展开/折叠状态，记录在该组件/视图层的 `manualOverrides: Map<string, boolean>` 中（按 `threadId` 隔离，切换会话重置）。
  - 当 `isActive` 从 `true` 变为 `false` 时，清除该回合在执行中产生的手动覆盖，确保「执行完毕自动折叠」的核心体验可靠触发。

#### 3.5.2 标题栏文案与耗时格式化

`formatDuration.ts`（支持中英文 i18n，见 `zh/shell.ts` 与 `en/shell.ts`）：
- `< 1s`：`< 1 秒` / `< 1s`
- `1s ~ 59s`：`12 秒` / `12s`
- `1m ~ 59m`：`2 分 34 秒` / `2m 34s`（整分时 `2 分钟` / `2m`）
- `>= 1h`：`1 小时 12 分` / `1h 12m`

标题栏展示（单行紧凑、轻量弱化边框，契合现有 `ReasoningBlock` / `ToolCallCard` 视觉语言）：
- **进行中（展开态）**：旋转/脉动指示点 + 实时跳动计时（`setInterval` 每 1s 更新，仅在 `isActive === true` 时运行，零空闲开销）
  - 中文：`正在执行 · 已耗时 {duration}`
  - 英文：`Working · {duration}`
- **已完成（有耗时数据）**：折叠箭头（`▸` / `▾`）+ 耗时标题 + 可选轻量步数副标签（如工具调用次数）
  - 中文：`已完成开发工作 · 耗时 {duration}`
  - 英文：`Worked for {duration}`
- **已完成（旧历史无耗时数据）**：
  - 中文：`查看执行过程（{count} 步）`
  - 英文：`Execution process ({count} steps)`

#### 3.5.3 与 `ChatView` 窗口化、滚动锚点、搜索的兼容设计

为确保不破坏 `ChatView` 既有的核心契约：

1. **三件行属性唯一来源不变**：
   - `ChatItem` 依然是唯一输出 `data-item-id`、`data-item-index`（绝对下标）、`data-transcript-region` 的节点。
   - `TurnProcessFold` 外壳**不**设置 `data-item-id` / `data-item-index` / `data-transcript-region`，只挂 `data-turn-process-fold={groupKey}` 与 `data-collapsed={expanded ? "false" : "true"}`。
2. **折叠态渲染策略**：
   - 折叠态时，外壳仅渲染单行标题按钮（可访问性 `aria-expanded`）；内部过程项通过 CSS `hidden`（`display: none`）保留或条件收起？
   - **决策**：采用**条件不挂载内部重型内容，但保留极轻量的零高锚点占位**不可取（会破坏 `ChatItem` 内部展开态与搜索 mark）；采用**条件渲染（折叠时不渲染子 `ChatItem`）**会带来极大性能收益（一个 80 步工具调用的回合折叠后 DOM 节点从数百个降为 1 个按钮！）。
   - **针对窗口化与搜索的配套处理**：
     - 窗口化：`HistoryWindow` 仅在 `collapsibleTurnProcess === true` 时渲染分组视图；折叠组的标题按钮始终可见，不参与伪造 `data-item-index`。
     - `Cmd+F` 搜索：在 `ChatView` 的 `activeHit` effect 中，若 `collapsibleTurnProcess === true` 且 `activeHit.itemId` 属于某个当前处于折叠态的 `TurnSegment.processItems`，**自动将该回合展开**（写入 `manualOverrides.set(groupKey, true)`），下一帧 `ChatItem` 挂载并标亮 `mark.search-hit[data-search-active="true"]` 且滚动对位。
     - 锚点恢复：若待恢复的 `anchor.itemId` 落在某个折叠回合的 `processItems` 内，同样自动展开该回合。
     - 贴底跟随：回合结束自动折叠时，内容高度突然变小，调用 `planLayout()` / `followIfAtBottom()` 确保用户平滑看到最终报告，不出现底部大块空白。
3. **主线零侵入保证**：
   - 当 `collapsibleTurnProcess === false`（默认值）时，`ChatView` 完全跳过 `groupTurnProcess()` 调用，直接走现有 `<HistoryWindow>` + `<LiveTail>` 渲染路径，不增加任何 DOM 节点、不增加任何 state 更新。

---

## 4. 错误处理与边界情况

| 场景 | 预期行为 |
|---|---|
| release / nogit 构建 | `flags/list` 返回 `-32601`，前端 fail-closed 为 `false`，实验功能 Tab 不显示，功能完全不可见 |
| dev 构建默认状态 | `collapsible_turn_process` 默认 `false`，与主线完全一致 |
| 简单一问一答（无思考、无工具、仅 1 条 `agentMessage`） | 不渲染空折叠区，直接显示用户消息与回复 |
| 回合被用户 Stop 中断或出错失败 | `turnActive` 变为 `false` 后自动收起过程区，标题展示截至中断/失败时的已耗时；错误横幅照常显示在外部 |
| 用户在执行中点击手动收起折叠区 | 允许用户提前收起；仍可再次点开；执行完毕时保持收起态 |
| 执行中客户端刷新/重连 | 从 `.partial.json` 经 `thread/readItems.turnTimings` 恢复 `started_at`，实时计时器从真实开始时刻续接，不归零 |
| 服务端时钟回拨 | 服务端优先使用 `Instant::elapsed()` 计算 `duration_ms`，回退减法做 `max(0)` 饱和，永不出现负耗时 |
| 旧历史会话（无 `thread_turn_timings`） | 优雅降级显示「查看执行过程（N 步）」，不显示伪造的 0 秒 |
| `Cmd+F` 搜索命中折叠区内的文本 | 自动展开该回合折叠区，标亮并滚动到命中位置 |

---

## 5. 测试与验收计划

1. **Rust 后端单元测试**：
   - `yi-agent-flags`：`collapsible_turn_process` 已注册、`default == false`、格式与过期日合法。
   - `yi-agent-app-server/thread_db` & `thread_store`：`thread_turn_timings` 幂等建表、写入、读取、删除、分叉；旧数据库无表/旧 JSON 无字段 100% 向后兼容；`PartialTurn.started_at` 读写。
   - `yi-agent-app-server/translate` & `server/tests/turn`：`TurnStarted.started_at`、`TurnCompleted.started_at/duration_ms` 下发与落盘一致；`set_turn` 清零旧 `completed_at`；`thread/readItems` 返回 `turnTimings`（无记录时省略该键）。
2. **Desktop 前端单元测试（Vitest）**：
   - `formatDuration.test.ts`：中英文各量级耗时格式化边界值。
   - `turnProcessGroup.test.ts`：单轮/多轮/活跃轮/简单问答/无报告中断轮/插话/历史截断前缀等全部归组边界。
   - `TurnProcessFold.test.tsx`：进行中默认展开 + 实时计时、完成后自动折叠、点击展开/收起、无 timing 降级文案。
   - `ChatView.test.tsx`：
     - `collapsibleTurnProcess={false}` 时零变化；
     - `collapsibleTurnProcess={true}` 时执行中展开、完成后自动折叠仅剩用户输入+耗时条+最终报告；
     - `Cmd+F` 搜索命中折叠内容时自动展开并高亮。
   - `useHandshakeRecovery.test.ts` & `App.test.tsx`：dev 下读取与热切换 `collapsible_turn_process`，release（`-32601`）下 fail-closed 为 `false`。
3. **视觉与端到端验证**：
   - 在 dev 构建下开启 `collapsible_turn_process` 开关，使用 `ui-screenshot` 或本地桌面端验收展开态与折叠态的排版、暗色/亮色主题对比度与滚动体验。
   - 运行 `cargo fmt --all` 与 `just ci` 全绿（含桌面端 Vitest 与 TypeScript 类型检查）。
