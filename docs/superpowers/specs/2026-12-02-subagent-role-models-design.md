# 按角色分配 Subagent 模型设计

**日期**：2026-12-02
**状态**：设计已确认

## 1. 目标与背景

目前 `yi-agent` 的模型配置分为两层：`models.json` 中的 `default_model`（全局默认）与 `subagent_model`（子代理默认，缺省跟随全局）。所有由 `spawn_agent` 派发的子代理共用同一个 `subagent_model`，且 `spawn_agent` 刻意禁止调用方显式传 `model`（避免主模型编造端点不支持的模型名导致 404 卡死）。

这一设计虽安全，但无法按任务类型平衡成本与质量：
- **Explore**（代码探索、调研、信息搜集）token 消耗大但推理门槛低，适合快速、低成本模型；
- **Plan**（架构设计、方案拆解）token 少但决策杠杆高，适合强推理模型；
- **Coding**（代码实现与调试）需要编码稳定性与速度/成本平衡；
- **Review**（代码审校、风险检查）适合高严谨度或与 Coding 异构的模型。

本设计在保留「全局默认 + Subagent 默认」两层基础体验的前提下，引入 **4 个子领域角色（Explore / Plan / Coding / Review）** 作为 Subagent 模型的高级覆写选项：
- 大模型在调用 `spawn_agent` 时只需声明意图角色（`role`），永远不直接写模型名；
- 具体角色到模型条目的映射完全由用户在设置里配置，并由 daemon 侧按 `role → subagent_model → default_model → cfg` 解析；
- 面向普通用户默认折叠隐藏，零配置时行为与现状完全一致；
- 全链路覆盖后端、RPC、桌面设置页、桌面子任务卡片与追踪视图、以及 TUI `/model` 选择器。

## 2. 核心设计原则

1. **角色 = 轻量模型路由，`mode` 保持正交**：`role` 只决定模型路由（及可观测元数据），不强制绑定或改写 `mode`（`read_only` / `coding`）的权限与 worktree 约束，也不引入复杂角色 prompt。
2. **折叠展开 + 逐项覆写（无总开关）**：不设独立的"启用按角色分配"布尔开关；每个角色缺省即"跟随 Subagent 默认"，配了哪项哪项生效，避免"配了却忘了开总开关"的心智负担。
3. **daemon 侧唯一解析，永不信任 caller 模型名**：保留 `spawn_model` 对显式 `model` 参数的拒绝守卫；模型选择始终通过强类型 `SubagentRole` 枚举查 `models.json` 完成。
4. **100% 向后兼容**：老版 `models.json`、老版 IPC 客户端、老版 SQLite 库、老版前端都能无痛升级或降级。

---

## 3. 数据模型与配置层

### 3.1 `SubagentRole` 枚举

在 `yi-agent-core::subagent::task` 中定义，与 `ChildWriteMode`、`TaskRole` 同级，全 workspace 共用：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentRole {
    Explore,
    Plan,
    Coding,
    Review,
}
```

提供方法：
- `pub const ALL: [SubagentRole; 4] = [Self::Explore, Self::Plan, Self::Coding, Self::Review];`
- `pub fn as_str(self) -> &'static str`（`"explore" | "plan" | "coding" | "review"`）
- `pub fn parse(raw: &str) -> Option<Self>`（大小写不敏感 trim 后匹配）
- `pub fn display_name(self) -> &'static str`（`"Explore" | "Plan" | "Coding" | "Review"`）

### 3.2 `models.json` 扩展

在 `yi-agent-runtime/src/models.rs` 的 `ModelCatalog` 新增字段：

```rust
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalog {
    #[serde(default)]
    pub models: Vec<ModelEntry>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub subagent_model: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "deserialize_subagent_role_models"
    )]
    pub subagent_role_models: BTreeMap<SubagentRole, String>,
}
```

- **容错反序列化**：`deserialize_subagent_role_models` 先读成 `BTreeMap<String, String>`（或容忍非对象时报错交由上层处理），对每个 `(k, v)` 用 `SubagentRole::parse(&k)` 解析；未知角色 key 或空白 value 记录 `tracing::warn!` 后忽略，不让整份 `models.json` 失效。
- **持久化写入口**：
  ```rust
  pub fn set_subagent_role_model(
      path: &Path,
      role: SubagentRole,
      name: Option<&str>,
  ) -> Result<(), CatalogEditError>
  ```
  复用 `set_reference`（进程内 `CATALOG_WRITE_LOCK` + 跨进程 `FileLock`）：
  - `Some(name)`：锁内校验 `catalog.models` 存在该条目，写入 `catalog.subagent_role_models.insert(role, name)`；不存在返回 `CatalogEditError::NotFound`。
  - `None`：执行 `catalog.subagent_role_models.remove(&role)`。
- **删除模型清理悬空引用**：在 `model_rpc.rs` 的 `delete_model`（以及 runtime 侧如有删除辅助）删除条目 `name` 时，同步执行：
  ```rust
  catalog.subagent_role_models.retain(|_, v| v != &name);
  ```

### 3.3 唯一解析链（Fallback）

在 `yi-agent-runtime/src/models.rs` 提供统一入口，并将当前无生产调用者的旧 `subagent_entry` 改为委托给新函数，确保只有一份解析逻辑：

```rust
pub fn subagent_entry_for_role<'a>(
    catalog: &'a ModelCatalog,
    role: Option<SubagentRole>,
) -> Option<&'a ModelEntry>
```

并在运行时通过 `resolve_subagent_effective` 计算最终生效的 `RuntimeConfig` 与命中的条目名：

```rust
pub fn resolve_subagent_effective(
    cfg: &RuntimeConfig,
    catalog: &ModelCatalog,
    role: Option<SubagentRole>,
) -> (RuntimeConfig, Option<String>)
```

优先级链（与既有 `resolve_effective(cfg, catalog, catalog.subagent_model.as_deref())` 语义完全对齐）：
1. 若 `role = Some(r)` 且 `catalog.subagent_role_models.get(&r)` 命中 `catalog.models`：使用该条目；
2. 否则若 `catalog.subagent_model` 命中 `catalog.models`：使用该条目；
3. 否则若 `cfg.model_injected == true`：不查 `default_model`，直接回退进程启动 `cfg`（返回 `hit = None`）；
4. 否则若 `catalog.default_model` 命中 `catalog.models`：使用该条目；
5. 否则回退进程启动 `cfg`（返回 `hit = None`）。

返回 `(生效的 RuntimeConfig, 命中的 catalog 条目名)`，供 worker 装配与展示名回填共用。

---

## 4. `spawn_agent`、持久化与 Worker 路由

### 4.1 `spawn_agent` 工具 Schema 与参数解析

在 `yi-agent-subagent/src/lib.rs`：
- `spawn_agent_schema()` 新增可选属性 `role`：
  ```json
  "role": {
    "type": "string",
    "enum": ["explore", "plan", "coding", "review"],
    "description": "Optional specialization that selects the configured model for this child: 'explore' (codebase search and research), 'plan' (architecture and planning), 'coding' (implementation), 'review' (code review and verification). Omit for general tasks."
  }
  ```
- 新增 `spawn_role(arguments: &Value) -> Result<Option<SubagentRole>, String>`：
  - 缺失或 `null` → `Ok(None)`；
  - 非字符串或非 4 个合法枚举值 → `Err("role must be one of: explore, plan, coding, review")`；
  - 合法值 → `Ok(Some(role))`。
- `spawn_model(arguments)` 保持不变：仍拒绝任何显式 `model` 参数。
- `spawn_agent_description()` 补充一句简短指引：可根据任务性质选填 `role`（`explore` / `plan` / `coding` / `review`）以路由到用户配置的对应模型，不填则使用默认子代理模型。

### 4.2 IPC 协议与 SQLite Schema v21

1. **IPC 协议**（`yi-agent-store/src/ipc/protocol.rs`）：
   - `SpawnChild` 与 `SpawnApplicationChild` 新增：
     ```rust
     #[serde(default, skip_serializing_if = "Option::is_none")]
     pub subagent_role: Option<SubagentRole>,
     ```
   - `IpcTaskSummary` 新增：
     ```rust
     #[serde(default, skip_serializing_if = "Option::is_none")]
     pub subagent_role: Option<SubagentRole>,
     #[serde(default, skip_serializing_if = "Option::is_none")]
     pub model: Option<String>,
     ```
2. **SQLite 迁移 v20 → v21**（`yi-agent-store/src/repository/`）：
   - `LATEST_SCHEMA_VERSION` 从 `20` 升至 `21`。
   - 迁移 SQL：`ALTER TABLE tasks ADD COLUMN subagent_role TEXT;`（可空，`NULL` 代表通用子代理）。
   - `tasks.model` 列（v10 已存在）保持复用，用于持久化子任务实际解析出的模型展示名（优先 catalog 条目名，无命中时写 `cfg.model`）。
   - 仓库读写方法：
     - 创建任务时写入 `subagent_role`；
     - 新增 `set_task_model(&self, task_id: &TaskId, model: &str)`（或复用已有写入入口）在 worker 启动拿到实际模型后回填 `tasks.model`；
     - `list_task_summaries` / 任务读取一并返回 `subagent_role` 与 `model`。
3. **Supervisor / Worker 边界**（`yi-agent-core/src/subagent/worker.rs`、`yi-agent-store/src/runtime.rs`）：
   - `WorkerStart` 新增 `pub subagent_role: Option<SubagentRole>`（`#[serde(default)]`）。
   - supervisor 派发及重启恢复任务时从任务行读取 `subagent_role` 填进 `WorkerStart`。

### 4.3 Worker 工厂按角色热加载与分槽缓存

在 `yi-agent-subagent/src/lib.rs`：
- `WorkerParts::rebuild_for_role(cfg, catalog, role: Option<SubagentRole>) -> anyhow::Result<WorkerParts>`：
  - 使用 `resolve_subagent_effective(cfg, catalog, role)` 构造对应 provider、agent_config、prompt_setup，并在 `WorkerParts` 上记录 `display_model: String`（命中的 catalog 条目名，否则 `effective.model`）。
- `WorkerRefresh` 缓存从单槽位升级为按角色分槽：
  ```rust
  struct WorkerRefresh {
      cfg: yi_agent_runtime::config::RuntimeConfig,
      watcher: Arc<CatalogWatcher>,
      cache: Mutex<HashMap<Option<SubagentRole>, (EffectiveKey, Arc<WorkerParts>)>>,
  }
  ```
  - `parts(&self, role: Option<SubagentRole>) -> Option<Arc<WorkerParts>>`：
    1. 读取 `catalog = self.watcher.current()`；
    2. 计算 `effective` 与 `key = EffectiveKey::of(&effective)`；
    3. 若 `cache.get(&role)` 命中相同 `key`，直接返回 `Arc::clone(parts)`；
    4. 未命中则调用 `WorkerParts::rebuild_for_role(&self.cfg, &catalog, role)`；成功则更新该 role 槽位并返回；
    5. 重建失败时记录 `tracing::warn!`，优先返回该 role 槽位上一次可用的缓存；若该槽位从未成功过，回退到默认 `WorkerParts`（工厂启动时装配的基线）。
- **无 watcher 静态模式**（测试或静态构造）：支持直接基于 `self.config` 走默认模型，不崩溃。
- **实际模型名回填**：`DaemonAgentWorkerFactory::start_worker` 解析出本次 `WorkerParts` 后，在启动执行前将 `parts.display_model` 写回 `tasks.model`（经 coordinator/repository），确保 `IpcTaskSummary` 与 `AgentChild` 立即可见实际使用的模型名。

---

## 5. App-Server RPC 与前端契约

### 5.1 模型管理 RPC（`yi-agent-app-server`）

1. **`model/list`（`Scope::Observe`）**：
   - 响应 JSON 新增字段：
     ```json
     "subagent_role_models": {
       "explore": "gpt-4o-mini",
       "review": "claude-opus"
     }
     ```
     无任何角色覆写时返回 `{}`。
2. **新增 `model/setSubagentRole`（`Scope::Control`）**：
   - 注册于 `rpc/model.rs`（写入类权限 `Scope::Control`）与 `model_rpc.rs`。
   - 入参：
     ```json
     { "role": "explore", "name": "gpt-4o-mini" }
     ```
     - `role` 必填，合法值 `"explore" | "plan" | "coding" | "review"`，非法返回 `InvalidParams`。
     - `name` 可选 / `null` / 空串视作清除该角色覆写（回到跟随 Subagent 默认）；非空时校验条目存在，不存在返回 `NotFound`。
   - 响应：`{ "ok": true }`（与 `model/setDefault` / `model/setSubagent` 一致）。
3. **`model/delete`**：删除条目时同步清理 `subagent_role_models` 中指向该条目的项。

### 5.2 子任务观测协议（`ts-rs` 自动生成）

在 `yi-agent-app-server/src/protocol.rs` 的 `AgentChild` 结构体新增：
```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub subagent_role: Option<String>, // "explore" | "plan" | "coding" | "review"
#[serde(default, skip_serializing_if = "Option::is_none")]
pub model: Option<String>,
```
- `server/watchers.rs` 的 `children_for_thread` 从 `IpcTaskSummary` 透传 `subagent_role`（`.map(|r| r.as_str().to_string())`）和 `model`。
- 重新导出 TypeScript bindings（保证 `just bindings-check` 全绿），更新 `desktop/src/lib/generated/AgentChild.ts` 及相关通知类型。

---

## 6. 桌面端 UI（`desktop/`）

### 6.1 `desktop/src/lib/routes.ts` & `desktop/src/lib/models.ts`
- `routes.ts` 新增 `MODEL_SET_SUBAGENT_ROLE = "model/setSubagentRole"`。
- `models.ts`：
  - 定义 `export type SubagentRole = "explore" | "plan" | "coding" | "review";` 及 `SUBAGENT_ROLES` 顺序常量（`["explore", "plan", "coding", "review"]`）。
  - `ModelList` 新增 `subagent_role_models?: Partial<Record<SubagentRole, string>>;`（默认 `{}`，兼容老后端）。
  - 新增 `setSubagentRoleModel(call, role: SubagentRole, name: string | null): Promise<void>`。

### 6.2 「设置 → 模型」页（`SettingsModelsTab.tsx` & `SettingsModelList.tsx`）
- **区块 1「默认分配」**：
  - 保留「全局默认模型」和「子 agent 模型」两行不变。
  - 在同一圆角分组框底部新增可折叠区块触发行（`<button type="button" aria-expanded={rolesExpanded}>`）：
    - 左侧：`▸ 按角色分配（高级）`（展开后 `▾ 按角色分配（高级）`）；
    - 右侧副文案：若 `overrideCount === 0` 显示 `默认全部跟随子 agent`，否则显示 `已覆写 ${overrideCount} 项`。
    - 初始默认折叠，点击切换展开/收起。
  - 展开后渲染 4 行（沿用现有左右分布 + `<select>` 样式）：
    - `Explore` — `代码搜索、调研与信息收集`（`id="models-role-explore-select"`）
    - `Plan` — `方案设计、拆解与架构权衡`（`id="models-role-plan-select"`）
    - `Coding` — `代码编写、修改与调试实现`（`id="models-role-coding-select"`）
    - `Review` — `代码审校、风险检查与验收`（`id="models-role-review-select"`）
    - 每行 `<select>` 首项为 `跟随子 agent 默认`（值 `""`），其余为 `catalog.models` 条目。
    - 变更时调用 `setSubagentRoleModel(rpc, role, value || null)`，随后 `reload()`（写后重读，与现有逻辑一致）。
- **区块 2「模型清单」（`SettingsModelList.tsx`）**：
  - 新增 `subagentRoleModels?: Partial<Record<SubagentRole, string>>` prop。
  - 在单条模型的角标区，除现有的 `默认`、`子代理` 角标外，按 `SUBAGENT_ROLES` 顺序为指向该条目的角色展示紧凑角标（`Explore` / `Plan` / `Coding` / `Review`）。

### 6.3 子任务列表与追踪视图（`SubagentRail.tsx` & `SubagentTrace.tsx` & `TraceTimeline.tsx`）
- `desktop/src/lib/subagents.ts` 的 `SubagentRow` 新增 `subagentRole: string | null` 与 `model: string | null`，由 `toRow(child)` 从 `AgentChild` 映射（缺省 `null`）。
- **`SubagentRail.tsx`**：
  - 当 `row.subagentRole` 非空时，在任务标题行展示角色徽标（`Explore` / `Plan` / `Coding` / `Review`）；通用子代理（`null`）不显示。
  - 当 `row.model` 非空时，在副行（token / 状态旁边）展示模型名。
- **`SubagentTrace.tsx` & `TraceTimeline.tsx`**：
  - 在任务元数据头信息中展示「角色」（`Explore` / `Plan` / `Coding` / `Review` 或「通用」）与「模型」（实际生效的模型名，缺失时沿用 `NOT_PROVIDED`）。

---

## 7. TUI 模型选择器（`yi-agent/src/tui/app.rs`）

沿用现有 `/model` 分级选择器交互：
1. `ModelPickerKind` 新增：
   - `SubagentRoles`（4 个角色列表子面板）
   - `SubagentRole(SubagentRole)`（单个角色的模型选择器）
2. `ModelPickerAction` 新增 `OpenSetSubagentRoles`（文案：`按角色设置子 agent 模型（高级）`），追加在 `Session` 面板管理动作末尾。
3. `SubagentRoles` 面板：
   - 展示 4 行角色项（`Explore` / `Plan` / `Coding` / `Review`），右侧显示当前绑定条目名或 `（跟随子 agent 默认）`。
   - `Enter` 打开对应 `ModelPickerKind::SubagentRole(role)`（`return_to_session = true`）；`Esc` 返回 `Session` 面板。
4. `SubagentRole(role)` 面板：
   - 首项为 `（跟随子 agent 默认）`（写 `None`），其余为 `catalog.models` 条目，预选当前绑定值。
   - `Enter` 调用 `yi_agent_runtime::models::set_subagent_role_model(model_state.path(), role, selected.as_deref())`，成功后在历史区打印反馈（如 `Explore 子 agent 模型: gpt-4o-mini` 或 `跟随子 agent 默认`）；`Esc` 返回 `SubagentRoles` 面板。
5. `PickerItem` 的角色列表项可使用独立变体 `PickerItem::Role { role: SubagentRole, current: Option<String> }`，保持强类型。

---

## 8. 错误处理与降级

- **未知/损坏 `models.json` 字段**：忽略未知角色 key，不阻断启动；文件整体不可解析时 `CatalogWatcher` 保留上一次可用清单。
- **单角色配置非法（如 provider 名非法）**：`WorkerRefresh` 仅该角色槽位降级到上一次可用缓存或默认 `WorkerParts`，不影响其他角色。
- **删除正在被某角色引用的模型**：`model/delete` 锁内原子清理 `subagent_role_models`，该角色自动退回跟随 Subagent 默认。
- **LLM 传入非法 `role` 或显式 `model`**：`spawn_agent` 立即返回清晰错误提示，不创建任务行。
- **老 daemon / 老数据库**：SQLite 启动自动 v20 → v21 迁移；前端与 RPC 对新增字段均做可选/默认容错。

---

## 9. 测试与验收

- **Rust**：
  - `yi-agent-core`：`SubagentRole` 编解码与解析测试。
  - `yi-agent-runtime`：`models.json` 读写、向后兼容、未知 key 忽略、4 层 fallback 链、`set_subagent_role_model`、删除清理。
  - `yi-agent-store`：v20 → v21 迁移测试、`subagent_role` 与 `model` 持久化与 `IpcTaskSummary` 透传。
  - `yi-agent-subagent`：`spawn_agent` schema/校验、`WorkerRefresh` 多角色分槽缓存与热更新、不同角色路由至不同 mock provider 并回填 `tasks.model`。
  - `yi-agent-app-server`：`model/list`、`model/setSubagentRole`（含 Scope 权限与 NotFound）、`AgentChild` 透传与 `just bindings-check`。
  - `yi-agent`（TUI）：`Session → SubagentRoles → SubagentRole` 选择器导航、Esc 回退、写盘与清除。
- **Frontend**：
  - `SettingsModelsTab.test.tsx`、`SettingsModelList.test.tsx`、`SubagentRail.test.tsx`、`SubagentTrace.test.tsx` 覆盖折叠态/展开态、覆写计数、保存重载、角标与卡片展示。
  - 使用 `ui-screenshot` 验证桌面设置页（折叠与展开）及子任务卡片视觉效果。
- **全量门禁**：`cd yi-agent-rs && just ci` 与 `cd desktop && npm test` 全绿；同步更新 `docs/project-management/` 对应模块条目与索引计数。
