# 视觉图片可配置项设计（历史图片数量上限 + 最大长边像素）

日期：2026-12-11

## 1. 背景与目标

当前系统已经具备历史图片裁剪（`image_projection`）和图片缩放（`image_prep` / `image_downscale`）能力，但两个关键参数均未暴露给用户配置：

1. **历史图片数量上限**：仅来自模型探测结果（`models.json` 的 `limits.max_images`），桌面端只能在上下文信息卡只读查看，命令行与运行参数均不可调。
2. **图片清晰度与缩放**：用户发图与 `view_image` 默认模式均写死长边上限 `2048px`，请求体过大降级写死 `1024px`，无法按需调低省流/省 token 或调高保留细节。

目标：通过**桌面端「运行参数」+ 命令行 flag（含环境变量）**，以统一优先级（`CLI flag > 进程环境变量 > settings.json > 默认值`）提供两项视觉图片配置，并支持运行期热生效。

---

## 2. 配置项定义

在 `settings.json` 与桌面端「运行参数」中新增独立分组 **`vision`（视觉图片）**，包含两个 `number` 类型字段：

| 配置项 | `settings.json` 键 | CLI flag | 环境变量 | 默认值 | 允许范围 | 生效策略 |
|---|---|---|---|---|---|---|
| 历史图片数量上限 | `vision.max_history_images` | `--max-history-images <N>` | `YI_AGENT_MAX_HISTORY_IMAGES` | 未设置（留空，不额外限制） | `1 – 1000` | `next_safe_point`（热生效） |
| 图片最大长边（像素） | `vision.max_image_dimension` | `--max-image-dimension <PX>` | `YI_AGENT_MAX_IMAGE_DIMENSION` | `2048` | `256 – 6000` | `next_safe_point`（热生效） |

说明：
- 两个字段在 `Settings` 中均为 `Option<u32>`；`None` / 留空代表使用默认值，「恢复默认」即删除该键。
- 严格文档校验（`validate_document`）和宽容启动读取（`load_from` / `normalized`）共用同一份范围校验规则：`max_history_images` 合法区间 `1..=1000`，`max_image_dimension` 合法区间 `256..=6000`。
- CLI 参数校验：`--max-history-images` 与 `--max-image-dimension` 在解析或配置加载阶段校验上述范围，越界明确报错。

---

## 3. 生效语义与边界规则

### 3.1 历史图片数量上限（`vision.max_history_images`）

1. **与模型探测上限的合并规则**：
   - 最终生效上限 = `min(用户配置上限, 模型探测上限)`（两者皆为 `Option<usize>`）：
     - 均有值：`Some(user_cap.min(model_cap))`
     - 仅有用户配置：`Some(user_cap)`
     - 仅有模型探测上限：`Some(model_cap)`
     - 均未设置：`None`（不做张数裁剪）
   - 该合并函数作为纯函数放在共享层，供初始装配、运行期热快照、切换模型、后台探测热应用（`HotApplyImageLimit`）以及上下文只读视图（`thread/context/read`）统一调用，避免多处口径漂移。
2. **裁剪行为**：
   - 沿用现有 `image_projection` 级别 0（张数裁剪）逻辑：按最新优先保留最近 `N` 张，将更早的图片在**请求副本**中替换为占位文字；磁盘历史 `.jsonl` 与桌面原图渲染不受影响。
   - 当因张数上限触发 `ProjectionStep::Trimmed` 时，通知文案准确反映生效的上限值。
3. **热生效**：
   - `LiveAgentSnapshot` 增加 `max_history_images: Option<u32>`。
   - 在 `Agent` 每个安全执行点合并静态配置与热快照时，用 `min(live.max_history_images, model_max_images)` 计算本次请求的 `request_max_images`。
   - `AgentConfig` 保留 `model_max_images: Option<usize>`（模型自身探测上限）与 `user_max_history_images: Option<usize>`（用户配置上限），或者在 `effective_request_max_images()` 中统一求最小值；这样 `HotApplyImageLimit` 或切换模型更新模型上限时不会覆盖用户配置，反之热修改用户配置也不会覆盖模型上限。
4. **上下文卡片同步**：
   - `context_read` 和会话元数据中的 `request_max_images` 统一展示合并后的生效上限（`min(用户配置, 模型上限)`）。

### 3.2 图片最大长边像素（`vision.max_image_dimension`）

1. **生效路径**：
   - **用户发送图片**（桌面选图、移动端分片上传经 `prepare_turn_core`）：调用 `image_prep` 时传入当前生效的最大长边（默认 `2048`）。
   - **Agent 调用 `view_image` 工具**：
     - `detail: high`（默认）使用当前生效的最大长边（默认 `2048`）；
     - `detail: original` 保持 `6000px` 上限不变，不因全局默认清晰度调低而破坏显式查原图能力。
   - **请求体过大二次降级（`image_projection` 第 2 级）**：
     - 目标长边取 `DOWNSCALE_MAX_EDGE.min(effective_max_image_dimension)`（即 `min(1024, 用户最大长边)`），避免当用户把最大长边设小于 1024px 时二次降级反而放大或无效重编码。
2. **单图预算降级边界**：
   - `image_prep::encode_within_budget` 在单图超过 4 MB base64 预算时逐步降 JPEG 质量并缩小分辨率（原下限 `MIN_DIMENSION = 512`）。
   - 当用户配置的 `dim_cap < 512`（例如 `256` 或 `384`）时，降采样下限同步收窄为 `MIN_DIMENSION.min(dim_cap)`，确保永不反向放大。
3. **热生效**：
   - `prepare_turn_core` 每次准备新轮次图片时，从当前 `RuntimeSettingsBinding`（若有）或静态配置解析最新的 `max_image_dimension`。
   - `ViewImageTool` 持有轻量的 `Arc<dyn Fn() -> u32 + Send + Sync>`（或共享读取器）来获取当前生效的 `max_image_dimension`，默认返回 `2048`；有 `RuntimeSettingsBinding` 时每次调用动态读取最新快照。
   - `LiveAgentSnapshot` 增加 `max_image_dimension: u32`，供请求体二次降级在安全执行点读取。
4. **存量历史图片**：
   - 修改 `vision.max_image_dimension` 只影响之后新进入对话的图片和后续请求体二次降级，不重写已经落盘或已入会话历史的 base64 图片。

---

## 4. 架构与模块改动范围

### 4.1 `yi-agent-core`
- `live_settings.rs`：`LiveAgentSnapshot` 增加 `max_history_images: Option<u32>` 与 `max_image_dimension: u32`。
- `image_projection.rs`：`ProjectionLimits` 增加 `downscale_max_edge: u32`（默认 `DOWNSCALE_MAX_EDGE = 1024`），第 2 级降级使用该字段而非硬编码常量。
- `agent.rs`：
  - `AgentConfig` 区分模型上限与用户历史图片上限（或新增 `user_max_history_images: Option<usize>`、`max_image_dimension: u32`），并提供 `effective_request_max_images()` 计算 `min(user, model)`；
  - 安全执行点将 `LiveAgentSnapshot` 的两项合并进当次请求的有效配置，并传入 `ProjectionLimits`（`max_images` 与 `downscale_max_edge = DOWNSCALE_MAX_EDGE.min(effective.max_image_dimension)`）。

### 4.2 `yi-agent-tools`
- `image_prep.rs`：
  - 新增 `DEFAULT_MAX_IMAGE_DIMENSION: u32 = 2048`、`MIN_CONFIGURABLE_IMAGE_DIMENSION: u32 = 256`、`MAX_CONFIGURABLE_IMAGE_DIMENSION: u32 = 6000`；
  - 提供支持显式传入 `high_max_dimension: u32` 的函数（如 `prepare_image_file_with_max_dim` / `prepare_image_bytes_with_max_dim`），现有 `prepare_image_file` / `prepare_image_bytes` 委托其默认 `2048`，保持向后兼容；
  - `encode_within_budget` 内将降采样下限调整为 `MIN_DIMENSION.min(dim_cap)`。
- `fs/view_image.rs`：
  - `ViewImageTool` 支持注入最大长边解析回调（默认返回 `2048`）；`detail: high` 使用该值，`detail: original` 仍使用 `6000`。

### 4.3 `yi-agent-runtime`
- `settings.rs`：
  - `Settings` 新增 `pub vision: VisionSettings`（含 `max_history_images: Option<u32>`、`max_image_dimension: Option<u32>`）；
  - `FIELDS` 注册 `vision.max_history_images` 和 `vision.max_image_dimension`；
  - `normalized()`、`validate_value()`、`apply_op()` 覆盖新字段。
- `settings/document.rs`：`GROUPS` 加入 `"vision"`；`apply_policy` 对两项均返回 `ApplyPolicy::NextSafePoint`。
- `config.rs`：
  - 新增常量 `MAX_IMAGE_DIMENSION_DEFAULT: u32 = 2048`；
  - `ConfigOverrides` 增加 `max_history_images: Option<u32>`、`max_image_dimension: Option<u32>`；
  - `RuntimeConfig` 增加 `max_history_images: Option<u32>`、`max_image_dimension: u32`，并提供合并辅助函数 `effective_max_images(&self) -> Option<u32>`。
- `live_settings/sources.rs` & `live_settings/binding.rs`：
  - 冻结来源表支持两项的 `CLI override > 环境变量 > settings.json > 默认值` 解析；
  - `LiveAgentSnapshot` 填充两项有效值；
  - `RuntimeSettingsBinding` 提供读取当前有效 `max_image_dimension()` 与 `max_history_images()` 的便捷方法，供 app-server 和 `ViewImageTool` 共用。
- `bootstrap.rs`：
  - 将 `cfg.max_history_images`、`cfg.model_max_images`、`cfg.max_image_dimension` 传入 `AgentConfig`；
  - 为 `ViewImageTool` 注入动态读取 `max_image_dimension` 的回调。

### 4.4 `yi-agent`（CLI）
- `config.rs`：
  - `Cli` 新增 `--max-history-images` 与 `--max-image-dimension`（带范围校验）；
  - 传入 `ConfigOverrides`。

### 4.5 `yi-agent-app-server`
- `settings_rpc.rs`：`current_value` 支持 `vision.max_history_images` 与 `vision.max_image_dimension`。
- `server/turn/mod.rs`：`prepare_turn_core` 准备图片时传入当前生效的 `max_image_dimension`。
- `server/turn/command.rs` & `rpc/thread/content/context_read.rs`：
  - 切换模型、`HotApplyImageLimit` 和上下文只读接口均保持 `min(用户配置, 模型上限)` 语义。

### 4.6 `desktop`（桌面端设置界面）
- `desktop/src/components/SettingsRuntimeTab.tsx`：
  - `GROUP_ORDER`、`GROUP_LABEL_KEYS`、`GROUP_HINT_KEYS` 加入 `vision` 分组（位于 `compact` 之后）；
  - `fieldLabel` / `fieldDescription` 补齐 `vision.max_history_images` 与 `vision.max_image_dimension`。
- `desktop/src/lib/i18n/messages/{zh,en}/settings.ts`：
  - 补齐 `vision` 分组标题/说明及两个字段的中英文文案。

---

## 5. 测试计划

1. **单元与集成测试（Rust）**：
   - `yi-agent-tools`：`image_prep` 自定义最大长边（`256`、`384`、`1024`、`4096`）、小于 `512` 不反向放大、`detail: original` 不受影响、`ViewImageTool` 动态读取回调生效。
   - `yi-agent-core`：`image_projection` 自定义 `downscale_max_edge`；`Agent` 在安全执行点热应用 `max_history_images` 与 `max_image_dimension`，并验证 `min(user, model)` 四种组合。
   - `yi-agent-runtime`：`settings.json` 读写/严格校验/越界拒绝、`CLI > env > settings > default` 优先级、`RuntimeSettingsBinding` 热快照与有效值读取。
   - `yi-agent`：CLI 解析 `--max-history-images`、`--max-image-dimension` 及越界拒绝。
   - `yi-agent-app-server`：`settings/read` & `settings/write` 读写新字段、`prepare_turn_core` 按配置缩放用户发图、切换模型与 `HotApplyImageLimit` 后保持 `min(user, model)` 语义、`thread/context/read` 返回正确生效上限。
2. **前端测试（Desktop）**：
   - `SettingsRuntimeTab.test.tsx`：渲染 `vision` 分组与两个数字字段、编辑/保存/恢复默认。
   - `i18nCoverage.test.ts`：中英文文案键完整覆盖。
