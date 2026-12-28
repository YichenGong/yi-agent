# 第三批重构（卡 1）：运行设置链路强类型化设计

> **状态**：待实施  
> **前置依赖**：`2026-12-28-batch2-backend-storage-convergence-design-2026-12-28-batch2-backend-storage-convergence`（避免 `app-server/src/server/tests/assembly.rs` 等装配测试文件冲突）  
> **关联调研**：全仓 Overdesign 调研 · 第三批候选 #1

---

## 1. 背景与问题

当前运行设置解析链在 `yi-agent-runtime/src/live_settings/sources.rs:74-79` 使用动态字符串键表作为中心承载结构：

```rust
pub struct EffectiveRuntimeSettings {
    pub values: BTreeMap<String, Value>,
    pub sources: BTreeMap<String, ValueSource>,
}
```

该动态表导致以下结构性维护成本：

1. **内部消费者被迫二次解析字符串与 `serde_json::Value`**：`config.rs::load_with_sources`（15 个字段 + `resolved_u64`）、`binding.rs::resolve_operation`（9 个字段）、`SessionAdmissionSource::snapshot`、`app-server/src/rpc/thread/content/context_read.rs::live_compact_fields`、`yi-agent/src/tui/slash.rs::controls_from` 都在重复做 `values.get("...").and_then(as_u64/as_str)` 与 fallback。
2. **字段增删缺乏编译期保护**：`FIELDS` 定义了 19 个字段（`sources.rs` 注释仍过时写 16），单个字段名（如 `"agent.max_turns"`）在 16 个文件中手工硬编码，任何改名或类型变更只能靠测试兜底而非编译器。
3. **热路径重复分配**：`RuntimeSettingsBinding` 的部分读取与每次操作都构造完整的 `BTreeMap<String, Value>`。

---

## 2. 目标与 Non-Goals

### 目标（In Scope）

1. 将 `EffectiveRuntimeSettings` 改造为覆盖全部 19 个字段的强类型结构体，并保留 `sources` 溯源信息供 `startup.sandbox` 显式性判断与 RPC/UI 展示。
2. 将所有**内部运行期消费点**切换为强类型字段直读，消除内部路径上的字符串键查询与二次 JSON 解析。
3. 仅在 **RPC / UI / TUI `/config` 边界**保留字符串键投影方法（`field_json_value(key)`、`source_for(key)`），保证对外协议 100% 兼容。
4. 为 `EffectiveRuntimeSettings` 手写脱敏 `Debug` 实现，防止 `system_prompt` 泄露到日志或 panic 输出；修正 `sources.rs` 中过时的“16 个字段”注释。

### Non-Goals（明确不做）

1. **不修改持久化 `Settings` 结构体与 `settings.json` 磁盘格式**：布尔/枚举字段在磁盘上仍保持 `Option<String>`，不破坏手工编辑、历史配置与桌面 UI 控件契约。
2. **不修改 RPC `settings/write` 点路径 patch 接口**：`FIELDS`、`Settings::field_value`、`document::validate_document`、`store::commit_patch`、`changed_keys`/`overridden_keys`、`InvalidSetting { key }` 继续使用字符串键。
3. **不修改 `settings/read` 与 `config/read` 的对外 JSON 形状**：`field.value`、`field.host_value` 的类型保持原样（布尔值仍输出 `"true"` / `"false"` 字符串，未设置为 `null`）。
4. **不修改 `LiveSettings::refresh()` 的 LKG 降级策略**（`LastKnownGood` / `StartupFallback`）及 `SettingsSnapshot` 字段。
5. **不修改 `ces_demo_gate::effective_max_history_images` 运行期上限收窄逻辑**（只作用于运行期，不写回 settings）。

---

## 3. 详细设计

### 3.1 强类型 `EffectiveRuntimeSettings`

位置：`yi-agent-rs/crates/yi-agent-runtime/src/live_settings/sources.rs`

覆盖 `settings.rs::FIELDS` 全部 19 个字段：

```rust
#[derive(Clone, PartialEq, Eq)]
pub struct EffectiveRuntimeSettings {
    pub max_turns: u32,
    pub max_direct_children: u16,
    pub max_resident_subagents: u16,
    pub system_prompt: Option<String>,
    pub skills_catalog_budget: usize,
    pub compact_ratio: u32,
    pub max_context_length: Option<u32>,
    pub compact_user_budget_tokens: usize,
    pub compact_tool_budget_tokens: usize,
    pub sandbox: yi_agent_tools::SandboxMode,
    pub notifications: bool,
    pub terminal_title: bool,
    pub notification_method: TuiNotificationMethod,
    pub notification_condition: TuiNotificationCondition,
    pub prevent_idle_sleep: bool,
    pub idle_grace_minutes: u64,
    pub remote_touch_minutes: u64,
    pub max_history_images: Option<u32>,
    pub max_image_dimension: u32,
    pub sources: BTreeMap<String, ValueSource>,
}
```

设计要点：
- **枚举类型复用**：`notification_method` / `notification_condition` 优先复用仓库已有枚举（或定义在 `yi-agent-runtime` 中，提供 `as_str()` 与 `from_str_lossy()`，合法值 `auto|osc9|bel` 与 `unfocused|always`），避免各处字符串拼写漂移。
- **手写脱敏 `Debug`**：`system_prompt` 不直接打印内容（如输出 `Some("<redacted>")` / `None`），与 `FrozenRuntimeSources` 的脱敏策略保持一致。
- **边界投影方法**：
  - `pub fn field_json_value(&self, key: &str) -> Option<serde_json::Value>`：覆盖全部 19 个 `FIELDS` 键，输出与原 `values[key]` 逐字节一致的 JSON 形态（例如 `bool` 投影为 `Value::String("true"|"false")`、`Option::None` 投影为 `Value::Null`、`SandboxMode` 投影为标准字符串）。
  - `pub fn source_for(&self, key: &str) -> Option<ValueSource>`：查 `self.sources.get(key).copied()`。
  - 提供单元测试断言：`FIELDS` 中每一个 `spec.key` 都能从 `field_json_value(spec.key)` 与 `source_for(spec.key)` 得到 `Some(...)`，且 `sources.len() == FIELDS.len()`。

### 3.2 `FrozenRuntimeSources::resolve` 与解析不变量

必须原样保留的语义约束（均需有对应单测保护）：

1. **优先级**：`Override > Environment > Settings > Default`，`sources` 如实记录生效层。
2. **env 解析语义**：
   - 数字解析失败静默忽略并回落下一层；`YI_AGENT_SANDBOX` 非法值仍是启动错误。
   - `YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH`、`YI_AGENT_MAX_HISTORY_IMAGES`、`YI_AGENT_MAX_IMAGE_DIMENSION` 越界 warn 后忽略并回落。
   - CLI / env 历史接受零值（`YI_AGENT_MAX_TURNS=0`、`compact.ratio=0`），**不得套用 settings 写入侧 min/max**。
   - 空 `YI_AGENT_SYSTEM_PROMPT` 或 override 空串表示“显式清空”，必须压过 settings（`system_prompt = None`，但 `sources["agent.system_prompt"]` 为 `Override`/`Environment`）。
3. **缺失与默认语义**：
   - `compact.max_context_length`、`vision.max_history_images` 未设置保持 `None`，不得折成 0。
   - `vision.max_image_dimension` 永远具体（默认 `2048`）。
   - `compact.user_budget_tokens == 0` 在 `config.rs` 仍是启动错误。
4. **字符串布尔/枚举兼容**：
   - `tui.notifications` / `tui.terminal_title` 遵循“缺失或非 `"false"` 为 `true`”。
   - `power.prevent_idle_sleep` 大小写不敏感判 `"false"`，缺失/未知按 `true`。
   - `startup.sandbox` 缺失/非法按 `SandboxMode::default()` 兜底。
5. **沙箱显式性**：仅当 `source_for("startup.sandbox")` 为 `Override | Environment` 时 `sandbox_promotable = false`；来自 `Settings | Default` 时仍可运行期提权。
6. **`from_pairs` 测试构造器**：不提前解析/panic，仍允许测试构造畸形冻结表交给 `validate()` 检验。

### 3.3 消费点改造清单

| 消费点 | 改动方式 |
|---|---|
| `yi-agent-runtime/src/config.rs` (`load_with_sources`) | 删除 `resolved_u64`；直接读 `effective.max_turns` 等 15 个强类型字段；用 `effective.sandbox` + `effective.source_for("startup.sandbox")` 判 explicit |
| `yi-agent-runtime/src/live_settings/binding.rs` (`resolve_operation`, `SessionAdmissionSource::snapshot`) | 直接读强类型字段（`system_prompt`、`skills_catalog_budget`、`compact_*`、`vision.*`、`max_direct_children`、`max_resident_subagents`）；保留 `ces_demo_gate::effective_max_history_images` 运行期收窄 |
| `yi-agent-app-server/src/rpc/thread/content/context_read.rs` (`live_compact_fields`) | 直接读 `effective.compact_ratio`、`effective.max_context_length` |
| `yi-agent/src/tui/slash.rs` (`controls_from`, `view`) | `controls_from` 直接读 4 个强类型 `tui.*` 字段；`view()` 用 `field_json_value` 或强类型转 JSON 保持 `/config` 展示和 `compact_ratio()` 兼容，`sources` 迭代保持不变 |
| `yi-agent-app-server/src/rpc/settings.rs` (`read_live_value`, `write_live_value`, `annotate_live_config_view`) | `read_live_value` 改用 `effective.field_json_value(field.key)` 与 `effective.source_for(field.key)`；`write_live_value` 改用 `effective.source_for(key)`；`annotate_live_config_view` 改用强类型取值 |

---

## 4. 验收标准

1. `EffectiveRuntimeSettings` 不再暴露 `pub values: BTreeMap<String, Value>`；上述 5 处内部消费者不再按字符串键读取运行设置值。
2. `EffectiveRuntimeSettings` 的 `Debug` 输出不含 `system_prompt` 原文（新增单测断言）。
3. `FIELDS` 全部 19 个键均通过 `field_json_value` 与 `source_for` 覆盖校验，`settings/read` 与 `config/read` 现有 RPC 契约测试零回归。
4. `yi-agent-runtime/tests/live_settings_process.rs`、`app-server` 的 `runtime_settings.rs`/`assembly.rs`、`yi-agent` TUI `slash.rs` 全部通过。
5. `cd yi-agent-rs && cargo fmt --all && just ci-fast` 与合并前 `just ci` 全绿。
