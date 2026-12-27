# 模型设置保存后活会话实时刷新与原地重命名设计

- **日期**：2026-12-27
- **状态**：待实现
- **涉及模块**：
  - `yi-agent-rs/crates/yi-agent-app-server`（会话驱动、会话命令、`model/upsert` 写路径与活会话分发）
  - `desktop`（模型设置页保存入参）

---

## 1. 问题陈述与根因

用户在「设置 → 模型」修改已有模型的配置（典型如修改 `api_url`）并保存后，回到普通会话页继续使用或重新选中该模型时，实际发往上游的请求仍命中旧 URL。排查确认由以下三个独立但叠加的缺陷引起：

1. **`turn_driver` 持有过期 `provider` / `config`，切模型后被后续事件静默回退**
   - `run_thread_driver`（`server/driver/turn_driver.rs`）将启动时装配的 `provider: Arc<dyn Provider>` 与 `config: AgentConfig` 存为不可变局部变量。
   - `apply_session_command`（`server/turn/command.rs`）在 `SessionCommand::SetModel` 分支中按新配置构造了新 `provider` 与新 `Agent`，但只返回 `(agent, persisted)`，从未把新 `provider` 和更新后的 `config` 同步回 `turn_driver`。
   - 此后只要触发以下任一操作，就会用 `turn_driver` 手上的旧 `provider` 重新 `Agent::new(...)`，把刚切好的新 URL 覆盖回旧 URL：
     - **`HotApplyImageLimit`**（`command.rs:584`）：修改 `api_url` 时 `model/upsert` 必然清空能力缓存并触发后台探测，探测完成得到 `max_images` 后立即投递 `HotApplyImageLimit`，直接把刚换好的新 `provider` 冲回旧 `provider`。
     - `SetReasoningEffort`（`command.rs:429`）、`ReloadMcp`（`command.rs:461`）、`SetPreserveThinking`（`command.rs:515`）。
     - 每轮开跑前的 MCP 自动刷新（`turn_driver.rs:566`）、手动 `/compact`（`command.rs:260`）、首轮标题生成（`turn_driver.rs:521, 1236`）。

2. **`model/upsert` 保存后不刷新任何已存活的会话**
   - `rpc/model/mod.rs` 的 `model/upsert` 只落盘 `models.json` 并按需触发后台探测，不会通知正在使用该模型条目的活会话重建 `provider`。
   - 桌面端切回已热会话时带 `skipHistory: true` 的 `thread/resume` 直接早退，不会重建 `agent`；同时配置查看接口实时从磁盘读 `api_url`，造成“界面显示新 URL，请求仍打旧 URL”的不一致。

3. **编辑模型时修改名称不是原地重命名，而是新建无 key 条目**
   - `desktop/src/components/SettingsModelsTab.tsx` 的 `saveDraft` 仅传新 `name`，未传 `draft.original`。
   - 服务端 `rpc/model/ops.rs` 按 `name` 查找不到原条目时，将其视为新增条目并置空 `api_key`，原条目与 `default_model`/`subagent_model`/`subagent_role_models`/会话 `model_ref` 均保留指向旧名。

---

## 2. 目标与非目标

### 目标

1. **驱动层权威同步**：`turn_driver` 中的 `provider` 与 `config` 随 `SetModel` 及模型热刷新同步更新，后续任何重建 `Agent`、`/compact`、首轮标题生成均使用最新 `provider` 与 `config`。
2. **保存即刷新活会话**：`model/upsert` 修改了条目（含连接字段 `provider`/`api_url`/`api_key`/`model`/`api_style`、默认 `reasoning_effort`、`context_length` 或重命名）后，向所有当前生效条目命中该条目的活会话自动投递热刷新，无需重启或手工重新切换模型。
3. **原地重命名语义完整**：`model/upsert` 支持可选 `original_name` 字段实现原地重命名：保留原条目位置与未改动的 `api_key`、校验目标名冲突与叠加层只读限制、级联更新清单内部引用（`default_model`、`subagent_model`、`subagent_role_models`）以及内存中活会话与磁盘 meta 的 `model_ref`。
4. **前端无缝对接**：桌面端编辑已有模型保存时透传 `original_name`（仅当编辑既有条目且名称发生变化时发送，保持向后兼容）。

### 非目标

- 不改动 `yi-agent-llm` 的 HTTP / 通道缓存策略（已核实均按 `base_url` 分键，无旧 URL 串用）。
- 不为冷线程（未加载到内存的普通历史会话）批量重写全仓库历史 `meta.json` 的 `model` 字符串（冷线程在下次 `thread/resume` 时会按最新 `models.json` 重新 `resolve_effective`）；但重命名场景下，**当前已打开/活着的会话**及当前已知工作区中指向旧 `model_ref` 的会话需要同步迁移 `model_ref`。

---

## 3. 详细设计

### 3.1 `turn_driver` 与 `apply_session_command` 同步 `provider` 和 `config`

1. 将 `run_thread_driver` 参数改为：
   - `mut provider: Arc<dyn yi_agent_core::Provider>`
   - `mut config: yi_agent_core::AgentConfig`
2. 将 `apply_session_command` 参数改为可变引用：
   - `provider: &mut Arc<dyn yi_agent_core::Provider>`
   - `config: &mut yi_agent_core::AgentConfig`
3. 在 `apply_session_command` 中：
   - `SessionCommand::SetModel` 成功构建新 `new_provider` 与 `next_config` 并替换 `agent` 后，同步写回：
     - `*provider = new_provider;`
     - `*config = agent.config().clone();`
   - `SessionCommand::HotRefreshModel`（见 §3.2）成功重建 `agent` 后，同样同步写回 `*provider` 与 `*config`。
   - `SetReasoningEffort`、`SetPreserveThinking`、`HotApplyImageLimit`、`ReloadMcp` 在 `agent = rebuilt;` 后也同步更新 `*config = agent.config().clone();`，确保 `turn_driver` 传给 `/compact` 和标题生成的 `config` 始终与 `agent.config()` 一致。
4. `turn_driver` 每轮开跑前的 MCP 刷新重建 `agent` 后，同样更新 `config = agent.config().clone();`。

### 3.2 `model/upsert` 保存后热刷新活会话

1. **新增命令变体 `SessionCommand::HotRefreshModel`**（`session.rs`）：
   ```rust
   HotRefreshModel {
       effective: Box<yi_agent_runtime::config::RuntimeConfig>,
       model_ref: Option<String>,
   }
   ```
   - **无 `reply` 通道**，与 `HotApplyImageLimit` 同类：属于后台/配置变更驱动的尽力而为热生效，不阻塞 `model/upsert` 响应。
   - **不抢占用户的 `pending_session_command` 槽位**：在 `turn_driver` 中新增独立暂存槽 `pending_model_refresh: Option<(Box<RuntimeConfig>, Option<String>)>`。当 turn 正在执行期间收到 `HotRefreshModel`，只写入/覆盖该槽位（保留最新一次保存），绝不占用用户显式操作（`Clear` / `Compact` / `SetModel` 等）的单槽位。
   - **turn 结束后的应用顺序**：
     1. 先应用 `pending_model_refresh`（若存在且 `last_persist.is_ok()`）
     2. 再应用 `pending_image_limit`（若存在且 `last_persist.is_ok()`）
     3. 最后应用 `pending_session_command`（用户显式操作永远具有最高优先级）
   - **`apply_session_command` 处理 `HotRefreshModel`**：
     - 调用 `build_provider(&effective)`；若构造失败（例如用户临时清空了 key），记录 `tracing::warn!` 并保留旧 `agent` / 旧 `provider`，绝不让活会话崩溃或半重建。
     - 复用与 `SetModel` 相同的配置合并辅助函数（抽取公共 helper `rebuild_agent_for_model(...)`）：保留 `session_handle`、`tools`、`permission`、`decision`、`carry_live_bindings`，保留会话当前的 `gen_params.reasoning_effort`（不覆盖用户手动给该会话设的 effort override，仅当会话无覆盖时按新 `effective` 生效），更新 `model`、`compact_threshold`、`request_max_images`、`user_max_history_images`，同步 `ContextInspector`，写回 `*provider` 与 `*config`。
     - 若 `effective.model` 相对旧 `agent.config().model` 发生变化，通过 `TurnEvent` 或广播 `thread/modelChanged`（由 RPC 层在派发前同步 `ThreadSession.model` 与 `store` 即可，见下）。

2. **派发时机与范围（`rpc/model/mod.rs`）**：
   - 抽取函数 `refresh_live_sessions_after_upsert(state, entry_name, old_name_if_renamed, before_catalog)`，在 `model/upsert` 成功写盘并回复 `Ok` 之后、`maybe_probe_after_upsert` 之前调用。
   - 判定是否需要刷新：
     - 从最新 `models.json` 读取 `after` 清单并定位目标条目 `after_entry`。
     - 若旧清单中存在对应条目（`old_name_if_renamed.unwrap_or(entry_name)`），比较以下影响运行时的字段是否变化：
       `provider`、`api_url`、`api_key`、`model`、`api_style`、`reasoning_effort`、`context_length`、`limits`，或发生了重命名（`old_name != entry_name`）。
     - 若是新建条目且该条目恰好成为新的 `default_model`（首个条目自动设为默认），同样需要刷新原本跟随默认且无 `model_ref` 的活会话。
     - 以上均未变化时直接返回（零开销）。
   - 定位受影响活会话：
     - 基于 `state.live_sessions` 的 `snapshot()`，找出当前生效条目为目标条目（重命名时同时匹配旧名与新名）的所有活 `thread_id`。
     - 对每条命中会话：
       1. 若发生重命名且该会话的 `model_ref` 恰好等于 `old_name`，先将 `state.live_sessions.set_model_ref(&thread_id, Some(entry_name.to_string()))`，并在 `store` 中将 `meta.model_ref` 更新为 `entry_name`（同时更新 `meta.model`）。
       2. 按该会话更新后的 `model_ref` 调用 `resolve_effective(state.cfg, &after, effective_ref.as_deref())` 得到 `effective`（若该会话存在会话级 `reasoning_effort` 覆盖，保持不丢失——`HotRefreshModel` 内按 `agent.config().gen_params.reasoning_effort` 保留或以 meta 为准，见 §3.2 实现细节）。
       3. 更新 `state.threads.get_mut(&thread_id)` 中的 `session.model = effective.model.clone()`。
       4. 通过 `live_index.deliver(&thread_id, SessionCommand::HotRefreshModel { effective: Box::new(effective), model_ref: effective_ref })` 投递热刷新。
   - **关于 `reasoning_effort` 保留**：`HotRefreshModel` 构造 `next_config` 时，若会话 meta 存在显式 `reasoning_effort` 覆盖（即 `meta.reasoning_effort.is_some()`），保留原 `agent.config().gen_params.reasoning_effort`；否则更新为 `effective.reasoning_effort.clone()`。这样修改条目的默认 `reasoning_effort` 对“继承默认”的活会话立即生效，同时不破坏用户为某条会话单独指定的档位覆盖。为实现这点，`HotRefreshModel` 只需额外携带一个 `preserve_session_effort: bool`（由派发侧读 `meta.reasoning_effort.is_some()` 决定）。

### 3.3 `model/upsert` 原地重命名（`original_name`）

1. **协议扩展（向后兼容）**：
   - `model/upsert` 接受可选字符串字段 `original_name`。
   - 缺省、`null`、空串或与 `name` 相等时，行为与现有 `model/upsert` 完全一致（按 `name` 查找更新或新增）。
   - 当 `original_name` 非空且 `original_name != name` 时，进入**原地重命名 + 更新**语义：
     1. 校验 `original_name` 在主清单 `models.json` 中必须存在；若存在于 `magpie.models.json` 叠加层则报 `invalid_model`（外部托管不可编辑），若完全不存在则报 `model_not_found(original_name)`。
     2. 校验目标 `name` 不能与主清单中其它已有条目重名，也不能与 `magpie.models.json` 叠加层条目重名；冲突时返回 `invalid_model`（例如 `"model '{name}' already exists"`），零副作用、不写盘。
     3. 在原索引 `idx` 就地替换为更新后的 `ModelEntry`（`api_key` 为 `Keep` 时从原索引条目继承，`context_length` 为 `Keep` 时从原索引条目继承，连接字段变化判定与原条目对比）。
     4. 级联更新清单内部引用：
        - `catalog.default_model` 若为 `Some(original_name)` → 更新为 `Some(name)`。
        - `catalog.subagent_model` 若为 `Some(original_name)` → 更新为 `Some(name)`。
        - `catalog.subagent_role_models` 中值为 `original_name` 的条目 → 更新为 `name`。
     5. 响应保持 `{ "ok": true, "default_model": ... }`，完全兼容旧客户端。
   - 落盘后在 `rpc/model/mod.rs`：
     - 将已加载工作区（`state.workspaces` 与默认 `state.cfg` store）中 `meta.model_ref == Some(original_name)` 的线程（至少覆盖所有活线程，并同步处理 `state.live_sessions`）的 `model_ref` 迁移为 `Some(name)`，同时对活会话派发 `HotRefreshModel`。
     - `maybe_probe_after_upsert` 对比旧条目时按 `original_name.unwrap_or(name)` 查找 `before` 中的旧条目：若仅改名而未改连接字段且已有能力缓存，不无故触发重新探测。

2. **前端对接（`desktop`）**：
   - `desktop/src/lib/models.ts`：
     - `ModelUpsertInput` 增加可选字段 `original_name?: string`。
     - `upsertModel` 在 `input.original_name !== undefined` 时写入 `params.original_name`。
   - `desktop/src/components/SettingsModelsTab.tsx`：
     - `saveDraft` 在编辑已有条目且 `draft.original !== null && draft.original !== draft.name` 时，设置 `input.original_name = draft.original`。
   - `runTest` 逻辑保持不变（已使用 `draft.original` 查找既有 key）。

---

## 4. 验证与测试策略

1. **Rust 单元测试与集成测试（`yi-agent-app-server`）**：
   - `set_model_updates_driver_provider_so_subsequent_hot_apply_image_limit_keeps_new_provider`：在 `apply_session_command` 上先 `SetModel` 切换到新 provider/URL，再依次执行 `HotApplyImageLimit`、`SetReasoningEffort`、`SetPreserveThinking`，断言 `provider` 与 `agent` 始终保持新 provider，不回退到旧 provider。
   - `model_upsert_url_change_hot_refreshes_live_session_provider`：启动活会话，通过 `model/upsert` 修改该条目的 `api_url`，验证活会话收到 `HotRefreshModel` 并切换到新 URL，且正在跑 turn 时不会抢占 `pending_session_command` 槽位。
   - `model_upsert_with_original_name_renames_in_place_and_migrates_references`：验证重命名保留 `api_key`、保持列表顺序、级联更新 `default_model` / `subagent_model` / `subagent_role_models`、拒绝与已有条目或叠加层重名、且仅改名时不清空能力缓存。
2. **前端单测（`desktop`）**：
   - `SettingsModelsTab.test.tsx`：验证编辑已有模型并修改名称后点击保存时，`model/upsert` 参数携带 `original_name: <旧名>` 与 `name: <新名>`；未改名或新建时不传 `original_name`。
3. **CI 验证**：
   - `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci`。
   - `desktop/` 下跑 `npm test`（或对应 vitest 测试）。
