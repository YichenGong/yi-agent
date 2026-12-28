# CLI `--system-prompt` 替换语义修正与 `--append-system-prompt` 设计

日期：2026-12-28
范围：`yi-agent-runtime`、`yi-agent`（CLI）

## 1. 背景与问题

当前 `yi-agent` 的系统提示词组装存在两处语义问题：

1. **`--system-prompt` 实际是追加而非替换**：
   - `LivePromptComposer::render_tracked`（`yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs:177-191`）和静态路径 `base_prompt_with_role`（`prompt.rs:269-285`）始终先把内建 `DEFAULT_SYSTEM_PROMPT` 写入 `prompt`，再将来自 CLI `--system-prompt` / 环境变量 `YI_AGENT_SYSTEM_PROMPT` / `settings.json` `agent.system_prompt` 的内容以 `\n\nUser-provided instructions:\n...` 追加在后面。
   - 这导致用户传入 `--system-prompt` 时无法替换内建系统提示词，且与 `settings.rs:314`（`覆盖默认系统提示词；留空表示用默认`）及 Desktop 中英文设置文案直接矛盾。
2. **缺少显式的追加入口**：
   - 修正 `--system-prompt` 为替换语义后，仍需要提供明确的追加入口，方便用户在保留默认（或替换后的）系统提示词基础上追加额外指令。
3. **顺带修复 `--naked` 的 live-settings 覆写隐患**：
   - `yi-agent run --naked` 在静态装配返回 `system_prompt: None`，但 `yi-agent/src/main.rs:2736-2740` 无条件调用 `live_source_for`，在 `catalog = None` 时构造 `PromptRole::Normal` 的 composer，会在首轮 `merge_static_and_live` 时把完整 system prompt 重新注入，违背 `--naked` 不补 system prompt 的契约。

## 2. 目标与全局约束

### 2.1 目标

1. **`--system-prompt <TEXT>`（替换模式）**：
   - 优先级链保持不变：CLI `--system-prompt` > 环境变量 `YI_AGENT_SYSTEM_PROMPT` > `settings.json` 的 `agent.system_prompt` > `None`。
   - 有效值非空（`trim()` 后非空）时，**替换**内建默认系统提示词 `DEFAULT_SYSTEM_PROMPT`（不再包含 `DEFAULT_SYSTEM_PROMPT` 正文，也不再包裹 `User-provided instructions:` 标题）。
   - 有效值为 `None` 或空白时，回退使用 `DEFAULT_SYSTEM_PROMPT`。
2. **`--append-system-prompt <TEXT>`（追加模式）**：
   - 在 CLI 全局参数 `Cli` 中新增 `--append-system-prompt <TEXT>`。
   - 同步支持环境变量 `YI_AGENT_APPEND_SYSTEM_PROMPT`（优先级：CLI `--append-system-prompt` > `YI_AGENT_APPEND_SYSTEM_PROMPT` > `None`；空白视为 `None`）。
   - 当值非空（`trim()` 后非空）时，紧跟在基础系统提示词（默认提示词或 `--system-prompt` 替换后的正文）之后追加 `\n\nUser-provided instructions:\n<append>`。
   - `--system-prompt` 与 `--append-system-prompt` 可同时使用：先以 `--system-prompt` 替换默认提示词，再在其后追加 `--append-system-prompt`。
3. **Tools 与 Skills Catalog 的行为保持不变**：
   - **Tools（内置工具、进程工具、Skill 工具、MCP 工具）**：通过 `ProviderRequest.tools`（LLM API 的 `tools` 参数）独立传递，不在 system prompt 文本中。替换或追加 system prompt 均不影响工具注册与下发。
   - **Skills catalog**：继续在 `stable_tail` 之后追加到 system prompt 末尾（`## Skills ...`），除非处于 `--naked` 模式。
4. **`--naked` 模式保持彻底裸模型**：
   - `yi-agent run --naked` 即使搭配 `--system-prompt` / `--append-system-prompt` 或 `settings.json` 中的 `agent.system_prompt`，也始终通过 `PromptRole::Naked` 产出 `system_prompt = None`、不扫描 skills catalog、不注册工具。

### 2.2 全局约束

1. **不改动 `settings.json` 的 16 字段 schema（`FIELDS`）**：不新增 `agent.append_system_prompt` 持久化设置键，不修改 Desktop 设置页结构，避免引入无关 schema/UI 变更。`append_system_prompt` 作为会话级稳定字段随 `RuntimeConfig` 进入 `LivePromptComposer`（与 `role_prompt` 一致）。
2. **保留 `normal_role_orders_every_segment` 测试名**：`scripts/runtime-settings-consumers.json` 等消费登记可能引用该测试名，保留函数名并更新其断言以反映新契约。
3. **单一组合实现**：静态路径（`base_prompt_with_role`）与 live 路径（`LivePromptComposer::render_tracked`）必须保持逐字节一致的段落顺序与分隔符。
4. **段落顺序契约（非 naked）**：
   1. `base`：`system_prompt`（非空时替换默认）或 `DEFAULT_SYSTEM_PROMPT`（未设/空白时）
   2. `append`（仅当 `append_system_prompt` 非空）：`\n\nUser-provided instructions:\n<trimmed>`
   3. `stable_tail`：`Project instructions (AGENTS.md):`（可选）→ `## Environment` → `Current date: YYYY-MM-DD`
   4. `skills catalog`（启用 skills 且非空时）：`\n\n<catalog>`
   5. `role_prompt`（若有，如组长会话）：`\n\n<role_prompt>`
   6. `side_system_prompt`（仅 `PromptRole::Side`，始终包在最外层尾部）
5. **项目规范**：严格在 worktree 分支开发，提交遵循 conventional commits（无 `Co-Authored-By`），合入前跑 `cargo fmt --all`、`just ci-fast` 与 `just ci` 全绿，同步更新 `docs/project-management/` 对应条目。

## 3. 分模块设计

### 3.1 `yi-agent-runtime/src/config.rs`

- `RuntimeConfig` 新增字段：
  ```rust
  pub append_system_prompt: Option<String>,
  ```
- `ConfigOverrides` 新增字段：
  ```rust
  pub append_system_prompt: Option<String>,
  ```
- `load_with_sources` 解析 `append_system_prompt`：
  - 优先取 `overrides.append_system_prompt`，否则读环境变量 `YI_AGENT_APPEND_SYSTEM_PROMPT`。
  - 经 `.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())` 规范化（空白视为 `None`）。
- `sample_config()` 初始化 `append_system_prompt: None`。
- 所有手写构造 `RuntimeConfig` / `ConfigOverrides` 的测试点同步补齐该字段（或使用 `..Default::default()`）。

### 3.2 `yi-agent-runtime/src/live_settings/prompt.rs`

- `LivePromptComposer` 新增稳定字段：
  ```rust
  /// Optional instructions appended after the base system prompt (`--append-system-prompt`).
  append_prompt: Option<String>,
  ```
  在 `LivePromptComposer::new` 中从 `cfg.append_system_prompt` 经 `trim().filter(!is_empty)` 固化。
- `LivePromptComposer::render_tracked(user: Option<&str>, budget: usize, source: ValueSource)`：
  - `user` 为有效 `agent.system_prompt`（经 `trim().filter(!is_empty)`）：
    ```rust
    let base = user.unwrap_or(&self.head);
    let mut prompt = String::with_capacity(base.len() + self.tail.len() + 256);
    prompt.push_str(base);
    if let Some(append) = &self.append_prompt {
        prompt.push_str("\n\nUser-provided instructions:\n");
        prompt.push_str(append);
    }
    prompt.push_str(&self.tail);
    ```
  - 后续 `catalog`、`role_prompt`、`PromptRole::Side` 保持不变。
- `base_prompt_with_role` 签名更新为：
  ```rust
  pub(crate) fn base_prompt_with_role(
      user: Option<&str>,
      append: Option<&str>,
      workdir: &Path,
      role: Option<&str>,
  ) -> String
  ```
  逻辑与 `render_tracked` 完全一致：
  - `user` 非空时替换 `AgentConfig::default_system_prompt()`；否则使用默认。
  - `append` 非空时追加 `\n\nUser-provided instructions:\n<append>`。
  - 接着拼接 `stable_tail(workdir)` 与可选 `role`。

### 3.3 `yi-agent-runtime/src/bootstrap.rs`

- `resolve_system_prompt_with_role(cfg: &RuntimeConfig)`：
  传入 `cfg.system_prompt.as_deref()`、`cfg.append_system_prompt.as_deref()`、`&cfg.workdir`、`cfg.role_prompt.as_deref()`。
- 新增 `live_source_for_naked`（或 `live_source_for_role`）：
  ```rust
  pub fn live_source_for_naked(
      cfg: &RuntimeConfig,
      binding: Option<&crate::live_settings::binding::RuntimeSettingsBinding>,
  ) -> Option<yi_agent_core::live_settings::SharedSettingsSource>
  ```
  内部使用 `PromptRole::Naked` 构造 `LivePromptComposer`（`skills: None`），确保 naked 会话仍可响应非 prompt 运行期设置（如 `max_turns`），同时 `snapshot().system_prompt` 恒为 `None`。
- 更新 `bootstrap.rs` 内的测试，覆盖：
  - `system_prompt` 为 `None` → 使用 `DEFAULT_SYSTEM_PROMPT`
  - `system_prompt` 为 `Some(...)` → 替换 `DEFAULT_SYSTEM_PROMPT`（不包含默认提示词，且仍保留 `AGENTS.md`、`Environment`、`Current date`、skills catalog）
  - `append_system_prompt` 为 `Some(...)` → 保留基础提示词并在其后追加 `User-provided instructions:`
  - 两者同时存在 → 替换基础提示词 + 追加 `User-provided instructions:` + `AGENTS.md` / `Environment` / `Current date` / skills catalog

### 3.4 `yi-agent/src/config.rs` 与 `yi-agent/src/main.rs`

- `yi-agent/src/config.rs`：
  - `Cli::system_prompt` 帮助文案更新为：
    `/// Replace the built-in default system prompt (skills catalog, project instructions, and tools still apply)`
  - `Cli` 新增：
    ```rust
    /// Append custom instructions after the system prompt
    #[arg(long)]
    pub append_system_prompt: Option<String>,
    ```
  - `From<&Cli> for ConfigOverrides` 补充 `append_system_prompt: cli.append_system_prompt.clone()`。
  - 更新 CLI 参数解析与 adapter 测试。
- `yi-agent/src/main.rs`：
  - `run_headless` 中根据 `naked` 分支选择 live source：
    ```rust
    let live_settings = if naked {
        yi_agent_runtime::bootstrap::live_source_for_naked(&config, Some(&settings_binding))
    } else {
        yi_agent_runtime::bootstrap::live_source_for(
            &config,
            setup.catalog.as_ref(),
            Some(&settings_binding),
        )
    };
    ```
  - 补充 headless 测试验证 `--system-prompt` 替换、`--append-system-prompt` 追加、以及 `--naked` 搭配 `--system-prompt` 时 live snapshot 仍产出 `None`。

## 4. 兼容性与回归检查

- `yi-agent-runtime/src/live_settings/binding.rs`、`yi-agent-app-server/src/server/tests/lead.rs`、`yi-agent-subagent` 等既有测试中：
  - 凡是往 `agent.system_prompt` 写入测试串（如 `"USER-A"`、`"USER-SEGMENT"`）的测试，替换为新语义后其 `system_prompt` 仍包含该测试串（且 `role_prompt` / `AGENTS.md` / `catalog` 顺序不变）；若存在断言「同时包含 `DEFAULT_SYSTEM_PROMPT` 与 `user`」的测试，按新语义更新或拆分为替换与追加两个用例。
- 全量验证命令（在 `yi-agent-rs/` 下）：
  - `just test-crate yi-agent-runtime`
  - `just test-crate yi-agent`
  - `just test-crate yi-agent-app-server`
  - `just test-crate yi-agent-subagent`
  - `cargo fmt --all`
  - `just ci`
