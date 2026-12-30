# 首轮会话标题生成默认使用全局 Subagent 模型设计

## 1. 背景与目标

当前新会话在首轮用户输入落地后，由 `yi-agent-app-server` 后台异步调用 `yi-agent-core::title::generate_title` 生成简短标题（`yi-agent-rs/crates/yi-agent-app-server/src/server/turn/title.rs`）。该调用目前直接复用当前会话 `DriverRuntime` 中的 `provider` 和 `config`（即主会话模型）。

当主会话使用的是响应较慢或成本较高的旗舰/推理模型时：

- 首轮标题生成会与主 turn 竞争同一主模型端点/配额，并产生不必要的旗舰模型调用开销；
- 用户通常已在 `models.json` 中通过 `subagent_model` 配置了一个更轻快、低成本的全局默认子代理模型，非常适合「读一句首轮提问、起一个短标题」这类轻量后台任务。

**目标**：让所有自动标题生成（Title 重命名）请求默认优先使用全局默认 subagent 模型（`models.json` 中的 `subagent_model`）发出；当未配置 `subagent_model`、引用悬空或构建 provider 失败时，安全回退到当前会话的 `(provider, config)`。

## 2. 现状核查

- **唯一 LLM 自动标题入口**：`yi-agent-app-server/src/server/turn/title.rs` 的 `generate_title_for_first_input`，由 `server/driver/turn_driver.rs` 在两处触发：
  1. 正常模式（`turn_driver.rs:771`）：首轮非空输入 `store.touch(...) == Ok(true)` 后立即 `tokio::spawn`；
  2. CES Demo 模式（`turn_driver.rs:1756`）：延迟到本轮主 turn 正常完成并落盘后 `tokio::spawn`。
- TUI / CLI / desktop 均无独立的 LLM 标题生成逻辑（CLI 仅写截断兜底标题，TUI 走 app-server，desktop 仅消费 `thread/titleChanged` 与手动 `thread/rename`）。
- **全局默认 subagent 模型定义**：`yi-agent-runtime/src/models.rs` 中 `ModelCatalog::subagent_model: Option<String>`，由 `model/setSubagent` RPC（`rpc/model/ops.rs:521-548`）写入 `models.json`。

## 3. 设计方案

### 3.1 标题模型来源与解析规则

在 `yi-agent-app-server/src/server/turn/title.rs` 中定义：

```rust
#[derive(Clone)]
pub(crate) struct TitleModelSource {
    pub(crate) models_path: std::path::PathBuf,
    pub(crate) base_cfg: yi_agent_runtime::config::RuntimeConfig,
}
```

并提供两层职责清晰的辅助函数：

1. **纯解析函数 `resolve_title_model_config`**

```rust
pub(crate) fn resolve_title_model_config(
    base_cfg: &yi_agent_runtime::config::RuntimeConfig,
    catalog: &yi_agent_runtime::models::ModelCatalog,
) -> Option<(yi_agent_runtime::config::RuntimeConfig, String)>
```

解析规则（仅看全局默认 `subagent_model`，**不**读取角色映射 `subagent_role_models`）：

- 若 `catalog.subagent_model` 为 `Some(name)` 且 `catalog.models` 中存在同名条目：
  - 调用 `yi_agent_runtime::models::resolve_effective(base_cfg, catalog, Some(name))` 得到完整的 `RuntimeConfig`（携带该条目的 `provider` / `api_url` / `api_key` / `model` / `api_style` / `reasoning_effort` / `context_length` / `limits`）；
  - 返回 `Some((effective, name.to_string()))`。
  - 与 `resolve_subagent_effective` 口径一致：即使 `base_cfg.model_injected == true`，显式配置的 `subagent_model` 依然生效。
- 若 `catalog.subagent_model` 为 `None`，或指向不存在的悬空条目：返回 `None`。

2. **运行时装配函数 `resolve_title_provider_and_config`**

```rust
fn resolve_title_provider_and_config(
    source: Option<&TitleModelSource>,
    fallback_provider: Arc<dyn yi_agent_core::Provider>,
    fallback_config: yi_agent_core::AgentConfig,
) -> (Arc<dyn yi_agent_core::Provider>, yi_agent_core::AgentConfig)
```

执行流程：

- `source == None`（例如裸测试 driver）：直接返回 `(fallback_provider, fallback_config)`。
- `source == Some(src)`：
  - 调用 `yi_agent_runtime::models::load_catalog_from(&src.models_path)` 读取最新 `models.json`（含 overlay）。该读取只在后台 `tokio::spawn` 的标题任务中执行，每个新会话最多一次，零阻塞主 turn，且 `model/setSubagent` 改盘后对下一个新会话立即生效。
  - 若 `resolve_title_model_config(&src.base_cfg, &catalog)` 返回 `Some((effective, model_ref))`：
    - 调用 `yi_agent_runtime::bootstrap::build_provider(&effective)`：
      - `Ok(provider)`：使用该 `provider` 与 `yi_agent_runtime::bootstrap::build_agent_config(&effective, None)` 作为本次标题生成的 `(provider, config)`（`yi_agent_core::title::generate_title` 内部仍统一覆盖 `max_tokens = TITLE_MAX_TOKENS`、`disable_thinking = Some(true)`、`reasoning_effort = None`）。
      - `Err(e)`：记录 `tracing::warn!(%e, %model_ref, "failed to build subagent provider for title generation; falling back to session model")`，回退到 `(fallback_provider, fallback_config)`。
  - 否则（未配置或悬空）：回退到 `(fallback_provider, fallback_config)`。

### 3.2 请求失败与超时语义

- 一旦成功选用 `subagent_model` 发起请求，若该次 LLM 请求返回网络/鉴权错误、超时（`TITLE_TIMEOUT = 30s`）或产出空标题，**沿用现有静默保留兜底标题的策略**（记 `tracing::info!`，不广播 `thread/titleChanged`）。
- **不做二次回退重发主模型**：避免单次标题生成耗时翻倍（最坏 60s），也避免在用户明确希望由子代理模型承担标题请求时意外消耗主模型配额。

### 3.3 挂载到 `DriverServices` 与全路径透传

- `yi-agent-app-server/src/server/driver/turn_driver.rs`：
  - 在 `DriverServices` 中新增 `pub(crate) title_model_source: Option<crate::server::turn::title::TitleModelSource>`。
  - 在 `prepare_turn`（正常模式立即 spawn）和 `finish_turn`（CES Demo 延迟 spawn）两处调用 `generate_title_for_first_input` 时，统一传入 `title_model_source.clone()`。
- 生产装配点（2 处）全部注入 `Some(TitleModelSource::new(models_path, cfg))`：
  - `yi-agent-app-server/src/server/turn/start.rs`（`start_thread_core`）
  - `yi-agent-app-server/src/server/driver_resume.rs`（冷恢复会话）
- 裸测试 driver（`tests/transport.rs`、`tests/turn.rs`、`tests/model_settings.rs`、`tests/lead.rs` 中直接构造 `DriverServices` 的单测）填入 `title_model_source: None`。
- 现有 `Harness` 集成测试使用隔离的空 `models.json`（`subagent_model == None`），因此自动回退到测试注入的 mock provider，保持零回归。

## 4. 非目标

- 不新增独立的 `title_model` 配置字段、RPC 接口或前端设置项（直接复用全局默认 `subagent_model`）。
- 不修改 `yi-agent-core::title::generate_title` 的系统提示词、`TITLE_MAX_TOKENS`、`disable_thinking` 策略或 `TITLE_TIMEOUT`（30s）。
- 不改变手动 `thread/rename`、CAS 并发保护（`set_title_if_unchanged`）、组长会话跳过命名、纯图片/空输入跳过命名或 CES Demo 延迟触发时机。
- 不在 `subagent_model` 请求失败/超时后自动二次调用主会话模型。

## 5. 验收标准

1. **单元测试（`server/turn/title.rs`）**：
   - `subagent_model` 指向 `catalog.models` 中存在的条目时，`resolve_title_model_config` 返回该条目的 `RuntimeConfig` 与条目名（含 `base_cfg.model_injected == true` 场景）。
   - `subagent_model` 为 `None` 或指向不存在的悬空条目时，`resolve_title_model_config` 返回 `None`。
   - `resolve_title_provider_and_config` 在 `source == None`、未配置 `subagent_model` 或 `build_provider` 失败（如 `model` 为空）时安全回退到 `(fallback_provider, fallback_config)`。
2. **端到端集成测试（`server/tests/title.rs`）**：
   - 使用 `Harness` + 本地 `TcpListener` 模拟 OpenAI Chat Completions SSE 端点，通过 `model/upsert` 与 `model/setSubagent` 配置全局默认 subagent 模型；发起首轮 `turn/start` 后：
     - 本地 subagent HTTP 端点收到标题请求，请求体包含 subagent 的 `model` 名称及 `TITLE_INSTRUCTIONS`；
     - 会话主 mock provider 收到 `0` 次标题请求；
     - 线程落盘标题及广播的 `thread/titleChanged` 为 subagent 端点返回的标题。
   - 通过 `model/setSubagent` 将 `subagent_model` 清空为 `null` 后，再新开会话发起首轮对话，标题请求自动回退到会话主 mock provider（验证热生效与回退）。
3. **CI 门禁**：`yi-agent-app-server` 全部 `title` 测试及 `just ci-fast` / `just ci` 全绿。
