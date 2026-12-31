# 系统提示词回复语言优先级强化（跟随用户指令而非附件文本）设计

## 1. 背景与目标

当前内建系统提示词（`yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`）对回复语言的约束较为简短：

- `Style` 段：`Always reply in the language the user writes in.`
- `Progress narration` 段：`- Narrate in the language the user writes in.`

在实际使用中，当用户发送的**指令语言**与**附件内容语言**不一致时（例如附件为中文文档或截图，但用户用英文提问），部分模型容易被大段附件文本的语言带偏，在回复或进度叙述中不稳定地切换为附件语言。

本次改动的目标是：仅通过强化内建系统提示词中的语言规则，明确“回复与叙述语言以用户本人输入的指令为准，不受附件、图片、读取文档或工具输出语言的影响；除非用户显式要求使用其他语言”。

## 2. 设计方案

**改动严格限定在 `yi-agent-core` 内建系统提示词正文及其契约单测，不修改附件清单注入格式或运行时配置。**

### 2.1 `prompt_tool_and_style!`（同时生效于普通模式与 CES Demo 模式）

在 `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` 中，`prompt_tool_and_style!` 由 `DEFAULT_SYSTEM_PROMPT` 与 `CES_DEMO_SYSTEM_PROMPT` 共享。将其中的语言句：

```text
Always reply in the language the user writes in.
```

替换为：

```text
Always reply in the language the user writes in, following the user's own prompt rather than the language of attached files, images, referenced documents, or tool outputs (unless the user explicitly asks for another language).
```

设计要点：

1. **保留既有契约子串**：完整保留 `"Always reply in the language the user writes in"`，不破坏既有单测 `default_system_prompt_contract`。
2. **明确排除干扰源**：点名 `attached files, images, referenced documents, or tool outputs`，覆盖文档附件、图片附件、工作区文件与工具返回内容等常见多语种上下文。
3. **显式指令优先**：通过 `(unless the user explicitly asks for another language)` 保留用户跨语言输出需求（例如用中文提问但明确要求用英文撰写）。
4. **纯附件无文本输入**：当用户仅发送附件而未输入文字指令时，不强行臆断语言，由模型沿用会话上下文或附件语言自然回复。

### 2.2 `progress_narration_section!`（生效于普通模式 `DEFAULT_SYSTEM_PROMPT`）

将 `progress_narration_section!` 中的末行：

```text
- Narrate in the language the user writes in.
```

替换为：

```text
- Narrate in the language the user writes in (matching the user's prompt, not attachments or tool outputs).
```

设计要点：

- 与 `Style` 规则保持一致，避免模型在调用 `read_document` 读取中文附件后的进度叙述中切换语言。
- 保留既有契约子串 `"in the language the user writes in"`。

## 3. 非目标

- 不修改 `yi-agent-app-server/src/attachments.rs` 中的 `prompt_with_attachments` 附件清单注入文本。
- 不修改用户在 `settings.json` 或 CLI `--system-prompt` 中显式配置的自定义 system prompt。
- 不新增配置项、开关或运行时语言检测/后处理逻辑。

## 4. 验收标准

1. `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` 新增单元测试 `built_in_prompts_prioritize_user_prompt_language_over_attachments_and_outputs`，验证：
   - `DEFAULT_SYSTEM_PROMPT` 与 `CES_DEMO_SYSTEM_PROMPT` 均包含：
     - `"Always reply in the language the user writes in"`
     - `"following the user's own prompt rather than the language of attached files, images, referenced documents, or tool outputs"`
     - `"unless the user explicitly asks for another language"`
   - `DEFAULT_SYSTEM_PROMPT` 的 `Progress narration` 段包含：
     - `"- Narrate in the language the user writes in (matching the user's prompt, not attachments or tool outputs)."`
2. `yi-agent-core` 既有测试 `default_system_prompt_contract` 与 `ces_demo_system_prompt_uses_codex_gpt6_identity_and_omits_narration` 保持全绿。
3. 同步更新 `docs/project-management/yi-agent-core.md` 与 `docs/project-management/README.md` 计数。
4. 分支内 `cargo fmt --all` 与 `just ci-fast` 全绿，合并到 `main` 前后各执行一次 `just ci` 全绿。
