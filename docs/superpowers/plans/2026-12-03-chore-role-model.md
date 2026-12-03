# 角色模型路由新增 `Chore`（杂活）角色 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在现有角色模型路由体系（`SubagentRole`）中新增第 5 个角色 `chore`（展示名 `Chore`，副标题 `日常运维、清理与机械性整理`），覆盖核心枚举、模型配置与回退、`spawn_agent` / `lead_create_thread` 工具 schema 与提示词、App-Server RPC 与 TS bindings、桌面端/移动端设置页与追踪组件、以及 TUI `/model` 选择器。

**Architecture:** 依托既有强类型 `SubagentRole` 单一真源（`yi-agent-core`）向全链路收敛扩展：`SubagentRole::ALL` 扩至 5 项后，`models.rs` 持久化、`WorkerRefresh` 分槽缓存、`yi-agent-store` SQLite/IPC 与 TUI 角色列表均自动受益；仅需同步补齐各工具描述/schema、错误文案、前端类型元数据及测试断言，零数据库迁移、100% 向后兼容。

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-runtime`, `yi-agent-subagent`, `yi-agent-app-server`, `yi-agent`), `ts-rs`, TypeScript / React / Vitest (`desktop/`), `cargo nextest`, `just ci`

## Global Constraints

- **角色标识与顺序**：线格式 `"chore"`，Rust 枚举 `SubagentRole::Chore`，展示名 `"Chore"`，设置页副标题 `"日常运维、清理与机械性整理"`，位于末尾：`["explore", "plan", "coding", "review", "chore"]`。
- **与 `mode` 正交**：`role: "chore"` 仅决定模型路由与可观测元数据，不改写 `spawn_agent` 的 `mode` 权限/worktree 约束，也不改写 `lead_create_thread` 的权限继承。
- **回退语义不变**：`spawn_agent` 走 `subagent_role_models[chore] → subagent_model → default_model → cfg`；`lead_create_thread` 走 `subagent_role_models[chore] → 继承组长模型`（跳过 `subagent_model`，命中时 `reasoning_effort = None` 且 `preserve_thinking = true`）。
- **零迁移与向后兼容**：不修改 SQLite schema 版本；旧 `models.json` 无 `chore` 键时按未配置处理；删除模型自动清理 `chore` 引用。
- **动态派生优先**：`lead.rs` 与 `model_rpc.rs` 的合法角色枚举/错误文案改为由 `SubagentRole::ALL` 动态派生，避免未来再次硬编码漂移。
- **提交与验收门禁**：业务实现须在独立 worktree 分支完成，提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci` 全绿，在 `desktop/` 下跑 `npm test` 全绿，并同步更新 `docs/project-management/` 对应模块条目与索引计数。

---

### Task 1: 扩展 `SubagentRole` 核心枚举与 `models.json` 读写测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/task.rs:457-497`, `1686-1706`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs:355-361`, `2130-2225`, `2685-2760`

**Interfaces:**
- Produces:
  - `yi_agent_core::subagent::task::SubagentRole::Chore`
  - `SubagentRole::ALL: [Self; 5] = [Self::Explore, Self::Plan, Self::Coding, Self::Review, Self::Chore]`
  - `SubagentRole::as_str(&self) -> &'static str`（含 `"chore"`）
  - `SubagentRole::parse(&str) -> Option<Self>`（含 `"chore"`，大小写不敏感 trim）
  - `SubagentRole::display_name(&self) -> &'static str`（含 `"Chore"`）

- [ ] **Step 1: 在 `yi-agent-core` 编写失败测试**

更新 `yi-agent-rs/crates/yi-agent-core/src/subagent/task.rs` 的 `subagent_role_roundtrip_and_parse`：

```rust
    #[test]
    fn subagent_role_roundtrip_and_parse() {
        assert_eq!(SubagentRole::ALL.len(), 5);
        for (role, raw, label) in [
            (SubagentRole::Explore, "explore", "Explore"),
            (SubagentRole::Plan, "plan", "Plan"),
            (SubagentRole::Coding, "coding", "Coding"),
            (SubagentRole::Review, "review", "Review"),
            (SubagentRole::Chore, "chore", "Chore"),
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

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(subagent_role_roundtrip_and_parse)'`
Expected: FAIL（`SubagentRole::Chore` 未定义）

- [ ] **Step 3: 实现 `SubagentRole::Chore` 并更新 `models.rs` 注释与测试**

在 `yi-agent-rs/crates/yi-agent-core/src/subagent/task.rs` 更新 `SubagentRole`：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentRole {
    Explore,
    Plan,
    Coding,
    Review,
    Chore,
}

impl SubagentRole {
    pub const ALL: [Self; 5] = [
        Self::Explore,
        Self::Plan,
        Self::Coding,
        Self::Review,
        Self::Chore,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Explore => "explore",
            Self::Plan => "plan",
            Self::Coding => "coding",
            Self::Review => "review",
            Self::Chore => "chore",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "explore" => Some(Self::Explore),
            "plan" => Some(Self::Plan),
            "coding" => Some(Self::Coding),
            "review" => Some(Self::Review),
            "chore" => Some(Self::Chore),
            _ => None,
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Explore => "Explore",
            Self::Plan => "Plan",
            Self::Coding => "Coding",
            Self::Review => "Review",
            Self::Chore => "Chore",
        }
    }
}
```

在 `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`：
- 更新 `role_models_from_value` 文档注释中“四档”为“五档”。
- 在 `tests` 中新增一条针对 `SubagentRole::Chore` 的测试，验证 `set_subagent_role_model(..., SubagentRole::Chore, Some("mini"))` 落盘为 `"chore": "mini"`、`resolve_subagent_effective` 命中 `"mini"`、清除后回退到 `subagent_model`：

```rust
    #[test]
    fn chore_role_sets_resolves_and_falls_back_when_cleared() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let initial = ModelCatalog {
            models: vec![
                sample_entry("main", "m-main"),
                sample_entry("sub", "m-sub"),
                sample_entry("cheap", "m-cheap"),
            ],
            default_model: Some("main".into()),
            subagent_model: Some("sub".into()),
            subagent_role_models: BTreeMap::new(),
        };
        save_catalog_to(&path, &initial).unwrap();

        set_subagent_role_model(&path, SubagentRole::Chore, Some("cheap")).unwrap();
        let loaded = load_catalog_from(&path);
        assert_eq!(
            loaded.subagent_role_models.get(&SubagentRole::Chore).map(String::as_str),
            Some("cheap")
        );
        let cfg = RuntimeConfig::default();
        let (eff, hit) = resolve_subagent_effective(&cfg, &loaded, Some(SubagentRole::Chore));
        assert_eq!(hit.as_deref(), Some("cheap"));
        assert_eq!(eff.model, "m-cheap");

        set_subagent_role_model(&path, SubagentRole::Chore, None).unwrap();
        let cleared = load_catalog_from(&path);
        let (eff_fb, hit_fb) = resolve_subagent_effective(&cfg, &cleared, Some(SubagentRole::Chore));
        assert_eq!(hit_fb.as_deref(), Some("sub"));
        assert_eq!(eff_fb.model, "m-sub");
    }
```

（注：如 `models.rs` 测试辅助函数名不是 `sample_entry`，沿用同模块已有构造辅助函数。）

- [ ] **Step 4: 运行 core 与 runtime 测试**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -p yi-agent-runtime`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/subagent/task.rs yi-agent-rs/crates/yi-agent-runtime/src/models.rs
git commit -m "feat(core,runtime): add Chore variant to SubagentRole"
```

---

### Task 2: 更新 `spawn_agent` 工具描述、Schema 与校验测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:2388-2443`, `6144-6180`

**Interfaces:**
- Consumes: `yi_agent_core::subagent::SubagentRole::ALL`（含 `Chore`）
- Produces: `spawn_agent` 工具 schema（`enum` 含 `"chore"`）与含 `chore` 使用指引的 `description`

- [ ] **Step 1: 在 `yi-agent-subagent` 补充 schema 与 description 断言测试**

在 `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` 的测试模块中（`spawn_role_rejects_invalid_values` 附近）新增测试：

```rust
    #[test]
    fn spawn_agent_schema_and_description_include_chore_role() {
        let schema = spawn_agent_schema();
        assert_eq!(
            schema["properties"]["role"]["enum"],
            json!(["explore", "plan", "coding", "review", "chore"])
        );
        let role_desc = schema["properties"]["role"]["description"]
            .as_str()
            .expect("role description");
        assert!(role_desc.contains("'chore'"), "missing chore in role desc: {role_desc}");
        let tool_desc = spawn_agent_description();
        assert!(tool_desc.contains("'chore'"), "missing chore in tool desc: {tool_desc}");
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(spawn_agent_schema_and_description_include_chore_role)'`
Expected: FAIL（`role_desc` 与 `tool_desc` 尚未包含 `'chore'`）

- [ ] **Step 3: 更新 `spawn_agent_description()` 与 `spawn_agent_schema()`**

在 `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`：
- 更新 `subagent_role_enum` 上方注释（`four` → `five`）。
- 更新 `spawn_agent_description()`：
  ```rust
  "Create an asynchronously scheduled direct child agent. A 'coding' child needs a git \
   worktree with at least one commit; when the spawn is refused with 'coding_requires_git', \
   ask the user whether to create one there, and do not retry a coding spawn in this session \
   once they decline. The task tree is only two levels deep (root -> child -> leaf): an agent \
   that is already a leaf cannot spawn, so do that work yourself instead. Pass an optional `role` \
   ('explore', 'plan', 'coding', 'review', 'chore') to run the child on that role's configured model; \
   omit it for a general child."
  ```
- 更新 `spawn_agent_schema()` 中 `role.description`：
  ```rust
  "description": "Optional specialization that selects the configured model for this child: 'explore' (codebase search and research), 'plan' (architecture and planning), 'coding' (implementation), 'review' (code review and verification), 'chore' (routine maintenance, cleanup, and mechanical tasks). Omit for general tasks."
  ```

- [ ] **Step 4: 运行 `yi-agent-subagent` 测试**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/src/lib.rs
git commit -m "feat(subagent): document chore role in spawn_agent schema and description"
```

---

### Task 3: 更新 App-Server（`lead_create_thread`、`model_rpc`、`protocol` 与 TS bindings）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs:521-574`, `1057-1135`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs:680-725`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/model_rpc.rs:390-415`, `1760-1820`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs:869-879`
- Modify: `desktop/src/lib/generated/AgentChild.ts`（通过 bindings 导出命令自动更新）

**Interfaces:**
- Consumes: `yi_agent_core::subagent::task::SubagentRole`（`ALL`、`as_str`、`parse`）
- Produces:
  - `LeadCreateThreadTool` schema（`enum` 动态派生自 `SubagentRole::ALL`）与错误提示
  - `model/setSubagentRole` 接受 `"chore"` 且错误提示动态派生自 `SubagentRole::ALL`
  - 同步后的 `desktop/src/lib/generated/AgentChild.ts`

- [ ] **Step 1: 更新 `lead.rs`、`lead_actions.rs` 与 `model_rpc.rs` 的测试断言**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs` 的 `lead_create_thread_tool_parses_optional_role_and_rejects_invalid` 中：
   - 断言 `schema["properties"]["role"]["enum"] == json!(["explore", "plan", "coding", "review", "chore"])`。
   - 增加对 `" Chore "` → `Some(SubagentRole::Chore)` 的校验。
   - 断言非法 role 报错包含 `"explore, plan, coding, review, chore"`。
2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs` 的单元测试中新增用例，验证 `resolve_lead_thread_model` 对 `Some(SubagentRole::Chore)` 命中配置时切到对应模型（`reasoning_effort = None`, `preserve_thinking = true`），未配置时跳过 `subagent_model` 直接继承组长模型。
3. 在 `yi-agent-rs/crates/yi-agent-app-server/src/model_rpc.rs` 的测试中补充：
   - `model/setSubagentRole` 设置并清除 `"chore"`；
   - `model/delete` 删除被 `"chore"` 引用的模型时自动清理 `subagent_role_models.chore`；
   - 非法 role 错误包含 `"chore"`。

- [ ] **Step 2: 运行定向测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(lead_create_thread_tool_parses_optional_role_and_rejects_invalid) | test(set_subagent_role)'`
Expected: FAIL（`lead.rs` 与 `model_rpc.rs` 仍硬编码 4 个角色）

- [ ] **Step 3: 实现 `lead.rs`、`model_rpc.rs`、`protocol.rs` 改动并重新导出 TS bindings**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs` 添加私有辅助函数（与 `yi-agent-subagent` 同风格）：
   ```rust
   fn subagent_role_names() -> String {
       yi_agent_core::subagent::task::SubagentRole::ALL
           .iter()
           .map(|r| r.as_str())
           .collect::<Vec<_>>()
           .join(", ")
   }

   fn subagent_role_enum() -> Value {
       let values: Vec<&'static str> = yi_agent_core::subagent::task::SubagentRole::ALL
           .iter()
           .map(|r| r.as_str())
           .collect();
       Value::from(values)
   }
   ```
   - `LeadCreateThreadTool::description()` 更新为包含 `explore / plan / coding / review / chore`。
   - `LeadCreateThreadTool::schema()` 中 `"enum": subagent_role_enum()`，`"description"` 更新为：
     ```text
     Optional specialization that selects the configured model for this conversation from subagent role settings: 'explore' (codebase search and research), 'plan' (architecture and planning), 'coding' (implementation), 'review' (code review and verification), 'chore' (routine maintenance, cleanup, and mechanical tasks). Omit (or if that role is not configured) to inherit the lead's current model.
     ```
   - `LeadCreateThreadTool::call()` 中非法 role 错误改为 `format!("role must be one of: {}", subagent_role_names())`。
2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/model_rpc.rs` 的 `set_subagent_role` 中：
   - 更新注释“四个角色”为“合法角色”。
   - 将错误文案改为由 `SubagentRole::ALL` 动态拼接：
     ```rust
     let allowed = SubagentRole::ALL
         .iter()
         .map(|r| r.as_str())
         .collect::<Vec<_>>()
         .join(", ");
     RpcError::invalid_params(format!(
         "unknown subagent role: {raw} (expected one of {allowed})"
     ))
     ```
3. 在 `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` 更新 `AgentChild.subagent_role` 注释补充 `` `chore` ``。
4. 重新导出 TS bindings 并校验：
   Run: `cd yi-agent-rs && just bindings-check`（该命令通过 `ts-rs` 的 `export_bindings` 测试自动重新生成 `desktop/src/lib/generated/` 并校验）

- [ ] **Step 4: 运行 `yi-agent-app-server` 测试**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/ desktop/src/lib/generated/AgentChild.ts
git commit -m "feat(app-server): support chore role in lead_create_thread and model RPC"
```

---

### Task 4: 更新 TUI `/model` 选择器注释与测试

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs:1116`, `1321`, `3594`, `3615`, `3685`, `3801`, `17788-17808`

**Interfaces:**
- Consumes: `yi_agent_core::subagent::SubagentRole::ALL`（含 `Chore`）
- Produces: TUI `/model` 角色子面板列出 5 个角色（含 `Chore`）并支持设置/清除

- [ ] **Step 1: 更新 `yi-agent/src/tui/app.rs` 角色列表测试**

将 `subagent_roles_panel_lists_four_roles_with_current_binding` 更新为断言 5 个角色（可重命名为 `subagent_roles_panel_lists_all_roles_with_current_binding`）：

```rust
            assert_eq!(
                roles,
                vec![
                    (SubagentRole::Explore, Some("C".to_string())),
                    (SubagentRole::Plan, Some("B".to_string())),
                    (SubagentRole::Coding, None),
                    (SubagentRole::Review, None),
                    (SubagentRole::Chore, None),
                ]
            );
```

同时更新 `app.rs` 中过时的“4 个角色 / 4 角色”注释为“各角色 / 角色列表”。

- [ ] **Step 2: 运行 TUI 测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(subagent_roles)'`
Expected: PASS

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app.rs
git commit -m "test(tui): cover chore role in /model subagent roles picker"
```

---

### Task 5: 更新桌面端/移动端前端类型、元数据与 UI 测试

**Files:**
- Modify: `desktop/src/lib/models.ts:108-135`
- Modify: `desktop/src/lib/subagents.ts:26-55`
- Modify: `desktop/src/components/TraceTimeline.tsx:49`
- Modify: `desktop/src/lib/models.test.ts:141-160`
- Modify: `desktop/src/lib/subagents.test.ts`（角色标签测试处）
- Modify: `desktop/src/components/SettingsModelsTab.test.tsx:695-775`
- Modify: `desktop/src/components/SettingsModelList.test.tsx:160-210`

**Interfaces:**
- Consumes: RPC `model/list` 与 `model/setSubagentRole`（支持 `role: "chore"`）、`AgentChild.subagentRole`
- Produces:
  - `SubagentRole = "explore" | "plan" | "coding" | "review" | "chore"`
  - `SUBAGENT_ROLES` 与 `SUBAGENT_ROLE_META`（末尾包含 `chore` / `Chore` / `日常运维、清理与机械性整理`）
  - `ROLE_LABELS` 包含 `["chore", "Chore"]`

- [ ] **Step 1: 在前端测试中补充 `chore` 角色断言**

1. `desktop/src/lib/models.test.ts`：补充 `setSubagentRoleModel(rpc, "chore", "B")` 与 `setSubagentRoleModel(rpc, "chore", null)` 断言。
2. `desktop/src/lib/subagents.test.ts`：补充 `expect(formatSubagentRoleLabel("chore")).toBe("Chore")`。
3. `desktop/src/components/SettingsModelsTab.test.tsx`：
   - 展开角色区块后新增断言：
     ```ts
     const chore = screen.getByLabelText("Chore") as HTMLSelectElement;
     expect(chore.value).toBe("");
     expect(chore.id).toBe("models-role-chore-select");
     expect(screen.getByText("日常运维、清理与机械性整理")).toBeTruthy();
     ```
   - 补充选择并保存 `chore` 覆写及清除的测试断言。
4. `desktop/src/components/SettingsModelList.test.tsx`：
   - 在“all role badges on one model”用例中加入 `chore: "all"`，断言 `Explore` / `Plan` / `Coding` / `Review` / `Chore` 顺序展示。

- [ ] **Step 2: 运行前端测试确认失败**

Run: `cd desktop && npm test -- src/lib/models.test.ts src/lib/subagents.test.ts src/components/SettingsModelsTab.test.tsx src/components/SettingsModelList.test.tsx`
Expected: FAIL（`Chore` 尚未加入 `SUBAGENT_ROLES` / `SUBAGENT_ROLE_META`）

- [ ] **Step 3: 更新前端类型与元数据**

1. `desktop/src/lib/models.ts`：
   ```ts
   export type SubagentRole = "explore" | "plan" | "coding" | "review" | "chore";

   export const SUBAGENT_ROLES: readonly SubagentRole[] = [
     "explore",
     "plan",
     "coding",
     "review",
     "chore",
   ];

   export const SUBAGENT_ROLE_META: ReadonlyArray<{
     role: SubagentRole;
     label: string;
     description: string;
   }> = [
     { role: "explore", label: "Explore", description: "代码搜索、调研与信息收集" },
     { role: "plan", label: "Plan", description: "方案设计、拆解与架构权衡" },
     { role: "coding", label: "Coding", description: "代码编写、修改与调试实现" },
     { role: "review", label: "Review", description: "代码审校、风险检查与验收" },
     { role: "chore", label: "Chore", description: "日常运维、清理与机械性整理" },
   ];
   ```
2. `desktop/src/lib/subagents.ts`：
   - 更新注释并向 `ROLE_LABELS` 新增 `["chore", "Chore"]`。
3. `desktop/src/components/TraceTimeline.tsx`：
   - 更新第 49 行注释补充 `` `chore` ``。

- [ ] **Step 4: 运行全量前端测试**

Run: `cd desktop && npm test`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/models.ts desktop/src/lib/subagents.ts desktop/src/components/TraceTimeline.tsx desktop/src/lib/models.test.ts desktop/src/lib/subagents.test.ts desktop/src/components/SettingsModelsTab.test.tsx desktop/src/components/SettingsModelList.test.tsx
git commit -m "feat(desktop): add Chore role to model settings and subagent labels"
```

---

### Task 6: 全量门禁验证与项目进度文档同步

**Files:**
- Modify: `docs/project-management/yi-agent-core.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`（若条目总数有变动则同步计数）

- [ ] **Step 1: 更新项目进度文档**

在 `docs/project-management/` 对应模块记录 `SubagentRole::Chore`（杂活）角色支持及其代码位置与验证命令。

- [ ] **Step 2: 执行格式检查与全量 CI / 前端测试**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Run: `cd desktop && npm test`
Expected: 全部绿灯（exit 0）

- [ ] **Step 3: Commit 并按 worktree 规范合并回 `main`**

```bash
git add docs/project-management/
git commit -m "docs: record Chore subagent role in project-management"
```
合并到 `main` 后按仓库规范在合并结果上复跑一次 `just ci` 与 `npm test`，确认通过后清理分支与 worktree。
