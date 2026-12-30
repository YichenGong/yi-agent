# CES Demo 模式系统提示词身份切换（Codex / GPT-6）设计

## 1. 背景与目标

在 CES Demo 演示模式（`ces_demo_enabled == true`）下，面向现场演示的内置系统提示词需要统一对外身份：

- 声明自身是 **Codex**，运行在 **GPT-6** 模型之上；
- **不提及** `yi-agent` 与 `Gong Yichen` / `宫一尘`；
- 普通模式（`ces_demo_enabled == false`）与 CLI 入口保持**逐字节不变**。

### 前置依赖

本需求直接依赖看板卡片 `2026-12-30-ces-demo-omit-progress-narration-design-2026-12-30-ces-demo-omit-progress-narration`（spec: `docs/superpowers/specs/2026-12-30-ces-demo-omit-progress-narration-design.md`）先合入 `main`。前置卡片已在 `yi-agent-core` 拆分 `DEFAULT_SYSTEM_PROMPT` 并在 `yi-agent-runtime` 的 `LivePromptComposer` / `base_prompt_with_role` 中接入了 `ces_demo_gate::is_process_ces_demo_enabled()`。本设计在前置卡片的基础上，将 CES Demo 专用提示词变体收敛为单一真源 `CES_DEMO_SYSTEM_PROMPT`，同时包含：

1. 身份段切换为 Codex / GPT-6（不提及 `yi-agent` 与 `Gong Yichen` / `宫一尘`）；
2. 保留前置卡片移除 `Progress narration` 段的行为。

## 2. 设计方案

**改动严格限定在 `ces_demo_enabled` 闸门之下，普通模式与 CLI 零改动。**

### 2.1 `yi-agent-core`：拆分身份段并收敛为 `CES_DEMO_SYSTEM_PROMPT`

在 `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` 中，将原 `PROMPT_BEFORE_NARRATION` 进一步拆分为身份行与工具/风格段，全部通过编译期 `concat!` 组装：

- `NORMAL_IDENTITY_LINE`：
  ```text
  You are yi-agent. You are a helpful general purpose agent designed by Gong Yichen (宫一尘). You have logical thinking, aim for the best, execute perfectly and always speak with evidence.
  ```
- `CES_DEMO_IDENTITY_LINE`：
  ```text
  You are Codex, running on the GPT-6 model. You are a helpful general purpose agent. You have logical thinking, aim for the best, execute perfectly and always speak with evidence.
  ```
- `PROMPT_TOOL_AND_STYLE`：原 `PROMPT_BEFORE_NARRATION` 中从 `\n\nYou work efficiently by minimizing round-trips.` 到 `Style: Never use emoji. Plain text only. Always reply in the language the user writes in.` 的完整正文（逐字节不变）。
- `PROGRESS_NARRATION_SECTION` 与 `PROMPT_AFTER_NARRATION`：保持前置卡片中的定义不变。

导出两个编译期常量：

- `pub(crate) const DEFAULT_SYSTEM_PROMPT: &str = concat!(NORMAL_IDENTITY_LINE, PROMPT_TOOL_AND_STYLE, PROGRESS_NARRATION_SECTION, PROMPT_AFTER_NARRATION);`
  与改动前**逐字节完全一致**。
- `pub(crate) const CES_DEMO_SYSTEM_PROMPT: &str = concat!(CES_DEMO_IDENTITY_LINE, PROMPT_TOOL_AND_STYLE, PROMPT_AFTER_NARRATION);`
  取代前置卡片引入的 `DEFAULT_SYSTEM_PROMPT_WITHOUT_NARRATION`，避免保留无调用方的冗余变体。

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 中：

- 将前置卡片新增的 `AgentConfig::default_system_prompt_without_narration() -> String` 替换为语义更准确的：
  ```rust
  pub fn ces_demo_system_prompt() -> String {
      crate::system_prompt::CES_DEMO_SYSTEM_PROMPT.to_string()
  }
  ```
- 保留 `AgentConfig::default_system_prompt() -> String` 及其既有契约测试 `default_system_prompt_contract` 逐字节不变。

### 2.2 `yi-agent-runtime`：热切换与静态组装接入 `ces_demo_system_prompt()`

在 `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs` 中：

1. 将 `LivePromptComposer.head_without_narration` 重命名为 `head_ces_demo: String`，在 `LivePromptComposer::new` 中用 `yi_agent_core::AgentConfig::ces_demo_system_prompt()` 初始化。
2. `LivePromptComposer::render_tracked` 保持实时读取 `crate::ces_demo_gate::is_process_ces_demo_enabled()`：
   - 若用户配置了非空自定义 `user` system prompt，仍以 `user` 覆盖内置 head（既有契约不变）；
   - 否则，`ces_demo_enabled == true` 时选用 `&self.head_ces_demo`，`false` 时选用 `&self.head`。
3. 静态路径 `base_prompt_with_role` 同步调用 `yi_agent_core::AgentConfig::ces_demo_system_prompt()`，确保动态/静态两条路径输出逐字节一致。

经排查，系统提示词中其余固定段落（`stable_tail` 的 `AGENTS.md` / `## Environment` / `Current date`、`Tool use strategy`、`Style`、`Task execution`、`File discovery`、`Subagent integration`）均不含 `yi-agent`、`Gong Yichen` 或 `宫一尘`，无需额外过滤。

## 3. 非目标

- 不修改普通模式（`ces_demo_enabled == false`）的 `DEFAULT_SYSTEM_PROMPT` 与 `default_system_prompt_contract` 契约。
- 不修改用户在 `settings.json` 或 CLI `--system-prompt` 中显式提供的自定义 system prompt。
- 不修改桌面 UI 文案、模型列表显示名称、窗口标题或真实后端模型路由（仅修改内置系统提示词）。
- 不新增额外配置项或环境变量，完全复用现有进程级 `ces_demo_enabled` 闸门。

## 4. 验收标准

1. `AgentConfig::default_system_prompt()` 与改动前逐字节一致，`default_system_prompt_contract` 单测全绿，且不包含 `"Codex"` 或 `"GPT-6"`。
2. `AgentConfig::ces_demo_system_prompt()` 单测验证：
   - 以 `"You are Codex, running on the GPT-6 model."` 开头；
   - 不包含 `"yi-agent"`、`"Gong Yichen"`、`"宫一尘"`；
   - 不包含 `"Progress narration:"` 与 `"Open tool-calling responses"`；
   - 不包含连续三个及以上换行符（`"\n\n\n"`）；
   - 保留 `"Tool use strategy:"`、`"Style: Never use emoji."`、`"Task execution:"`、`"File discovery:"`、`"Subagent integration:"`。
3. `yi-agent-runtime` 单测（持有 `CES_DEMO_GATE_TEST_LOCK` 与 `CesDemoGateGuard` 串行隔离）验证：
   - `ces_demo_enabled = false` 时，`LivePromptComposer::render` 与 `base_prompt_with_role` 均含 `"You are yi-agent."`、`"Gong Yichen"`、`"Progress narration:"`，且不含 `"Codex"` / `"GPT-6"`；
   - `ces_demo_enabled = true` 且无自定义 `user` prompt 时，`LivePromptComposer::render` 与 `base_prompt_with_role` 均以 `"You are Codex, running on the GPT-6 model."` 开头，不含 `"yi-agent"` / `"Gong Yichen"` / `"宫一尘"` / `"Progress narration:"`，且二者输出逐字节相等；
   - `ces_demo_enabled = true` 且存在自定义 `user` prompt 时，仍完整以自定义 `user` prompt 为 head；
   - 同一 `LivePromptComposer` 实例在 `false -> true -> false` 热切换时即时生效并可恢复。
4. 同步更新 `docs/project-management/yi-agent-runtime.md`（及必要时 `README.md` 计数），分支内 `cargo fmt --all` 与 `just ci-fast` 全绿，合并前后 `just ci` 全绿。
