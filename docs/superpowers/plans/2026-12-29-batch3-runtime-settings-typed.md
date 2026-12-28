# 第三批重构（卡 1）：运行设置链路强类型化实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 `EffectiveRuntimeSettings` 从 `BTreeMap<String, Value>` 改造为覆盖全部 19 个字段的强类型结构体，消除内部消费点的字符串键查询与二次 JSON 解析，同时在 RPC/UI/TUI 边界通过投影方法保持 100% 协议兼容。

**Architecture:** 在 `yi-agent-runtime/src/live_settings/sources.rs` 中将 `EffectiveRuntimeSettings` 改为强类型字段 + `sources: BTreeMap<String, ValueSource>`，提供手写脱敏 `Debug`、边界投影 `field_json_value(key)` 与 `source_for(key)`；再依次将 `config.rs`、`binding.rs`、`app-server` 与 `yi-agent` TUI 消费点切换为强类型直读。

**Spec:** `docs/superpowers/specs/2026-12-29-batch3-runtime-settings-typed-design.md`

---

### 文件清单

- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/sources.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/mod.rs`（导出新增枚举或强类型辅助，若需要）
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/binding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/context_read.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`
- Check / Update Tests: `yi-agent-rs/crates/yi-agent-runtime/tests/live_settings_process.rs`, `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/runtime_settings.rs`, `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/assembly.rs`

---

### Task 1: 梳理现有 19 字段与边界语义，补充强类型前置基线测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/sources.rs`

- [ ] **Step 1: 核对 `settings.rs::FIELDS` 全部 19 个字段与当前 `sources.rs` 解析语义**
  - 阅读 `yi-agent-rs/crates/yi-agent-runtime/src/settings.rs` 中 `FIELDS` 定义与 `sources.rs` 的 `resolve()`、`FrozenRuntimeSources::from_pairs()`、`validate()`。
  - 确认仓库内是否已有 `tui.notification_method` / `tui.notification_condition` 的枚举定义（如在 `yi-agent` 或 `yi-agent-runtime`），避免重复定义或语义分歧。
- [ ] **Step 2: 编写覆盖 19 字段与关键不变量的单元测试（TDD 红灯）**
  - 断言 `FIELDS` 中每一个 `spec.key` 都有对应的 `field_json_value(spec.key)` 与 `source_for(spec.key)`，且 `sources.len() == FIELDS.len()`。
  - 断言 `format!("{effective:?}")` 不包含 `system_prompt` 原文（脱敏 `Debug`）。
  - 断言优先级 `Override > Environment > Settings > Default`、空 `YI_AGENT_SYSTEM_PROMPT` 显式清空并记录 `Environment`/`Override` 溯源、CLI/env 零值（`YI_AGENT_MAX_TURNS=0`、`compact.ratio=0`）允许通过、越界数值 warn 后回落、`from_pairs` 接受畸形值交给 `validate()` 检验。
  - 断言布尔投影与原 JSON 一致（`"true"` / `"false"` 字符串），缺失的可选整数字段投影为 `Value::Null`。
- [ ] **Step 3: 运行定向测试确认红灯**
  ```bash
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(live_settings::sources)'
  ```

---

### Task 2: 将 `EffectiveRuntimeSettings` 改为强类型结构体并保留边界投影

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/sources.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/mod.rs`

- [ ] **Step 1: 定义强类型 `EffectiveRuntimeSettings` 与配套枚举**
  - 移除 `pub values: BTreeMap<String, Value>`，替换为全部 19 个强类型字段 + `pub sources: BTreeMap<String, ValueSource>`。
  - 提供 `TuiNotificationMethod`（`Auto`/`Osc9`/`Bel`，含 `as_str()` 与 `from_str_lossy()`）与 `TuiNotificationCondition`（`Unfocused`/`Always`，含 `as_str()` 与 `from_str_lossy()`），按需在 `live_settings/mod.rs` 重导出。
  - 手写 `impl fmt::Debug for EffectiveRuntimeSettings`，脱敏 `system_prompt`（例如 `Some("<redacted>")` / `None`）。
  - 修正 `sources.rs` 中过时的“16 个字段”注释。
- [ ] **Step 2: 实现 `field_json_value(&self, key: &str) -> Option<serde_json::Value>` 与 `source_for(&self, key: &str) -> Option<ValueSource>`**
  - 覆盖全部 19 个 `FIELDS` 键，确保返回 JSON 形态与改造前逐字节一致（布尔输出 `"true"`/`"false"` 字符串、`None` 输出 `Value::Null`、`SandboxMode` 输出标准字符串）。
- [ ] **Step 3: 重写 `FrozenRuntimeSources::resolve` 为直接产出强类型 `EffectiveRuntimeSettings`**
  - 严格保持 `Override > Environment > Settings > Default` 优先级、env 越界 warn 回落、零值兼容、空 `system_prompt` 显式清空、字符串布尔/枚举兼容规则及 `from_pairs` 不提前 panic 特性。
- [ ] **Step 4: 更新 `sources.rs` 内既有单测，运行验证绿灯**
  ```bash
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(live_settings::sources)'
  ```
- [ ] **Step 5: 提交本阶段进度**
  ```bash
  git add yi-agent-rs/crates/yi-agent-runtime/src/live_settings/
  git commit -m "refactor(runtime): make EffectiveRuntimeSettings strongly typed"
  ```

---

### Task 3: 切换 `yi-agent-runtime` 内部消费点（`config.rs` 与 `binding.rs`）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/binding.rs`

- [ ] **Step 1: 改造 `config.rs::load_with_sources`**
  - 删除 `resolved_u64` 等基于 `effective.values.get(...)` 的字符串解析辅助。
  - 直接读取 `effective.max_turns`、`effective.max_direct_children`、`effective.max_resident_subagents`、`effective.system_prompt`、`effective.skills_catalog_budget`、`effective.compact_*`、`effective.sandbox`、`effective.prevent_idle_sleep`、`effective.idle_grace_minutes`、`effective.remote_touch_minutes`、`effective.max_history_images`、`effective.max_image_dimension`。
  - 使用 `effective.source_for("startup.sandbox")` 判定 `sandbox_promotable`（仅 `Override | Environment` 禁用提权，`Settings | Default` 允许提权）。
  - 保留 `compact.user_budget_tokens == 0` 启动报错逻辑。
- [ ] **Step 2: 改造 `binding.rs::resolve_operation` 与 `SessionAdmissionSource::snapshot`**
  - 将 9 个字段与准入字段全部改为强类型直读。
  - 原样保留 `ces_demo_gate::effective_max_history_images` 运行期上限收窄逻辑。
- [ ] **Step 3: 运行 `yi-agent-runtime` 全量测试（含进程测试）**
  ```bash
  cd yi-agent-rs && just test-crate yi-agent-runtime
  ```
- [ ] **Step 4: 提交本阶段进度**
  ```bash
  git add yi-agent-rs/crates/yi-agent-runtime/
  git commit -m "refactor(runtime): read typed EffectiveRuntimeSettings in config and binding"
  ```

---

### Task 4: 切换 `app-server` 与 `yi-agent` TUI 消费点

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/context_read.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`
- Check / Update Tests: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/runtime_settings.rs`, `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/assembly.rs`

- [ ] **Step 1: 改造 `app-server/src/rpc/thread/content/context_read.rs::live_compact_fields`**
  - 直接读取 `effective.compact_ratio` 与 `effective.max_context_length`。
- [ ] **Step 2: 改造 `app-server/src/rpc/settings.rs`**
  - `read_live_value` 改用 `effective.field_json_value(field.key)` 与 `effective.source_for(field.key)`。
  - `write_live_value` 改用 `effective.source_for(key)`。
  - `annotate_live_config_view` 改用强类型读取，确保 `settings/read` 与 `config/read` 返回的 JSON 形状 100% 不变。
- [ ] **Step 3: 改造 `yi-agent/src/tui/slash.rs`**
  - `controls_from` 直接读取 4 个强类型 `tui.*` 字段（`notifications`、`terminal_title`、`notification_method`、`notification_condition`）。
  - `view()` 与 `compact_ratio()` 使用强类型或 `field_json_value` 保持 `/config` 展示与 `sources` 迭代行为不变。
- [ ] **Step 4: 全仓检索残留 `effective.values` 引用**
  - 运行 `rg '\.values\b'` 核查 `live_settings` / `effective` 调用点，确认不再残留对已移除字段的引用。
- [ ] **Step 5: 运行跨 crate 定向测试**
  ```bash
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(runtime_settings) | test(settings) | test(context_read) | test(assembly)'
  cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(slash)'
  ```
- [ ] **Step 6: 提交本阶段进度**
  ```bash
  git add yi-agent-rs/crates/yi-agent-app-server/ yi-agent-rs/crates/yi-agent/
  git commit -m "refactor(rpc,tui): consume typed EffectiveRuntimeSettings"
  ```

---

### Task 5: 最终门禁验证与文档收尾

- [ ] **Step 1: 格式化并运行分支快速门禁**
  ```bash
  cd yi-agent-rs && cargo fmt --all && just ci-fast
  ```
- [ ] **Step 2: 合并前在 worktree 内运行完整本地 CI**
  ```bash
  cd yi-agent-rs && just ci
  ```
- [ ] **Step 3: 核验所有验收标准**
  - 确认 `EffectiveRuntimeSettings` 无 `pub values`，19 字段全覆盖，脱敏 `Debug` 有单测，`settings/read` 与 `config/read` 零回归。
