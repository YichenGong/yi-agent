# Lead 创建会话继承权限与模型并支持按角色路由模型设计

**日期**：2026-12-03
**状态**：设计已确认

## 1. 目标与背景

目前项目组长（Lead Agent）通过 `lead_create_thread` 在本项目内新建普通会话时，主循环 `LeadActionCtx::create_thread` 硬编码了 `ThreadMode::Normal`，且未传入任何模型覆写或推理参数。这导致两个问题：

1. **权限模式不继承**：即使组长本身已切换到 `Yolo` 模式，由它创建的普通会话仍退回 `Normal`，需要用户逐个手动放行。
2. **模型不继承且无法按任务性质选择**：即使组长当前运行在指定模型（`model_ref`）上，新会话也只能回落到全局默认模型；同时，组长也无法像 `spawn_agent` 那样按任务角色（探索 / 规划 / 编码 / 审校）选用用户预先配置好的对应模型。

本设计让 `lead_create_thread` 具备与组长一致的默认继承语义，并复用既有的 Subagent 角色模型配置体系：
- 新建会话**默认严格继承组长的权限模式（`permission_mode`）**，工具不暴露权限覆盖参数；
- 新建会话**默认继承组长的模型配置**（`model_ref`、以及同模型下的 `reasoning_effort` 与 `preserve_thinking`）；
- `lead_create_thread` 新增可选参数 `role`（复用 `SubagentRole`：`explore` / `plan` / `coding` / `review`），当用户在 `models.json` 的 `subagent_role_models` 中为该角色配置了有效模型条目时，使用该条目，否则回落继承组长模型。

## 2. 核心设计原则

1. **权限严格继承，防止提权**：`lead_create_thread` 不提供 `permission_mode` 参数。新会话创建时快照继承组长当前生效的 `ThreadMode`（`Normal` / `Yolo`），杜绝 `Normal` 组长自行创建 `Yolo` 会话的权限逃逸。创建后新会话为独立普通会话，用户仍可在 UI 单独修改其权限。
2. **复用 `SubagentRole` 模型映射，永不信任自由模型名**：不让组长直接传任意模型名（避免 LLM 幻觉出不存在的模型名导致 404）；模型路由通过强类型 `SubagentRole` 枚举查 `models.json` 的 `subagent_role_models` 完成。
3. **未配置角色直接回落组长模型（不落入 `subagent_model`）**：解析优先级为 `subagent_role_models[role]`（且条目存在于 `models` 清单） → 继承组长当前模型。跳过 `subagent_model` 是刻意的：用户可能将 `subagent_model` 配为廉价小模型专供短生命周期子代理，不应让未配置角色的主会话悄悄降级。
4. **换模型不串用推理档位**：仅在走继承路径（未换模型）时一并继承组长的 `reasoning_effort` 与 `preserve_thinking`；通过 `role` 命中新模型条目时，`reasoning_effort` 置为 `None`（跟随目标模型条目默认档位），`preserve_thinking` 为默认 `true`。
5. **创建时快照语义**：权限与模型配置在创建瞬间快照写入新会话的运行时与 `ThreadMeta`。后续修改组长或新会话的设置互不影响。
6. **最小侵入，零迁移**：全部改动收敛在 `yi-agent-app-server`，复用现有 `models.json`、`ThreadMeta`、`SubagentRole` 与前端设置页，无需数据库迁移、无需新增设置项或 RPC。

---

## 3. 工具层契约（`yi-agent-app-server/src/lead.rs`）

### 3.1 `LeadActionKind::CreateThread`

新增可选角色字段：

```rust
CreateThread {
    title: Option<String>,
    initial_message: Option<String>,
    role: Option<yi_agent_core::subagent::task::SubagentRole>,
}
```

### 3.2 `LeadCreateThreadTool`

- **Schema** 新增可选属性 `role`：
  ```json
  "role": {
    "type": "string",
    "enum": ["explore", "plan", "coding", "review"],
    "description": "Optional specialization that selects the configured model for this conversation from subagent role settings: 'explore' (codebase search and research), 'plan' (architecture and planning), 'coding' (implementation), 'review' (code review and verification). Omit (or if that role is not configured) to inherit the lead's current model."
  }
  ```
- **Description** 补充说明：新会话默认继承组长的权限模式与模型，可通过 `role` 按任务性质路由到已配置的角色模型。
- **参数解析**：
  - `role` 缺失或 `null` → `Ok(None)`；
  - `role` 为字符串：调用 `SubagentRole::parse(raw)`（大小写不敏感、自动 trim），命中返回 `Ok(Some(role))`，否则返回工具错误 `"role must be one of: explore, plan, coding, review"`；
  - `role` 为非字符串类型 → 返回同样的参数错误。
  - 非法 `role` 在工具 `call()` 侧直接拒绝，不投递到主循环。

---

## 4. 主循环执行与解析规则（`yi-agent-app-server`）

### 4.1 透传发起方组长 ID

- `LeadActionCtx`（`src/server/driver/lead_actions.rs`）新增字段 `pub(crate) from_lead_thread_id: String`。
- 主循环 `serve()`（`src/server/transport/mod.rs`）构造 `LeadActionCtx` 时透传 `req.from_lead_thread_id.clone()`。

### 4.2 读取组长当前状态

在 `LeadActionCtx::create_thread` 中，先计算项目根 `cwd` 并构造 `store = ThreadStore::new(Path::new(&cwd))`，从 `self.from_lead_thread_id` 读取组长当前状态：

1. **读取组长 `ThreadMeta`**：`let lead_meta = store.load(&self.from_lead_thread_id).ok().flatten().map(|loaded| loaded.meta);`
2. **解析权限模式（`mode: ThreadMode`）**：
   - 优先读内存活会话 `self.threads.get(&self.from_lead_thread_id)` 的 `yolo.is_enabled()`：`true` → `ThreadMode::Yolo`，`false` → `ThreadMode::Normal`；
   - 若组长不在内存（如测试直接投递动作），回退 `lead_meta.as_ref().map(|m| m.permission_mode)`；
   - 均不可得时回退 `ThreadMode::Normal`。
3. **解析模型与推理参数**：
   定义纯函数辅助（便于单元测试与阅读）：
   ```rust
   struct ResolvedLeadThreadModel {
       model_ref: Option<String>,
       reasoning_effort: Option<String>,
       preserve_thinking: bool,
   }
   ```
   解析规则：
   - 若 `role = Some(r)`：从 `self.models_path` 加载当前清单 `catalog = yi_agent_runtime::models::load_catalog_from(self.models_path)`，检查 `catalog.subagent_role_models.get(&r)` 对应的条目名是否存在于 `catalog.models`（`catalog.models.iter().any(|m| m.name == name)`）：
     - **命中有效条目 `entry_name`**：
       - `model_ref = Some(entry_name.to_string())`
       - `reasoning_effort = None`
       - `preserve_thinking = true`
     - **未配置或悬空条目（已从 `catalog.models` 删除）**：回落到下方继承分支。
   - **继承分支**（未传 `role` 或 `role` 未命中有效条目）：
     - `model_ref = lead_meta.as_ref().and_then(|m| m.model_ref.clone())`
     - `reasoning_effort = lead_meta.as_ref().and_then(|m| m.reasoning_effort.clone())`
     - `preserve_thinking = lead_meta.as_ref().map(|m| m.preserve_thinking).unwrap_or(true)`

### 4.3 装配、落盘与返回值

1. **装配 agent**（与 `thread/start` 保持同一 thread-local 装配顺序）：
   ```rust
   let built = with_session_model_ref(resolved.model_ref.clone(), || {
       with_session_extra_roots(extra_roots.clone(), || {
           with_session_reasoning_effort(resolved.reasoning_effort.clone(), || {
               with_session_preserve_thinking(resolved.preserve_thinking, || {
                   crate::server::with_session_is_lead(false, || {
                       (self.build_agent)(None, Path::new(&cwd), mode)
                   })
               })
           })
       })
   })
   .map_err(|error| format!("创建会话失败：{error}"))?;
   ```
2. **登记并落盘**：
   - 将 `mode`、`model = built.agent.config().model.clone()`、`resolved.model_ref.clone()` 传入 `start_thread_core`。
   - 由于 `start_thread_core` 创建的新 `ThreadMeta` 默认写 `reasoning_effort: None` 与 `preserve_thinking: true`，若 `resolved.reasoning_effort.is_some()` 或 `!resolved.preserve_thinking`，在 `start_thread_core` 返回后通过 `session.store` 分别调用 `set_reasoning_effort` 与 `set_preserve_thinking` 落盘，确保重启后 `thread/resume` 读回与创建时一致（失败仅记日志，不阻断创建）。
3. **工具回执 JSON**：
   保留既有 `thread_id` 与 `title` 字段，并补充实际生效的 `permission_mode`、`model` 与 `model_ref`（当非 `None` 时或固定输出），方便组长确认创建结果：
   ```json
   {
     "thread_id": "...",
     "title": "...",
     "permission_mode": "yolo",
     "model": "...",
     "model_ref": "..."
   }
   ```

---

## 5. 边界与异常处理

| 场景 | 预期行为 |
|---|---|
| `role` 传入非法值（如 `"fast"` 或非字符串） | `LeadCreateThreadTool::call` 直接返回 `ToolResult::error`，不投递主循环 |
| `role` 合法但 `subagent_role_models` 未配置该角色（即使 `subagent_model` 已配） | 平滑回落继承组长当前模型与推理参数，不报错、不落入 `subagent_model` |
| `subagent_role_models[role]` 指向已删除的模型条目 | 视为未命中，平滑回落继承组长当前模型，不报错 |
| 组长 `model_ref` 为 `None`（跟随全局默认）且未指定 `role` | 新会话 `model_ref` 为 `None`，同样跟随全局默认 |
| 组长会话尚未落盘或不在内存（极端测试路径） | 权限回退 `Normal`，模型回退 `None` / `None` / `true`，与旧行为一致 |
| 创建后用户修改组长的权限或模型 | 不影响已创建的普通会话（创建时快照语义） |

---

## 6. 验证与测试策略

1. **工具单元测试（`yi-agent-app-server/src/lead.rs`）**：
   - `LeadCreateThreadTool::schema()` 包含 `role` 且枚举为 `["explore", "plan", "coding", "review"]`；
   - 缺省 `role` / `null` → `role: None`；
   - 合法 `role`（含大小写与首尾空白，如 `" Coding "`）→ `Some(SubagentRole::Coding)`；
   - 非法 `role`（如 `"unknown"`、数字）→ 返回 error 且不往 `LeadActionInbox` 投递任何消息。
2. **模型解析单元测试（`yi-agent-app-server/src/server/driver/lead_actions.rs`）**：
   - 覆盖全部 5 条路径：无 `role` 继承组长（含 `reasoning_effort` / `preserve_thinking`）；无 `role` 且组长无 meta 兜底；`role` 命中有效条目（清空 `reasoning_effort`、重置 `preserve_thinking = true`）；`role` 未配置但 `subagent_model` 已配置时跳过 `subagent_model` 回落组长；`role` 指向悬空条目时回落组长。
3. **主循环端到端集成测试（`yi-agent-app-server/src/server/tests/lead.rs`）**：
   - 权限继承：组长在 `Normal` 时创建的新会话落盘 `permission_mode == Normal`；通过真实路径把组长切到 `Yolo` 后创建的新会话落盘 `permission_mode == Yolo` 且内存运行态为 `Yolo`。
   - 模型继承：组长设置了 `model_ref`（及 `reasoning_effort` / `preserve_thinking = false`）时，不传 `role` 创建的新会话继承相同 `model_ref`、`model`、`reasoning_effort`、`preserve_thinking`。
   - 角色路由与回落：在隔离的 `models.json` 中配置 `subagent_role_models.coding` 与 `subagent_model`，验证传 `role: Some(Coding)` 路由到对应模型且不继承组长原 `reasoning_effort`；传未配置的 `role: Some(Explore)` 回落到组长模型而非 `subagent_model`。
4. **文档同步**：在 `docs/project-management/` 对应模块记录完成状态与代码位置。
