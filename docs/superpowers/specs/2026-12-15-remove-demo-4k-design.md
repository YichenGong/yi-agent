# 移除 TUI `--demo-4k` 功能设计

日期：2026-12-15
分支：`refactor/remove-demo-4k`
工作区：`.worktrees/remove-demo-4k`

## 1. 背景与目标

此前为适配 4k 共享上下文端点新增了 `--demo-4k` 纯聊模式（提交区间 `23391207..8642f203`，合并点 `b2f704e7` 与 `8642f203`）。现确认该需求下线，需要将其在代码、测试与文档中的所有引入整体移除，确保：

- 仓库中不再保留 `--demo-4k` CLI flag、TUI 专用分支、以及仅为该需求引入的 `shared_context_budget` 钳制机制。
- 其余所有功能（默认 TUI、`resume`/`fork`、`run`/headless、`app-server`、桌面端、子 agent、MCP、compact、`/model` 切模型与 `/effort` 覆盖）保持原样，零行为回归。
- 不修改或回滚 `8642f203` 之后合入的任何无关提交（如 v0.1.22 发布、kanban UI、CI 配置等）。

## 2. 精确移除范围

经全仓 `grep`（覆盖 `demo_4k`、`demo-4k`、`DEMO_4K`、`shared_context_budget`）及 `git log 8642f203..HEAD` 核验，`--demo-4k` 的全部痕迹仅存在于以下 **6 个文件**，且 4 个 Rust 文件在 `8642f203` 之后没有任何其他提交修改过：

### 2.1 `yi-agent-core`（2 个文件）

1. `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
   - 删除 `AgentConfig.shared_context_budget: Option<u32>` 字段及其 `Default` 初始化。
   - 删除常量 `SHARED_BUDGET_SAFETY_MARGIN`、`SHARED_BUDGET_MIN_OUTPUT_TOKENS` 和辅助函数 `clamp_max_tokens_for_shared_budget`。
   - 恢复 `prepare_think_request` 中 `let request = ProviderRequest { ... }`（去除 `mut` 及 `effective.shared_context_budget` 的 `max_tokens` 钳制块）。
   - 恢复 `estimate_prefill_tokens` 可见性为模块私有 `fn`（去除 `pub(crate)`）。
   - 删除测试结构体中的 `shared_context_budget: None` 字段初始化及 2 个单测：`shared_context_budget_clamps_max_tokens`、`shared_context_budget_applies_to_think_request`。
2. `yi-agent-rs/crates/yi-agent-core/src/compact.rs`
   - 恢复 `compact_session_with_budgets` 直接内联 `ProviderRequest` 调用 `provider.call(...)`，去除 `config.shared_context_budget` 钳制逻辑。
   - 删除单测 `compact_session_clamps_max_tokens_under_shared_context_budget`。

### 2.2 `yi-agent` CLI / TUI（2 个文件）

3. `yi-agent-rs/crates/yi-agent/src/config.rs`
   - 删除 `Cli.demo_4k: bool`（`#[arg(long = "demo-4k")]`）及文档注释。
   - 删除单测 `cli_parses_demo_4k_flag_for_tui_and_resume_and_fork`。
4. `yi-agent-rs/crates/yi-agent/src/main.rs`
   - 删除 `DEMO_4K_CONTEXT_LENGTH`、`DEMO_4K_COMPACT_RATIO`、`DEMO_4K_COMPACT_USER_BUDGET_TOKENS`、`DEMO_4K_COMPACT_TOOL_BUDGET_TOKENS`、`DEMO_4K_SYSTEM_PROMPT` 常量。
   - 删除 `validate_demo_4k_command`、`apply_demo_4k_config`、`demo_4k_system_prompt`、`build_demo_4k_tui_setup` 函数。
   - 删除 `main()` 中的 `validate_demo_4k_command(&cli)?;` 调用。
   - 恢复 `run_agent_with_seed`：
     - 去除 `let (mut config, ...)` 的 `mut` 与 `apply_demo_4k_config(&mut config, &cli);`。
     - 去除 `if cli.demo_4k { ... } else { ... }` 外壳，恢复无条件的 Skills / Builtin / Process / MCP / `mcp_reload` 工具注册、`build_agent_config` 与 `live_source_for`，向 `run_tui_agent` 直接传 `prompt.catalog`。
   - 恢复 `LiveRebuild::apply_selection`：删除 `self.config.shared_context_budget` 同步块。
   - 恢复 `run_tui_agent`：
     - 删除 `if !cli.demo_4k` 对 `attach_tui_runtime` 的包裹。
     - 删除 `DriverControl::McpReload` 与 `DriverControl::McpRefresh` 中的 `if cli.demo_4k { continue; }`。
     - 删除 `DriverControl::SetModel` 中 `effective` 的 `mut` 与 `apply_demo_4k_config(&mut effective, &cli);`。
     - 删除运行期 MCP 自动重载条件中的 `!cli.demo_4k &&`。
   - 删除 5 个单测：
     - `demo_4k_command_validation_accepts_tui_and_rejects_other_subcommands`
     - `demo_4k_config_sets_shared_4096_defaults_and_respects_explicit_flags`
     - `demo_4k_system_prompt_is_minimal_and_honors_override`
     - `demo_4k_tui_agent_config_has_zero_tools_minimal_prompt_and_4k_budget`
     - `demo_4k_model_switch_keeps_4096_shared_budget_and_threshold`

### 2.3 旧设计/计划文档（2 个文件）

5. 删除 `docs/superpowers/specs/2026-12-15-tui-demo-4k-design.md`
6. 删除 `docs/superpowers/plans/2026-12-15-tui-demo-4k.md`

## 3. 不变性保证与边界

- **无公开 API 破坏**：`shared_context_budget` 仅在本次 `--demo-4k` 需求中新增且只在 `yi-agent-core` 与 `yi-agent` 内部使用；全仓无任何其他 crate、desktop 前端、脚本或配置引用。
- **行为逐字节还原**：4 个 Rust 文件在移除后与 `23391207` 时刻的内容完全一致，保证普通 TUI、`resume`/`fork`、compact、MCP、subagent、`/model` 切换逻辑零意外改动。
- **不涉及 `docs/project-management/`**：`--demo-4k` 未写入项目进度表，无需修改进度文档。

## 4. 验收标准

1. 全仓残留扫描：`rg -n "demo_4k|demo-4k|DEMO_4K|shared_context_budget" yi-agent-rs/` 返回 0 匹配。
2. 4 个 Rust 文件与 `23391207` 对比零差异：`git diff 23391207 -- yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-core/src/compact.rs yi-agent-rs/crates/yi-agent/src/config.rs yi-agent-rs/crates/yi-agent/src/main.rs` 为空。
3. 格式与静态检查：`cargo fmt --all` + `just check-fast` + `just lint` 全绿。
4. 受影响范围测试：`just test-affected` 全绿；合并前在 worktree 跑完整 `just ci` 全绿。
5. CLI 冒烟：`cargo run -p yi-agent -- --demo-4k` 以 clap 未知参数错误退出（非 0），`cargo run -p yi-agent -- --help` 输出中不含 `--demo-4k`。
