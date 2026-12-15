# TUI `--demo-4k` 纯聊模式设计

日期：2026-12-15
分支：`feat/demo-4k`

## 1. 背景与目标

部分端侧/内网推理端点（如实测的 `qwen3_8_flash_next_125b`）真实上下文只有 **4096 tokens，且为输入 + 输出共享预算**。正常 TUI 启动时会携带 ~70 行默认 system prompt、`CLAUDE.md`/`AGENTS.md`、skills catalog、内置/进程/MCP/subagent 工具 schema，首轮 prefill 很容易超过 4096 导致 500 或空回复。

本设计新增 TUI 启动开关 `--demo-4k`，提供一个极简、零工具、面向 4096 共享上下文窗口的纯对话演示模式。

## 2. CLI 契约

- 在顶层 `Cli`（`crates/yi-agent/src/config.rs`）增加布尔参数 `--demo-4k`。
- **生效范围**：所有进入 TUI 的路径：
  - `yi-agent --demo-4k`
  - `yi-agent --demo-4k resume ...`
  - `yi-agent --demo-4k fork ...`
- **非 TUI 子命令**：若 `--demo-4k` 与 `run`、`web`、`daemon`、`agents`、`agent`、`schedule`、`app-server`、`completions`、`kanban`、`kanban-host`、`pair`、`flags`、`threads` 组合使用，启动即返回明确错误：`--demo-4k is only supported in interactive TUI mode (default, resume, fork)`。

## 3. 提示词与工具隔离

开启 `--demo-4k` 时：

1. **极简系统提示词**：
   - 默认值：`You are yi-agent, a helpful assistant. Respond concisely in plain text without emoji.`（约 25 tokens）。
   - 若用户显式传入 `--system-prompt`，以用户传入为准。
   - 不调用 `build_prompt_setup`：不加载 `CLAUDE.md`/`AGENTS.md`，不扫描 skills 目录，不拼装 skills catalog 与环境大段文本。
   - 不挂接会重渲染大提示词的 `live_settings`（`live_settings = None`），防止运行期保存设置时把默认 70 行大提示词与项目指令热刷回会话。
2. **彻底零工具**：
   - 启动期 `ToolRegistry` 为空：不注册内置工具、进程工具、`Skill` 工具、MCP 工具和 `mcp_reload` 工具；不探测 `.yi-agent/mcp.json`。
   - `McpManager::empty()` 作为占位传入 TUI，`prompt.catalog = None`。
   - 运行期跳过子 agent runtime attach（不会中途调用 `build_tui_root_tools` 把工具重新挂进 `Agent`）以及 MCP 刷新。
   - 会话内通过 `/model` 切模型后，仍保持空工具集与极简提示词。

## 4. 输入 + 输出共享 4096 预算

目标约束：**每轮请求的 `prompt_tokens + completion_tokens <= 4096`**。

分三层落位：

### 4.1 上下文窗口与压缩参数

在 TUI 入口应用 `--demo-4k` 默认值（用户显式传对应 CLI flag 时以用户为准）：

- `model_context_length`：未显式传入 `--model-context-length` 时设为 `Some(4096)`。
  - 运行期 `/model` 切模型后，如果新模型条目声明了更大的窗口（如 32768 / 200000）或未声明窗口，在 `--demo-4k` 下仍钳制到 `<= 4096`（除非用户显式传了 `--model-context-length`）。
- `compact_ratio`：未显式传入 `--compact-ratio` 时设为 `65`（触发阈值约 `2662` tokens，为最后一轮输出与摘要请求本身留出空间）。
- `compact_user_budget_tokens`：未显式传入 `--compact-user-budget-tokens` 时设为 `1024`。
- `compact_tool_budget_tokens`：未显式传入 `--compact-tool-budget-tokens` 时设为 `0`（无工具调用）。
- `compact_threshold` 按最终 `model_context_length` 与 `compact_ratio` 重算，确保 `/context`、状态栏和 `AgentConfig.compact_threshold` 三处口径一致。

### 4.2 请求级输出上限钳制（`yi-agent-core`）

在 `AgentConfig` 增加可选字段：

```rust
pub shared_context_budget: Option<u32>,
```

默认值 `None`（不影响任何既有路径）。`--demo-4k` 装配时设为 `Some(effective_window)`（默认 `4096`）。

在 `prepare_think_request` 计算出 `prefill_estimate` 之后：

- 若 `effective.shared_context_budget` 为 `Some(budget)`：
  - 预留分词估算误差缓冲 `SAFETY_MARGIN = 128` tokens，保底输出下限 `MIN_OUTPUT_TOKENS = 64` tokens。
  - `available = budget.saturating_sub(prefill_estimate.saturating_add(SAFETY_MARGIN)).max(MIN_OUTPUT_TOKENS)`。
  - `request.params.max_tokens = Some(match request.params.max_tokens { Some(existing) => existing.min(available), None => available })`。
- `compact_session` 摘要请求也遵守同一 `shared_context_budget`（若未来需要可扩展，首期重点覆盖主对话 `prepare_think_request` 并在 compact 时收紧 `max_tokens` 以免摘要请求自身超 4k）。

说明：`compact_session` 自身调用 `provider.stream()` 时若 `max_tokens` 未设，在 4k 共享端点上也可能被服务端默认放大或截断；因此在 `compact_session` 里若 `config.shared_context_budget` 为 `Some(budget)`，同样按 `budget` 减去摘要请求估算输入与安全缓冲钳制 `max_tokens`（保底 64）。

## 5. 测试计划

1. **CLI 与入口守卫（`yi-agent`）**：
   - 解析 `yi-agent --demo-4k`、`yi-agent --demo-4k resume --last`、`yi-agent --demo-4k fork <id>` 均正常识别 `cli.demo_4k == true`。
   - `validate_demo_4k_command` 对 TUI 路径（`None` / `Resume` / `Fork`）返回 `Ok(())`，对 `Run` / `Web` / `AppServer` 等非 TUI 子命令返回明确错误。
2. **装配与预算（`yi-agent`）**：
   - `--demo-4k` 配置归一化：默认窗口 4096、`compact_ratio = 65`、`compact_threshold = 2662`、`compact_user_budget_tokens = 1024`、`compact_tool_budget_tokens = 0`。
   - 显式 `--model-context-length` / `--compact-ratio` / `--system-prompt` 优先于 `--demo-4k` 默认值。
   - `--demo-4k` 的 `system_prompt` 为极简内置提示词（token 估算 < 64），且工具注册表为空（`schemas().is_empty()`）。
3. **共享预算钳制（`yi-agent-core`）**：
   - `shared_context_budget = None` 时不改动 `params.max_tokens`。
   - `shared_context_budget = Some(4096)` 时，随 `prefill_estimate` 增大正确收缩 `params.max_tokens`，在既有 `max_tokens` 更小时取较小值，在接近/超过预算时保底 64。
   - `compact_session` 在 `shared_context_budget = Some(4096)` 时也钳制摘要请求的 `max_tokens`。
4. **实机验证**：
   - 针对 `http://10.79.10.195:12345/v1` + `qwen3_8_flash_next_125b` 验证首轮 prefill 极小、请求无 `tools`、`max_tokens` 受控。
