# TUI 看板功能设计

日期：2026-12-06
状态：待审阅

## 1. 目标与范围

在 `yi-agent` TUI 中新增项目级看板功能，提供「交互式看板视图 + 斜杠命令输出」双入口，覆盖看板浏览、卡片详情、合并控制、合并锁恢复与项目开关切换，并在看板服务未运行时自动降级为只读离线视图。

### 本次范围（In Scope）

- 在现有 `Ctrl+P` 运行时弹窗中新增第 4 个标签页 `Kanban`（顺序：`Bash Tasks` / `Processes` / `Agents` / `Kanban`）。
- 交互式看板视图：四列浏览（宽屏 4 列 / 窄屏单列切换）、卡片详情页、手动与定时刷新、请求/取消合并、恢复卡住的合并锁、切换项目看板开关（`on/off`）、展开/收起历史已完成卡片。
- `/kanban` 斜杠命令：
  - `/kanban`：直接打开 `Ctrl+P` 运行时弹窗并切到 `Kanban` 标签页
  - `/kanban list [--all]`：在对话历史输出看板摘要
  - `/kanban on` / `/kanban off`：开关当前项目看板并输出结果
  - `/kanban merge <card-id>`：请求合并指定卡片
  - `/kanban merge-cancel <card-id>`：取消指定卡片的合并排队
  - `/kanban merge-recover <card-id> <action-id> [done|needs_you]`：恢复卡住的合并锁
- 在线/离线双源读取：优先走运行中看板的 `plugin.query` Unix socket；socket 不可达时降级读本地 `<workdir>/.yi-agent/superpowers-kanban/board.json` 与开关配置，进入「只读离线」模式。

### 非本次范围（Out of Scope）

- 在 TUI 内投递新卡片（`enqueue` / `enqueue_prequeued` / `promote`）或初始化安装看板清单（`kanban/add`）。
- 在 TUI 内直接跳进卡片的执行会话或内嵌卡片会话流。
- 修改看板 daemon、IPC 协议或桌面端看板组件。

---

## 2. 架构与模块划分

遵循 TUI 现有分层（参照 `tui/trace.rs` 与 `tui/process_popup.rs`），把数据访问、UI 状态机与渲染、事件循环编排拆开：

```text
yi-agent-rs/crates/yi-agent/
├── Cargo.toml                 # 将 yi-agent-kanban-core、yi-agent-kanban-ipc 提到 [dependencies]
└── src/tui/
    ├── kanban_client.rs       # 新增：socket 查询 + 离线 board.json 降级 + 写操作封装
    ├── kanban_popup.rs        # 新增：KanbanPopup 状态机、布局渲染、按键处理（纯内存，零 IO）
    ├── process_popup.rs       # 扩展 RuntimeTab 增加 Kanban 变体
    ├── slash.rs               # 扩展 SlashCommand::Kanban 及子命令解析/摘要格式化
    └── app.rs                 # 接入 RuntimePopup::Kanban、异步刷新/操作通道、/kanban 命令路由
```

### 职责边界

- `kanban_client.rs` 负责所有磁盘和 Unix socket I/O，以及把 `board/list` JSON 或本地 `Board` 统一归一为 `KanbanBoardSnapshot`。
- `kanban_popup.rs` 不持有路径、socket 或异步运行时，只接收 `KanbanBoardSnapshot` 和键盘事件，产出 `KanbanAction` 意图；可 100% 脱离 daemon 做状态机与 `TestBackend` 渲染测试。
- `app.rs` 持有后台异步任务通道，负责在 `tokio::task::spawn_blocking` 中执行 `kanban_client` 调用并将结果回传主循环，保证 30Hz TUI 渲染不卡顿。

---

## 3. 数据层与离线降级（`tui/kanban_client.rs`）

### 3.1 路径解析

对于当前 TUI 会话的 `workdir`：
- 状态目录：`state_dir = <workdir>/.yi-agent/superpowers-kanban`
- 查询 socket：`yi_agent_kanban_ipc::server::socket_path(&state_dir)`（与看板插件服务端和宿主转发表同源）
- 本地看板文件：`state_dir.join("board.json")`
- 项目开关文件：`yi_agent_kanban_core::layout::project_preferences_path(&state_dir)`（即 `<workdir>/.yi-agent/preferences.json`）

### 3.2 统一快照模型

```rust
pub enum BoardMode {
    Online,
    OfflineReadOnly { reason: String },
    EmptyNoBoard,
}

pub enum KanbanColumn {
    Queued,       // pre_queued, queued
    Doing,        // running, merge_queued, 以及未知状态兜底
    NeedDecision, // needs_you, awaiting_merge
    Done,         // done, failed, cancelled
}

pub struct KanbanCardView {
    pub id: String,
    pub title: String, // 优先 title -> spec_path 文件名 -> id
    pub state: String,
    pub column: KanbanColumn,
    pub kind: String,  // "implementation" | "merge"
    pub spec_path: Option<String>,
    pub plan_path: Option<String>,
    pub workdir: Option<String>,
    pub thread_id: Option<String>,
    pub origin_thread_id: Option<String>,
    pub source_ref: Option<String>,
    pub base_ref: Option<String>,
    pub origin_card: Option<String>,
    pub detail: Option<String>,
    pub enqueued_at: Option<String>,
    pub terminal_at: Option<String>,
    pub merge_queued_at: Option<String>,
    pub observed_at: Option<String>,
    pub last_alive_at: Option<String>,
    pub stale: bool,
    pub merging: bool,
    pub merge_queue_position: Option<usize>,
}

pub struct MergeBlockInfo {
    pub card_id: String,
    pub action_id: Option<String>,
    pub reason: String,
}

pub struct KanbanBoardSnapshot {
    pub mode: BoardMode,
    pub switch_enabled: bool,
    pub switch_scope: String, // "project" | "global" | "default"
    pub cards: Vec<KanbanCardView>,
    pub merge_block: Option<MergeBlockInfo>,
    pub parse_warning: Option<String>,
}
```

### 3.3 列映射与排序规则（对齐桌面端 `desktop/src/lib/kanbanColumns.ts`）

- 四列归类：
  - `Queued`（排队中）：`pre_queued`、`queued`
  - `Doing`（进行中）：`running`、`merge_queued`，以及任何未知状态串
  - `NeedDecision`（待处理）：`needs_you`、`awaiting_merge`
  - `Done`（已完成）：`done`、`failed`、`cancelled`
- 过滤：`archived == true` 的卡片不展示。
- 排序：
  - `Queued`、`Doing`、`NeedDecision` 保持看板原始顺序（FIFO / `order` 升序）。
  - `Done` 按 `terminal_at ?? enqueued_at` 倒序（最新完成在前），默认展示前 10 张，可按需展开全部。

### 3.4 读写路由

| 操作 | 在线路径（socket 可达，超时 1.5s） | 离线降级路径（socket 不可达） |
|---|---|---|
| 读取看板 | `plugin.query` `board/list` + `board/readSwitch` | 读 `board.json` + 本地开关解析；若 `board.json` 不存在则返回 `EmptyNoBoard`，损坏时回退空板并填 `parse_warning` |
| 开关 `on/off` | `plugin.query` `board/writeSwitch`（`scope: "project"`, `value: "on"\|"off"`） | 直接调用 `yi_agent_kanban_core::switch::write_layer` 写 `<workdir>/.yi-agent/preferences.json` |
| 请求合并 | `plugin.query` `merge_request`（`card_id`） | 返回明确错误：「看板服务未运行，无法执行合并操作」 |
| 取消合并 | `plugin.query` `merge_cancel`（`card_id`） | 返回明确错误：「看板服务未运行，无法取消合并」 |
| 恢复合并锁 | `plugin.query` `merge_recover`（`card_id`, `action_id`, 可选 `target_state`） | 返回明确错误：「看板服务未运行，无法恢复合并锁」 |

### 3.5 不污染项目目录约束

仅在用户显式触发开关切换（`/kanban on|off` 或弹窗内按 `t`）时写入 `preferences.json`。只读查询、切标签页、`/kanban list` 均不得创建 `.yi-agent/` 目录或改写 `preferences.json`。

---

## 4. 交互式界面与状态机（`tui/kanban_popup.rs`）

### 4.1 入口与标签页切换

- `RuntimeTab` 新增 `Kanban` 变体，顺序为 `BashTasks -> Processes -> Agents -> Kanban -> BashTasks`。
- `RuntimePopup` 新增 `Kanban(Box<KanbanPopup>)`。
- 弹窗顶部的标签栏更新为 4 个标签；`Ctrl+P` 仍默认打开第一个标签页，按 `Tab` 可循环切到 `Kanban`；`/kanban` 直接打开弹窗并定位到 `Kanban`。

### 4.2 布局与渲染

- **顶栏状态条**：显示运行模式（`[在线]` / `[只读离线]` / `[未初始化]`）、开关状态（`开关: 开 (default)` 等）、四列计数汇总。
- **合并锁警示条**（仅当 `merge_block` 非空时出现）：显示卡住的 `card_id`、原因，以及 `按 R 恢复合并锁`。
- **主体区（两种视图）**：
  1. **四列看板视图（Board）**：
     - 终端宽度 `>= 100` 列：横向 4 列均分渲染，当前焦点列高亮边框，选中卡片反色/高亮。
     - 终端宽度 `< 100` 列：自动降级为单列视图，上方展示 4 个列标签（带计数），高亮当前列，避免窄屏挤压。
     - 每张卡片显示一行状态标签（如 `[待合并]` `[合并中]` `[排队#2]` `[需处理]` `[失联]`）和标题。
     - `已完成` 列默认展示最新 10 张；超出时列尾显示 `... 还有 N 张，按 a 展开/收起`。
  2. **卡片详情视图（Detail）**：
     - 展示 Card ID、标题、类型、当前状态、分支（`source_ref -> base_ref`）、Spec/Plan 路径、Worktree 目录、Thread ID / Origin Thread ID、失败/阻塞原因 `detail`、关键时间戳。
     - 支持上下滚动（`↑/↓`、`j/k`、`PgUp/PgDn`）。
- **底栏提示与反馈**：
  - 正常态显示快捷键提示；刚执行完操作时优先显示操作结果或错误消息（下次按键或刷新后可覆盖）。
  - 确认态（合并/取消合并/恢复锁）在底栏高亮显示确认提示（如 `确认请求合并 card-1？[y/n]`）。

### 4.3 快捷键表

| 视图 | 按键 | 行为 |
|---|---|---|
| Board | `Tab` | 切换到下一个 `RuntimeTab` |
| Board | `←` / `→` / `h` / `l` | 左右切换焦点列 |
| Board | `↑` / `↓` / `j` / `k` | 在当前列上下移动选中卡片 |
| Board | `Enter` | 打开选中卡片的详情视图 |
| Board | `r` | 立即触发异步刷新 |
| Board | `t` | 切换当前项目看板开关（`on` <-> `off`） |
| Board | `m` | 选中卡为 `awaiting_merge` 时弹出请求合并确认；为 `merge_queued` 时弹出取消合并确认；其它状态在底栏提示当前状态不可合并 |
| Board | `R` | 当存在 `merge_block` 且在线时弹出恢复确认（含目标状态选择 `1=done / 2=needs_you` 或 `y` 直接确认） |
| Board | `a` | 展开 / 收起 `已完成` 列超过 10 张的历史卡片 |
| Board | `Esc` / `q` | 关闭运行时弹窗 |
| Detail | `↑` / `↓` / `j` / `k` | 上下滚动详情内容 |
| Detail | `m` / `r` | 同 Board 视图对当前卡片触发合并/刷新 |
| Detail | `Esc` / `q` | 返回 Board 视图 |
| 任意确认态 | `y` / `n` / `Esc`（或 `1` / `2`） | 确认或取消待执行操作 |
| 全局 | `Ctrl+Q` | 保持既有全局退出语义，不被弹窗吞掉 |

### 4.4 刷新与焦点保持

- 切入 `Kanban` 标签页时立即触发一次异步拉取；弹窗保持在 `Kanban` 页时每 3 秒自动轮询一次。
- 收到新快照时，按原先选中的 `card_id` 在新快照中重新定位（跨列移动也能跟住）；若该卡片已归档或消失，则停留在当前列并将索引安全钳位到有效范围。
- 用递增的 `generation`（或检查当前弹窗是否仍为 `RuntimePopup::Kanban`）丢弃弹窗关闭后才返回的过期异步结果。

---

## 5. 斜杠命令（`tui/slash.rs` & `tui/app.rs`）

在 `SlashCommand` 中新增 `Kanban`（名称 `"kanban"`，描述 `"查看或控制项目看板"`），加入命令补全弹窗与 `/help`。

| 命令 | 行为 |
|---|---|
| `/kanban` | 打开 `Ctrl+P` 运行时弹窗并直接切到 `Kanban` 标签页，触发异步刷新 |
| `/kanban list` | 在对话历史追加当前看板摘要（模式、开关状态、各列卡片计数与列表、`Done` 默认最多 10 张、合并锁警示） |
| `/kanban list --all` | 同上，但展开全部未归档的 `Done` 卡片 |
| `/kanban on` | 将当前项目看板开关设为开启，并在对话历史打印生效结果 |
| `/kanban off` | 将当前项目看板开关设为关闭，并在对话历史打印生效结果 |
| `/kanban merge <card-id>` | 在线发送 `merge_request`，打印排队位置或拒绝原因；离线给出明确提示 |
| `/kanban merge-cancel <card-id>` | 在线发送 `merge_cancel`，打印取消结果；离线给出明确提示 |
| `/kanban merge-recover <card-id> <action-id> [done\|needs_you]` | 在线发送 `merge_recover`，打印恢复结果；离线给出明确提示 |
| 其它无效子命令/参数 | 在对话历史打印 `/kanban` 用法说明 |

---

## 6. 错误处理与边界情况

- **Socket 连接失败 / 超时（1.5s）**：读操作静默降级至 `OfflineReadOnly`，在顶栏说明离线原因；写合并/恢复操作返回中文错误提示，不崩溃、不卡死。
- **`board.json` 缺失**：返回 `EmptyNoBoard`，四列依然渲染为空框架并在顶栏提示「当前项目暂无看板记录」。
- **`board.json` 损坏**：不 panic，安全回退空卡片列表并在状态栏展示 `parse_warning`。
- **并发与异步安全**：所有 socket 与文件读写在 `spawn_blocking` 内执行，通过 `mpsc::UnboundedSender<KanbanAsyncResult>` 回传主循环，不阻塞终端输入和动画。

---

## 7. 验证与测试计划

1. **`kanban_client.rs` 单元测试**
   - 搭建临时 `UnixListener` 模拟 `plugin.query` 服务端，验证 `board/list`、`board/readSwitch`、`board/writeSwitch`、`merge_request`、`merge_cancel`、`merge_recover` 的线格式编解码与返回值映射。
   - 验证 socket 不存在时自动降级读本地 `board.json` + `preferences.json`，且 `board.json` 不存在时返回 `EmptyNoBoard`。
   - 验证离线模式下 `merge_request` / `merge_cancel` / `merge_recover` 返回明确错误，而 `on/off` 可正常写项目 `preferences.json`。
   - 验证 9 种 `CardState` 到 4 列的映射、`archived` 过滤以及 `Done` 列按 `terminal_at ?? enqueued_at` 倒序排列。
2. **`kanban_popup.rs` 单元测试**
   - 使用 `ratatui::backend::TestBackend` 验证宽屏（`120x30`）四列渲染与窄屏（`80x24`）单列切换渲染。
   - 验证列切换、卡片上下移动、详情页打开/滚动/返回、`a` 展开收起、`m -> y/n` 合并确认、`R` 合并锁恢复确认。
   - 验证快照刷新后按 `card_id` 保持焦点，以及目标卡片消失时的安全钳位。
3. **`slash.rs` 与 `app.rs` 集成测试**
   - `RuntimeTab` 4 标签页循环切换测试更新。
   - `/kanban` 参数解析与非法参数用法提示测试。
   - `/kanban` 打开弹窗切到 Kanban 页、`/kanban list` / `on` / `off` 输出验证、弹窗打开时 `Ctrl+Q` 正常退出。
   - 既有测试 `the TUI must never rewrite <workdir>/.yi-agent/preferences.json` 保持通过。
