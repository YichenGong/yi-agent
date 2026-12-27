# 模型设置保存后活会话实时刷新与原地重命名 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复修改模型设置（如 URL）保存后普通会话未更新以及编辑改名变成新建无 key 条目的三个缺陷，使 `turn_driver` 同步最新 `provider`/`config`、`model/upsert` 主动热刷新受影响活会话，并支持 `original_name` 原地重命名。

**Architecture:** 后端分三层推进：（1）将 `turn_driver` 的 `provider`/`config` 改为可变并经 `apply_session_command` 回写，堵住后续重建命令把 `provider` 冲回旧值的漏洞；（2）引入无回执的 `SessionCommand::HotRefreshModel` 与独立暂存槽 `pending_model_refresh`，在 `model/upsert` 写盘后向使用该条目的活会话派发热刷新；（3）在 `rpc/model/ops.rs` 增加 `original_name` 原地重命名与引用级联更新，并在桌面端 `models.ts` / `SettingsModelsTab.tsx` 透传 `original_name`。

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-runtime`, `yi-agent-core`, tokio, serde_json), TypeScript / React (`desktop`, vitest).

## Global Constraints

- 严禁在 `main` 分支上直接修改或提交；必须在 worktree 内完成开发与验证。
- Commit message 使用 conventional commits（首行 <= 72 字符），不要写 `Co-Authored-By: Claude ...`。
- Rust 代码改动提交前必须在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci` 全绿；测试优先按 crate（`just test-crate yi-agent-app-server`）或单个测试运行，避免直接 `cargo test --workspace`。
- `model/upsert` 的 `original_name` 必须向后兼容（缺省/`null`/等于 `name` 时行为与现状逐字节一致）。
- `HotRefreshModel` 必须无 `reply` 通道且不占用 `pending_session_command` 单槽位，绝不能阻塞或拒绝用户显式操作。

---

### Task 1: 让 `turn_driver` 与 `apply_session_command` 同步更新 `provider` 和 `config`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs:155-600`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:60-66, 165-176, 555-584, 1270-1325`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs`

**Interfaces:**
- Produces:
  ```rust
  pub(crate) async fn apply_session_command(
      mut agent: yi_agent_core::Agent,
      command: SessionCommand,
      provider: &mut Arc<dyn yi_agent_core::Provider>,
      config: &mut yi_agent_core::AgentConfig,
      store: &crate::thread_store::ThreadStore,
      thread_id: &str,
      hub: &crate::broadcast::Broadcaster,
      turn_tx: &mpsc::Sender<TurnEvent>,
      status: &Arc<std::sync::Mutex<ThreadStatus>>,
      mcp: Option<&Arc<yi_agent_mcp::McpManager>>,
      mcp_workdir: &std::path::Path,
      pending: &mut super::persist::PendingPersistence,
      inspector: Option<&Arc<ContextInspector>>,
  ) -> (yi_agent_core::Agent, Result<(), String>)
  ```
- Produces (internal helper in `command.rs`):
  ```rust
  fn rebuild_agent_for_model(
      agent: &yi_agent_core::Agent,
      effective: &yi_agent_runtime::config::RuntimeConfig,
      preserve_session_effort: bool,
  ) -> Result<(Arc<dyn yi_agent_core::Provider>, yi_agent_core::Agent), String>
  ```

- [ ] **Step 1: 在 `model_settings.rs` 编写失败测试，复现 `SetModel` 后再 `HotApplyImageLimit` 回退旧 `provider`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs` 末尾新增测试（利用 `Arc::ptr_eq` 检查 `provider` 指针是否被更新并被后续重建保留）：

```rust
#[tokio::test]
async fn set_model_updates_driver_provider_for_subsequent_rebuilds() {
    let initial_provider: Arc<dyn yi_agent_core::Provider> = Arc::new(MockProvider);
    let mut provider = Arc::clone(&initial_provider);
    let mut config = yi_agent_core::AgentConfig::default();
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    drop(client_r);
    let (hub, _client) = test_hub(server_w);
    let (turn_tx, _turn_rx) = mpsc::channel::<TurnEvent>(8);
    let store_dir = tempfile::TempDir::new().unwrap();
    let store = crate::thread_store::ThreadStore::new(store_dir.path());
    let tools = Arc::new(yi_agent_core::ToolRegistry::new());
    let agent = yi_agent_core::Agent::new(Arc::clone(&provider), tools, config.clone());
    let status = ThreadSession::new_status();
    let mut pending = PendingPersistence::default();

    let mut effective = crate::test_support::test_config();
    effective.model = "updated-model".into();
    effective.api_url = "https://updated.example/v1".into();

    let (reply, answer) = oneshot::channel();
    let (agent, res) = apply_session_command(
        agent,
        SessionCommand::SetModel {
            effective: Box::new(effective),
            model_ref: Some("M".into()),
            reply,
        },
        &mut provider,
        &mut config,
        &store,
        "t-provider-sync",
        &hub,
        &turn_tx,
        &status,
        None,
        store_dir.path(),
        &mut pending,
        None,
    )
    .await;
    assert!(res.is_ok());
    assert!(answer.await.unwrap().is_ok());
    assert!(
        !Arc::ptr_eq(&provider, &initial_provider),
        "SetModel must update the driver's provider handle"
    );
    assert_eq!(config.model, "updated-model");

    let provider_after_set = Arc::clone(&provider);
    let (agent, res) = apply_session_command(
        agent,
        SessionCommand::HotApplyImageLimit { max_images: 8 },
        &mut provider,
        &mut config,
        &store,
        "t-provider-sync",
        &hub,
        &turn_tx,
        &status,
        None,
        store_dir.path(),
        &mut pending,
        None,
    )
    .await;
    assert!(res.is_ok());
    assert!(Arc::ptr_eq(&provider, &provider_after_set));
    assert_eq!(agent.config().model, "updated-model");
    assert_eq!(agent.config().request_max_images, Some(8));
    assert_eq!(config.request_max_images, Some(8));
}
```

- [ ] **Step 2: 运行单测确认当前编译失败（签名尚未改为 `&mut`）**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(set_model_updates_driver_provider_for_subsequent_rebuilds)'`
Expected: FAIL（编译错误：`apply_session_command` 尚不接受 `&mut provider` / `&mut config`）。

- [ ] **Step 3: 修改 `command.rs`、`turn_driver.rs` 及既有测试调用点**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs` 中：
   - 抽取 `rebuild_agent_for_model(agent, effective, preserve_session_effort)`，封装 `build_provider(effective)`、更新 `model` / `user_max_history_images` / `compact_threshold` / `request_max_images`、按 `preserve_session_effort` 决定是否保留 `agent.config().gen_params.reasoning_effort`（为 `false` 时设为 `effective.reasoning_effort.clone()`）、重建 `Agent` 与 `carry_live_bindings`，返回 `Ok((new_provider, rebuilt))`。
   - 将 `apply_session_command` 的 `provider` / `config` 参数改为 `&mut Arc<dyn yi_agent_core::Provider>` 与 `&mut yi_agent_core::AgentConfig`。
   - 在 `SessionCommand::SetModel` 成功重建后：
     ```rust
     *provider = new_provider;
     agent = rebuilt;
     *config = agent.config().clone();
     ```
   - 在 `SetReasoningEffort`、`ReloadMcp`、`SetPreserveThinking`、`HotApplyImageLimit` 成功 `agent = rebuilt;` 后同步 `*config = agent.config().clone();`；在 `Compact` 臂使用 `&*provider` 与 `&*config`。
2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` 中：
   - 将参数 `provider`、`config` 改为 `mut provider`、`mut config`。
   - 三处 `apply_session_command` 调用（L168、L1280、L1305）改为传 `&mut provider, &mut config`。
   - 每轮开跑前 MCP 刷新（L577）后补上 `config = agent.config().clone();`。
3. 更新 `server/tests/model_settings.rs`、`server/tests/turn.rs`、`server/tests/thread_lifecycle.rs` 中既有 `apply_session_command` 调用点为 `&mut provider, &mut config`（给对应局部绑定加上 `mut`）。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(set_model_updates_driver_provider_for_subsequent_rebuilds) | test(set_model_command_rebuilds_with_the_new_model)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs
git commit -m "fix(app-server): sync driver provider and config on session model updates"
```

---

### Task 2: 新增 `SessionCommand::HotRefreshModel` 并在 `model/upsert` 后热刷新活会话

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs:170-204`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs:330-420, 560-600`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:130-140, 1140-1180, 1270-1300`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs:39-67, 250-327`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs` (inline `#[cfg(test)]`)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`

**Interfaces:**
- Consumes: Task 1 的 `apply_session_command(..., provider: &mut ..., config: &mut ...)` 与 `rebuild_agent_for_model(...)`。
- Produces:
  ```rust
  // session.rs
  SessionCommand::HotRefreshModel {
      effective: Box<yi_agent_runtime::config::RuntimeConfig>,
      model_ref: Option<String>,
      preserve_session_effort: bool,
  }
  ```
  ```rust
  // rpc/model/mod.rs
  fn refresh_live_sessions_after_upsert(
      state: &mut crate::rpc::AppState<'_>,
      entry_name: &str,
      original_name: Option<&str>,
      before: &yi_agent_runtime::models::ModelCatalog,
  )
  ```

- [ ] **Step 1: 编写失败测试覆盖 `HotRefreshModel` 行为与 `model/upsert` 派发**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs` 新增测试 `hot_refresh_model_updates_provider_and_respects_effort_override`：
   - 先构造带 `reasoning_effort = Some("high")` 的 agent，派发 `HotRefreshModel { effective, model_ref: Some("M"), preserve_session_effort: true }`（`effective.reasoning_effort = Some("low")`），断言 `provider` 更新、`agent.config().model` 更新、但 `gen_params.reasoning_effort` 保持 `Some("high")`。
   - 再派发 `preserve_session_effort: false`，断言 `gen_params.reasoning_effort` 更新为 `Some("low")`。
   - 再派发一个无效 provider 的 `HotRefreshModel`（例如 `provider = "unknown"`），断言不崩溃、保留旧 `provider` 和旧 `agent`。
2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs` 的 `#[cfg(test)] mod tests` 中新增测试 `upsert_url_change_delivers_hot_refresh_to_matching_live_sessions`：
   - 注册两条活会话：一条使用条目 `"A"`，一条使用条目 `"B"`。
   - 调用辅助派发逻辑（当 `"A"` 的 `api_url` 从 `https://old.example/v1` 改为 `https://new.example/v1`），断言只有 `"A"` 对应的通道收到 `SessionCommand::HotRefreshModel` 且 `effective.api_url == "https://new.example/v1"`，`"B"` 通道为空。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(hot_refresh_model_updates_provider_and_respects_effort_override) | test(upsert_url_change_delivers_hot_refresh_to_matching_live_sessions)'`
Expected: FAIL（`HotRefreshModel` 尚未定义）。

- [ ] **Step 3: 实现 `HotRefreshModel`、driver 独立槽位与 `model/upsert` 派发**

1. `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`：
   - 在 `SessionCommand` 新增 `HotRefreshModel { effective: Box<yi_agent_runtime::config::RuntimeConfig>, model_ref: Option<String>, preserve_session_effort: bool }`。
   - 在 `SessionCommand::refuse` 中加入 `Self::HotRefreshModel { .. } => {}`（与 `HotApplyImageLimit` 一致，无回执静默丢弃）。
2. `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs`：
   - 在 `apply_session_command` 新增 `SessionCommand::HotRefreshModel` 分支：
     - 调用 `rebuild_agent_for_model(&agent, &effective, preserve_session_effort)`。
     - `Err(error)` 时 `tracing::warn!(%error, ?model_ref, "live session model refresh failed; keeping previous agent");` 并原样保留 `agent` / `provider` / `config`。
     - `Ok((new_provider, rebuilt))` 时更新 `*provider = new_provider; agent = rebuilt; *config = agent.config().clone();`，若有 `inspector` 则调用 `sync_model_metadata(inspector, &effective, agent.config())`。
3. `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`：
   - 新增独立暂存槽 `let mut pending_model_refresh: Option<(Box<yi_agent_runtime::config::RuntimeConfig>, Option<String>, bool)> = None;`。
   - 内层 `select!` 收到 `SessionCommand::HotRefreshModel { effective, model_ref, preserve_session_effort }` 时直接存入 `pending_model_refresh = Some((effective, model_ref, preserve_session_effort));`，不占 `pending_session_command`。
   - turn 收尾处（L1274 之前），若 `let Some((effective, model_ref, preserve_session_effort)) = pending_model_refresh.take()` 且 `last_persist.is_ok()`，先调用 `apply_session_command` 执行 `HotRefreshModel`（随后再执行 `pending_image_limit` 与 `pending_session_command`）。
4. `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs`：
   - 新增判定函数 `entry_runtime_changed(old: &ModelEntry, new: &ModelEntry) -> bool`，比较 `provider`、`api_url`、`api_key`、`model`、`api_style`、`reasoning_effort`、`context_length`、`limits`。
   - 新增 `refresh_live_sessions_after_upsert(state, entry_name, original_name, before)`：
     - 从 `state.models_path` 读最新 `after` 清单，找 `after_entry`。
     - 判断是否需要刷新：重命名了（`original_name.is_some_and(|o| o != entry_name)`），或旧条目存在且 `entry_runtime_changed(old, after_entry)`，或旧条目不存在但 `after.default_model.as_deref() == Some(entry_name)` 且 `before.default_model.as_deref() != Some(entry_name)`。
     - 通过 `state.live_sessions` 取 `snapshot()`，对每条命中会话（若重命名，先将 `model_ref == Some(old_name)` 迁移到 `Some(entry_name)`，更新 `live_sessions.set_model_ref` 与 `store.set_model`），计算 `effective = resolve_effective(state.cfg, &after, effective_ref.as_deref())`，读取 `meta.reasoning_effort.is_some()` 作为 `preserve_session_effort`，更新 `state.threads.get_mut(&thread_id)` 的 `session.model`，通过 `live_sessions.deliver(&thread_id, SessionCommand::HotRefreshModel { ... })` 投递。
   - 在 `"model/upsert"` 成功响应后、`maybe_probe_after_upsert` 之前调用 `refresh_live_sessions_after_upsert`。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(hot_refresh_model_updates_provider_and_respects_effort_override) | test(upsert_url_change_delivers_hot_refresh_to_matching_live_sessions)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/session.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs
git commit -m "fix(app-server): hot-refresh live sessions after model/upsert"
```

---

### Task 3: 后端 `model/upsert` 支持 `original_name` 原地重命名与引用级联更新

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs:250-377`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs:48-67, 289-327`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs` (inline `#[cfg(test)]`)

**Interfaces:**
- Consumes: Task 2 的 `refresh_live_sessions_after_upsert`。
- Produces: `model/upsert` JSON-RPC 入参新增可选 `original_name?: string`。

- [ ] **Step 1: 在 `rpc/model/ops.rs` 编写失败测试覆盖原地重命名与边界条件**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs` 的测试模块新增以下测试：
1. `upsert_with_original_name_renames_in_place_keeps_key_and_updates_references`：
   - 预置两个条目 `["A", "B"]`，其中 `"A"` 有 `api_key = "sk-secret"` 与 `reasoning_capabilities = Some(...)`，且 `default_model = Some("A")`、`subagent_model = Some("A")`、`subagent_role_models[Explore] = "A"`。
   - 调用 `model/upsert`，传 `original_name: "A"`, `name: "A-renamed"`，不传 `api_key`，连接字段不变。
   - 断言：条目顺序仍为 `["A-renamed", "B"]`、`api_key` 仍为 `"sk-secret"`、`reasoning_capabilities` 未被清空、`default_model == Some("A-renamed")`、`subagent_model == Some("A-renamed")`、`subagent_role_models[Explore] == "A-renamed"`。
2. `upsert_with_original_name_rejects_duplicate_target_name`：
   - 尝试把 `"A"` 重命名为已存在的 `"B"`，断言返回 `invalid_model` 错误且原清单零修改。
3. `upsert_with_original_name_rejects_missing_original`：
   - `original_name: "NonExistent"`，断言返回 `model_not_found` 错误且零修改。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(upsert_with_original_name_)'`
Expected: FAIL（`original_name` 尚未被解析，当前会新增一条无 key 的 `"A-renamed"`）。

- [ ] **Step 3: 实现 `ops.rs` 与 `mod.rs` 中的 `original_name` 支持**

1. `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs` 的 `upsert()`：
   - 解析 `let original_name = optional_string_field(params, "original_name").filter(|s| s != &name);`。
   - 用私有枚举 `UpsertReject { ManagedExternally(String), NotFound(String), AlreadyExists(String) }` 在 `update_catalog_if` 闭包外记录拒绝原因，确保校验与落盘在同一把文件锁内原子完成：
     - 当 `original_name` 为 `Some(ref orig)` 时：
       - 查找 `orig_idx = catalog.models.iter().position(|m| &m.name == orig)`；若为 `None`，检查 `has_overlay_model(path, orig)` 分别记录 `ManagedExternally` 或 `NotFound` 并返回 `None`。
       - 检查目标 `name` 不能在 `catalog.models` 中已存在（`iter().any(|m| m.name == name)`）且不能在叠加层中存在（`has_overlay_model(path, &name)`），冲突则记录 `AlreadyExists` / `ManagedExternally` 并返回 `None`。
       - `existing = Some(orig_idx)`：沿用该索引继承 `api_key`、`reasoning_capabilities`、`limits`、`context_length` 并在原索引就地替换 `catalog.models[orig_idx] = entry`。
       - 级联更新 `default_model`、`subagent_model`、`subagent_role_models` 中所有等于 `orig` 的值为 `name`。
     - 当 `original_name` 为 `None` 时：完全保持现有逻辑。
   - 失败时按 `UpsertReject` 返回对应 `RpcError::invalid_model(...)` 或 `RpcError::model_not_found(...)`。
2. `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs`：
   - 从 `req.params` 读取 `original_name = req.params.get("original_name").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty())`。
   - 传给 `refresh_live_sessions_after_upsert(state, name, original_name, &before)` 与 `maybe_probe_after_upsert(state, &req.params, &before)`（`maybe_probe_after_upsert` 查找 `before` 旧条目时优先按 `original_name` 再回退 `name`，避免仅改名时误触发重探测）。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(upsert_with_original_name_)'`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs
git commit -m "feat(app-server): support original_name in-place rename in model/upsert"
```

---

### Task 4: 桌面端编辑模型保存时透传 `original_name`

**Files:**
- Modify: `desktop/src/lib/models.ts:214-255`
- Modify: `desktop/src/components/SettingsModelsTab.tsx:270-292`
- Test: `desktop/src/components/SettingsModelsTab.test.tsx`

**Interfaces:**
- Consumes: Task 3 的 `model/upsert` `original_name` 字段。
- Produces: `ModelUpsertInput.original_name?: string`。

- [ ] **Step 1: 在 `SettingsModelsTab.test.tsx` 新增失败测试**

新增测试 `sends original_name when renaming an existing model entry`：
- 渲染 `SettingsModelsTab`，列表中已有条目 `"OldName"`（`has_key: true`）。
- 点击“编辑”，将名称输入框改为 `"NewName"`，修改 URL 为 `"https://new.example/v1"`，不改 API Key，点击“保存”。
- 断言发出的 `model/upsert` RPC 参数包含 `{ original_name: "OldName", name: "NewName", api_url: "https://new.example/v1" }` 且不包含 `api_key`。
- 同时断言未改名保存时不含 `original_name`。

- [ ] **Step 2: 运行前端测试确认失败**

Run: `cd desktop && npx vitest run src/components/SettingsModelsTab.test.tsx`
Expected: FAIL（`original_name` 未被发送）。

- [ ] **Step 3: 更新 `desktop/src/lib/models.ts` 与 `desktop/src/components/SettingsModelsTab.tsx`**

1. `desktop/src/lib/models.ts`：
   - 在 `ModelUpsertInput` 中增加 `original_name?: string;`。
   - 在 `upsertModel` 中增加：
     ```ts
     if (input.original_name !== undefined) params.original_name = input.original_name;
     ```
2. `desktop/src/components/SettingsModelsTab.tsx` 的 `saveDraft`：
   - 构造 `input` 后加入：
     ```ts
     if (draft.original !== null && draft.original !== draft.name) {
       input.original_name = draft.original;
     }
     ```

- [ ] **Step 4: 运行前端测试验证通过**

Run: `cd desktop && npx vitest run src/components/SettingsModelsTab.test.tsx`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/models.ts \
        desktop/src/components/SettingsModelsTab.tsx \
        desktop/src/components/SettingsModelsTab.test.tsx
git commit -m "fix(desktop): send original_name when renaming a model entry"
```

---

### Task 5: 全量验证（Rust CI + 桌面端测试）

**Files:**
- 无新增代码修改（仅验证与格式化检查）

- [ ] **Step 1: 运行 Rust 格式化与全量 CI**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: 全绿（0 errors, 0 warnings）。

- [ ] **Step 2: 运行桌面端全量单元测试**

Run: `cd desktop && npm test`
Expected: 全绿。
