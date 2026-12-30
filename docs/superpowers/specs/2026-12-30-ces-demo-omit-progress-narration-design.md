# CES Demo 模式移除系统提示词 Progress narration 设计

## 1. 背景与问题

在 Codex-CES 端到端回归（`case_c32`，配置：`api_style: "chat"`、`model: "qwen3_8_flash_next_125b"`、`reasoning_effort: "low"`、`ces_demo_enabled: true`）中，模型在完成 2 轮只读 `bash` 探测后，于第 3 轮仅输出一段即将写文件的过渡旁白即返回 `finish_reason: "stop"`（`EndTurn`，0 个 tool call），导致整轮任务空交付（`file_changes = 0`）：

> `Good, all dependencies are available. Let me now create the game source files. I'll start with the main game module, then the HTML template, and finally the build script.`

### 受控对照实验证据（空闲板卡 `10.79.14.202:12345`，`qwen3_8_flash_next_125b`）

复用 `yi-agent-dev` 真实 system prompt + 工具 schema + `case_c32` `threads.db` 前 5 条精确消息，在 `reasoning_effort: "low"` 下仅改变单变量：

- **`baseline`（原样，含 `Progress narration` 段）**：**0 / 7** 发出 `tool_calls`，**7 / 7 (100%)** 输出过渡话后直接 `finish_reason: "stop"`；
- **`no_narration`（仅删除 `Progress narration` 4 行）**：**5 / 5 (100%)** 正常发出 `tool_calls`（`['bash']`），**0 / 5** 提前 `stop`；
- **Turn 1 干净起手对照（`reasoning_effort: "low"`）**：
  - `baseline`：输出 130 字符过渡句后调用 `bash`（`13.26s`）；
  - `no_narration`：0 字符过渡正文，直接调用 `bash`（`10.08s`）。

### 根因

`yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs:13-17` 在 `DEFAULT_SYSTEM_PROMPT` 中强约束模型每次调用工具前先输出 1-2 句过渡旁白：

```text
Progress narration:
- Open tool-calling responses with 1-2 sentences of prose saying what you are about to do and why.
- At least every ~10 tool calls, say where you are, what you found, and what is next.
- Narration rides along with the tool call in the same response.
- Narrate in the language the user writes in.
```

在端侧模型 `qwen3_8_flash_next_125b`（低推理档 `effort=low` 或关闭思考）下，强迫模型在 `<tool_call>` 之前先生成完整英文陈述句，会显著抬高句号 `.` 处采样 `<|im_end|>`（EOS）的概率，导致模型说完“我接下来要写文件”就提前结束回合。

## 2. 设计方案

**改动严格限定在 `ces_demo_enabled` 开关之下，普通模式与 CLI 零改动。**

### 2.1 `yi-agent-core`：提供无 `Progress narration` 段的默认提示词变体

- 在 `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` 中，将 `DEFAULT_SYSTEM_PROMPT` 拆分为三段编译期常量并用 `concat!` 组装：
  - `PROMPT_BEFORE_NARRATION`（从 `You are yi-agent...` 到 `Style: ...` 结尾）
  - `PROGRESS_NARRATION_SECTION`（`\n\nProgress narration:\n...` 共 5 行）
  - `PROMPT_AFTER_NARRATION`（`\n\nTask execution:\n...` 到末尾）
- 导出两个常量（均在编译期零拷贝拼接，单一真相源，消除文本重复与运行时字符串替换脆弱性）：
  - `pub(crate) const DEFAULT_SYSTEM_PROMPT: &str = concat!(PROMPT_BEFORE_NARRATION, PROGRESS_NARRATION_SECTION, PROMPT_AFTER_NARRATION);`（与原文本**逐字节完全一致**）
  - `pub(crate) const DEFAULT_SYSTEM_PROMPT_WITHOUT_NARRATION: &str = concat!(PROMPT_BEFORE_NARRATION, PROMPT_AFTER_NARRATION);`（移除 `Progress narration` 段，段落间保持单个空行 `\n\n`，不引入多余空行）
- 在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 中紧邻 `AgentConfig::default_system_prompt()` 新增公开访问器：
  - `pub fn default_system_prompt_without_narration() -> String`

### 2.2 `yi-agent-runtime`：在 prompt 组装层接入 `ces_demo_gate`

- `yi-agent-runtime::ces_demo_gate::is_process_ces_demo_enabled()` 是进程级 `AtomicBool`，由启动加载与 `ui/settings/write` 热切换维护。
- 在 `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs` 中：
  1. `LivePromptComposer` 新增字段 `head_without_narration: String`（在 `LivePromptComposer::new` 中用 `yi_agent_core::AgentConfig::default_system_prompt_without_narration()` 初始化）。
  2. `LivePromptComposer::render_tracked` 每次渲染时实时读取 `crate::ces_demo_gate::is_process_ces_demo_enabled()`：
     - 若用户提供了非空自定义 `user` system prompt，仍以 `user` 覆盖内置 head（保持既有契约）；
     - 否则，当 `is_process_ces_demo_enabled()` 为 `true` 时使用 `&self.head_without_narration`，为 `false` 时使用 `&self.head`。
  3. 静态组装镜像 `base_prompt_with_role` 遵循完全一致的分支逻辑：无自定义 `user` 且 `is_process_ces_demo_enabled()` 为 `true` 时使用 `AgentConfig::default_system_prompt_without_narration()`，否则使用 `AgentConfig::default_system_prompt()`。
- 由此同时满足：
  - **热切换生效**：在桌面设置中开关 `ces_demo_enabled`（`ui/settings/write`）后，下一次 turn 渲染即时切换，无需重启 app-server；
  - **静态/动态路径一致**：`LivePromptComposer` 与 `base_prompt_with_role` 行为完全对齐；
  - **普通模式零影响**：`ces_demo_enabled == false`（含所有 CLI 入口）下输出逐字节不变，既有 `default_system_prompt_contract` 契约测试原样通过。

## 3. 非目标

- 不在 CES Demo 提示词中新增替代性英文文案（如额外的“禁止过渡句”规则），仅纯粹移除 `Progress narration` 段。
- 不修改普通模式下的 `DEFAULT_SYSTEM_PROMPT` 与 `default_system_prompt_contract` 契约。
- 不修改 agent turn loop（`agent.rs`）的 `EndTurn` 终止逻辑，不引入启发式文本匹配续推。
- 不涉及 `yi-agent-llm` 的 `ThinkingBlock` / `guard_terminal` 流解析问题（该问题由独立 spec+plan 跟进）。

## 4. 验收标准

1. `AgentConfig::default_system_prompt()` 与改动前逐字节一致，`default_system_prompt_contract` 单测保持全绿。
2. `AgentConfig::default_system_prompt_without_narration()`：
   - 不包含 `"Progress narration:"` 及 `"Open tool-calling responses"`；
   - 保留 `Style:`、`Task execution:`、`File discovery:`、`Subagent integration:` 等其余全部段落；
   - 不含连续三个及以上换行符（`"\n\n\n"`）。
3. `yi-agent-runtime` 新增单测（使用 `CES_DEMO_GATE_TEST_LOCK` 与 `CesDemoGateGuard` 串行隔离）：
   - `ces_demo_enabled = false` 时，`LivePromptComposer::render` 与 `base_prompt_with_role` 均包含 `"Progress narration:"`；
   - `ces_demo_enabled = true` 且无自定义 `user` prompt 时，`LivePromptComposer::render` 与 `base_prompt_with_role` 均不包含 `"Progress narration:"`，且二者渲染结果一致；
   - `ces_demo_enabled = true` 且存在自定义 `user` prompt 时，仍完整使用自定义 `user` prompt；
   - 同一 `LivePromptComposer` 实例在 `ces_demo_enabled` 从 `false -> true -> false` 热切换时，连续 `render` 即时反映最新开关状态。
4. 同步更新 `docs/project-management/yi-agent-runtime.md`（及必要时 `README.md` 计数），分支内 `just ci-fast` 与合并前后 `just ci` 全绿。
