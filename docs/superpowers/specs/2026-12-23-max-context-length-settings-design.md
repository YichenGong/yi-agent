# 最大上下文长度设置（模型级窗口 + 全局软上限）设计文档

- 日期：2026-12-23
- 状态：已确认待实现

## 1. 背景与问题

当前 macOS 桌面端（及共享 Web/iOS 前端）设置页面没有「最大上下文长度」的任何配置入口：

1. **设置 -> 运行参数（`SettingsRuntimeTab`）**：`compact` 分组仅有 `compact.ratio`、`compact.user_budget_tokens`、`compact.tool_budget_tokens`，无上下文长度配置。
2. **设置 -> 模型（`SettingsModelForm`）**：新增/编辑模型表单未暴露 `context_length` 字段。
3. **后端 RPC 断层与隐蔽缺陷（`yi-agent-app-server/src/rpc/model/ops.rs`）**：
   - `yi-agent-runtime` 的 `ModelEntry` 已有 `context_length: Option<u32>`，且 `resolve_effective`、会话切模型（`SetModel`）、`/context` 面板均已支持读取它。
   - 但 `model/list`（`entry_view`、`effective_view`）未向前端输出 `context_length`。
   - `model/upsert` 硬编码 `context_length: None`（`ops.rs:345`），导致用户即使手工在 `~/.yi-agent/models.json` 写入 `context_length`，只要在 App 中编辑并保存一次模型，就会被静默清空。
   - `model/importEnv` 同样硬编码 `context_length: None`（`ops.rs:543`），未保留 `cfg.model_context_length`。

## 2. 目标与范围

采用「两层并存 + 软上限语义」：

1. **模型层（「设置 -> 模型」）**：在每个模型条目上配置该模型的真实上下文窗口 `context_length`（tokens，可留空），并修复 `model/upsert` / `model/importEnv` 静默丢失 `context_length` 的问题。
2. **全局层（「设置 -> 运行参数 -> 压缩」）**：新增运行参数 `compact.max_context_length`（tokens，可留空），作为用户级全局软上限，支持 `LiveSettings` 热更新（`next_safe_point`）。
3. **作用域边界**：上下文长度继续用于两处语义——计算自动压缩触发阈值（`effective_context_length * compact.ratio / 100`）与 `/context` 窗口展示分母，不做消息硬截断。

## 3. 核心合并语义（唯一真源）

在 `yi-agent-runtime::config` 定义常量与合并函数（与现有 `combine_max_images` 同构）：

- 合法范围常量：
  - `CONTEXT_LENGTH_MIN: u32 = 1_000`
  - `CONTEXT_LENGTH_MAX: u32 = 10_000_000`
- 兜底常量：沿用 `FALLBACK_MODEL_CONTEXT_LENGTH: u32 = 200_000`。
- 合并函数：
  ```rust
  pub fn combine_context_length(user_max: Option<u32>, model_window: Option<u32>) -> u32
  ```
  先将 `Some(0)` 归一为 `None`（防御手写 JSON），再按四组合计算：
  - `(Some(u), Some(m)) => u.min(m)`（既尊重模型物理上限，又尊重用户主动压低上限）
  - `(Some(u), None) => u`（模型未声明窗口时，直接采用用户设定，允许高于或低于 200K）
  - `(None, Some(m)) => m`（用户未设全局上限时，采用模型声明窗口）
  - `(None, None) => FALLBACK_MODEL_CONTEXT_LENGTH`（兜底 `200_000`）
- `context_window_is_default` 判定：当且仅当归一化后的 `user_max.is_none() && model_window.is_none()` 时为 `true`。
- 自动压缩阈值：
  - `ratio == 0` 时返回 `0`（`/context` 归一为 `None`，表示自动压缩关闭）。
  - 否则 `(u64::from(effective_window) * u64::from(ratio) / 100).min(u64::from(u32::MAX)) as u32`。

## 4. 后端设计

### 4.1 模型层（`yi-agent-runtime/src/models.rs` & `yi-agent-app-server/src/rpc/model/ops.rs`）

1. **`model/list` 输出**：
   - `entry_view(entry)` 增加 `"context_length": entry.context_length`。
   - `effective_view(catalog, cfg)` 的 `catalog` 分支增加 `"context_length": entry.context_length`，`env` 分支增加 `"context_length": cfg.model_context_length`。
2. **`model/upsert` 写入语义**：
   - 键完全省略（`!params.as_object().is_some_and(|o| o.contains_key("context_length"))`）：更新已有条目时保留原 `entry.context_length`；新增条目时为 `None`（向后兼容旧客户端，杜绝静默清空）。
   - 值为 `null`：显式清空为 `None`。
   - 值为整数且在 `CONTEXT_LENGTH_MIN..=CONTEXT_LENGTH_MAX` 内：写入 `Some(n)`。
   - 其他类型（字符串、浮点、布尔、对象）、`0`、负数或越界：返回 `RpcError::invalid_model(...)`，不写盘。
3. **`model/importEnv`**：
   - 将 `cfg.model_context_length.filter(|&v| (CONTEXT_LENGTH_MIN..=CONTEXT_LENGTH_MAX).contains(&v))` 写入新条目。
4. **探测指纹（`entry_fingerprint`）**：
   - **不包含** `context_length`：仅修改上下文长度不会清空已探测的 `reasoning_capabilities` 与 `limits.max_images`。

### 4.2 全局层（`yi-agent-runtime`）

1. **`settings.rs`**：
   - `CompactSettings` 新增 `pub max_context_length: Option<u32>`（`#[serde(default, deserialize_with = "de_optional_u32")]`）。
   - `FIELDS` 注册 `compact.max_context_length`：
     - `group: "compact"`
     - `label: "最大上下文长度"`
     - `field_type: FieldType::Number`
     - `min: Some(CONTEXT_LENGTH_MIN as i64)`、`max: Some(CONTEXT_LENGTH_MAX as i64)`
     - `default` 展示为空串 `""`（三态「未设置」语义，同 `vision.max_history_images`）。
   - `normalized()`、`get_value()`、写入校验、范围拒绝测试同步覆盖 `compact.max_context_length`。
2. **`live_settings/sources.rs`**：
   - 保持 `YI_AGENT_MODEL_CONTEXT_LENGTH` 为模型注入层环境变量（落 `RuntimeConfig.model_context_length`），不与用户软上限混淆。
   - `FrozenRuntimeSources` 支持可选环境变量 `YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH`（越界时 warn 忽略，与 `YI_AGENT_MAX_HISTORY_IMAGES` 一致），`default_value_for("compact.max_context_length")` 返回 `Value::Null`，`number_fits_key` 校验 `u32`。
   - 生效策略表登记 `compact.max_context_length` 为 `ApplyPolicy::NextSafePoint`。
3. **`config.rs` & `models.rs`**：
   - `RuntimeConfig` 新增 `pub max_context_length: Option<u32>`（来自 `resolved` 的 `compact.max_context_length`）。
   - `RuntimeConfig::effective_context_length(&self) -> u32` 调用 `combine_context_length(self.max_context_length, self.model_context_length)`。
   - 启动期计算 `compact_threshold` 与 `models::resolve_effective` 改写条目 `context_length` 后重算 `compact_threshold`，均统一通过 `effective_context_length()` 计算。
4. **`live_settings/binding.rs`**：
   - `AgentSettingsContext.model_context_length` 类型由 `u32` 调整为 `Option<u32>`（`None` = 模型未声明，`Some(n)` = 模型声明了 `n > 0`）。
   - `ResolvedOperation` 新增 `max_context_length: Option<u32>`。
   - `RuntimeSettingsBinding` 新增实时访问器 `pub fn max_context_length(&self) -> Option<u32>`（与 `max_history_images()` 同路径）。
   - `SessionSettingsSource::snapshot()` 与 `compact_snapshot()` 每次动态计算：
     `let window = combine_context_length(operation.max_context_length, self.context.model_context_length);`
     再由 `compact_threshold(window, operation.compact_ratio)` 产出最新阈值。

### 4.3 `/context` 实时一致性（`yi-agent-core/src/context_status.rs` & `yi-agent-app-server`）

1. `ContextMetadata` 新增内部字段 `pub model_context_length: Option<u32>`（由 `build_context_metadata` 与 `SetModel` 写入，不改变对外 wire DTO `ThreadContextStatus`）。
2. `rpc/thread/content/context_read.rs`：
   - **活跃会话路径**：读取 `binding.live.refresh()` 后的最新 `compact.ratio` 与 `compact.max_context_length`，基于 `metadata.model_context_length` 重新计算：
     - `effective_window = combine_context_length(live_max_context, metadata.model_context_length)`
     - `context_window_is_default = live_max_context.is_none() && metadata.model_context_length.is_none()`
     - `compact_threshold` 按 `effective_window * ratio / 100` 计算。
     - 无论用户收紧、放宽还是清空 `compact.max_context_length`，`/context` 卡片均即时双向精确反映。
   - **冷态会话路径**：同样通过 `binding.max_context_length()`（存在绑定时以绑定为准，避免清空后回退到启动旧值）与生效模型条目 `model_context_length` 计算 `combine_context_length`，与热态口径完全一致。
3. **消费清单（`yi-agent-rs/scripts/runtime-settings-consumers.json`）**：
   - 新增 `compact.max_context_length` 条目，指向真实运行的热更新集成测试（运行中修改 `compact.max_context_length` 立即改变自动压缩触发行为）。

## 5. 桌面端 UI 设计

### 5.1 模型层（`desktop/src/lib/models.ts`、`SettingsModelsTab.tsx`、`SettingsModelForm.tsx`）

1. `ModelEntryView`、`EffectiveModel`、`ModelUpsertInput` 新增 `context_length?: number | null`。
2. `ModelDraft` 新增 `context_length: string`（空串代表未声明）。
   - 新增模型初始化为 `""`；
   - 编辑模型初始化为 `entry.context_length != null ? String(entry.context_length) : ""`。
3. `SettingsModelForm` 在「推理与高级」分组新增「最大上下文长度（tokens）」输入框：
   - `type="number"`、`inputMode="numeric"`、`min={1000}`、`max={10000000}`、`step={1000}`；
   - placeholder 提示「留空则使用默认（200,000）」；
   - 前端在保存前校验：非空时必须为 `1000..=10000000` 的整数，否则直接在表单顶部显示 `actionError` 阻止提交；
   - 保存时：空串发送 `context_length: null`（明确清空），合法数字发送 `context_length: Number(trimmed)`。

### 5.2 全局层（`SettingsRuntimeTab.tsx` & `i18n`）

1. `SettingsRuntimeTab.tsx` 的 `fieldLabel` / `fieldDescription` 补齐 `compact.max_context_length` 映射。
2. `zh/settings.ts` 与 `en/settings.ts` 补充中英文文案：
   - 运行参数 `compact.max_context_length` 的标题与说明（说明留空跟随模型配置、默认 200,000，与模型上下文长度同时设置时取较小值）；
   - 模型表单 `contextLength` 的标题、placeholder、非法值错误提示。

## 6. 验证与测试计划

1. **Rust 单元测试与集成测试**：
   - `yi-agent-runtime::config`：`combine_context_length` 四组合及 `Some(0)` 边界测试。
   - `yi-agent-runtime::settings`：`compact.max_context_length` 写入、`null` 清空、越界拒绝、脏文件 `normalized()` 降级。
   - `yi-agent-runtime::live_settings::binding`：热更新 `compact.max_context_length` 实时改变 `compact_threshold`（含模型有/无声明两分支）。
   - `yi-agent-core`（`live_compact_settings`）：端到端热更新测试，供 `runtime-settings-consumers.json` 验收。
   - `yi-agent-app-server::rpc::model::ops`：`entry_view`/`effective_view` 输出、`upsert` 的设置/清空/省略保留/越界拒绝、`import_env` 继承、改 `context_length` 不清空探测能力。
   - `yi-agent-app-server::server::tests::context_read`：热态与冷态下 `compact.max_context_length` 收紧、放宽、清空后 `/context` 精确更新。
2. **Desktop 前端测试**：
   - `SettingsModelForm.test.tsx` / `SettingsModelsTab.test.tsx`：回填、合法保存、清空发送 `null`、非法输入拦截。
   - `SettingsRuntimeTab.test.tsx`：渲染 `compact.max_context_length` 与三态行为。
   - `i18nCoverage.test.ts`：确保中英文 key 完整对称。
3. **CI 全量验收**：
   - 在 worktree 内运行 `cargo fmt --all`、`just ci`、`cd desktop && npm test`。
   - 合并到 `main` 后再跑一次 `just ci`。
