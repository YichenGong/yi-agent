# TUI 顶层状态 Owner (`TuiApp`) 与模块拆分设计

- **日期**：2026-12-13
- **范围**：`yi-agent-rs/crates/yi-agent/src/tui/` 与 `yi-agent-rs/crates/yi-agent/src/main.rs` 的单处调用点
- **目标**：消除 TUI 无顶层状态 Owner 导致的 18~22 参数函数、四层临时借用上下文、重复帧布局计算、重复主/旁视图分支以及 22k 行单文件膨胀，使 TUI 生产代码模块化、可维护、零行为回归。

---

## 1. 背景与现状诊断

`yi-agent-rs/crates/yi-agent/src/tui/app.rs` 当前共 22,206 行，其中约 8,159 行为生产代码（L1..L8159），约 14,047 行为内联 `#[cfg(test)] mod tests`（L8160..EOF）。

尽管历史上已经把部分状态收成了子结构体（`TuiChannels`、`SessionUi`、`SideSession`、`PopupStack`、`ModelState`、`LoopBookkeeping`、`TraceRuntime`、`KanbanLoopState`、`TuiSessionSeed`、`SideRuntime`），但始终**缺少顶层 Owner 类型（`TuiApp`）**，导致五个紧密关联的结构性问题：

1. **状态散落在主循环栈上，入口参数爆炸**：
   - `run_tui`（`app.rs:204`）有 17 个位置参数并加了 `#[allow(clippy::too_many_arguments)]`。
   - `run_loop_with_side`（`app.rs:1939`）有 19 个位置参数、函数体 818 行。
   - `run_tui_with_backend*` 存在 4 层测试包装函数，同样全部依赖 `#[allow(clippy::too_many_arguments)]`。
2. **临时借用包装壳与巨型分发器**：
   - 为了把栈上的散装变量传进 `handle_key`，构造了 4 个临时借用结构体：`KeyContext`、`ViewContext`、`RuntimeContext`、`ModelContext`（`app.rs:5926-5966`）。
   - `execute_slash_command`（`app.rs:6778-7260`）有 22 个参数、483 行，其中 `_input_tx`、`_interrupt_tx`、`_kill_tx` 三个参数完全未被读取。
3. **帧循环内重复计算与重复分支**：
   - 单帧内重复调用 `compute_layout` 3 次（`app.rs:2036`, `:2094`, `:2229`）、`text_width` 3 次（`:2052`, `:2109`, `:2171`），缺少统一的每帧几何快照。
   - `if side_session.in_side() { &mut side_session.history } else { history }` 在 40 行内逐字复制 5 处（`app.rs:2166-2210`），生产代码共出现 16 次 `side_session.in_side()` 分支。
4. **8k 行生产代码与 14k 行测试混在单一文件**：
   - 主循环、按键路由、斜杠分发、浮层交互、旁支流程、模型选择器、daemon IPC 辅助、布局计算全挤在 `tui/app.rs`，单次修改难以装进上下文。
5. **遗留 pre-theming 死 shim**：
   - `tui/process_popup.rs`（L136, L191）、`tui/queued.rs`（L137）、`tui/bash_popup.rs`（L100, L184）、`tui/trace.rs`（L673, L960）保留了标注 `Kept as the pre-theming signature; app.rs uses _with` 的旧函数，生产 0 调用，只由旧单测调用。

### 外部依赖面核实

全仓库对 `crate::tui::app::*` 的外部引用仅 5 个公开符号（`main.rs`）：
- `crate::tui::app::run_tui`（唯一生产调用点：`main.rs:3988`）
- `crate::tui::app::SideRuntime`（`main.rs:3198`）
- `crate::tui::app::TuiSessionSeed`（`main.rs:3231`）
- `crate::tui::app::EffortSource`（`main.rs` 单测）
- `crate::tui::app::resolve_effort_state`（`main.rs` 单测）

因此，将 `src/tui/app.rs` 升级为目录模块 `src/tui/app/mod.rs` 并 re-export 上述符号，可以做到外部路径零破坏。

---

## 2. 非目标（明确边界）

为保证本卡聚焦且可控，以下事项**明确不在本次范围内**（留作独立卡片）：
- **不重构** `main.rs::run_tui_agent` 内部 1,114 行的 driver / side scheduler 编排逻辑（仅把 `main.rs:3988` 调用 `run_tui(...)` 的 17 个位置参数改为构造 `TuiLaunchParams`）。
- **不重构** `main.rs` 的 TUI 工具 bootstrap 与 `yi_agent_runtime::bootstrap::build_tool_setup_in` 的分叉。
- **不修改** `daemon_*` 与 `yi-agent-store` 之间的 IPC 协议（仅将 `app.rs` 里的 `daemon_*` 函数原样归位到 `src/tui/app/daemon_ops.rs`）。
- **不改变**任何 TUI 用户可见行为、快捷键绑定、渲染像素布局、主题配色或通知策略。

---

## 3. 核心架构设计

### 3.1 启动参数对象：`TuiLaunchParams`

替换 `run_tui` 原有的 17 个位置参数，对外公开 `TuiLaunchParams` 与 `TuiChannels`：

```rust
pub struct TuiLaunchParams {
    pub agent_rx: tokio::sync::mpsc::Receiver<AgentEvent>,
    pub channels: TuiChannels,
    pub is_running: Arc<AtomicBool>,
    pub model: String,
    pub process_manager: Arc<yi_agent_tools::ProcessManager>,
    pub workdir: PathBuf,
    pub mcp: Arc<yi_agent_mcp::McpManager>,
    pub config: TuiConfigSnapshot,
    pub catalog: yi_agent_runtime::models::ModelCatalog,
    pub replay_cells: Vec<HistoryCell>,
    pub side_runtime: SideRuntime,
    pub context_inspector: Option<Arc<yi_agent_core::ContextInspector>>,
    pub session_seed: TuiSessionSeed,
}

pub fn run_tui(params: TuiLaunchParams) -> std::io::Result<()>
```

- `TuiChannels` 提升为 `pub struct TuiChannels`（字段保持 `input` / `interrupt` / `kill` / `control` / `decision` / `side`，`main.rs` 构造时 `side: None`，由 `TuiApp::new` 接管 `side_runtime.commands` 挂入 `channels.side`，与现行语义一致）。
- `run_tui` 负责终端生命周期（`enable_raw_mode`、主题检测、`EnterAlternateScreen`/`EnableBracketedPaste`/`EnableFocusChange`、`TitleHandle`、退出时 `restore_terminal`），内部构造 `TuiApp::new(params, theme, title)` 并调用 `app.run(&mut terminal, &CrosstermEventSource)`。
- 彻底移除 `run_tui` 上的 `#[allow(clippy::too_many_arguments)]`。

### 3.2 顶层状态 Owner：`TuiApp`

将 `run_loop_with_side` 栈上的全部运行态收口到 `TuiApp`，按可变性与生命周期分组，确保 Rust 借用检查在子字段间可自由拆分借用（disjoint field borrowing）：

```rust
pub(crate) struct TuiApp {
    /// 会话期只读的环境句柄与配置快照
    pub(crate) env: AppEnv,
    /// 异步输入通道、运行期设置观察租约与终端标题句柄
    pub(crate) io: AppIo,
    /// 主会话视图（转录历史 + 输入行）
    pub(crate) main_history: HistoryState,
    pub(crate) main_input: InputLine,
    /// 旁支会话视图（自带独立 HistoryState / InputLine / entry_id / in_side）
    pub(crate) side: SideSession,
    /// 会话级模型、effort、状态栏与成本状态
    pub(crate) session: SessionUi,
    /// 模型清单状态与重载路径
    pub(crate) models: ModelState,
    /// 全部交互浮层栈
    pub(crate) popups: PopupStack,
    /// 可变终端行为开关镜像（notifications / terminal_title / ...）
    pub(crate) controls: crate::tui::slash::TuiLiveControls,
    /// 终端窗口焦点标记
    pub(crate) focused: std::sync::atomic::AtomicBool,
    /// 循环记账：退出标记、审批输入模式、排队消息、任务/进程/看板状态、通知队列
    pub(crate) loop_bk: LoopBookkeeping,
}
```

其中：
- `AppEnv` 持有：`channels: TuiChannels`、`is_running: Arc<AtomicBool>`、`process_manager: Arc<ProcessManager>`、`workdir: PathBuf`、`mcp: Arc<McpManager>`、`config: TuiConfigSnapshot`、`theme: TuiTheme`、`context_inspector: Option<Arc<ContextInspector>>`。
- `AppIo` 持有：`agent_rx: Receiver<AgentEvent>`、`side_events: Option<Receiver<ConversationEvent>>`、`settings_lease: Option<SettingsObserverLease>`、`settings_wake: Option<watch::Receiver<u64>>`、`title: TitleHandle`。
  - **关键时序约束保持不变**：`settings_lease` 作为 `TuiApp` 字段自然活到 `TuiApp` drop（即整个主循环结束），满足"观察线程租约必须覆盖整场循环"的既有不变式。

#### 消除的临时壳与死参数
- 删除 `KeyContext`、`ViewContext`、`RuntimeContext`、`ModelContext` 四个临时借用结构体。
- `handle_key(&mut self, key: KeyEvent, frame: &FramePlan) -> KeyOutcome`、`handle_key_intercepts(&mut self, ...)`、`handle_mouse(&mut self, ...)`、`execute_slash_command(&mut self, cmd: SlashCommand, args: Option<String>, frame: &FramePlan) -> KeyOutcome` 全部成为 `TuiApp` 方法（或接收 `&mut TuiApp` 的子模块函数）。
- 删除 `execute_slash_command` 中 3 个未使用的参数 `_input_tx`、`_interrupt_tx`、`_kill_tx`。

### 3.3 单帧几何快照 (`FramePlan`) 与活动视图访问 (`ActiveView`)

#### `FramePlan`
每帧循环开头计算一次，贯穿该帧的渲染、视口锚定、按键滚动与斜杠输出：

```rust
pub(crate) struct FramePlan {
    pub area: Rect,
    pub layout: LayoutInfo,
    pub history_width: u16,
    pub history_height: u16,
    pub input_width: u16,
    pub max_scroll_offset: usize,
}
```

- 构造函数 `TuiApp::plan_frame(&self, area: Rect) -> FramePlan` 只调用一次 `compute_layout`。
- 单帧内不再重复计算 `compute_layout` 或 `text_width`；若本帧有 resize 或弹窗/队列高度变化导致视口锚点迁移，使用同一 `FramePlan` 更新 `previous_viewport`。

#### 活动视图访问器
在 `TuiApp` 上提供统一的活动视图访问方法，取代主循环里 5 处逐字复制的 `if side_session.in_side()` 分支：

```rust
impl TuiApp {
    pub(crate) fn in_side(&self) -> bool {
        self.side.in_side()
    }

    pub(crate) fn active_history(&self) -> &HistoryState {
        if self.side.in_side() { &self.side.history } else { &self.main_history }
    }

    pub(crate) fn active_history_mut(&mut self) -> &mut HistoryState {
        if self.side.in_side() { &mut self.side.history } else { &mut self.main_history }
    }

    pub(crate) fn active_input(&self) -> &InputLine {
        if self.side.in_side() { &self.side.input } else { &self.main_input }
    }

    pub(crate) fn active_input_mut(&mut self) -> &mut InputLine {
        if self.side.in_side() { &mut self.side.input } else { &mut self.main_input }
    }
}
```

### 3.4 主循环分层（`TuiApp::run`）

将原 818 行的 `run_loop_with_side` 拆为清晰的帧阶段方法，每帧主循环一目了然：

```rust
impl TuiApp {
    pub(crate) fn run<B: Backend, E: EventSource>(
        &mut self,
        terminal: &mut Terminal<B>,
        events: &E,
    ) -> std::io::Result<usize> {
        loop {
            self.poll_live_settings();
            self.drain_agent_events(terminal_width);
            self.drain_side_events(terminal_width);
            self.poll_background_subsystems(); // processes, subagent poller, trace streams, kanban async, model probe
            let frame = self.plan_frame(area);
            self.draw_frame(terminal, &frame)?;
            self.flush_notifications();
            if self.handle_next_event(events, &frame)? == LoopFlow::Break {
                break;
            }
        }
        Ok(self.finish_and_report_dropped())
    }
}
```

*(具体每一阶段的顺序严格保持与现行 `run_loop_with_side` 逐行等价，不改动帧首刷新、draw、notify flush、event poll 的相对时序，防止破坏任何测试断言。)*

### 3.5 模块目录结构（`src/tui/app/`）

将原 `src/tui/app.rs` 替换为目录模块 `src/tui/app/`：

```text
yi-agent-rs/crates/yi-agent/src/tui/app/
├── mod.rs            # pub use 对外 5 个符号 + TuiLaunchParams + run_tui + TuiApp 定义与 run() 主循环
├── state.rs          # TuiChannels, SideRuntime, TuiSessionSeed, SessionUi, ModelState, LoopBookkeeping, NotificationState, EffortSource, resolve_effort_state, EventSource, CrosstermEventSource
├── frame.rs          # LayoutInfo, FramePlan, compute_layout, wrap_input_buffer_with_cursor, build_input_line_with, draw_frame
├── input_routing.rs  # handle_key, handle_key_intercepts, handle_mouse, route_event, KeyOutcome, InterceptContext, ExitKeyVerdict, ApprovalRoute
├── slash_exec.rs     # execute_slash_command（按域拆成私有辅助：local UI / model&effort / daemon / side）
├── popups.rs         # PopupStack, RuntimePopup, AgentsPopup, ModelPicker, ModelProbe, KanbanLoopState, TraceRuntime, SubagentPollerHandle 及各弹窗渲染/按键处理
├── side_flow.rs      # SideSession, SideParentState, intercept_side_command, execute_side_command_in_main, handle_side_key, submit_side_draft, side_items_to_cells, format_side_usage
├── daemon_ops.rs     # daemon_* 与 subagent_children_at / format_agents_summary（原样归位）
└── tests.rs          # 原 app.rs:8160..22206 的测试模块 + TuiApp::for_test(...) 测试构建器与兼容薄包装
```

### 3.6 测试入口收口与历史 pre-theming shim 清理

1. **测试构建器 `TuiApp::for_test(...)`**（`#[cfg(test)]`）：
   - 提供链式配置方法（`.with_theme(...)`, `.with_side_runtime(...)`, `.with_seed(...)`, `.with_context_inspector(...)`, `.with_config(...)`, `.with_catalog(...)`, `.with_replay_cells(...)`），让新测试直接构造 `TuiApp` 跑 `app.run(&mut terminal, &events)`，无需再叠 19 参数的包装函数。
   - 原有 `run_tui_with_backend*` / `run_loop` 等测试辅助函数全部收口进 `#[cfg(test)]` 下的薄转发层，直接委托给 `TuiApp::for_test(...).run(...)`。既保证 68 处既有测试零改写全绿，又把测试脚手架完全隔离出生产代码。
2. **清理明确废弃的 pre-theming shim**：
   - 检查并移除 `src/tui/process_popup.rs`（`render_process_list_popup`, `render_process_detail_popup`）、`src/tui/queued.rs`（`render_queued_preview`）、`src/tui/bash_popup.rs`（`render_bash_popup`, `render_bash_detail_popup`）、`src/tui/trace.rs`（两个 pre-theming 函数）中标注 `Kept as the pre-theming signature; app.rs uses _with` 的旧函数，同时把调用它们的内部单测切到对应的 `_with(..., TuiTheme::DARK)` 版本。
   - 不碰未标注 pre-theming 且可能被其他测试/将来使用的 `#[allow(dead_code)]`（如 `trace.rs:68, 601, 657`）。

---

## 4. 风险与缓解

| 风险 | 缓解措施 |
|---|---|
| 拆分 8k 行生产代码时引入微妙的帧阶段顺序变化 | 每个子模块按"先搬迁函数、保持语义逐行一致，再做结构体收口"的渐进任务拆分；每步跑 `cargo test -p yi-agent --lib tui::app` 验证全绿 |
| `TuiApp` 方法内部出现可变借用冲突（例如同时借 `main_history` 和 `env.channels`） | `TuiApp` 按 `env` / `io` / `main_*` / `side` / `session` / `popups` / `loop_bk` 分域持有，必要时对单个小方法解构字段或传 `&mut self.main_history` + `&self.env` |
| `main.rs` 源码自检测试（如 `main.rs:5405` 检查 `fn run_tui_agent(`）意外失败 | 本卡不改动 `fn run_tui_agent(` 签名与函数名，只替换其内部 `run_tui(...)` 调用为 `TuiLaunchParams` |
| 14k 行测试搬迁时 `use super::*` 可见性报错 | `app/mod.rs` 对子模块内部协作类型统一用 `pub(super)` / `pub(crate)`，并在 `tests.rs` 顶部集中导入，确保所有 68 处调用点无缝编译 |

---

## 5. 验收标准

1. `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 已替换为 `src/tui/app/` 目录模块，单文件不再超过 ~1,500 行生产代码（`tests.rs` 除外）。
2. 存在顶层 `TuiApp` 与公开 `TuiLaunchParams`；`run_tui` 和 `TuiApp::run` 不再带有 `#[allow(clippy::too_many_arguments)]`。
3. `KeyContext`、`ViewContext`、`RuntimeContext`、`ModelContext` 四个临时借用结构体完全删除；`execute_slash_command` 不再包含 `_input_tx`/`_interrupt_tx`/`_kill_tx` 死参数。
4. 主循环每帧只调用一次 `compute_layout`（通过 `FramePlan`），活动视图访问通过 `TuiApp::active_history*` / `active_input*` 统一收口。
5. 标记 `Kept as the pre-theming signature; app.rs uses _with` 的废弃渲染 shim 全部清理完毕，对应单测已切到 `_with`。
6. `cargo fmt --all -- --check`、`just test-crate yi-agent`、`just ci` 全部通过，无新增 clippy warning。
