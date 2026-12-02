# 按角色分配 Subagent 模型 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为 `yi-agent` 引入 4 个 Subagent 角色（`Explore` / `Plan` / `Coding` / `Review`）作为 Subagent 模型的高级覆写选项，覆盖 `models.json` 配置解析、`spawn_agent` 调度、SQLite v21 持久化、Worker 按角色分槽热加载、App-Server RPC、桌面端设置页与子任务卡片展示以及 TUI `/model` 选择器。

**Architecture:** 在 `yi-agent-core` 定义强类型 `SubagentRole` 枚举作为全链路单一类型；`models.json` 新增向后兼容的 `subagent_role_models` 映射并由 `resolve_subagent_effective` 实现 4 层 fallback 链（`role → subagent_model → default_model → cfg`）；`spawn_agent` 新增可选 `role` 参数经 IPC 与 SQLite v21 `tasks.subagent_role` 透传到 `WorkerRefresh` 按角色分槽缓存，启动时回填实际模型名到 `tasks.model`；前后端通过 `model/list`、`model/setSubagentRole` 与 `AgentChild` 同步，桌面设置页以默认折叠的「按角色分配（高级）」逐项覆写，TUI 在 `/model` 面板下新增二级角色选择器。

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-runtime`, `yi-agent-store`, `yi-agent-subagent`, `yi-agent-app-server`, `yi-agent`), SQLite (`rusqlite`), `ts-rs`, TypeScript / React / Vitest (`desktop/`).

## Global Constraints

- 角色 = 轻量模型路由，`mode`（`read_only` / `coding`）保持完全正交，不改变沙箱与 worktree 规则，不添加角色专属 system prompt。
- 不设独立的"启用按角色分配"布尔总开关；所有角色默认跟随 Subagent 默认，逐项覆写即生效。
- 保留 `spawn_model` 对显式 `model` 参数的拒绝守卫，模型选择始终在 daemon 侧通过 `SubagentRole` 查 `models.json` 完成。
- 100% 向后兼容：老版 `models.json`、老版 IPC 请求、SQLite v20 数据库、老版前端均可无缝升级或降级。
- 严禁在 `main` 分支直接修改；所有代码提交前必须跑 `cargo fmt --all`（在 `yi-agent-rs/` 下）与相关测试，最终合并前跑通 `cd yi-agent-rs && just ci` 与 `cd desktop && npm test`。
- `AgentChild` 变更后必须运行 ts-rs bindings 导出并保证 `just bindings-check` 通过。
- 完成后同步更新 `docs/project-management/` 下对应模块条目与 `docs/project-management/README.md` 计数。

---

### Task 1: `yi-agent-core` — 定义 `SubagentRole` 枚举与 `WorkerStart` 字段

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/task.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/supervisor.rs`

**Interfaces:**
- Consumes: 无
- Produces:
  - `yi_agent_core::subagent::task::SubagentRole`（re-export 于 `yi_agent_core::subagent::SubagentRole`）
  - `SubagentRole::ALL: [SubagentRole; 4]`
  - `SubagentRole::as_str(&self) -> &'static str`
  - `SubagentRole::parse(value: &str) -> Option<Self>`
  - `SubagentRole::display_name(&self) -> &'static str`
  - `WorkerStart.subagent_role: Option<SubagentRole>`（带 `#[serde(default)]`）

- [ ] **Step 1: 在 `task.rs` 编写 `SubagentRole` 的失败单元测试**

在 `yi-agent-rs/crates/yi-agent-core/src/subagent/task.rs` 的 `#[cfg(test)] mod tests` 中添加：

```rust
#[test]
fn subagent_role_roundtrip_and_parse() {
    assert_eq!(SubagentRole::ALL.len(), 4);
    for (role, raw, label) in [
        (SubagentRole::Explore, "explore", "Explore"),
        (SubagentRole::Plan, "plan", "Plan"),
        (SubagentRole::Coding, "coding", "Coding"),
        (SubagentRole::Review, "review", "Review"),
    ] {
        assert_eq!(role.as_str(), raw);
        assert_eq!(role.display_name(), label);
        assert_eq!(SubagentRole::parse(raw), Some(role));
        assert_eq!(SubagentRole::parse(&format!("  {}  ", label)), Some(role));
        let json = serde_json::to_string(&role).unwrap();
        assert_eq!(json, format!("\"{raw}\""));
        assert_eq!(serde_json::from_str::<SubagentRole>(&json).unwrap(), role);
    }
    assert_eq!(SubagentRole::parse("unknown"), None);
    assert_eq!(SubagentRole::parse(""), None);
}
```

- [ ] **Step 2: 运行测试确认编译失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core subagent_role_roundtrip_and_parse`
Expected: FAIL（`SubagentRole` 未定义）

- [ ] **Step 3: 实现 `SubagentRole` 并在 `WorkerStart` 添加 `subagent_role` 字段**

1. 在 `yi-agent-rs/crates/yi-agent-core/src/subagent/task.rs`（紧随 `ChildWriteMode` 之后）添加：

```rust
/// Subagent specialization used for model routing, orthogonal to `ChildWriteMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentRole {
    Explore,
    Plan,
    Coding,
    Review,
}

impl SubagentRole {
    pub const ALL: [Self; 4] = [Self::Explore, Self::Plan, Self::Coding, Self::Review];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Explore => "explore",
            Self::Plan => "plan",
            Self::Coding => "coding",
            Self::Review => "review",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "explore" => Some(Self::Explore),
            "plan" => Some(Self::Plan),
            "coding" => Some(Self::Coding),
            "review" => Some(Self::Review),
            _ => None,
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Explore => "Explore",
            Self::Plan => "Plan",
            Self::Coding => "Coding",
            Self::Review => "Review",
        }
    }
}
```

2. 在 `yi-agent-rs/crates/yi-agent-core/src/subagent/mod.rs` re-export `SubagentRole`。
3. 在 `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs` 的 `WorkerStart` 结构体新增：
   ```rust
   #[serde(default)]
   pub subagent_role: Option<SubagentRole>,
   ```
   并在 `yi-agent-core` 内所有构造 `WorkerStart` 的位置（`supervisor.rs` 及测试）补齐 `subagent_role: None`（在 `supervisor.rs` 中若任务元数据提供 role 则透传，否则先填 `None`，Task 3 接入持久化读取）。

- [ ] **Step 4: 运行 `yi-agent-core` 测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-core`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-core
git commit -m "feat(core): add SubagentRole enum and WorkerStart.subagent_role"
```

---

### Task 2: `yi-agent-runtime` — `models.json` 角色映射、容错反序列化与 4 层解析链

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`

**Interfaces:**
- Consumes: `yi_agent_core::subagent::SubagentRole`
- Produces:
  - `ModelCatalog.subagent_role_models: BTreeMap<SubagentRole, String>`
  - `set_subagent_role_model(path: &Path, role: SubagentRole, name: Option<&str>) -> Result<(), CatalogEditError>`
  - `subagent_entry_for_role<'a>(catalog: &'a ModelCatalog, role: Option<SubagentRole>) -> Option<&'a ModelEntry>`
  - `resolve_subagent_effective(cfg: &RuntimeConfig, catalog: &ModelCatalog, role: Option<SubagentRole>) -> (RuntimeConfig, Option<String>)`

- [ ] **Step 1: 在 `models.rs` 编写失败单元测试**

在 `yi-agent-rs/crates/yi-agent-runtime/src/models.rs` 的 `#[cfg(test)] mod tests` 中添加覆盖：
1. 老版 `models.json`（无 `subagent_role_models` 字段）正常反序列化为空 map，序列化时省略该字段；
2. `subagent_role_models` 含未知 key（如 `"mystery": "m1"`）和空白 value（`"plan": "  "`）时忽略非法项而不让整份清单失效；
3. `set_subagent_role_model` 设置、覆写、传入不存在模型名返回 `CatalogEditError::NotFound`、传入 `None` 清除；
4. `resolve_subagent_effective` 完整 4 层 fallback：
   - `role = Some(Explore)` 命中 `subagent_role_models[Explore]` → 用角色模型并返回 `Some("mini")`；
   - `role = Some(Plan)` 未配置或指向已删条目 → 回落 `subagent_model`；
   - `subagent_model` 为 `None` → 回落 `default_model`；
   - 全部缺失 → 回落进程 `cfg` 并返回 `None`；
   - `role = None` → 直接从 `subagent_model` 开始；
   - `cfg.model_injected == true` 时的优先级与现有 `resolve_effective` 语义一致。

```rust
#[test]
fn subagent_role_models_roundtrip_and_unknown_keys_ignored() {
    let raw = r#"{
        "models": [],
        "default_model": "main",
        "subagent_role_models": {
            "explore": "fast",
            "unknown_role": "bad",
            "plan": "   "
        }
    }"#;
    let catalog: ModelCatalog = serde_json::from_str(raw).unwrap();
    assert_eq!(catalog.subagent_role_models.len(), 1);
    assert_eq!(
        catalog.subagent_role_models.get(&SubagentRole::Explore).map(String::as_str),
        Some("fast")
    );
}

#[test]
fn set_subagent_role_model_sets_validates_and_clears() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("models.json");
    let catalog = ModelCatalog {
        models: vec![entry("main"), entry("mini")],
        default_model: Some("main".into()),
        subagent_model: None,
        subagent_role_models: BTreeMap::new(),
    };
    save_catalog_to(&path, &catalog).unwrap();

    set_subagent_role_model(&path, SubagentRole::Explore, Some("mini")).unwrap();
    let loaded = load_catalog_from(&path);
    assert_eq!(
        loaded.subagent_role_models.get(&SubagentRole::Explore).map(String::as_str),
        Some("mini")
    );

    let err = set_subagent_role_model(&path, SubagentRole::Review, Some("ghost")).unwrap_err();
    assert!(matches!(err, CatalogEditError::NotFound(_)));

    set_subagent_role_model(&path, SubagentRole::Explore, None).unwrap();
    let cleared = load_catalog_from(&path);
    assert!(!cleared.subagent_role_models.contains_key(&SubagentRole::Explore));
}

#[test]
fn resolve_subagent_effective_follows_four_tier_fallback() {
    let mut mini = entry("mini");
    mini.model = "claude-haiku".into();
    let mut sub = entry("sub");
    sub.model = "claude-sonnet".into();
    let mut def = entry("def");
    def.model = "claude-opus".into();

    let mut catalog = ModelCatalog {
        models: vec![mini, sub, def],
        default_model: Some("def".into()),
        subagent_model: Some("sub".into()),
        subagent_role_models: BTreeMap::from([(SubagentRole::Explore, "mini".into())]),
    };
    let mut cfg = RuntimeConfig::default();
    cfg.model = "fallback-cfg".into();

    let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, Some(SubagentRole::Explore));
    assert_eq!(eff.model, "claude-haiku");
    assert_eq!(hit.as_deref(), Some("mini"));

    let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, Some(SubagentRole::Plan));
    assert_eq!(eff.model, "claude-sonnet");
    assert_eq!(hit.as_deref(), Some("sub"));

    catalog.subagent_model = None;
    let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, Some(SubagentRole::Plan));
    assert_eq!(eff.model, "claude-opus");
    assert_eq!(hit.as_deref(), Some("def"));

    catalog.default_model = None;
    let (eff, hit) = resolve_subagent_effective(&cfg, &catalog, None);
    assert_eq!(eff.model, "fallback-cfg");
    assert_eq!(hit, None);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-runtime subagent_role_models`
Expected: FAIL（字段与函数未定义）

- [ ] **Step 3: 实现 `ModelCatalog` 扩展、写入口与解析链**

在 `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`：
1. 引入 `std::collections::BTreeMap` 与 `yi_agent_core::subagent::SubagentRole`。
2. `ModelCatalog` 添加字段：
   ```rust
   #[serde(
       default,
       skip_serializing_if = "BTreeMap::is_empty",
       deserialize_with = "deserialize_subagent_role_models"
   )]
   pub subagent_role_models: BTreeMap<SubagentRole, String>,
   ```
3. 实现 `deserialize_subagent_role_models`：反序列化为 `BTreeMap<String, String>`，逐项用 `SubagentRole::parse(&k)` 解析，忽略未知 key 与 trim 后为空的 value 并 `tracing::warn!`。
4. 实现 `set_subagent_role_model(path: &Path, role: SubagentRole, name: Option<&str>) -> Result<(), CatalogEditError>`，复用 `set_reference`：
   ```rust
   pub fn set_subagent_role_model(
       path: &Path,
       role: SubagentRole,
       name: Option<&str>,
   ) -> Result<(), CatalogEditError> {
       set_reference(path, name, |catalog, value| match value {
           Some(v) => {
               catalog.subagent_role_models.insert(role, v);
           }
           None => {
               catalog.subagent_role_models.remove(&role);
           }
       })
   }
   ```
5. 实现 `subagent_entry_for_role` 与 `resolve_subagent_effective`：
   ```rust
   pub fn subagent_entry_for_role<'a>(
       catalog: &'a ModelCatalog,
       role: Option<SubagentRole>,
   ) -> Option<&'a ModelEntry> {
       let by_name = |name: &str| catalog.models.iter().find(|m| m.name == name);
       role.and_then(|r| catalog.subagent_role_models.get(&r))
           .map(String::as_str)
           .and_then(by_name)
           .or_else(|| catalog.subagent_model.as_deref().and_then(by_name))
           .or_else(|| catalog.default_model.as_deref().and_then(by_name))
   }

   /// 解析子代理实际生效的 `RuntimeConfig` 与命中的条目名。
   /// 优先级：`subagent_role_models[role]` → `subagent_model` →（非整包注入时）`default_model` → `cfg`。
   pub fn resolve_subagent_effective(
       cfg: &RuntimeConfig,
       catalog: &ModelCatalog,
       role: Option<SubagentRole>,
   ) -> (RuntimeConfig, Option<String>) {
       let by_name = |name: &str| catalog.models.iter().find(|m| m.name == name);
       let override_name = role
           .and_then(|r| catalog.subagent_role_models.get(&r))
           .map(String::as_str)
           .filter(|name| by_name(name).is_some())
           .or_else(|| {
               catalog
                   .subagent_model
                   .as_deref()
                   .filter(|name| by_name(name).is_some())
           });
       let hit = effective_entry_for(cfg, catalog, override_name).map(|e| e.name.clone());
       let effective = resolve_effective(cfg, catalog, override_name);
       (effective, hit)
   }
   ```
   保留 `subagent_entry` 委托给 `subagent_entry_for_role(catalog, None)`（兼容已有单测）。
6. 补齐 workspace 内其他直接字面量构造 `ModelCatalog { .. }` 的地方（如有，添加 `subagent_role_models: Default::default()` 或 `..Default::default()`）。

- [ ] **Step 4: 运行 `yi-agent-runtime` 测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-runtime`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-runtime
git commit -m "feat(runtime): support per-role subagent model mapping and four-tier fallback"
```

---

### Task 3: `yi-agent-store` — SQLite v21 迁移、IPC 协议扩展与任务模型回填

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/helpers.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/task/field.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/read.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`

**Interfaces:**
- Consumes: `yi_agent_core::subagent::{SubagentRole, WorkerStart}`
- Produces:
  - `LATEST_SCHEMA_VERSION = 21`（`tasks.subagent_role TEXT` 可空列）
  - `Repository::task_subagent_role(&self, task: &TaskId) -> Result<Option<SubagentRole>, RepositoryError>`
  - `Repository::set_task_subagent_role(&self, task: &TaskId, role: Option<SubagentRole>) -> Result<(), RepositoryError>`
  - `Repository::set_task_model(&self, task: &TaskId, model: &str) -> Result<(), RepositoryError>`
  - `IpcRequest::SpawnChild { .., subagent_role: Option<SubagentRole> }`
  - `IpcRequest::SpawnApplicationChild { .., subagent_role: Option<SubagentRole> }`
  - `IpcTaskSummary { .., subagent_role: Option<SubagentRole>, model: Option<String> }`
  - `RuntimeCoordinator::set_task_model(&self, task_id: &TaskId, model: &str) -> Result<(), RuntimeError>`（供 worker 启动回填实际模型名）

- [ ] **Step 1: 编写 SQLite v20 → v21 迁移与读写失败测试**

在 `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs` 参照 v20 迁移测试添加：
1. 升级测试：构造 v20 库（无 `subagent_role` 列），打开 `Repository` 后版本升至 `21`，老任务 `task_subagent_role` 为 `None`；
2. 读写测试：`set_task_subagent_role` / `task_subagent_role` / `set_task_model` / `task_model` 往返正确，`list_task_summaries` 返回 `subagent_role` 和 `model`。
3. 同步更新现有测试中断言 `LATEST_SCHEMA_VERSION == 20` 的位置（`repository/mod.rs:1403`）为 `21`。

- [ ] **Step 2: 运行 `yi-agent-store` 测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-store --all-features`
Expected: FAIL

- [ ] **Step 3: 实现 v21 迁移、Repository 读写、IPC 与 Coordinator 透传**

1. `repository/mod.rs`：`pub const LATEST_SCHEMA_VERSION: i64 = 21;`。
2. `repository/helpers.rs`：
   - 新库建表 SQL 的 `tasks` 表加上 `subagent_role TEXT`。
   - 迁移末尾新增 `if current_version < 21` 块：先探测 `pragma_table_info('tasks')` 是否已有 `subagent_role`，无则 `ALTER TABLE tasks ADD COLUMN subagent_role TEXT;`，再 `INSERT INTO schema_migrations (version) VALUES (21)`。
3. `repository/task/field.rs`：
   - 实现 `task_subagent_role`、`set_task_subagent_role`、`set_task_model`。
4. `repository/read.rs`：
   - 在 `list_task_summaries` 查询中加 `t.subagent_role, t.model` 两列并映射到返回结构体。
5. `ipc/protocol.rs`：
   - `SpawnChild`、`SpawnApplicationChild` 新增 `#[serde(default, skip_serializing_if = "Option::is_none")] pub subagent_role: Option<SubagentRole>`。
   - `IpcTaskSummary` 新增 `#[serde(default, skip_serializing_if = "Option::is_none")] pub subagent_role: Option<SubagentRole>` 与 `#[serde(default, skip_serializing_if = "Option::is_none")] pub model: Option<String>`。
6. `ipc/daemon.rs` 与 `runtime.rs`：
   - `daemon.rs` 将 `SpawnChild` / `SpawnApplicationChild` 的 `subagent_role` 传入 `coordinator`；
   - `runtime.rs` 在创建子任务时落盘 `subagent_role`，在构造 `WorkerStart`（首次启动及恢复）时读取 `subagent_role` 填入 `WorkerStart.subagent_role`；
   - 暴露 `set_task_model` 以便 worker 启动解析出实际模型名后写回 `tasks.model`。

- [ ] **Step 4: 运行 `yi-agent-store` 全量测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-store --all-features`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-store
git commit -m "feat(store): persist subagent_role (schema v21) and expose role/model in IPC"
```

---

### Task 4: `yi-agent-subagent` — `spawn_agent` 的 `role` 参数与 `WorkerRefresh` 按角色分槽路由

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs`

**Interfaces:**
- Consumes:
  - `yi_agent_core::subagent::SubagentRole`
  - `yi_agent_runtime::models::resolve_subagent_effective`
  - `yi_agent_store::ipc::IpcRequest::{SpawnChild, SpawnApplicationChild}` (`subagent_role`)
  - `yi_agent_store::runtime::RuntimeCoordinator::set_task_model`
- Produces:
  - `spawn_agent` 工具 schema 新增可选 `role`（`["explore", "plan", "coding", "review"]`）
  - `WorkerRefresh::parts(&self, role: Option<SubagentRole>) -> Option<Arc<WorkerParts>>`（多角色分槽缓存 + 热重载）
  - worker 启动时按 `request.subagent_role` 选择 `WorkerParts` 并回填 `tasks.model`

- [ ] **Step 1: 在 `yi-agent-subagent` 编写失败测试**

在 `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` 的测试模块添加：
1. `spawn_role` 校验测试：省略/`null` 返回 `Ok(None)`，4 个合法值返回 `Ok(Some(role))`，非法字符串/数字返回 `Err(...)`；显式 `model` 仍然返回错误；
2. `spawn_agent_schema` 包含 `role` 枚举且仅 4 个值，`required` 仍只有 `["task"]`；
3. `WorkerRefresh` 多角色分槽缓存与热更新测试：
   - 构造包含 `default`、`sub`、`explore_fast` 三条模型的 `models.json`，配置 `subagent_role_models = { explore: "explore_fast" }`；
   - `parts(Some(Explore))` 解析到 `explore_fast`，`parts(Some(Review))` 解析到 `sub`，`parts(None)` 解析到 `sub`；
   - 交替调用 `parts(Some(Explore))` 与 `parts(Some(Review))` 均命中各自缓存（指针 `Arc::ptr_eq` 相等）；
   - 修改 `models.json` 将 `review` 指向 `explore_fast` 后，下一次 `parts(Some(Review))` 热更新到新模型；
   - 写入损坏配置时保留对应角色槽位上一次可用 `WorkerParts`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-subagent --lib`
Expected: FAIL

- [ ] **Step 3: 实现 `spawn_agent` 参数透传与 `WorkerRefresh` 分槽路由**

1. `spawn_agent_schema()` 添加 `role` 属性（见 spec §4.1）；`spawn_agent_description()` 补充简短 `role` 选用指引。
2. 实现 `spawn_role(arguments: &Value) -> Result<Option<SubagentRole>, String>`；在 `DaemonApplicationSpawnAgentTool::call` 与 `DaemonSpawnAgentTool::call` 中调用 `spawn_role(&arguments)` 并传入 `SpawnApplicationChild.subagent_role` / `SpawnChild.subagent_role`。
3. `WorkerParts` 新增 `display_model: String`（取 `resolve_subagent_effective` 返回的命中条目名，否则 `effective.model`），将 `WorkerParts::rebuild` 泛化为 `WorkerParts::rebuild_for_role(cfg, catalog, role: Option<SubagentRole>)`。
4. `WorkerRefresh` 的 `cache` 改为 `Mutex<HashMap<Option<SubagentRole>, (EffectiveKey, Arc<WorkerParts>)>>`，`parts(&self, role: Option<SubagentRole>) -> Option<Arc<WorkerParts>>` 按 `role` 查/建/降级缓存。
5. `DaemonAgentWorkerFactory::start_worker` 调用 `refresh.parts(request.subagent_role)` 取得对应 `WorkerParts`，并将 `parts.display_model` 回填到 `tasks.model`（在启动执行前通过注入的回调或 coordinator/repository 句柄写入，若写入失败记 warn 不阻断执行）。
6. `attach.rs` 的基线 `build_worker_factory` 改用 `resolve_subagent_effective(cfg, catalog, None)`。

- [ ] **Step 4: 运行 `yi-agent-subagent` 测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-subagent`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-subagent
git commit -m "feat(subagent): add role parameter to spawn_agent and per-role WorkerRefresh cache"
```

---

### Task 5: `yi-agent-app-server` — RPC 扩展、`AgentChild` 透传与 TS bindings 重新生成

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/model_rpc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs`
- Modify: `desktop/src/lib/generated/AgentChild.ts`（以及 `ts-rs` 导出的相关文件）

**Interfaces:**
- Consumes:
  - `yi_agent_core::subagent::SubagentRole`
  - `yi_agent_runtime::models::ModelCatalog.subagent_role_models`
  - `yi_agent_store::ipc::IpcTaskSummary.{subagent_role, model}`
- Produces:
  - RPC `model/list` 返回含 `"subagent_role_models": { ... }`
  - RPC `model/setSubagentRole`（`Scope::Control`，入参 `{ role, name }`，返回 `{ ok: true }`）
  - `AgentChild` 含 `subagentRole?: string | null`、`model?: string | null`（经 `ts-rs` 导出到 `desktop/src/lib/generated/AgentChild.ts`）

- [ ] **Step 1: 在 `model_rpc.rs` 和 `watchers.rs` 编写失败测试**

1. `model_rpc.rs` 单元测试：
   - `model/list` 返回 `subagent_role_models`（空时为 `{}`）；
   - `model/setSubagentRole` 正常设值、清除（`name: null`）、非法 `role` 报参数错、未知 `name` 报 `model_not_found`；
   - `model/delete` 删除被角色引用的模型后，`subagent_role_models` 中对应项被同步清理。
2. `rpc/model.rs` 权限测试：`model/setSubagentRole` 要求 `Scope::Control`（`Observe` 拒绝）。
3. `watchers.rs` 测试：`children_for_thread` 将 `IpcTaskSummary.subagent_role` 与 `model` 正确透传到 `AgentChild`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server model_rpc`
Expected: FAIL

- [ ] **Step 3: 实现 RPC 变更、`AgentChild` 扩展并导出 TS bindings**

1. `rpc/model.rs`：将 `"model/setSubagentRole"` 加入 `Scope::Control` 写方法路由。
2. `model_rpc.rs`：
   - `list` 响应新增 `"subagent_role_models": catalog.subagent_role_models`；
   - `handle_model_request_at` 分发 `"model/setSubagentRole" => set_subagent_role(path, params)`；
   - 实现 `set_subagent_role`：校验 `role`（`SubagentRole::parse`），`name` 接受 `None | Null | String`（空串/空白按 `None` 处理），在 `update_catalog_if` 锁内校验条目存在后插入/移除；
   - `delete` 中增加 `catalog.subagent_role_models.retain(|_, v| v != &name);`。
3. `protocol.rs`：`AgentChild` 新增：
   ```rust
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub subagent_role: Option<String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub model: Option<String>,
   ```
4. `server/watchers.rs`：`children_for_thread` 填充 `subagent_role: task.subagent_role.map(|r| r.as_str().to_string())` 与 `model: non_blank(task.model.as_deref())`；同步更新测试构造 `AgentChild` 的位置。
5. 运行 bindings 导出命令重新生成 `desktop/src/lib/generated/`。

- [ ] **Step 4: 运行 `yi-agent-app-server` 测试与 `just bindings-check`**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server && just bindings-check`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/generated
git commit -m "feat(app-server): add model/setSubagentRole RPC and expose role/model on AgentChild"
```

---

### Task 6: 桌面端「设置 → 模型」页 — 高级按角色分配与模型清单角标

**Files:**
- Modify: `desktop/src/lib/routes.ts`
- Modify: `desktop/src/lib/models.ts`
- Modify: `desktop/src/components/SettingsModelsTab.tsx`
- Modify: `desktop/src/components/SettingsModelList.tsx`
- Modify: `desktop/src/components/SettingsModelsTab.test.tsx`
- Modify: `desktop/src/components/SettingsModelList.test.tsx`

**Interfaces:**
- Consumes:
  - RPC `model/list` (`subagent_role_models`)
  - RPC `model/setSubagentRole` (`{ role, name }`)
- Produces:
  - `SubagentRole` type, `SUBAGENT_ROLES`, `SUBAGENT_ROLE_META` in `desktop/src/lib/models.ts`
  - `setSubagentRoleModel(call, role, name)` in `desktop/src/lib/models.ts`
  - 折叠式「按角色分配（高级）」UI 与 `SettingsModelList` 角色角标

- [ ] **Step 1: 编写前端组件失败测试**

1. 在 `desktop/src/components/SettingsModelsTab.test.tsx` 添加用例：
   - 默认折叠，不显示 4 个角色 `<select>`，右侧副文案无覆写时显示「默认全部跟随子 agent」；
   - 当 `subagent_role_models` 有 2 项时，折叠态副文案显示「已覆写 2 项」；
   - 点击「按角色分配（高级）」展开 4 个下拉框（`Explore` / `Plan` / `Coding` / `Review`），默认值正确；
   - 切换 `Explore` 下拉触发 `model/setSubagentRole { role: "explore", name: "fast" }` 并重新加载 `model/list`；
   - 切回「跟随子 agent 默认」触发 `model/setSubagentRole { role: "explore", name: null }`。
2. 在 `desktop/src/components/SettingsModelList.test.tsx` 添加用例：
   - 传入 `subagentRoleModels={{ explore: "fast", review: "opus" }}` 时，对应模型行渲染 `Explore`、`Review` 角标。

- [ ] **Step 2: 运行前端测试确认失败**

Run: `cd desktop && npx vitest run src/components/SettingsModelsTab.test.tsx src/components/SettingsModelList.test.tsx`
Expected: FAIL

- [ ] **Step 3: 实现 `routes.ts`、`models.ts`、`SettingsModelsTab.tsx`、`SettingsModelList.tsx`**

1. `desktop/src/lib/routes.ts` 新增 `MODEL_SET_SUBAGENT_ROLE: "model/setSubagentRole"`。
2. `desktop/src/lib/models.ts`：
   - 导出 `SubagentRole = "explore" | "plan" | "coding" | "review"` 与顺序元数据数组：
     ```ts
     export const SUBAGENT_ROLE_META: ReadonlyArray<{
       role: SubagentRole;
       label: string;
       description: string;
     }> = [
       { role: "explore", label: "Explore", description: "代码搜索、调研与信息收集" },
       { role: "plan", label: "Plan", description: "方案设计、拆解与架构权衡" },
       { role: "coding", label: "Coding", description: "代码编写、修改与调试实现" },
       { role: "review", label: "Review", description: "代码审校、风险检查与验收" },
     ];
     ```
   - `ModelList` 新增 `subagent_role_models?: Partial<Record<SubagentRole, string>>`。
   - 导出 `setSubagentRoleModel(call, role: SubagentRole, name: string | null)`。
3. `SettingsModelsTab.tsx`：
   - 新增状态 `const [rolesExpanded, setRolesExpanded] = useState(false);`。
   - 新增 `changeSubagentRole(role: SubagentRole, value: string)` 调用 `setSubagentRoleModel(rpc, role, value === FOLLOW_GLOBAL ? null : value)` 后 `reload()`。
   - 在区块 1「默认分配」的分组框末尾添加折叠触发按钮与展开后的 4 行角色 `<select>`（见 spec §6.2）。
   - 向 `<SettingsModelList>` 透传 `subagentRoleModels={catalog.subagent_role_models}`。
4. `SettingsModelList.tsx`：
   - 新增可选 prop `subagentRoleModels?: Partial<Record<SubagentRole, string>>`；
   - 按 `SUBAGENT_ROLE_META` 顺序找出绑定到当前 `entry.name` 的角色，渲染与 `子代理` 同风格的紧凑角标。

- [ ] **Step 4: 运行前端测试确认通过**

Run: `cd desktop && npx vitest run src/components/SettingsModelsTab.test.tsx src/components/SettingsModelList.test.tsx`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/routes.ts desktop/src/lib/models.ts desktop/src/components/SettingsModelsTab.tsx desktop/src/components/SettingsModelList.tsx desktop/src/components/SettingsModelsTab.test.tsx desktop/src/components/SettingsModelList.test.tsx
git commit -m "feat(desktop): add collapsible per-role subagent model settings and list badges"
```

---

### Task 7: 桌面端子任务卡片与追踪视图 — 角色徽标与实际模型展示

**Files:**
- Modify: `desktop/src/lib/subagents.ts`
- Modify: `desktop/src/lib/subagents.test.ts`
- Modify: `desktop/src/components/SubagentRail.tsx`
- Modify: `desktop/src/components/SubagentRail.test.tsx`
- Modify: `desktop/src/components/SubagentTrace.tsx`
- Modify: `desktop/src/components/SubagentTrace.test.tsx`
- Modify: `desktop/src/components/TraceTimeline.tsx`
- Modify: `desktop/src/components/TraceTimeline.test.tsx`

**Interfaces:**
- Consumes: `AgentChild.{subagentRole, model}`（Task 5 生成）
- Produces:
  - `SubagentRow.{subagentRole: string | null, model: string | null}`
  - `formatSubagentRoleLabel(role: string | null): string | null`
  - `SubagentRail` 角色徽标 + 模型名展示、`SubagentTrace` / `TraceTimeline` 头部角色与模型元数据

- [ ] **Step 1: 编写失败测试**

1. `subagents.test.ts`：`toRow` 正确映射 `subagentRole` 和 `model`，缺失时为 `null`。
2. `SubagentRail.test.tsx`：带 `subagentRole: "explore", model: "gpt-4o-mini"` 的子任务渲染 `Explore` 徽标与 `gpt-4o-mini`；通用子任务（`subagentRole: null`）不渲染角色徽标。
3. `SubagentTrace.test.tsx` & `TraceTimeline.test.tsx`：任务头部信息渲染角色与模型名，缺失时正确降级。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/subagents.test.ts src/components/SubagentRail.test.tsx src/components/SubagentTrace.test.tsx src/components/TraceTimeline.test.tsx`
Expected: FAIL

- [ ] **Step 3: 实现映射与展示**

1. `desktop/src/lib/subagents.ts`：
   - `SubagentRow` 新增 `subagentRole: string | null`、`model: string | null`；
   - `toRow` 映射 `subagentRole: child.subagentRole ?? null`、`model: child.model ?? null`；
   - 导出 `formatSubagentRoleLabel(role: string | null): string | null`（将 `"explore" | "plan" | "coding" | "review"` 映射为 `"Explore" | "Plan" | "Coding" | "Review"`，其他非空原样首字母大写，`null` 返回 `null`）。
2. `SubagentRail.tsx`：
   - 在标题旁渲染角色徽标（仅当 `formatSubagentRoleLabel(row.subagentRole)` 非空）；
   - 在 `sublineFor(row)` 中若 `row.model` 非空追加模型名。
3. `SubagentTrace.tsx` 与 `TraceTimeline.tsx`：
   - `taskInfo` 传入 `subagentRole` 与 `model`，在元数据区展示「角色」与「模型」。
4. 补齐其他测试文件中手写 `SubagentRow` fixture 的新字段（默认 `null`）。

- [ ] **Step 4: 运行全量前端测试确认通过**

Run: `cd desktop && npm test`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/subagents.ts desktop/src/lib/subagents.test.ts desktop/src/components
git commit -m "feat(desktop): display subagent role badge and resolved model in rail and trace"
```

---

### Task 8: TUI `/model` 选择器 — 二级按角色配置子面板

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`

**Interfaces:**
- Consumes:
  - `yi_agent_core::subagent::SubagentRole`
  - `yi_agent_runtime::models::{ModelCatalog, set_subagent_role_model}`
- Produces:
  - `ModelPickerKind::{SubagentRoles, SubagentRole(SubagentRole)}`
  - `ModelPickerAction::OpenSetSubagentRoles`
  - `PickerItem::Role { role: SubagentRole, current: Option<String> }`

- [ ] **Step 1: 在 `tui/app.rs` 编写失败单元测试**

在 `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 的测试模块添加：
1. `Session` 面板包含 `ModelPickerAction::OpenSetSubagentRoles`；
2. 打开 `SubagentRoles` 面板包含 4 个 `PickerItem::Role`（Explore / Plan / Coding / Review），显示当前绑定值；
3. 从 `SubagentRoles` 按 `Enter` 进入 `SubagentRole(Explore)`，首项为「跟随子 agent 默认」，预选当前已绑定条目；
4. 在 `SubagentRole(Explore)` 选定模型后写入 `models.json`，选首项清除覆写；按 `Esc` 返回 `SubagentRoles`，再按 `Esc` 返回 `Session`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent tui::app::tests::model_picker`
Expected: FAIL

- [ ] **Step 3: 实现 TUI 二级角色选择器**

在 `yi-agent-rs/crates/yi-agent/src/tui/app.rs`：
1. 扩展 `ModelPickerKind` 新增 `SubagentRoles` 与 `SubagentRole(SubagentRole)`；
2. 扩展 `ModelPickerAction` 新增 `OpenSetSubagentRoles`；
3. 扩展 `PickerItem` 新增 `Role { role: SubagentRole, current: Option<String> }`；
4. 在 `ModelPicker::new_session` 末尾追加 `PickerItem::Action(ModelPickerAction::OpenSetSubagentRoles)`；
5. 新增 `ModelPicker::new_subagent_roles(catalog, return_to_session)` 构建 4 行角色列表；
6. 在 `ModelPicker::new_subpicker` 支持 `ModelPickerKind::SubagentRole(role)`（首项为跟随项，文案 `（跟随子 agent 默认）`，预选 `catalog.subagent_role_models.get(&role)`）；
7. 更新按键分发（`Enter` / `Esc`）与渲染标题/文案逻辑：
   - `SubagentRoles` 中 `Enter` 打开 `SubagentRole(role)`，`Esc` 返回 `Session`；
   - `SubagentRole(role)` 中 `Enter` 调 `set_subagent_role_model` 并输出反馈，`Esc` 返回 `SubagentRoles`。

- [ ] **Step 4: 运行 `yi-agent` 测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent --lib`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent/src/tui/app.rs
git commit -m "feat(tui): add per-role subagent model picker under /model"
```

---

### Task 9: 视觉验收、项目进度文档更新与全量 CI 验证

**Files:**
- Modify: `docs/project-management/yi-agent-runtime.md`（或实际对应模块文件）
- Modify: `docs/project-management/yi-agent-subagent.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: Task 1–8 全部产物
- Produces: 更新后的项目进度文档、截图视觉验收与全绿 CI 证据

- [ ] **Step 1: 桌面 UI 截图视觉验收**

使用 `ui-screenshot` skill 对涉及的 fixture/页面截图检查：
- 设置页「模型」Tab 折叠态与展开态（检查布局、对齐、字号与暗/亮主题对比度）；
- 子任务卡片角色徽标与模型名渲染（检查无溢出/挤压）。

- [ ] **Step 2: 同步更新 `docs/project-management/`**

在对应模块文件中登记已完成的按角色分配 Subagent 模型条目（附带 `file.rs:line` 判据，状态 `[x]`），同步更新 `docs/project-management/README.md` 的完成/总计计数。

- [ ] **Step 3: 运行全量验证**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm test && npm run build
```
Expected: 全部 exit 0，无 warning / lint / bindings 漂移。

- [ ] **Step 4: 提交**

```bash
git add docs/project-management
git commit -m "docs: record per-role subagent model support in project management"
```
