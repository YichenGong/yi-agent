# 项目组长会话编排、双向通信与自定义头像设计

日期：2026-12-03
状态：待审阅
承接与修订：
- 修订 [2026-12-02-lead-agent-reshape-design.md](./2026-12-02-lead-agent-reshape-design.md)（在保留实时开关、非阻塞投递与看板只读视野的基础上，补齐会话编排、全异步双向通信、可配置防循环熔断与自定义 emoji 头像）

模块：`yi-agent-app-server`、`yi-agent-flags`、`desktop`

## 1. 背景与目标

2026-12-02 的 reshape 把项目组长（Lead Agent）收敛为稳定的常驻协调者，但在实际使用中仍缺少三项核心闭环：

1. **会话生命周期编排缺失**：组长目前只能只读查看会话，无法自己发起新的普通会话、停跑/关闭已完成的会话，或清理不再需要的临时会话。
2. **通信仍为单向盲发**：普通会话只能用 `ask_lead` 单向发留言，且队列满时静默丢弃；组长也无法主动向普通会话发消息、下发指示或回复确认信息。
3. **组长头像观感与辨识度差**：当前侧栏组长行硬编码一个反色字母 `L` 圆点，视觉突兀且多项目之间无法区分，缺少让用户点击头像直接选择 emoji 替换的能力。

本次设计的目标：

1. **会话生命周期管理**：为组长新增 `lead_create_thread`、`lead_close_thread`、`lead_delete_thread` 三个工具，覆盖本项目全部普通会话（排除组长自身与看板卡片），免人工确认，自动同步侧栏。
2. **全异步双向通信 + 可配置熔断**：新增 `lead_send_message` 工具，将 `ask_lead` 升级为带入队回执的异步投递；在主循环集中维护自动往返熔断计数器，并将熔断上限作为可配置项挂到设置页「实验功能」中的 `lead_agent` 条目下。
3. **可定制 Emoji 头像**：替换默认字母 `L` 外观，在 `ThreadMeta` 持久化每个组长独立的自定义 emoji，提供 `thread/setAvatar` RPC 与 `thread/avatarChanged` 实时广播，前端点击头像弹出 `Popover`（精选网格 + 自定义单 emoji 输入 + 恢复默认）。

**非目标**：
- 本次**不**将 `lead_agent` 从实验开关转正。
- 本次**不**支持阻塞式同步等待回复（`ask_lead` 保持全异步非阻塞，不阻塞工具调用方也不阻塞主循环）。
- 本次**不**允许组长修改、关闭、删除或投递消息给看板卡片会话（看板卡片仍由看板编排管理，组长对其保持只读视野）。
- 本次**不**在主聊天区顶部新增会话标题栏（组长头像仍呈现在侧栏组长行）。

## 2. 总体架构

沿用主循环独占 `threads: HashMap<String, ThreadSession>` 的架构不变量，采用**双通道 + 主循环集中裁决**方案：

```text
普通会话 (AskLeadTool)
    ──[LeadInbox: mpsc<LeadEnvelope + oneshot>]──▶  app-server 主循环
                                                      ├─ 实时查 LeadGate
                                                      ├─ 校验/递增自动交互计数（防循环熔断）
                                                      ├─ 投递到组长 prompt_tx (try_send / 冷启动)
                                                      └─ 回传入队结果 (Ok / Err)

组长会话 (lead_create / lead_send / lead_close / lead_delete)
    ──[LeadActionInbox: mpsc<LeadActionRequest + oneshot>]──▶  app-server 主循环
                                                      ├─ 实时查 LeadGate 与项目归属
                                                      ├─ 执行创建 / 投递 / 关闭 / 删除
                                                      ├─ 广播 thread/listChanged 或状态更新
                                                      └─ 回传执行结果 (Ok / Err)
```

选择**带 `oneshot` 入队/动作回执的 `mpsc` 通道**而非 fire-and-forget 的原因：
1. `lead_create_thread` 必须把新生成的 `thread_id` 与最终标题立即返回给组长，组长才能继续向该会话发消息。
2. `lead_send_message` 与 `ask_lead` 在命中熔断、队列满或目标不存在时必须把真实错误返回给模型，避免模型误判投递成功。
3. 回执只等待主循环完成「校验 + 建档/入队」，**绝不等待对方 LLM 跑完一轮**，因此不存在串行卡死风险；工具侧对回执等待统一设 15 秒超时兜底。

## 3. 组长会话生命周期管理

### 3.1 新增工具清单

仅在 `is_lead && lead_gate.is_enabled()` 时注册，全部为 `requires_confirmation: false`、`read_only: false`、`ToolSource::Extension { name: "lead" }`：

| 工具名 | 入参 | 语义 | 返回值 |
|---|---|---|---|
| `lead_create_thread` | `{ title?: string, initial_message?: string }` | 在当前项目 `cwd` 下创建新普通会话（`ThreadMode::Normal`、`role: None`）；若提供 `initial_message`，建完立即作为首轮投递并计入自动交互计数 | `{ thread_id, title }` 文本摘要 |
| `lead_close_thread` | `{ thread_id: string }` | **停跑并释放运行态，保留历史**：若会话在内存中且有活跃轮，先中断并等待落盘，再从 `threads` 移除（drop `prompt_tx` 使 driver 退出）；若本就不在内存中，幂等成功 | 关闭状态确认文本 |
| `lead_delete_thread` | `{ thread_id: string }` | **停止并彻底删除**：强制取消活跃子代理 → 中断并等待 writer 落盘 → 删除存储/附件/分组记录 → 从内存移除并触发空闲运行时回收 | 删除成功确认文本 |

### 3.2 归属校验与安全边界

主循环执行 `close` / `delete` / `send_message` 前必须通过统一校验函数 `validate_lead_target_thread`：

1. 目标 `thread_id` 必须存在于发送方组长对应的 `project_key`（即同 `project_root` 下的 `ThreadStore`）。
2. 目标不能是组长自身（`meta.role.as_deref() == Some("lead")` 拒绝）。
3. 目标不能是看板卡片会话（`meta.driver_project.is_some()` 拒绝）。
4. `lead_gate.is_enabled()` 必须为 `true`（运行期关掉开关后，旧组长会话再调工具立即返回关闭错误）。

### 3.3 关闭与删除的执行细节

- **`lead_close_thread`**：
  - 内存热会话：若 `active_turn_id.is_some()`，调用既有 `interrupt_and_wait_for_persist`（带 5 秒超时防挂死，超时仍强制摘除并记日志）；随后从 `threads`、`pending_activation`、`thread_roots`（调用 `detach()`）、`view_frames` 中移除并停掉该会话的 file watches，再调用 `detach_unused_runtimes`。
  - 磁盘 `.meta.json` 与 `.jsonl` 历史**原样保留**，侧栏条目不消失；用户之后点击该会话走标准 `thread/resume` 即可无缝续聊。
  - 若会话原先非 Idle，广播 `thread/status/updated`（Idle）刷新侧栏徽章。
- **`lead_delete_thread`**：
  - 复用 `rpc/thread/lifecycle/delete.rs` 的核心删除逻辑（抽取共享 helper，以 `force = true` 执行），严格保证「先 `interrupt_and_wait_for_persist` 等 writer 落盘，再 `store.delete` 删文件」的顺序不变量，杜绝 `.jsonl` 复活。
  - 同时清理主循环中的 `auto_exchange_counts` 对应条目。
- **侧栏同步**：
  - `lead_create_thread` 与 `lead_delete_thread` 成功后，主循环广播 `thread/listChanged`，前端侧栏自动拉新并显示/移除会话。

## 4. 双向异步通信与可配置防循环熔断

### 4.1 组长 → 普通会话：`lead_send_message`

- 入参：`{ thread_id: string, message: string }`（`message` trim 后非空）。
- 走 `LeadActionInbox`，经 `validate_lead_target_thread` 校验归属后检查熔断计数。
- 消息格式：投递给普通会话的 prompt 统一附加来源前缀 `[来自项目组长] {message}`（`display_text` 同步保留该前缀，用户在普通会话转录中可清晰识别是组长发来的消息）。
- **热会话路径**：按目标会话此刻是否在跑分四象限（`deliver_prompt_to_thread` 的 `launcher.rs::interject_hot_running` / `dispatch_prepared_turn`）。
  - 目标**空闲**（`active_turn_id == None`）：走与冷启动同一份「宣告三件套」helper（`prepare_turn_core` 占位 → 广播 `turn/started` + `thread/status/updated(running)` + 开场 `userMessage` item → 入 `prompt_tx`），当场开新一轮。热空闲与冷启动共用一份实现，避免两条路径漂移。
  - 目标**正在运行**：改为**像用户插话一样并入当前轮**（mid-turn interjection）——这是相对旧版「排在当前轮之后自然承接」的语义变更。投递前先对会话的在途插话计数器 `in_flight_interjections`（`Arc<AtomicUsize>`，`session.rs::INTERJECTION_IN_FLIGHT_CAP = 16`）CAS 预占一个名额，再 `interject_tx.try_send(InterjectionRequest { fallback_to_new_turn: true, counted: true, .. })`；成功后立即向订阅端广播 `Notification::InterjectionQueued { thread_id, turn_id, interjection_id, text }`（`protocol.rs`），让用户当场看到自己这条消息。main 循环 `select!` 内**绝不** `send().await`。
  - 竞态兜底：若消息到达时本轮已收尾/被取消，driver 不静默丢弃，而是在 `Finished` 之后发 `TurnEvent::FallbackPrompt`，由主循环按热空闲路径**自动新开一轮**（`turn_driver.rs` 的空闲分支与竞态点 B/C 收口，`transport/mod.rs` 处理该事件）。
  - 背压：预占名额达到 `INTERJECTION_IN_FLIGHT_CAP`（16，与 `core::Inbox::CAPACITY` 对齐）时立即返回明确错误；`try_send` 失败（`Full`/`Closed`）会回滚名额并返回对应错误。绝不在主循环 `select!` 分支中 `send().await`。
  - 计数器精确归还：每条受计数请求在**任一**终结路径（进入 `inbox` 后被消耗、本轮提前结束被退回、未命中当前轮、空闲期到达、流异常提前终止）恰好归还一次；`turn_driver.rs::CountedInFlight` 的 `Drop` 兜住内层早退，`remove` 门控保证幂等不重复归还。
- **用户手动 `turn/interject` 不受影响**：其请求 `fallback_to_new_turn = false, counted = false`，仍走原有「未并入即退回 `turn/interjectionsReturned`」语义，与组长投递互不干扰。
- **`ask_lead` 保持排队语义**（`is_lead_target == true` 分支）：组长自身作为目标时仍是帧内无回显的非阻塞 `try_send`，不做 mid-turn 折叠、不发 `InterjectionQueued`。
- **冷会话路径**：复用 `deliver_to_lead` 的冷启动 helper（`build_agent` → 从 `ThreadStore` 加载历史 → `replace_messages` + 恢复 token 用量 → `apply_session` → `start_thread_core` → `prepare_turn_core` → 投递），确保冷会话带完整上下文唤醒，不失忆。
- 投递成功后调用 `session.store.mark_input(&thread_id)` 更新排序时间，并递增自动交互计数。

### 4.2 普通会话 → 组长：`ask_lead` 升级

- 保持 `{ message: string }` 简洁契约与全异步语义（不等待组长跑完一轮）。
- 通道从单向 `broadcast::Sender<LeadEnvelope>` 改为带入队回执的 `mpsc::Sender<LeadDeliveryRequest>`（容量 64，内含 `envelope` 与 `oneshot::Sender<Result<(), String>>`）：
  - 主循环收到后检查 `lead_gate`、校验熔断计数、执行热会话 `try_send` 或冷启动投递，并将真实的入队结果通过 `oneshot` 返给 `AskLeadTool`。
  - 队列满或触发熔断时，`AskLeadTool` 返回 `ToolResult::error(...)`，不再静默吞掉消息。
  - 组长侧投递消息前缀保持 `[来自会话 {from_thread_id}] {message}`。
- 工具描述更新为：「向本项目组长发送一条异步消息（可用于汇报进展或请求确认信息）。消息入队后立即返回，不会阻塞等待回复；若需等组长确认后再继续，请在消息中说明问题并结束本轮，组长回复时会自动唤醒本会话。」

### 4.3 防乒乓循环熔断

- **数据结构**：主循环独占维护 `auto_exchange_counts: HashMap<(String, String), u32>`，键为 `(project_key, thread_id)`（始终以普通会话的 `thread_id` 为维度）。
- **计数规则**：
  - `ask_lead` 成功入队到组长时：`(project_key, from_thread_id)` 计数 `+1`。
  - `lead_send_message` 成功入队到普通会话时：`(project_key, target_thread_id)` 计数 `+1`。
  - `lead_create_thread` 携带非空 `initial_message` 并成功投递时：`(project_key, new_thread_id)` 计数初始化为 `1`。
  - 投递前检查：若 `current_count >= max_auto_exchanges`，拒绝本次投递并返回明确错误：「已达到组长与该会话的连续自动交互上限（{limit} 次），为防止循环已暂停自动投递，请等待用户介入。」
- **清零规则**：
  - 用户通过 `turn/start` 向某普通会话发送消息时，移除 `(project_key, thread_id)` 的计数。
  - 用户通过 `turn/start` 向某项目组长发送消息时，移除该 `project_key` 下所有条目。
  - 会话被删除时，移除对应条目。
- **配置项与生效方式**：
  - 配置键：`lead_max_auto_exchanges`（整数，默认值 `6`，对应 3 个完整来回；允许范围 `1..=50`）。
  - 存储位置：与现有宿主级偏好同处 `<workdir>/.yi-agent/preferences.json`，通过既有 `ui/settings/read` 与 `ui/settings/write` 读写（`settings_store.rs` 补齐读取与范围校验，非法值/超界拒绝写入）。
  - 实时读取：主循环在每次熔断判定时读取当前生效值（内存缓存随 `ui/settings/write` 立即更新），修改后无需重启、无需新建会话即可生效。

### 4.4 实验功能设置页集成

- 在 `desktop/src/components/SettingsFlagsTab.tsx` 中，当渲染到 `row.name === "lead_agent"` 条目且该开关已开启（或始终折叠展示在说明下方、未开启时置灰）时，内联展示「自动交互熔断上限」数字设置项：
  - 标签：「双向自动交互上限（次）」
  - 辅助说明：「无用户介入时，组长与同一会话连续自动互发消息的上限（默认 6 次，即 3 个来回），用户发消息后自动重置。」
  - 控件：紧凑数字输入框（`min={1}`、`max={50}`），失焦或回车时调 `ui/settings/write({ lead_max_auto_exchanges })` 持久化；进入页面时通过 `ui/settings/read` 加载当前值。
  - 注意：`SettingsFlagsTab` 当前接收 `call`（走当前槽位 RPC），读写设置时走同一 `call` 即可在本地和远程 SSH 槽位上分别配置各自宿主的熔断上限。

### 4.5 组长系统提示词与工具摘要更新

- **`LEAD_SYSTEM_PROMPT`**（`lead.rs`）更新为：
  - 身份与职责：项目常驻组长，负责跨普通会话与看板卡片协调进展、沉淀长期决策、按需委派与跟进普通会话。
  - 工具规范：
    - `lead_list_threads` / `lead_read_thread`：按需只读查看本项目普通会话与看板卡片，避免臆测；
    - `lead_create_thread` / `lead_send_message` / `lead_close_thread` / `lead_delete_thread`：管理本项目普通会话的创建、异步沟通、停跑关闭与删除（不操作看板卡片）；
    - `lead_remember` / `lead_recall`：沉淀不可再生的决策理由与跨会话约定；
    - 熔断纪律：双向通信为异步且有连续交互次数上限；收到普通会话确认请求时给出清晰结论，避免无意义来回；触及熔断上限后停止尝试并向用户汇报。
- **前端工具摘要**（`desktop/src/lib/toolSummary.ts`）：
  - `lead_create_thread` → 「创建会话」+ 标题预览
  - `lead_send_message` → 「向会话发消息」+ 消息预览
  - `lead_close_thread` → 「关闭会话」+ `thread_id`
  - `lead_delete_thread` → 「删除会话」+ `thread_id`
  - `ask_lead` → 「向组长发消息」+ 消息预览
- **`yi-agent-flags/src/registry.rs`**：同步更新 `lead_agent` 的 `summary` 文案，反映会话管理与双向异步通信能力。

## 5. 组长可定制 Emoji 头像

### 5.1 后端持久化与协议

1. **`ThreadMeta` 扩展**（`thread_store.rs`）：
   - 新增字段：
     ```rust
     #[serde(default, skip_serializing_if = "Option::is_none")]
     pub avatar: Option<String>,
     ```
   - 旧 `.meta.json` 零迁移。
2. **`ThreadStore::set_avatar`**（`thread_store.rs`）：
   - 签名：`pub fn set_avatar(&self, thread_id: &str, avatar: Option<&str>) -> std::io::Result<bool>`，与 `set_tag` 同构，在 `meta_lock` 内执行读-改-原子写。
3. **输入校验**：
   - `None` 或 trim 后为空串 → 存为 `None`（恢复默认头像）。
   - 非空串 → 限制字符长度不超过 16 字节且至多 1 个扩展字形簇（或最多 8 个 Unicode 标量值，兼容 ZWJ 组合 emoji 如带肤色/职业的 emoji，同时拒绝换行符、控制字符与普通多字长句）；不合法返回 `-32602 Invalid params`。
4. **列表与通知协议**：
   - `thread_summary_json` 与 `thread_summary_json_with_status`（`server/thread_index.rs`）：两处同步仅在 `meta.avatar.is_some()` 时写入 `"avatar"` 字段，不污染普通会话 JSON 快照。
   - 新增 RPC `thread/setAvatar({ thread_id, avatar })`（位于 `rpc/thread/settings/mod.rs`，同步登记 `owns()` 与 `thread_methods_baseline.txt`）：落盘成功后返回 `ok {}` 并广播 `thread/avatarChanged { thread_id, avatar: Option<String> }`（`Delivery::Content`，与 `thread/tagChanged` 同构）。

### 5.2 前端交互与视觉设计

1. **默认外观升级**（`desktop/src/components/LeadAvatar.tsx`）：
   - 移除原本的黑底白字 `L` 圆点。
   - 默认展示一个清晰的默认 emoji（`🧭`），容器使用圆角底色 `bg-raised ring-1 ring-line`（22×22px），在浅色和深色主题下都柔和协调、与普通会话行拉开区分。
   - 当 `avatar` 非空时直接渲染用户的自定义 emoji；保留 `data-lead-avatar=""` 测试钩子。
2. **点击展开选择器**（`desktop/src/components/LeadAvatarPicker.tsx`）：
   - 在 `ThreadSidebar.tsx` 的组长行中，将 `LeadAvatar` 渲染为 `<button type="button" aria-label="更换组长头像">`：
     - `onClick`、`onPointerDown`、`onContextMenu` 均调用 `e.stopPropagation()`，避免点击头像时误触发选中会话、拖拽或右键菜单；
     - 因本身是 `<button>`，自动命中 `sidebarPress.ts` 的 `PRESS_IGNORE_SELECTOR`，移动端点击可正常展开浮层。
   - 点击后使用项目现有 `Popover` 组件（带透明遮罩 + Esc 关闭）在头像下方展开紧凑浮层，包含三部分：
     1. **精选网格**：30 个常用头像 emoji（6 列 × 5 行），覆盖角色、工具、自然与符号类，点击即刻应用并关闭浮层；当前选中的项带高亮边框。
     2. **自定义输入**：底部一行紧凑输入框（`placeholder="粘贴或输入 emoji"`）+ 确认按钮，支持系统表情面板或直接粘贴任意单个 emoji，按回车或点确认提交；校验失败时在输入框下方显示简短红字提示。
     3. **恢复默认**：在面板右上角或底部提供「恢复默认」按钮（当已设置自定义头像时可点），点击后发送 `avatar: null`。
3. **前端状态流**：
   - `desktop/src/lib/protocol.ts` 在 `ThreadSummary` 中增加 `avatar?: string`。
   - `App.tsx` 中新增 `handleSetLeadAvatar(threadId, avatar)`：先乐观更新本地 `threads` 列表中的 `avatar`，再调用 `rpc("thread/setAvatar", { thread_id, avatar })`，失败时回滚并提示错误。
   - 监听 `thread/avatarChanged` 通知，就地更新对应 `thread_id` 的 `avatar`（多窗口与远程槽位实时一致）。

## 6. 风险与对策

| 风险 | 对策 |
|---|---|
| 组长与普通会话无限互相唤醒烧 token | 主循环集中计数 + 达到 `lead_max_auto_exchanges`（默认 6）硬拒绝；仅人类用户发消息才重置计数 |
| `lead_close_thread` / `lead_delete_thread` 等待落盘卡住主循环 | 复用既有 `interrupt_and_wait_for_persist` 并设 5 秒保护超时；工具侧 `oneshot` 等待设 15 秒超时 |
| 组长误操作看板卡片或跨项目会话 | 主循环 `validate_lead_target_thread` 强制校验同 `project_key`、`role != "lead"`、`driver_project.is_none()` |
| 自定义 emoji 输入超长文本撑破侧栏布局 | 前后端双重校验（非空、无控制字符、限单 emoji 长度）；前端容器固定 22×22px + `overflow-hidden` |
| 侧栏头像点击冒泡误选中会话或打开行菜单 | 头像按钮显式 `stopPropagation()`，Popover 遮罩同样 `stopPropagation()`，单测覆盖点击隔离 |

## 7. 测试与验收判据

1. **后端单测与集成测试（`yi-agent-app-server`、`yi-agent-flags`）**：
   - `lead_create_thread`：创建新普通会话并返回 `thread_id`；携带 `initial_message` 时自动启动首轮并广播 `thread/listChanged`。
   - `lead_close_thread`：运行中会话先中断落盘再摘除内存态、保留磁盘历史；冷会话幂等成功。
   - `lead_delete_thread`：停止并彻底删除磁盘与内存状态、广播 `thread/listChanged`，删除后不可复活。
   - 权限边界：拒绝跨项目 `thread_id`、拒绝操作组长自身、拒绝操作看板卡片、拒绝在 `lead_gate` 关闭后执行。
   - `lead_send_message` 与 `ask_lead`：覆盖热会话、冷会话上下文恢复、满队列非阻塞报错、以及 `ask_lead` 入队回执。
   - 防循环熔断：达到默认 6 次后拒绝继续投递；通过 `ui/settings/write` 修改 `lead_max_auto_exchanges` 后新上限立即生效；用户向普通会话或组长发消息后计数清零。
   - `thread/setAvatar`：合法单 emoji 落盘并推送 `thread/avatarChanged`；`null` 清除恢复默认；非法长文本返回 `-32602`；`thread/listAll` 仅在设置后下发 `avatar` 字段。
2. **前端单测与视觉验证（`desktop`）**：
   - `LeadAvatar` / `LeadAvatarPicker`：默认渲染新 emoji（不再是 `L`）；点击头像展开浮层且不触发 `onSelect`；点选预设 / 输入自定义 emoji / 恢复默认正确触发 `thread/setAvatar` 并乐观更新；收到 `thread/avatarChanged` 就地同步。
   - `SettingsFlagsTab`：`lead_agent` 条目下展示并可修改 `lead_max_auto_exchanges`，读/写分别调用 `ui/settings/read` 与 `ui/settings/write`。
   - `toolSummary`：4 个新组长工具与 `ask_lead` 均渲染可读中文摘要。
   - 使用 `ui-screenshot` 验证侧栏组长新头像与展开后的 emoji 选择浮层在浅色/深色主题下的排版与对比度。
3. **全量门禁**：
   - `cd yi-agent-rs && just ci` 全绿；
   - `cd desktop && npm test && npm run build` 全绿；
   - 实现完成时同步更新 `docs/project-management/yi-agent-app-server.md`、`docs/project-management/desktop.md` 与 `docs/project-management/README.md`。
