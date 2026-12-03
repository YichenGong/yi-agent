# Lead 创建会话继承权限与模型并支持按角色路由模型 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 `lead_create_thread` 新建的普通会话默认严格继承组长当前生效的权限模式（`Normal` / `Yolo`）与模型配置（含同模型下的 `reasoning_effort` 与 `preserve_thinking`），并支持可选 `role` 参数复用 `models.json` 的 `subagent_role_models` 路由模型。

**Architecture:** 全部改动收敛在 `yi-agent-app-server`：在 `src/lead.rs` 扩展 `LeadActionKind::CreateThread` 与 `LeadCreateThreadTool` 接收并校验强类型 `SubagentRole`；在主循环 `src/server/transport/mod.rs` 将 `req.from_lead_thread_id` 透传进 `LeadActionCtx`；在 `src/server/driver/lead_actions.rs` 读取组长当前权限与模型配置，通过纯函数解析目标模型（`subagent_role_models[role]` 有效条目 → 继承组长模型，不经 `subagent_model`），并通过既有 thread-local 装配通道与 `start_thread_core` 完成创建与落盘。

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-core`, `yi-agent-runtime`), `tokio`, `serde_json`, `cargo nextest`

## Global Constraints

- **严格继承权限，不暴露权限参数**：`lead_create_thread` 不提供 `permission_mode` 参数；新会话严格快照继承组长当前生效的 `ThreadMode`（优先读内存 `threads[from_lead_thread_id].yolo.is_enabled()`，不在内存时回退盘上 `meta.permission_mode`，均不可得回退 `Normal`）。
- **复用 `SubagentRole` 映射，不信任自由模型名**：`role` 枚举仅允许 `explore` / `plan` / `coding` / `review`（大小写不敏感 trim 解析），非法值在工具 `call()` 侧直接拒绝，不投递主循环。
- **未配置或悬空 `role` 直接回落组长模型（跳过 `subagent_model`）**：只有当 `catalog.subagent_role_models.get(&role)` 命中且该条目名存在于 `catalog.models` 时才使用角色模型；否则一律回落继承组长模型。
- **换模型不串用推理档位**：走继承路径时一并继承组长的 `reasoning_effort` 与 `preserve_thinking`；通过 `role` 命中新模型条目时，`reasoning_effort = None` 且 `preserve_thinking = true`。
- **提交与验证门禁**：实现完毕后须在 `yi-agent-rs/` 下跑 `cargo fmt --all`、`just ci` 全绿，并同步更新 `docs/project-management/` 对应模块与索引计数。

---

### Task 1: `LeadActionKind::CreateThread` 与 `LeadCreateThreadTool` 支持 `role` 参数

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs:144-160`, `491-562`, `860-1031`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs:100-120`（先在解构分支里忽略 `_role`，保持编译通过，留待 Task 2 实现）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`（为既有构造 `LeadActionKind::CreateThread` 的测试补 `role: None`）

**Interfaces:**
- Consumes: `yi_agent_core::subagent::task::SubagentRole`（`SubagentRole::parse(&str) -> Option<SubagentRole>`）
- Produces:
  - `LeadActionKind::CreateThread { title: Option<String>, initial_message: Option<String>, role: Option<yi_agent_core::subagent::task::SubagentRole> }`
  - `LeadCreateThreadTool` schema 含可选 `role` 枚举与合法性校验

- [x] **Step 1: 在 `src/lead.rs` 编写工具解析失败测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs` 的 `#[cfg(test)] mod tests` 末尾新增测试：

```rust
    #[tokio::test]
    async fn lead_create_thread_tool_parses_optional_role_and_rejects_invalid() {
        use yi_agent_core::subagent::task::SubagentRole;

        let inbox = LeadActionInbox::new();
        let mut rx = inbox.take_receiver().expect("receiver");
        let tool = LeadCreateThreadTool::new(inbox.clone(), "proj-A".into(), "lead-1".into());

        let schema = tool.schema();
        assert_eq!(
            schema["properties"]["role"]["enum"],
            json!(["explore", "plan", "coding", "review"])
        );

        // 1. 缺省 role -> None；合法 role（含大小写与空白）-> Some(Coding)
        let server = tokio::spawn(async move {
            let req1 = rx.recv().await.expect("req1");
            match req1.kind {
                LeadActionKind::CreateThread { role, .. } => assert_eq!(role, None),
                other => panic!("expected CreateThread, got {other:?}"),
            }
            let _ = req1.reply.send(Ok("ok1".into()));

            let req2 = rx.recv().await.expect("req2");
            match req2.kind {
                LeadActionKind::CreateThread { role, .. } => {
                    assert_eq!(role, Some(SubagentRole::Coding))
                }
                other => panic!("expected CreateThread, got {other:?}"),
            }
            let _ = req2.reply.send(Ok("ok2".into()));

            // 确认非法调用不会投递任何消息
            assert!(rx.try_recv().is_err(), "invalid role must not enqueue");
        });

        let r1 = tool.call(json!({"title": "t1"})).await;
        assert!(!r1.is_error, "missing role must succeed: {r1:?}");

        let r2 = tool.call(json!({"title": "t2", "role": " Coding "})).await;
        assert!(!r2.is_error, "valid role must succeed: {r2:?}");

        // 2. 非法字符串与非字符串均直接报错，不投递
        for bad in [json!({"role": "fast"}), json!({"role": 123}), json!({"role": ""})] {
            let err = tool.call(bad).await;
            assert!(err.is_error, "invalid role must error: {err:?}");
            assert!(
                err.content.contains("explore, plan, coding, review"),
                "unexpected error text: {}",
                err.content
            );
        }

        server.await.expect("fake main loop must not panic");
    }
```

- [x] **Step 2: 运行单测确认编译失败 / 测试失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(lead_create_thread_tool_parses_optional_role_and_rejects_invalid)'`
Expected: FAIL（`LeadActionKind::CreateThread` 无 `role` 字段）

- [x] **Step 3: 更新 `LeadActionKind::CreateThread` 与 `LeadCreateThreadTool`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs` 中：

1. `LeadActionKind::CreateThread` 增加字段：
```rust
    CreateThread {
        title: Option<String>,
        initial_message: Option<String>,
        role: Option<yi_agent_core::subagent::task::SubagentRole>,
    },
```

2. 更新 `CreateThreadArgs` 与 `LeadCreateThreadTool`：
```rust
#[derive(Debug, Deserialize)]
struct CreateThreadArgs {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    initial_message: Option<String>,
    #[serde(default)]
    role: Option<Value>,
}
```
在 `description(&self)` 中补充：
```rust
"在本项目里新建一个普通会话来承接一项具体工作。新会话默认继承组长的权限模式与模型；可选传 role（explore / plan / coding / review）按用户配置的角色模型路由，未配置时回落继承组长模型。可给出标题与首条消息；首条消息以「[来自项目组长]」前缀投递并立刻开跑，不会等待它完成。"
```
在 `schema(&self)` 的 `properties` 中新增：
```rust
                "role": {
                    "type": "string",
                    "enum": ["explore", "plan", "coding", "review"],
                    "description": "Optional specialization that selects the configured model for this conversation from subagent role settings: 'explore' (codebase search and research), 'plan' (architecture and planning), 'coding' (implementation), 'review' (code review and verification). Omit (or if that role is not configured) to inherit the lead's current model."
                }
```
在 `call(&self, args: Value)` 中解析 `role`：
```rust
        let role = match parsed.role {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => match yi_agent_core::subagent::task::SubagentRole::parse(&raw) {
                Some(r) => Some(r),
                None => {
                    return ToolResult::error(
                        "role must be one of: explore, plan, coding, review",
                    );
                }
            },
            Some(_) => {
                return ToolResult::error(
                    "role must be one of: explore, plan, coding, review",
                );
            }
        };
```
并将 `role` 传入 `LeadActionKind::CreateThread { title, initial_message, role }`。

3. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs` 的 `dispatch` 匹配臂补上 `role: _`（Task 2 再消费），并在 `src/server/tests/lead.rs` 所有构造 `LeadActionKind::CreateThread` 的位置补上 `role: None`。

- [x] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(lead_create_thread_tool_parses_optional_role_and_rejects_invalid)'`
Expected: PASS

- [x] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/lead.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs
git commit -m "feat(app-server): add optional role argument to lead_create_thread tool"
```

---

### Task 2: 主循环透传 `from_lead_thread_id` 并实现权限/模型继承与角色路由解析

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs:1010-1043`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs:51-218`, `485-504`

**Interfaces:**
- Consumes:
  - `LeadActionRequest.from_lead_thread_id`
  - `LeadActionKind::CreateThread { title, initial_message, role }`
  - `yi_agent_runtime::models::{ModelCatalog, load_catalog_from}`
  - `crate::server::{with_session_extra_roots, with_session_is_lead, with_session_model_ref, with_session_preserve_thinking, with_session_reasoning_effort}`
- Produces:
  - `LeadActionCtx.from_lead_thread_id: String`
  - 纯函数 `resolve_lead_thread_model(catalog: &ModelCatalog, lead_meta: Option<&ThreadMeta>, role: Option<SubagentRole>) -> ResolvedLeadThreadModel`
  - `LeadActionCtx::create_thread` 按组长权限与解析出的模型装配、落盘，并在回执 JSON 中补充 `permission_mode`、`model`、`model_ref`

- [x] **Step 1: 在 `src/server/driver/lead_actions.rs` 编写模型解析纯函数单元测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs` 末尾新增 `#[cfg(test)] mod tests`：

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use yi_agent_core::subagent::task::SubagentRole;
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry};

    fn entry(name: &str, model: &str) -> ModelEntry {
        ModelEntry {
            name: name.to_string(),
            provider: "openai".to_string(),
            model: model.to_string(),
            api_url: "https://example.invalid/v1".to_string(),
            api_key: Some("k".to_string()),
            api_key_env: None,
            context_window: None,
            reasoning_effort: None,
            reasoning_efforts: Vec::new(),
            capabilities: None,
        }
    }

    fn lead_meta(model_ref: Option<&str>, effort: Option<&str>, preserve: bool) -> crate::thread_store::ThreadMeta {
        crate::thread_store::ThreadMeta {
            thread_id: "thread-lead-1".to_string(),
            cwd: "/tmp/proj".to_string(),
            model: "lead-model".to_string(),
            created_at: 1,
            updated_at: 1,
            title: Some("proj 组长".to_string()),
            permission_mode: crate::thread_store::ThreadMode::Yolo,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: model_ref.map(str::to_string),
            reasoning_effort: effort.map(str::to_string),
            tag: None,
            avatar: None,
            preserve_thinking: preserve,
            extra_roots: Vec::new(),
            role: Some(crate::thread_store::LEAD_ROLE.to_string()),
            content_epoch: 0,
            last_item_id: None,
            anchor_sha: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        }
    }

    #[test]
    fn resolve_lead_thread_model_inherits_lead_when_role_omitted() {
        let catalog = ModelCatalog::default();
        let meta = lead_meta(Some("LeadPro"), Some("high"), false);
        let got = resolve_lead_thread_model(&catalog, Some(&meta), None);
        assert_eq!(got.model_ref.as_deref(), Some("LeadPro"));
        assert_eq!(got.reasoning_effort.as_deref(), Some("high"));
        assert!(!got.preserve_thinking);
    }

    #[test]
    fn resolve_lead_thread_model_uses_configured_role_and_resets_reasoning_overrides() {
        let catalog = ModelCatalog {
            models: vec![entry("LeadPro", "m-lead"), entry("CoderFast", "m-code")],
            default_model: Some("LeadPro".into()),
            subagent_model: Some("LeadPro".into()),
            subagent_role_models: BTreeMap::from([(SubagentRole::Coding, "CoderFast".into())]),
        };
        let meta = lead_meta(Some("LeadPro"), Some("high"), false);
        let got = resolve_lead_thread_model(&catalog, Some(&meta), Some(SubagentRole::Coding));
        assert_eq!(got.model_ref.as_deref(), Some("CoderFast"));
        assert_eq!(got.reasoning_effort, None);
        assert!(got.preserve_thinking);
    }

    #[test]
    fn resolve_lead_thread_model_falls_back_to_lead_skipping_subagent_model() {
        let catalog = ModelCatalog {
            models: vec![
                entry("LeadPro", "m-lead"),
                entry("CheapSub", "m-cheap"),
            ],
            default_model: Some("LeadPro".into()),
            subagent_model: Some("CheapSub".into()),
            subagent_role_models: BTreeMap::from([
                // 悬空条目：不在 catalog.models 中
                (SubagentRole::Review, "DeletedModel".into()),
            ]),
        };
        let meta = lead_meta(Some("LeadPro"), Some("medium"), false);

        // 未配置的 role（Explore）不落入 subagent_model，直接回落组长模型
        let unconfigured = resolve_lead_thread_model(&catalog, Some(&meta), Some(SubagentRole::Explore));
        assert_eq!(unconfigured.model_ref.as_deref(), Some("LeadPro"));
        assert_eq!(unconfigured.reasoning_effort.as_deref(), Some("medium"));
        assert!(!unconfigured.preserve_thinking);

        // 悬空条目（Review）同样回落组长模型
        let dangling = resolve_lead_thread_model(&catalog, Some(&meta), Some(SubagentRole::Review));
        assert_eq!(dangling.model_ref.as_deref(), Some("LeadPro"));
        assert_eq!(dangling.reasoning_effort.as_deref(), Some("medium"));
        assert!(!dangling.preserve_thinking);
    }

    #[test]
    fn resolve_lead_thread_model_defaults_when_lead_meta_missing() {
        let catalog = ModelCatalog::default();
        let got = resolve_lead_thread_model(&catalog, None, None);
        assert_eq!(got.model_ref, None);
        assert_eq!(got.reasoning_effort, None);
        assert!(got.preserve_thinking);
    }
}
```

- [x] **Step 2: 运行单测确认编译失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(resolve_lead_thread_model)'`
Expected: FAIL（`resolve_lead_thread_model` 未定义）

- [x] **Step 3: 实现 `from_lead_thread_id` 透传、`resolve_lead_thread_model` 与 `create_thread` 装配**

1. `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`：
   在构造 `LeadActionCtx` 处增加：
   ```rust
   from_lead_thread_id: req.from_lead_thread_id.clone(),
   ```

2. `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs`：
   - 在 `LeadActionCtx` 增加字段：
     ```rust
     pub(crate) from_lead_thread_id: String,
     ```
   - 新增辅助类型与纯函数：
     ```rust
     #[derive(Debug, Clone, PartialEq, Eq)]
     struct ResolvedLeadThreadModel {
         model_ref: Option<String>,
         reasoning_effort: Option<String>,
         preserve_thinking: bool,
     }

     fn resolve_lead_thread_model(
         catalog: &yi_agent_runtime::models::ModelCatalog,
         lead_meta: Option<&crate::thread_store::ThreadMeta>,
         role: Option<yi_agent_core::subagent::task::SubagentRole>,
     ) -> ResolvedLeadThreadModel {
         if let Some(entry_name) = role
             .and_then(|r| catalog.subagent_role_models.get(&r))
             .filter(|name| catalog.models.iter().any(|m| m.name == name.as_str()))
         {
             return ResolvedLeadThreadModel {
                 model_ref: Some(entry_name.clone()),
                 reasoning_effort: None,
                 preserve_thinking: true,
             };
         }
         ResolvedLeadThreadModel {
             model_ref: lead_meta.and_then(|m| m.model_ref.clone()),
             reasoning_effort: lead_meta.and_then(|m| m.reasoning_effort.clone()),
             preserve_thinking: lead_meta.map(|m| m.preserve_thinking).unwrap_or(true),
         }
     }
     ```
   - 在 `dispatch` 中把 `role` 传给 `self.create_thread(title, initial_message, role).await`。
   - 在 `create_thread` 中：
     1. 从 `store = crate::thread_store::ThreadStore::new(Path::new(&cwd))` 读取 `lead_meta = store.load(&self.from_lead_thread_id).ok().flatten().map(|loaded| loaded.meta)`。
     2. 解析权限模式：
        ```rust
        let mode = self
            .threads
            .get(&self.from_lead_thread_id)
            .map(|s| {
                if s.yolo.is_enabled() {
                    crate::thread_store::ThreadMode::Yolo
                } else {
                    crate::thread_store::ThreadMode::Normal
                }
            })
            .or_else(|| lead_meta.as_ref().map(|m| m.permission_mode))
            .unwrap_or(crate::thread_store::ThreadMode::Normal);
        ```
     3. 加载清单并解析模型：
        ```rust
        let catalog = yi_agent_runtime::models::load_catalog_from(self.models_path);
        let resolved = resolve_lead_thread_model(&catalog, lead_meta.as_ref(), role);
        ```
     4. 用 thread-local 装配 `built`：
        ```rust
        let built = crate::server::with_session_model_ref(resolved.model_ref.clone(), || {
            crate::server::with_session_extra_roots(extra_roots.clone(), || {
                crate::server::with_session_reasoning_effort(
                    resolved.reasoning_effort.clone(),
                    || {
                        crate::server::with_session_preserve_thinking(
                            resolved.preserve_thinking,
                            || {
                                crate::server::with_session_is_lead(false, || {
                                    (self.build_agent)(None, Path::new(&cwd), mode)
                                })
                            },
                        )
                    },
                )
            })
        })
        .map_err(|error| format!("创建会话失败：{error}"))?;
        ```
     5. 将 `mode`、`model.clone()`、`resolved.model_ref.clone()` 传给 `start_thread_core`。
     6. 在 `start_thread_core` 成功后，若 `resolved.reasoning_effort.is_some()` 或 `!resolved.preserve_thinking`，调用 `session.store.set_reasoning_effort(&thread_id, resolved.reasoning_effort.as_deref())` / `session.store.set_preserve_thinking(&thread_id, resolved.preserve_thinking)` 落盘（错误记 `tracing::warn!` 不阻断）。
     7. 返回 JSON 包含 `thread_id`、`title`、`permission_mode`、`model`、`model_ref`。

- [x] **Step 4: 运行单测验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(resolve_lead_thread_model)'`
Expected: PASS（4 个测试全绿）

- [x] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs
git commit -m "feat(app-server): inherit lead permission/model and support role routing in lead_create_thread"
```

---

### Task 3: 主循环端到端集成测试（权限继承、模型继承、角色路由与回落）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`

**Interfaces:**
- Consumes: `LeadActionKind::CreateThread { title, initial_message, role }`, `Harness`, `ThreadStore`, `production_factory`, `save_catalog_to`
- Produces: 覆盖权限继承（Normal / Yolo）、模型与推理参数继承、`role` 路由与回落（含跳过 `subagent_model`）的端到端测试

- [x] **Step 1: 在 `src/server/tests/lead.rs` 编写端到端集成测试**

新增辅助 `run_lead_action_from(h, project, from_lead_thread_id, kind)`（不破坏现有 `run_lead_action`），并添加以下 3 个端到端测试：

1. `lead_create_thread_inherits_lead_permission_mode_normal_and_yolo`：
   - 启动 `isolated_lead_harness()` 并 `initialize`；
   - 通过 `thread/lead` 拿到组长 `lead_id`，并用 `thread/resume` 激活组长进入内存；
   - 组长默认 `Normal` 时调用 `run_lead_action_from(..., &lead_id, CreateThread { ..., role: None })`，断言新会话 `meta.permission_mode == ThreadMode::Normal` 且回执 `payload["permission_mode"] == "normal"`；
   - 通过 RPC `thread/setPermissionMode`（或 `thread/permissionMode/set`，以 `src/rpc/thread/settings/model.rs` 实际方法名为准）把组长切到 `yolo`，再次调用 `run_lead_action_from`，断言新会话 `meta.permission_mode == ThreadMode::Yolo` 且回执 `payload["permission_mode"] == "yolo"`；同时验证此前创建的旧会话仍保持 `Normal`（快照语义）。

2. `lead_create_thread_inherits_lead_model_and_reasoning_settings`：
   - 准备隔离的 `models.json`，写入条目 `LeadModel`（`model: "m-lead"`）与 `DefaultModel`（`model: "m-default"`，设为 `default_model`），并用 `production_factory`（搭配 `CatalogWatcher`）启动带 `lead_gate = true` 的 `Harness`（参考 `src/server/tests/model_settings.rs` 2123-2141 行的写法，确保 `RuntimeAttachments.models_path` 指向同一份 `models.json`）；
   - 确保组长存在，设置组长 meta 的 `model_ref = Some("LeadModel")`、`reasoning_effort = Some("high")`、`preserve_thinking = false`；
   - 调 `run_lead_action_from`（`role: None`），断言新建会话的 `meta.model_ref.as_deref() == Some("LeadModel")`、`meta.model == "m-lead"`、`meta.reasoning_effort.as_deref() == Some("high")`、`meta.preserve_thinking == false`，且回执 JSON 的 `model` 与 `model_ref` 匹配。

3. `lead_create_thread_routes_by_role_and_falls_back_to_lead_skipping_subagent_model`：
   - 同上使用真实 `production_factory` + 隔离 `models.json`，配置：
     - `default_model = "DefaultModel"`
     - `subagent_model = "CheapSub"`（`model: "m-cheap"`）
     - `subagent_role_models = { coding: "CoderModel" }`（`model: "m-coder"`）
     - 组长 meta 设置 `model_ref = Some("LeadModel")`（`model: "m-lead"`）、`reasoning_effort = Some("high")`、`preserve_thinking = false`；
   - 传 `role: Some(SubagentRole::Coding)`：断言新会话 `meta.model_ref.as_deref() == Some("CoderModel")`、`meta.model == "m-coder"`、`meta.reasoning_effort == None`、`meta.preserve_thinking == true`；
   - 传 `role: Some(SubagentRole::Explore)`（未配置）：断言新会话回落继承组长，`meta.model_ref.as_deref() == Some("LeadModel")`、`meta.model == "m-lead"`、`meta.reasoning_effort.as_deref() == Some("high")`、`meta.preserve_thinking == false`（不落入 `CheapSub`）。

- [x] **Step 2: 运行新增集成测试与既有 `lead` 全套测试**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(lead_create_thread)'`
Expected: PASS（既有与新增测试全绿）

- [x] **Step 3: 同步更新项目进度文档与最终全量门禁验证**

1. 在 `docs/project-management/` 下找到记录组长编排能力的模块文件，登记本次 `lead_create_thread` 权限/模型继承与角色路由能力及代码位置，并更新 `docs/project-management/README.md` 对应计数（如新增条目）。
2. 运行格式化与完整 CI 门禁：
   Run: `cd yi-agent-rs && cargo fmt --all && just ci`
   Expected: 全绿（exit 0）

- [x] **Step 4: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs docs/project-management/
git commit -m "test(app-server): cover lead_create_thread permission/model inheritance and role routing"
```
