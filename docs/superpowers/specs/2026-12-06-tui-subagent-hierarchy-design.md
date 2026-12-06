# TUI Subagent 层级可视化与交互体验优化设计

日期：2026-12-06
状态：待审阅
范围：`yi-agent-rs/crates/yi-agent/src/tui/`（`trace.rs`、`app.rs`、`statusbar.rs`、`process_popup.rs` 及新建纯函数树模块）

## 1. 背景与目标

当前 TUI 已经具备 `Ctrl+P` 运行时弹窗中的 `Agents` 页签、详情钻取、消息发送（`m`）与两步取消（`k`）骨架，但在实际使用中存在四类问题：

1. **无层级呈现**：`Ctrl+P` Agents 列表和 `/agents` 命令输出均为扁平列表，无法看出「子 agent -> 孙 agent」的父子归属关系。
2. **三处实质性功能缺陷**：
   - `sync_trace_streams` 将项目 `workdir` 误当成 daemon `.sock` 路径传给 `IpcTraceSource`，导致详情页轨迹恒为空且每帧重复连接失败。
   - 详情页底部固定 `Constraint::Length(4)`（边框占 2 行，仅剩 2 行正文），导致 `m 发消息 · k 取消` 与孙任务行被裁剪。
   - 详情页底部渲染了 `[1] [2] ...` 编号，但按键未实现数字键钻取，`Enter` 恒进入第一个孙任务，其余孙任务不可达。
3. **已有后端信息未消费**：`IpcTaskSummary` 已提供 `objective`、`last_step`、`subagent_role`、`model`、`usage`，但 TUI 映射层将 `objective` 和 `last_step` 写死为 `None`，且未接入其余字段，导致列表只显示 UUID。
4. **交互与感知断层**：列表打开后不自动刷新、无视口滚动、无筛选、状态色表与终态判定和后端 15 种状态不一致；详情页无面包屑、不支持鼠标滚轮与粘贴、取消预览丢弃影响范围且在渲染线程同步阻塞；主界面状态栏无活跃 subagent 感知。

本设计的目标是**在不改动 daemon IPC 协议的前提下**，一次性补齐子/孙层级可视化并系统优化 TUI subagent 全链路体验。

---

## 2. 总体架构

遵循「纯函数状态与树构建 + 轻量后台异步通道 + 声明式 ratatui 渲染」三层分离：

1. **纯函数层（无 IO，可独立单测）**：
   - **唯一状态呈现表**：`task_state_presentation(state: &str)` 集中定义标签、状态图标、语义色调、是否活跃、是否终态，供列表、详情、状态栏、`/agents` 共用。
   - **任务树构建器**：从平铺 `Vec<SubagentListItem>` 与 `root_task_id` 重建父子孙树（后端硬上限为 `Root -> Child -> Leaf`，渲染层仍带自引用/环防御），按折叠集合和「仅看进行中」筛选输出扁平化的可视节点列表（含 `depth`、`is_last_sibling`、`ancestor_guides`、`child_count`、`active_child_count`、`collapsed`）。
2. **后台通道层（不阻塞 TUI 渲染循环）**：
   - **快照轮询器**：在后台 tokio task 中定期调用 `ListTaskSummaries`，通过非阻塞 channel 推回最新 `SubagentSnapshot`（区分 `Ok(items)` 与 `Err(reason)`）。Agents 弹窗打开时 `500ms` 轮询，关闭时降频至 `1.5s` 为状态栏服务。
   - **异步动作执行器**：`SendUserMessage`、`PreviewCancel`、`ConfirmCancel` 交由后台 task 执行并通过 channel 回传结果，避免 `ConfirmCancel` 等待优雅退出时冻结 TUI。
3. **渲染与交互层**：
   - `Ctrl+P` Agents 树形列表（两行紧凑树 + 连接线 + 折叠/展开 + 视口滚动 + 筛选 + 鼠标滚轮）。
   - `TraceDetailPopup` 详情页（面包屑 + 动态头/下级任务条/脚注 + `1-9` 直达孙任务 + `r` 切换递归取消 + 粘贴 + 鼠标滚轮 + 正确分页）。
   - `/agents` 树形 Markdown 输出、主界面状态栏活跃计数与 `Ctrl+P` 智能落点。

---

## 3. 详细设计

### 3.1 底层 Bug 修复与数据接线

1. **修复 `sync_trace_streams` socket 路径**：
   - 在创建 `IpcTraceSource` 前调用 `crate::runtime_socket_for(workdir)` 解析真实 `.sock` 路径；若解析失败，在详情页记录明确错误状态并按退避间隔（如 2s）重试，不再每帧触发失败 syscall。
   - 调整事件循环顺序：在 `render_runtime_popup` 之前执行 `sync_trace_streams` 的状态同步，消除打开详情首帧闪现「暂无轨迹」的现象。
2. **透传 `IpcTaskSummary` 字段**：
   - 扩展 `SubagentListItem`：
     ```rust
     pub struct SubagentListItem {
         pub task_id: String,
         pub objective: Option<String>,
         pub state: String,
         pub last_step: Option<String>,
         pub active: bool,
         pub parent_task_id: Option<String>,
         pub subagent_role: Option<SubagentRole>,
         pub model: Option<String>,
         pub usage: SubagentUsage, // input_tokens, output_tokens, cache_read_tokens
     }
     ```
   - `subagent_children_at` 直接透传 `task.objective`、`task.last_step`、`task.subagent_role`、`task.model`、`task.usage`，终态任务按桌面端约定不展示 `last_step`。
   - `SubagentListState` 记录 `root_task_id: Option<String>` 和 `fetch_error: Option<String>`，明确区分「确实无子任务」与「无法连接 daemon」。
3. **移除冗余单变体包装**：
   - 移除 `enum TracePopup { Detail(TraceDetailPopup) }`，在 `AgentsPopup` 中直接持有 `detail: Option<TraceDetailPopup>`。

### 3.2 唯一状态呈现表

新增 `TaskStatePresentation`：

| 字段 | 说明 |
|---|---|
| `label: &'static str` | 中文状态词（未知状态回落原始 `state`） |
| `icon: &'static str` | 形状先于颜色：`●`（running/waiting）、`○`（queued）、`‖`（paused）、`✓`（completed/completed_no_changes）、`✗`（failed/timed_out/budget_exhausted/stalled/blocked/recovery_required）、`—`（cancelled/unknown） |
| `tone: StateTone` | `Active` / `Warn` / `Success` / `Danger` / `Muted`，映射至 `TuiTheme` 对应颜色 |
| `is_active: bool` | `queued`、`running`、`waiting_for_resource`、`waiting_for_permission`、`waiting_for_children` 为 `true` |
| `is_terminal: bool` | `completed`、`completed_no_changes`、`failed`、`cancelled`、`timed_out`、`budget_exhausted`、`stalled`、`blocked`、`recovery_required` 为 `true`；`paused` 与未知状态均为 `false` |

列表着色、筛选计数、详情头、`/agents` 输出、状态栏计数全部统一读取此表。

### 3.3 树构建器与折叠/筛选规则

新增 `yi-agent-rs/crates/yi-agent/src/tui/subagent_tree.rs`：

- **建树规则**：
  - 保留 daemon 返回的同级创建顺序，不按状态重排（防止刷新时列表项上下乱跳）。
  - 去重相同 `task_id`（首次优先）；忽略自引用；`parent_task_id == root_task_id` 或父节点不在当前快照中的孤儿项视为顶层节点（`depth = 0`）。
  - 深度优先遍历输出 `Vec<SubagentTreeNode>`，记录 `depth`、`is_last_sibling`、`ancestor_guides: Vec<bool>`、`child_count`、`active_child_count`、`collapsed`。带访问集合防止环导致死循环。
- **筛选规则（`active_only: bool`）**：
  - 当 `active_only == true` 时，保留「自身活跃」或「任意后代活跃」的节点，确保运行中的孙任务始终保留父节点路径上下文。
  - 当总活跃数归零时，列表状态自动退出 `active_only` 模式，避免空白死锁。
- **折叠规则（`collapsed: HashSet<String>`）**：
  - 默认全部展开；仅对 `child_count > 0` 的节点生效。
  - 折叠某节点时隐藏其孙节点，并在主行追加 `(含 K 个孙任务) [▸]`（含活跃孙任务时为 `(含 K 个孙任务，M 进行中) [▸]`）。
  - 若当前选中项位于被折叠的子树内，选中项自动回退至该父节点。

### 3.4 `Ctrl+P` Agents 树形列表

- **顶部汇总与边框标题**：
  - 标题行：`子 agent · 全部 N · 进行中 M · 总计 X tokens`（无 token 时省略总计；`M > 0` 时右侧追加 `[f 仅看进行中]` 或 `[f 显示全部]`）。
  - 底部操作提示集成在边框底标题或最后 1 行：`Enter 详情 · Space/←→ 折叠 · f 筛选 · Tab 切页签 · Esc 关闭`。
- **节点渲染（每节点 2 行）**：
  - 主行：`{marker}{tree_prefix}{icon} {role_badge}{objective_or_short_id}{collapse_hint}` + 右对齐 `{tokens}`（`input + output`，为 0 省略）。
    - `depth == 0`：`tree_prefix` 为空；
    - `depth >= 1`：按 `ancestor_guides` 拼接 `│ ` 或 `  `，末尾接 `├─`（非末兄弟）或 `└─`（末兄弟）。
  - 副行：对齐正文起点的缩进（带延续 `│ `）+ 副文本：
    - 活跃态且有 `last_step`：`{label} · {last_step}`；否则 `{label}`；
    - `completed` 成功终态：不重复打印「已完成」，保持安静；`completed_no_changes` 显示「无变更」；
    - 异常/等待/暂停/未知状态：显示 `{label}`；
    - 后接 `· {model}`（若有）和 `· {short_id}`（前 8 位）。
  - 所有行按终端可用显示宽度（CJK 宽字符感知）截断，不发生意外换行错位。
- **视口滚动与焦点保持**：
  - 根据 `area.height` 计算每页可显示的节点数（每节点 2 行），维护 `scroll_top`，确保选中节点始终在可视窗口内；上下有隐藏项时在边框标题提示滚动位置（如 `3/12`）。
  - 选中状态以 `selected_task_id: Option<String>` 为真值源，刷新快照或切换筛选后按 ID 找回选中行；若原 ID 不在可见列表则就近夹取。
- **按键与鼠标**：
  - `↑`/`k`、`↓`/`j` 移动；`Space`/`←`/`→` 折叠/展开；`f` 切换仅看进行中；`Enter` 打开详情；`Tab` 切换 RuntimePopup 页签；`Esc`/`q` 关闭弹窗；鼠标滚轮上下移动选中/滚动。

### 3.5 `TraceDetailPopup` 详情页

- **动态三/四段垂直布局**：
  1. **面包屑 + 身份头（固定 4 行含边框，2 行正文）**：
     - 框标题为单行面包屑：`全部 / <父任务短标题> / <当前任务短标题> (Esc 返回)`，超宽时从左侧省略，始终保留末尾当前节点。
     - 正文第 1 行：`{icon} [{Role}] {objective_or_short_id}`；
     - 正文第 2 行：`{label} · {model} · {short_id} · tokens {total} (入 {in} / 出 {out} / 缓存 {cache}) · 轨迹 {n} 条`（无模型/无用量时自动省略对应段）。状态与字段实时读取最新快照。
  2. **下级子任务条（仅当 `drill_targets` 非空时渲染）**：
     - 框标题：`下级子任务 (N · M 进行中)`（`M == 0` 时省略后半段），超过 3 个默认折叠（显示 `按 c 展开查看全部 N 个下级子任务`），`<= 3` 个默认展开；切换任务时按新任务数量重置折叠状态。
     - 展开时每项占 1 行（最多显示 5 行，超出提示省略）：`[1] ● [Coding] 重构 trace 接线  8.1k`；前 9 项标注 `[1]`..`[9]`。
  3. **实时轨迹区（`Constraint::Min(3)`）**：
     - 继续复用 `HistoryView`；
     - 在 `TraceFeed::push_fact` 收到 `ToolResult` 时，向前查找最近一条同名且状态为 `Running` 的 `ToolCall` cell，将其状态回填为 `Done` 或 `Error`，避免所有历史工具永远停在运行态。
     - 滚动修正：`PageUp`/`PageDown` 按轨迹视口实际高度翻页；`scroll` 向上移动时钳制到最大有效偏移，消除向上过冲；`handle_mouse` 将滚轮事件路由到 `detail.feed_mut()`，不再穿透滚动背景主转录。
  4. **动态底部动作栏（高度 = 内容行数 + 2，保证永不裁剪）**：
     - 若有 `status`（执行结果/加载态/错误）：首行显示。
     - 普通态：1 行操作提示 `m 发消息 · k 取消 · 1-9 进入子任务(有子任务时) · ↑↓/PgUp/PgDn/g/G 滚动 · Esc 返回`。
     - 发消息态（`m`）：`发消息> {input}_` + `Enter 发送 · Esc 取消`；支持 `Event::Paste` 粘贴文本；忽略带 `Ctrl`/`Alt` 修饰的 `KeyCode::Char`。
     - 取消确认态（`k`）：展示 `PreviewCancel` 影响范围，例如 `将取消 N 个任务（含 M 个未合并交付）· 范围：仅本任务 / 含下级递归`，操作提示 `y 确认 · r 切换递归 · 其他键放弃`。按 `r` 时异步重新请求对应 `recursive` 的 `PreviewCancel` 刷新预览与 token。
- **钻取按键**：
  - `1`-`9` 直接钻入对应编号的下级子任务（将 `task_id` 压入 `detail.stack`）；
  - 仅 1 个下级子任务时按 `Enter` 快捷钻入；多个时提示按数字键选择；
  - `c` 展开/折叠下级子任务条；
  - `Esc` / `q` 沿 `detail.stack` 逐级退回，栈底退回 Agents 树列表并保持原选中行。

### 3.6 `/agents` 输出、状态栏与 `Ctrl+P` 智能落点

1. **`/agents` 树形输出**：
   - `format_agents_summary` 复用 `subagent_tree` 构建器输出带 `├─` / `└─` / `│` 的缩进树，展示状态图标、`[Role]`、`objective`（无则短 id）、token 用量、当前步骤。
   - `/agents --all` 按 root 任务分组展示每棵树；`/agents --active` 保留活跃子/孙任务的父路径。
2. **主界面状态栏**：
   - `StatusBarState`（或渲染入参）接收 `SubagentActivitySummary { active_children: usize, active_grandchildren: usize }`。
   - 当 `active_children + active_grandchildren > 0` 时，在运行态段显示 `● 子agent {total}`（若 `active_grandchildren > 0` 则显示 `● 子agent {total}(含{active_grandchildren}孙)`）；为 0 时隐藏。
3. **`Ctrl+P` 智能落点**：
   - 按 `Ctrl+P` 打开 `RuntimePopup` 时：
     - 若当前有运行中 bash 任务，仍默认落 `Bash` tab；
     - 否则若有托管进程，落 `Processes` tab；
     - 否则若存在 subagent（有活跃或非空列表），直接落 `Agents` tab；
     - 全部为空时维持默认 `Bash` tab。
   - `Tab` 仍按 `Bash -> Processes -> Agents -> Bash` 正常循环。

### 3.7 后台快照轮询与异步动作

- **轮询器**：
  - 仅在 `current_attached_root()` 存在时启动；通过 `watch` 或原子标志感知「Agents 弹窗是否打开」，动态在 `500ms`（打开）与 `1.5s`（关闭）之间切换周期；收到退出信号时干净结束。
  - 每次查询 `ListTaskSummaries { session_id: Some(root.session_id), active_only: false, thread_id: None }`，结果通过 `mpsc::Receiver<SubagentSnapshotUpdate>` 在渲染循环每帧 `try_recv` 消费，更新 `popup_stack.subagent_children`、`AgentsPopup.children`（如果打开）以及状态栏计数。
- **异步动作**：
  - `SendUserMessage`、`PreviewCancel { task_id, recursive }`、`ConfirmCancel { task_id, recursive, token }` 在后台 task 中执行，结果通过 `mpsc::Receiver<TraceActionOutcome>` 回传（携带 `request_id` 或目标 `task_id`，若用户已切换任务或关闭确认则忽略过期回包）。
  - 执行期间在底部状态行提示「正在发送消息… / 正在获取取消预览… / 正在取消任务…」。

---

## 4. 边界与错误处理

- **daemon 不可达 / socket 不存在**：不静默伪装成空列表；Agents 列表显示「无法连接子 agent runtime：{原因}」，详情轨迹显示明确错误并按 2s 退避重试，状态栏隐藏活跃计数。
- **快照中缺失当前详情任务**（如跨 session `/agent <id>`）：面包屑与身份头回落短 `task_id`，标注「（不在当前会话快照中）」，轨迹流与发消息/取消仍正常工作。
- **取消预览过期或并发状态变化**：若 `ConfirmCancel` 返回错误，在底部状态行展示 daemon 返回的清晰错误原因并退出确认态。
- **极窄终端（如宽 40、高 12）**：列表截断按 Unicode 显示宽度处理，详情动态脚注不侵占轨迹最小 3 行，避免 ratatui panic 或渲染错位。

---

## 5. 测试计划

1. **纯函数单测（`subagent_tree.rs` & `trace.rs`）**：
   - 状态呈现表覆盖全部 15 个已知状态 + 未知状态。
   - 树构建：子/孙层级、连接线 `├─`/`└─`/`│`、同级顺序、孤儿提升、自引用与环检测。
   - 折叠/展开：默认展开、折叠后子孙隐藏与计数标注、折叠父节点时选中项自动回退。
   - 筛选：「仅看进行中」保留活跃孙任务的父路径、活跃归零自动退出筛选。
   - 列表渲染：两行格式、窄宽截断、视口滚动窗口保持选中可见、空态与 daemon 错误态区分。
   - 详情渲染：面包屑生成与左侧截断、动态脚注不裁剪操作提示、下级子任务 `<=3` 展开 / `>3` 折叠、取消预览影响范围与递归切换展示、`ToolResult` 回填 `ToolCall` 状态。
2. **交互与集成回归测试（`app.rs`）**：
   - `sync_trace_streams` 真实 socket 解析回归测试（确保不再传 `workdir`）。
   - 数字键 `1-9` 钻取指定孙任务、单孙任务 `Enter` 钻取、`Esc` 逐级退回。
   - `PageUp`/`PageDown` 按视口高度滚动、上滚不越界过冲、鼠标滚轮路由到 Agents 列表与详情、消息输入支持 Paste 且过滤 Ctrl 组合键。
   - `/agents` 树形格式输出、状态栏活跃子/孙计数显示与隐藏、`Ctrl+P` 智能落点规则。
