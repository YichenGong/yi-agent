# `/context` 命令设计文档

- 日期：2026-11-29
- 分支：`feat/context-command`
- 范围：`yi-agent-core`、`yi-agent-app-server`、`yi-agent`（TUI）、`desktop`（桌面端）

## 1. 目标与范围

为用户提供 `/context` 命令，在桌面端和 TUI 中直观查看当前会话的上下文状态：
- 当前上下文总占用、模型上下文窗口上限、自动压缩阈值与剩余余量；
- 按组成维度的 token 拆解（System Prompt、内置工具、MCP 工具、用户消息、助手消息、工具调用与结果、图片）；
- 影响上下文的关键策略摘要（当前模型、自动压缩阈值与比例、图片上限、保留思考开关、消息总数）。

### 非目标
- 不取代 `/usage`（累计用量与美元成本）或 `/cost`（TUI 累计 token 表格）；`/context` 专注“当前上下文快照”。
- 不在 `/context` 中执行修改操作（如触发压缩、清空历史或改配置），保持纯只读诊断。
- 不拆解 System Prompt 内部子段落（基础指令 / AGENTS.md / Skills 目录）或按单条消息做 Top-N 排行。

---

## 2. 架构决策

采用 **`yi-agent-core` 共享快照计算 + 轻量只读 `ContextInspector`** 方案：
- `yi-agent-core::context_status` 作为双端唯一口径源，复用 `yi-agent-core::token_estimate`。
- 活跃会话的 `ContextInspector` 持有已有的 `Arc<Mutex<Session>>`（短持锁只读，不跨 `.await`）与一份 `Arc<RwLock<ContextMetadata>>`（仅在会话装配、切模型、重载 MCP、改 `preserve_thinking` / 图片上限、读取前刷新热更新配置时更新）。
- 不走 `SessionCommand` / `DriverControl` 命令队列，从而保证 **turn 运行中也能零阻塞实时查看 `/context`**。
- 桌面端查看未加载的冷态历史会话时，app-server 直接从持久化 `ThreadStore` + 生效模型配置计算快照，不拉起 driver、不抢 writer 锁。

---

## 3. 核心数据模型与计算口径（`yi-agent-core::context_status`）

### 3.1 数据结构

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextUsageSource {
    /// 来自上一轮 provider 实测 `prompt_total + output`（与 `Session::compact_judge_tokens` 同源）
    Measured,
    /// 来自各分段本地估算总和（尚无实测值、刚 `/clear`、刚 `/compact` 或冷态会话）
    Estimated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBucket {
    pub tokens: u32,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantContextBucket {
    pub tokens: u32,
    pub thinking_tokens: u32,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBreakdown {
    pub system_prompt_tokens: u32,
    pub builtin_tools: ContextBucket,
    pub mcp_tools: ContextBucket,
    pub user_messages: ContextBucket,
    pub assistant_messages: AssistantContextBucket,
    pub tool_activity: ContextBucket,
    pub images: ContextBucket,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextMetadata {
    pub model: String,
    pub context_window: u32,
    pub context_window_is_default: bool,
    pub compact_threshold: Option<u32>,
    pub compact_ratio: Option<u32>,
    pub request_max_images: Option<u32>,
    pub preserve_thinking: bool,
    pub system_prompt_tokens: u32,
    pub builtin_tools: ContextBucket,
    pub mcp_tools: ContextBucket,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextStatus {
    pub model: String,
    pub used_tokens: u32,
    pub used_source: ContextUsageSource,
    pub estimated_total_tokens: u32,
    pub context_window: u32,
    pub context_window_is_default: bool,
    pub compact_threshold: Option<u32>,
    pub compact_ratio: Option<u32>,
    pub remaining_to_window: u32,
    pub remaining_to_compact: Option<u32>,
    pub request_max_images: Option<u32>,
    pub preserve_thinking: bool,
    pub message_count: u32,
    pub breakdown: ContextBreakdown,
}
```

### 3.2 总览计算规则
- `estimated_total_tokens` = 7 个分段估算 token 的饱和加和：`system_prompt_tokens + builtin_tools.tokens + mcp_tools.tokens + user_messages.tokens + assistant_messages.tokens + tool_activity.tokens + images.tokens`。
- `used_tokens` 与 `used_source`：
  - 若 `session.last_input_tokens()` 为 `Some(input)`，取 `input.saturating_add(session.last_output_tokens().unwrap_or(0))`，`used_source = Measured`；
  - 否则取 `estimated_total_tokens`，`used_source = Estimated`（不使用旧的 `last_request_estimate`，因为本地分段总和始终反映当前最新的会话消息和元数据）。
- `context_window`：取 `RuntimeConfig.model_context_length`（`> 0` 时），`context_window_is_default = false`；未声明时使用兜底常量 `200_000`（复用 `yi-agent-runtime` 现有默认窗口常量），`context_window_is_default = true`。
- `compact_threshold`：`Some(t)` 且 `t > 0` 视为启用；`None` 或 `Some(0)` 归一化为 `None`（自动压缩已关闭）。
- `remaining_to_window = context_window.saturating_sub(used_tokens)`。
- `remaining_to_compact = compact_threshold.map(|t| t.saturating_sub(used_tokens))`。

### 3.3 七个组成桶的计算规则（互不重叠）

| 桶 | 统计内容 | `count` 含义 |
|---|---|---|
| `system_prompt_tokens` | `estimate_text_tokens(system_prompt)` | 无（固定 1 份） |
| `builtin_tools` | 所有非 MCP 工具的 `name + description + input_schema` 估算之和 | 内置工具数 |
| `mcp_tools` | 所有 MCP 工具（工具名以 `mcp__` 开头）的 `name + description + input_schema` 估算之和 | MCP 工具数 |
| `user_messages` | `Role::User` 消息中的非图片文本块（`ContentBlock::Text` 等） | `Role::User` 消息条数 |
| `assistant_messages` | `Role::Assistant` 消息中的 `ContentBlock::Text` + `ContentBlock::Thinking`；同时将 `Thinking` 估算单独记入 `thinking_tokens` | `Role::Assistant` 消息条数 |
| `tool_activity` | `ContentBlock::ToolUse`（`name + input`）+ `ContentBlock::ToolResult` 中的非图片文本部分 | `ToolUse` 块数量 |
| `images` | 所有 `ContentBlock::Image`（含用户消息图片及 `ToolResult` 内嵌图片），每张按 `IMAGE_TOKEN_ESTIMATE`（1844）计 | 图片总张数 |

关键不变量：
- `ContentBlock::Image` 只计入 `images` 桶，不重复计入 `user_messages` 或 `tool_activity`。
- 7 个桶的 `tokens` 之和精确等于 `estimated_total_tokens`。
- UI 渲染进度条分段占比与明细占比时，均以 `estimated_total_tokens` 为分母（当 `estimated_total_tokens == 0` 时全为 0%），保证各分段占比之和为 100%，不会因实测值与本地估算偏差产生视觉矛盾。

### 3.4 `ContextInspector`
- 结构：`ContextInspector { session: Arc<Mutex<Session>>, metadata: Arc<RwLock<ContextMetadata>> }`。
- 方法：
  - `new(session: Arc<Mutex<Session>>, metadata: ContextMetadata) -> Self`
  - `snapshot(&self) -> ContextStatus`（先短持锁读 `metadata` clone，再短持锁遍历 `session.messages()` 与 `last_input_tokens`/`last_output_tokens`，锁绝不嵌套、绝不跨 `.await`）
  - `update_metadata(&self, f: impl FnOnce(&mut ContextMetadata))`
- 工具估算辅助函数 `summarize_tools(defs: &[ToolDefinition]) -> (ContextBucket, ContextBucket)`，返回 `(builtin_tools, mcp_tools)`，按 `def.name.starts_with("mcp__")` 区分。

---

## 4. 协议层与后端接入

### 4.1 app-server RPC：`thread/context/read`
- 方法名：`thread/context/read`（同步更新 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt`）。
- 参数：`{ "threadId": "<id>" }`。
- 响应类型：`ThreadContextStatus`（定义于 `yi-agent-app-server/src/protocol.rs`，带 `#[derive(Serialize, TS)]` 并导出到 `desktop/src/lib/generated/ThreadContextStatus.ts`）：
  - 包含 `ContextStatus` 全部字段（展平或嵌套同构子结构），额外包含 `is_cold: bool`（活跃会话为 `false`，冷态持久化会话为 `true`）。
- 路由归属：`rpc/thread/content/context_read.rs`，在 `rpc/thread/content/mod.rs` 与 `rpc/thread/mod.rs` 分派。

### 4.2 活跃会话与元数据同步点（app-server）
- `ThreadSession` 新增 `pub context_inspector: Arc<ContextInspector>` 字段。
- 活跃会话查询 `thread/context/read` 时：
  1. 若存在 `live_settings`，刷新 `compact_threshold`、`compact_ratio` 和最新 `system_prompt_tokens` 到 `context_inspector`（短写锁）；
  2. 调用 `context_inspector.snapshot()`，附 `is_cold: false` 返回。
- 元数据同步点：
  1. 会话启动/恢复装配完成（`server/assembly.rs` / `server/driver/launcher.rs`）：基于初始 `AgentConfig`、`ToolRegistry`、生效 `RuntimeConfig` 构造 `ContextInspector`；
  2. `SessionCommand::SetModel` 成功重建后：更新 `model`、`context_window`、`context_window_is_default`、`compact_threshold`、`compact_ratio`、`request_max_images`；
  3. `SessionCommand::ReloadMcp` 成功后：按重建后的 `ToolRegistry` 重算 `builtin_tools`、`mcp_tools`；
  4. `SessionCommand::SetPreserveThinking` 成功后：更新 `preserve_thinking`；
  5. `SessionCommand::HotApplyImageLimit` 成功后：更新 `request_max_images`。

### 4.3 冷态会话回退路径（app-server）
- 当 `threadId` 不在 `state.threads` 时，从 `ThreadStore` 查找元数据（找不到返回既有 unknown-thread 错误）：
  1. 通过 `store.load_session(thread_id)` 载入历史消息与持久化的 token 状态；
  2. 通过与 `thread_config_view` 相同的 `models::resolve_effective` 路径解析该会话生效模型、`context_window`、`compact_threshold`、`compact_ratio`、`request_max_images`、`preserve_thinking`；
  3. 用该会话 `cwd` 估算 `system_prompt_tokens`，`builtin_tools` / `mcp_tools` 记为 `0`（不拉起工具/MCP 实例）；
  4. 计算快照并置 `is_cold: true` 返回。

### 4.4 TUI 接入（`crates/yi-agent`）
- `main.rs` 装配 `Agent` 时创建 `Arc<ContextInspector>`，传入 TUI 主循环与 driver。
- driver 在处理 `SetModel`、MCP 重载、配置变更时同步更新 `ContextInspector` 元数据；执行 `/context` 前若存在 `TuiLiveSettings`，同步刷新热更新的 `compact_ratio` / `compact_threshold` 与最新 system prompt token。
- TUI 的 `/context` 命令直接调用 `inspector.snapshot()`，即使在 turn 运行中也可立即渲染，不等待当前 turn 结束。

---

## 5. 桌面端与 TUI 展示设计

### 5.1 桌面端（`desktop/`）
- **Slash 命令注册**：
  - `desktop/src/lib/slash.ts`：`SLASH_COMMANDS` 新增 `{ name: "context", description: "查看当前上下文占用与组成", usage: null, needsArg: false, availableDuringTurn: true }`；`HELP_GROUPS` 中「状态」分组改为 `["config", "usage", "context"]`。
  - `desktop/src/lib/sideCommands.ts`：`SIDE_SAFE_COMMANDS` 加入 `"context"`。
- **卡片状态与渲染**：
  - `desktop/src/lib/session.ts`：`NoticeBody` 新增 `{ kind: "context"; data: ThreadContextStatus | null; error: string | null }`，`CARD_KINDS` 补 `context: true`。
  - `desktop/src/App.tsx`：`onSlashCommand` 新增 `case "context"`，调用 `c.request<ThreadContextStatus>("thread/context/read", { threadId: id })`，成功写入 `data`，失败写入 `error`。
  - `desktop/src/components/ChatView.tsx`：穷尽 `switch` 新增 `case "context"` 渲染 `<ContextCard data={body.data} error={body.error} />`。
- **`ContextCard.tsx` 布局**：
  - 沿用 `UsageCard` / `ConfigCard` 的圆角边框容器（`data-testid="context-card"`）。
  - **标题行**：「上下文状态」+ 来源徽标（`实测` 或 `估算`，`is_cold` 时额外附 `历史快照`）。
  - **总览与分段进度条**：
    - 主数值：`已用 / 上限 (xx.x%)`；`context_window_is_default` 为真时附注「默认窗口」。
    - 横向分段条：按 7 桶占比分配色段；当 `compact_threshold` 存在且 `< context_window` 时在对应百分比处绘制竖向阈值刻度线。
    - 进度条超过 100% 时条宽封顶 100%，百分比按真实值显示并使用警告色。
    - 余量提示行：
      - 自动压缩开启且未达阈值：`距自动压缩余量 X tokens · 距窗口上限余量 Y tokens`
      - 已达到或超过阈值：`已超过自动压缩阈值，将在下一轮前自动压缩`
      - 自动压缩关闭：`自动压缩已关闭 · 距窗口上限余量 Y tokens`
  - **组成拆解表**：7 行（色点 + 分类名、数量、估算 token、占比 %）：
    - System Prompt
    - 内置工具（`N 个`）
    - MCP 工具（`N 个`）
    - 用户消息（`N 条`）
    - 助手消息（`N 条`，`thinking_tokens > 0` 时附注 `含 thinking X`）
    - 工具调用与结果（`N 次`）
    - 图片（`N 张`）
  - **策略摘要**：模型、自动压缩阈值（带比例 % 或「已关闭」）、图片上限（如 `当前 2 / 上限 3 张`，无上限时仅显示 `当前 N 张`）、保留思考（`开` / `关`）、消息总数。
  - 错误态：与 `ConfigCard` 一致显示错误提示文本。

### 5.2 TUI（`crates/yi-agent/src/tui/`）
- `slash.rs`：新增 `SlashCommand::Context`，名称 `"context"`，描述 `"查看当前上下文占用与组成"`，加入 `all()` 与 `/help`。
- `app.rs`：`SlashCommand::Context` 分发：
  - 若带参数，提示 `用法: /context`（与 `/config` 一致）；
  - 否则刷新热配置后取 `inspector.snapshot()`，调用 `tui::context::render(&status)` 产出 Markdown，推入 `HistoryCell::Markdown`。
  - 允许在 turn 运行中直接执行。
- `context.rs` 渲染格式：
  - 标题 + ASCII 进度条（20 格）+ 总览与来源标记；
  - 自动压缩余量与窗口余量行；
  - Markdown 表格列出 7 桶（分类 / 数量 / 估算 Token / 占比）+ 估算总计行；
  - 底部策略摘要行（模型、自动压缩阈值、图片上限、保留思考、消息数）。

---

## 6. 边界情况

1. **全新空会话（0 消息）**：正常渲染 System Prompt + 工具定义的静态基线占用，`used_source = Estimated`，不报错、不提示“无数据”。
2. **刚 `/clear` 或刚 `/compact` 之后**：`Session::clear_token_tracking()` 清空了 `last_input_tokens`，`ContextStatus` 自动切到 `Estimated`，立即反映清空/压缩后的真实低占用，而不是残留压缩前的旧实测值。
3. **自动压缩关闭（`None` 或 `0`）**：不画刻度线，明确提示「自动压缩已关闭」。
4. **已用超过窗口上限**：进度条封顶 100%，`remaining_to_window` 饱和为 `0`，百分比按实际值展示并高亮警告。
5. **冷态历史会话**：标记 `is_cold = true`，不拉起 driver，界面展示「历史快照」。

---

## 7. 测试与验收计划

1. **`yi-agent-core` 单元测试**：
   - 空会话静态基线；
   - 实测优先与估算回退；
   - 7 桶拆解准确性（图片与 `ToolResult` 内嵌图片只计入 `images`、thinking 拆解、MCP 工具按 `mcp__` 归类）；
   - 自动压缩关闭、超窗口上限饱和边界；
   - `ContextInspector` 并发读取与元数据更新。
2. **`yi-agent-app-server` 测试**：
   - `thread/context/read` 活跃会话（含 turn 运行中读取）、冷态会话、未知 thread 错误；
   - `SetModel` / `ReloadMcp` / `SetPreserveThinking` / `HotApplyImageLimit` 后元数据同步；
   - `thread_methods_baseline` 校验与 `just bindings-check`。
3. **`yi-agent`（TUI）测试**：
   - `/context` 命令解析、前缀补全、`/help` 展示、带参提示；
   - `tui::context::render` 输出覆盖正常态、空会话、自动压缩关闭、超限态；
   - turn 运行中触发 `/context` 立即渲染。
4. **`desktop` 测试与视觉检查**：
   - `slash.test.ts`、`sideCommands.test.ts`、`session.test.ts`、`ContextCard.test.tsx`、`ChatView.test.tsx`、`App.test.tsx`；
   - 通过 `ui-screenshot` 验证深/浅主题下的 `ContextCard` 布局与对比度。
5. **收尾门禁**：`cargo fmt --all`、`just ci`（全 24 项门禁全绿）、桌面端 `npm test` & `npm run build`、更新 `docs/project-management/` 对应模块进度。
