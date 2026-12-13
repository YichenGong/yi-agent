# `yi-agent-app-server` 双层 RPC 收口与 `AppState` 响应/权限辅助 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 消除 `yi-agent-app-server` 顶层 8 个 `src/*_rpc.rs` 与 `src/rpc/*.rs` 的双层结构、将 `settings/*` 独立为 `Domain::Settings`，并在 `AppState` 上引入 4 个轻量辅助方法全面收口 `src/rpc/` 的响应与权限检查样板。

**Architecture:** 保留 Wave-2 确立的 `serve()` 局部宏 `app_state!` + `dispatch_domain!` 与 `handle(&mut AppState<'_>, &RequestEnvelope, RequestId) -> anyhow::Result<Flow>` 统一签名不变。在 `AppState` 新增 `&self` 辅助方法 `ok` / `err` / `respond` / `require_scope`，将 5 个中小顶层域直接合并进对应 `src/rpc/<domain>.rs`、`settings_rpc.rs` 独立为 `src/rpc/settings.rs`、`model_rpc.rs` 与 `kanban_rpc.rs` 收编为 `src/rpc/{model,kanban}/{mod.rs, ops.rs}`，最后统一收口其余域样板并补齐路由回归守卫。

**Tech Stack:** Rust (`yi-agent-app-server` crate), Tokio, Serde JSON, `cargo nextest` (`just` test tiers & `just ci`).

## Global Constraints

- **零行为与协议变化**：所有 JSON-RPC 方法名、参数/响应 JSON 形状、错误码、`ts-rs` 绑定（`just bindings-check` 零 diff）、`lib.rs` 对外 `pub mod kanban_ops` 路径与 `Flow::Unknown` 兜底 `method_not_found` 语义 100% 保持不变。
- **遵守 Wave-2 布局硬约束**：`app_state!` + `dispatch_domain!` 局部宏必须留在 `src/server/transport/mod.rs` 的 `serve()` 内（`app_state!` 在前）；`src/server.rs` 保持 file+dir 布局；`ADMIN_METHODS` 拦截逻辑位置不变；`src/rpc/thread/mod.rs` 的 `owns_coverage` 基线测试不变。
- **禁止 `use super::*`**：所有移动或新建文件均使用显式 `crate::server::X` / `crate::rpc::X` 导入。
- **不强行抽象异步延迟回包**：`src/rpc/side.rs` 中 4 处 `side_tasks.spawn(...)` 捕获 `hub.clone()` / `client.clone()` 延迟回包，保持原 `write_response` 调用不变。
- **保持副作用时序**：凡原先“先回包再广播/spawn”的 handler，必须保持 `state.ok(id, value).await?` 在广播/spawn 之前执行。
- **所有命令的 crate 根**：`yi-agent-rs/` 下执行 `just` / `cargo` 命令；每次提交前确保 `cargo fmt --all`；最终收尾在 `yi-agent-rs/` 下跑 `just ci` 全绿。

---

### Task 1: 在 `AppState` 上新增 `ok` / `err` / `respond` / `require_scope` 辅助方法并补单测

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`

**Interfaces:**
- Consumes: `crate::server::{ok_response, err_response, write_response}`, `crate::protocol::{RequestId, RpcError, Scope}`
- Produces:
  - `AppState::ok(&self, id: RequestId, value: serde_json::Value) -> anyhow::Result<()>`
  - `AppState::err(&self, id: RequestId, error: RpcError) -> anyhow::Result<()>`
  - `AppState::respond(&self, id: RequestId, result: Result<serde_json::Value, RpcError>) -> anyhow::Result<()>`
  - `AppState::require_scope(&self, id: &RequestId, required: Scope) -> anyhow::Result<bool>`

- [ ] **Step 1: 在 `src/rpc/mod.rs` 中添加 `impl AppState<'_>` 的 4 个辅助方法与注释修正**

1. 在 `src/rpc/mod.rs` 顶部导入补充 `RequestId, RpcError`：
   ```rust
   use crate::protocol::{RequestId, RpcError, Scope};
   ```
2. 将 `src/rpc/mod.rs:276` 处过期的 `32 个字段` 注释更新为 `43 个字段`。
3. 在 `AppState` 结构体定义末尾（约 line 455 之后）新增 `impl AppState<'_>`：

```rust
impl AppState<'_> {
    /// 向当前客户端写入一条成功 JSON-RPC 响应。
    pub(crate) async fn ok(&self, id: RequestId, value: serde_json::Value) -> anyhow::Result<()> {
        crate::server::write_response(
            self.hub,
            self.client,
            crate::server::ok_response(id, value),
        )
        .await
    }

    /// 向当前客户端写入一条错误 JSON-RPC 响应。
    pub(crate) async fn err(&self, id: RequestId, error: RpcError) -> anyhow::Result<()> {
        crate::server::write_response(
            self.hub,
            self.client,
            crate::server::err_response(id, error),
        )
        .await
    }

    /// 将 `Result<Value, RpcError>` 直接写为 JSON-RPC 成功或错误响应。
    pub(crate) async fn respond(
        &self,
        id: RequestId,
        result: Result<serde_json::Value, RpcError>,
    ) -> anyhow::Result<()> {
        match result {
            Ok(value) => self.ok(id, value).await,
            Err(error) => self.err(id, error).await,
        }
    }

    /// 检查当前客户端是否具备 `required` 权限。
    ///
    /// 权限满足时返回 `Ok(true)`（不消费 `id`）；权限不足时立即向客户端写入
    /// `RpcError::insufficient_scope(required)` 并返回 `Ok(false)`。
    pub(crate) async fn require_scope(
        &self,
        id: &RequestId,
        required: Scope,
    ) -> anyhow::Result<bool> {
        if self.client_scope < required {
            self.err(id.clone(), RpcError::insufficient_scope(required))
                .await?;
            return Ok(false);
        }
        Ok(true)
    }
}
```

- [ ] **Step 2: 跑快速类型检查与现有单元测试确认编译无警告**

Run:
```bash
cd yi-agent-rs && cargo check --all-targets --all-features -p yi-agent-app-server
```
Expected: 编译通过，0 error（若因尚未调用出现 `dead_code` 警告，在 Task 2 首次使用后会立即消除；暂勿添加 `#[allow(dead_code)]`）。

- [ ] **Step 3: 提交 Task 1**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs
git commit -m "refactor(app-server): add response and scope helpers on AppState"
```

---

### Task 2: 收编 5 个中小顶层域（`flags` / `skill` / `websearch` / `onboarding` / `mcp`）入 `src/rpc/`

**Files:**
- Delete:
  - `yi-agent-rs/crates/yi-agent-app-server/src/flags_rpc.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/skill_rpc.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/websearch_rpc.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/onboarding_rpc.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/mcp_rpc.rs`
- Modify:
  - `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`（移除上述 5 条 `pub mod *_rpc;` 声明）
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/skill.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/websearch.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/onboarding.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mcp.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs:250`（`crate::onboarding_rpc::missing_name` → `crate::rpc::onboarding::missing_name`）

**Interfaces:**
- Consumes: `AppState::{ok, err, respond, require_scope}` (Task 1)
- Produces:
  - `crate::rpc::onboarding::missing_name` (`pub(crate)`)
  - 5 个自包含的单文件域模块，无外部 `*_rpc` 依赖

- [ ] **Step 1: 合并 `flags_rpc.rs` → `src/rpc/flags.rs`**

1. 将 `src/flags_rpc.rs` 的生产代码与 `#[cfg(test)] mod tests` 合入 `src/rpc/flags.rs`（注意不要与 `rpc/flags.rs` 已有的 `#[cfg(test)] mod tests` 命名冲突，将两组测试合并进同一个 `mod tests`）。
2. `handle_flags_request` 改为私有函数；在 `handle()` 中改为：
   ```rust
   match req.method.as_str() {
       "flags/list" | "build/info" => {
           state
               .respond(id, handle_flags_request(req.method.as_str(), &req.params))
               .await?;
       }
       "flags/set" => {
           if !state.require_scope(&id, Scope::Control).await? {
               return Ok(Flow::Continue);
           }
           state
               .respond(id, handle_flags_request(req.method.as_str(), &req.params))
               .await?;
       }
       _ => return Ok(Flow::Unknown),
   }
   ```
3. 删除 `src/flags_rpc.rs` 及 `src/lib.rs` 中 `pub mod flags_rpc;`；移除 `rpc/flags.rs` 中不再使用的 `err_response`/`ok_response`/`write_response` 导入。

- [ ] **Step 2: 合并 `skill_rpc.rs` → `src/rpc/skill.rs`**

1. 将 `src/skill_rpc.rs` 的全部生产代码与测试合入 `src/rpc/skill.rs`；`handle_skill_request` 改为私有函数。
2. `handle()` 改为：
   ```rust
   match req.method.as_str() {
       "skill/list" | "skill/read" => {
           let result = handle_skill_request(
               state.theme_handle.workdir(),
               state.skills_home,
               req.method.as_str(),
               &req.params,
           );
           state.respond(id, result).await?;
       }
       _ => return Ok(Flow::Unknown),
   }
   ```
3. 删除 `src/skill_rpc.rs` 及 `src/lib.rs` 中 `pub mod skill_rpc;`；清理无用导入。

- [ ] **Step 3: 合并 `websearch_rpc.rs` → `src/rpc/websearch.rs`**

1. 将 `src/websearch_rpc.rs` 的全部生产代码与测试合入 `src/rpc/websearch.rs`；`handle_websearch_request` 改为私有函数。
2. `handle()` 改为：
   ```rust
   match req.method.as_str() {
       "websearch/get" => {}
       "websearch/set" | "websearch/test" => {
           if !state.require_scope(&id, Scope::Control).await? {
               return Ok(Flow::Continue);
           }
       }
       _ => return Ok(Flow::Unknown),
   }
   let result = handle_websearch_request(
       state.websearch_path,
       req.method.as_str(),
       &req.params,
   )
   .await;
   state.respond(id, result).await?;
   ```
3. 删除 `src/websearch_rpc.rs` 及 `src/lib.rs` 中 `pub mod websearch_rpc;`；清理无用导入。

- [ ] **Step 4: 合并 `onboarding_rpc.rs` → `src/rpc/onboarding.rs` 并更新引用**

1. 将 `src/onboarding_rpc.rs` 的全部生产代码与测试合入 `src/rpc/onboarding.rs`，保留 `pub(crate) fn missing_name(...)`。
2. 在 `src/rpc/onboarding.rs` 的 `handle()` 中，把全部 3 处 `if state.client_scope < Scope::...` 替换为 `state.require_scope(&id, ...).await?`，全部 13 处 `write_response(state.hub, state.client, ...)` 替换为 `state.ok` / `state.err` / `state.respond`。
3. 更新 `src/rpc/thread/lifecycle/mod.rs:250`：`crate::onboarding_rpc::missing_name` → `crate::rpc::onboarding::missing_name`。
4. 删除 `src/onboarding_rpc.rs` 及 `src/lib.rs` 中 `pub mod onboarding_rpc;`；清理无用导入。

- [ ] **Step 5: 合并 `mcp_rpc.rs` → `src/rpc/mcp.rs`**

1. 将 `src/mcp_rpc.rs` 的生产代码与测试合入 `src/rpc/mcp.rs`（与已有 `#[cfg(test)] mod tests` 合并，避免重名）。
2. 在 `handle()` 中：
   - `"mcp/list"` 改为 `state.respond(id, handle_mcp_request(...)).await?;`
   - `"mcp/set"` 权限检查改为 `if !state.require_scope(&id, Scope::Control).await? { return Ok(Flow::Continue); }`；成功分支保留 `tokio::spawn` 热重载与 `state.ok(id, value).await?` 原顺序，错误分支改为 `state.err(id, error).await?`。
3. 删除 `src/mcp_rpc.rs` 及 `src/lib.rs` 中 `pub mod mcp_rpc;`；清理无用导入。

- [ ] **Step 6: 运行 app-server 单测验证 5 个域全部通过**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(flags) | test(skill) | test(websearch) | test(onboarding) | test(mcp)'
```
Expected: 全部 PASS，无新增 clippy/compiler warning。

- [ ] **Step 7: 提交 Task 2**

```bash
cd yi-agent-rs && cargo fmt --all
git add -A yi-agent-rs/crates/yi-agent-app-server/src
git commit -m "refactor(app-server): consolidate flags, skill, websearch, onboarding, and mcp RPC modules"
```

---

### Task 3: 独立 `Domain::Settings` 并收编 `settings_rpc.rs` → `src/rpc/settings.rs`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/settings.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/settings_rpc.rs`
- Modify:
  - `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`（移除 `pub mod settings_rpc;`）
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`（新增 `pub(crate) mod settings;`、`Domain::Settings`、`domain_for("settings") => Domain::Settings`）
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`（迁出 `settings/read` & `settings/write`，剩余 `config/read` & `ui/settings/*` 改用 `AppState` 辅助方法）
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`（新增 `Domain::Settings => dispatch_domain!(crate::rpc::settings::handle),`；同步 line 729 注释“16 个臂”→“20 个域臂”）
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs:346-347`（`settings/read`、`settings/write` 期望改为 `Domain::Settings`）
  - 注释更新：`yi-agent-rs/crates/yi-agent-app-server/src/server/tests/runtime_settings.rs:3`、`yi-agent-rs/crates/yi-agent-app-server/src/server/rpc_io.rs:22`、`yi-agent-rs/crates/yi-agent-kanban-runner/src/readiness.rs:362`

**Interfaces:**
- Consumes: `AppState::{ok, err, respond, require_scope}` (Task 1)
- Produces:
  - `crate::rpc::Domain::Settings`
  - `crate::rpc::settings::handle(&mut AppState<'_>, &RequestEnvelope, RequestId) -> anyhow::Result<Flow>`
  - `crate::rpc::settings::annotate_live_config_view(&mut serde_json::Value, &RuntimeSettingsBinding)` (`pub(crate)`)

- [ ] **Step 1: 创建 `src/rpc/settings.rs` 并迁入 `settings_rpc.rs` + `settings/*` handler 臂**

1. 将 `src/settings_rpc.rs` 的全部生产代码与单元测试搬入 `src/rpc/settings.rs`，将 `annotate_live_config_view` 保留为 `pub(crate)`。
2. 将 `src/rpc/ui.rs` 中 `"settings/read"` 与 `"settings/write"` 两个臂搬入 `src/rpc/settings.rs` 的 `pub(crate) async fn handle(...)`，并将权限检查和回包改用 `state.require_scope(&id, Scope::Control).await?` 与 `state.ok` / `state.err` / `state.respond`（保持 `"settings/write"` 中先 `state.ok(id, value).await?` 再广播 `settings/changed` 的原顺序）。
3. 删除 `src/settings_rpc.rs` 及 `src/lib.rs` 中 `pub mod settings_rpc;`。

- [ ] **Step 2: 精简并收口 `src/rpc/ui.rs`**

1. 移除 `src/rpc/ui.rs` 中已迁出的 `"settings/read"` 与 `"settings/write"` 臂。
2. 更新 `"config/read"` 中 `crate::settings_rpc::annotate_live_config_view` → `crate::rpc::settings::annotate_live_config_view`，并改写为：
   ```rust
   "config/read" => {
       let mut result = match req.params.get("threadId").and_then(|v| v.as_str()) {
           Some(thread_id) => match crate::server::thread_cwd(
               state.threads,
               state.workspaces,
               state.cfg,
               thread_id,
           ) {
               Some(cwd) => Ok(crate::rpc::thread_config_view(
                   state.cfg,
                   state.threads,
                   state.workspaces,
                   state.models_path,
                   thread_id,
                   &cwd,
               )),
               None => Err(RpcError::unknown_thread(thread_id)),
           },
           None => Ok(state.cfg.redacted_view()),
       };
       if let (Some(binding), Ok(view)) = (state.live_settings, result.as_mut()) {
           crate::rpc::settings::annotate_live_config_view(view, binding);
       }
       state.respond(id, result).await?;
   }
   ```
3. 将 `"ui/settings/read"` 与 `"ui/settings/write"` 中的全部 `write_response` 与 `client_scope` 替换为 `state.ok` / `state.err` / `state.require_scope`，并移除无用的 `ok_response`/`err_response`/`write_response` 导入。

- [ ] **Step 3: 注册 `Domain::Settings` 与分派臂并同步注释**

1. `src/rpc/mod.rs`：
   - 声明 `pub(crate) mod settings;`
   - `Domain` 新增变体 `/// \`settings/*\`(运行期全局设置读写与热生效)。\n    Settings,`
   - `domain_for` 中拆分：
     ```rust
     Some("ui") | Some("config") => Domain::Ui,
     Some("settings") => Domain::Settings,
     ```
2. `src/server/transport/mod.rs`：
   - 在 `match domain` 新增 `Domain::Settings => dispatch_domain!(crate::rpc::settings::handle),`
   - 更新 line 729 处过期注释（“16 个臂”→“20 个域臂”）。
3. 更新 `src/server/tests/thread_index.rs:346-347`，将 `"settings/read"` 与 `"settings/write"` 的期望域改为 `Domain::Settings`。
4. 更新引用旧文件名 `settings_rpc` 的 3 处注释（`runtime_settings.rs:3`、`rpc_io.rs:22`、`yi-agent-kanban-runner/src/readiness.rs:362`）。

- [ ] **Step 4: 运行 settings 与 ui 相关测试验证**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(settings) | test(config_read) | test(unknown_method_returns_method_not_found)'
```
Expected: 全部 PASS。

- [ ] **Step 5: 提交 Task 3**

```bash
cd yi-agent-rs && cargo fmt --all
git add -A yi-agent-rs/crates/yi-agent-app-server/src yi-agent-rs/crates/yi-agent-kanban-runner/src/readiness.rs
git commit -m "refactor(app-server): split Domain::Settings and consolidate settings_rpc"
```

---

### Task 4: 收编 2 个大顶层域（`model` / `kanban`）为 `src/rpc/<domain>/{mod.rs, ops.rs}`

**Files:**
- Create:
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/ops.rs`
- Delete:
  - `yi-agent-rs/crates/yi-agent-app-server/src/model_rpc.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`
- Modify:
  - `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`（移除 `pub(crate) mod kanban_rpc;` 与 `pub mod model_rpc;`；确认 `pub mod kanban_ops` 继续从 `crate::rpc::kanban` 导出相同 4 函数 + 1 结构体）
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs:322`（`crate::model_rpc::ProbeRegistry` → `crate::rpc::model::ProbeRegistry`）
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs:255,460,464,480,481`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/process.rs:1289`
  - `yi-agent-rs/crates/yi-agent-app-server/src/server/legacy_migration_tests.rs:404`
  - `yi-agent-rs/crates/yi-agent-app-server/src/kanban_gate.rs:46`

**Interfaces:**
- Consumes: `AppState::{ok, err, respond, require_scope}` (Task 1)
- Produces:
  - `crate::rpc::model::{handle, ProbeRegistry}`
  - `crate::rpc::kanban::{handle, RemovalPlan, install_project, plan_removal, uninstall_project}`
  - `crate::rpc::kanban::ops::{sweep_targets, sweep_orphan_manifests, resolve_kanban_binary, upgrade_added_manifests, switch_key}` (`pub(crate)`)
  - 公开 API `yi_agent_app_server::kanban_ops::{is_added, RemovalPlan, install_project, plan_removal, uninstall_project}` 签名与路径零变化

- [ ] **Step 1: 收编 `model_rpc.rs` + `rpc/model.rs` → `src/rpc/model/{mod.rs, ops.rs}`**

1. 将 `src/model_rpc.rs` 移至 `src/rpc/model/ops.rs`；将 `src/rpc/model.rs` 移至 `src/rpc/model/mod.rs`。
2. 在 `src/rpc/model/mod.rs` 声明 `pub(crate) mod ops;` 与 `pub(crate) use ops::ProbeRegistry;`，将模块内对 `crate::model_rpc::` 的调用改为 `ops::`。
3. 在 `src/rpc/model/mod.rs` 的 `handle()` 中，把全部 3 处 `client_scope` 门禁替换为 `state.require_scope(&id, Scope::Control).await?`，把全部 12 处 `write_response` 替换为 `state.ok` / `state.err` / `state.respond`（保持 `model/upsert` 等后台探测 spawn 与回包顺序不变）；清理无用导入。
4. 同步更新 3 处外部引用：
   - `src/rpc/mod.rs:322` → `crate::rpc::model::ProbeRegistry`
   - `src/server/transport/mod.rs:255` → `crate::rpc::model::ProbeRegistry`
   - `src/server/tests/process.rs:1289` → `crate::rpc::model::ProbeRegistry`
5. 删除 `src/lib.rs` 中 `pub mod model_rpc;`。

- [ ] **Step 2: 收编 `kanban_rpc.rs` + `rpc/kanban.rs` → `src/rpc/kanban/{mod.rs, ops.rs}`**

1. 将 `src/kanban_rpc.rs` 移至 `src/rpc/kanban/ops.rs`；将 `src/rpc/kanban.rs` 移至 `src/rpc/kanban/mod.rs`。
2. 在 `src/rpc/kanban/mod.rs` 声明 `pub(crate) mod ops;`，将模块内对 `crate::kanban_rpc::` 的调用改为 `ops::`；保留 `pub use` / `pub fn` 导出 `RemovalPlan`, `install_project`, `plan_removal`, `uninstall_project`，使 `src/lib.rs:17-20` 的 `pub mod kanban_ops` 无需改任何外部可见符号。
3. 在 `src/rpc/kanban/mod.rs` 的 `handle()` 中，把全部 7 处 `client_scope` 门禁替换为 `state.require_scope(&id, Scope::Control).await?`，把全部 29 处 `write_response` 替换为 `state.ok` / `state.err` / `state.respond`；清理无用导入。
4. 同步更新 3 个文件的内部引用：
   - `src/server/transport/mod.rs:460,464,480,481` → `crate::rpc::kanban::ops::{sweep_targets, sweep_orphan_manifests, resolve_kanban_binary, upgrade_added_manifests}`
   - `src/server/legacy_migration_tests.rs:404` → `crate::rpc::kanban::ops::sweep_targets`
   - `src/kanban_gate.rs:46` → `crate::rpc::kanban::ops::switch_key`
5. 删除 `src/lib.rs` 中 `pub(crate) mod kanban_rpc;`。

- [ ] **Step 3: 确认顶层不再有任何 `*_rpc.rs` 并运行 `model`、`kanban` 及依赖 crate 编译测试**

Run:
```bash
ls yi-agent-rs/crates/yi-agent-app-server/src/*_rpc.rs 2>/dev/null && echo "ERROR: leftover *_rpc.rs" && exit 1 || echo "OK: no top-level *_rpc.rs"
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(model) | test(kanban)' && cargo check --all-targets --all-features -p yi-agent
```
Expected: 输出 `OK: no top-level *_rpc.rs`，`model`/`kanban` 测试全部 PASS，`yi-agent`（依赖 `kanban_ops`）编译 0 error。

- [ ] **Step 4: 提交 Task 4**

```bash
cd yi-agent-rs && cargo fmt --all
git add -A yi-agent-rs/crates/yi-agent-app-server/src
git commit -m "refactor(app-server): move model_rpc and kanban_rpc into rpc/{model,kanban} subdirs"
```

---

### Task 5: 收口其余 10 个单文件域的响应与权限样板

**Files:**
- Modify:
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/resident.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/preview.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/pair.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/side.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/workspace.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/process.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/agent.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/image.rs`

**Interfaces:**
- Consumes: `AppState::{ok, err, respond, require_scope}` (Task 1)
- Produces: 10 个单文件域均不再出现同步 `write_response(state.hub, state.client, ...)` 或手写 `if state.client_scope < Scope::...` 样板

- [ ] **Step 1: 收口轻量 5 域（`resident`、`fs`、`preview`、`pair`、`side`）**

1. `resident.rs`、`fs.rs`、`preview.rs`、`pair.rs`：所有 `write_response(state.hub, state.client, ok_response/err_response(...)).await?` 替换为 `state.ok` / `state.err` / `state.respond`；`fs.rs` 的 `client_scope` 门禁替换为 `state.require_scope(&id, ...).await?`；移除无用导入。
2. `side.rs`：**仅**替换同步路径上的 `write_response`（如门禁关闭报错、参数校验失败等）与 `client_scope` 门禁；**保留** 4 处 `state.side_tasks.spawn(async move { ... write_response(&hub, &client, ...).await; })` 异步延迟回包不动。

- [ ] **Step 2: 收口中量 5 域（`turn`、`workspace`、`process`、`agent`、`image`）**

1. 将每个文件中的全部 `write_response(state.hub, state.client, ok_response/err_response(...)).await?` 替换为 `state.ok` / `state.err` / `state.respond`。
2. 凡有 `client_scope` 权限门禁的臂，统一替换为 `if !state.require_scope(&id, Scope::...).await? { return Ok(Flow::Continue); }`。
3. 严格保持原副作用顺序（例如 `workspace/add`、`workspace/remove` 先 `state.ok` 再广播 `thread/listChanged`）。
4. 移除各文件不再使用的 `ok_response`/`err_response`/`write_response` 导入。

- [ ] **Step 3: 校验无残留同步样板并运行测试**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(resident) | test(fs) | test(preview) | test(pair) | test(device) | test(side) | test(turn) | test(workspace) | test(process) | test(agent) | test(image)'
```
Expected: 全部 PASS。

- [ ] **Step 4: 提交 Task 5**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/{resident,fs,preview,pair,side,turn,workspace,process,agent,image}.rs
git commit -m "refactor(app-server): adopt AppState response and scope helpers across single-file RPC domains"
```

---

### Task 6: 收口 `src/rpc/thread/` 子树的响应与权限样板

**Files:**
- Modify:
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/diff_read.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/context_read.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/groups/mod.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/mod.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/model.rs`
  - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/effort.rs`

**Interfaces:**
- Consumes: `AppState::{ok, err, respond, require_scope}` (Task 1)
- Produces: `src/rpc/thread/` 全子树零直接 `write_response(state.hub, state.client, ...)` 与零手写 `client_scope` 门禁，`owns_coverage` 基线零变动

- [ ] **Step 1: 收口 `content/` 与 `groups/`（5 个文件）**

替换 `content/{mod.rs, list_all.rs, diff_read.rs, context_read.rs}` 和 `groups/mod.rs` 中全部 `write_response` 与 `client_scope` 门禁，清理无用导入。

- [ ] **Step 2: 收口 `lifecycle/`（3 个文件）**

替换 `lifecycle/{mod.rs, resume.rs, delete.rs}` 中全部 `write_response` 与 `client_scope` 门禁（保持 `thread/resume` 重放顺序与 `thread/delete` 清理/广播顺序不变），清理无用导入。

- [ ] **Step 3: 收口 `settings/`（3 个文件）**

替换 `settings/{mod.rs, model.rs, effort.rs}` 中全部 `write_response` 与 `client_scope` 门禁，清理无用导入。

- [ ] **Step 4: 运行 `thread` 全量测试与 `owns_coverage` 守卫**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread) | test(owns_coverage)'
```
Expected: 全部 PASS。

- [ ] **Step 5: 提交 Task 6**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread
git commit -m "refactor(app-server): adopt AppState response and scope helpers across rpc/thread"
```

---

### Task 7: 补齐路由回归守卫、全局样板残余扫描与 `just ci` 全量验收

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`

**Interfaces:**
- Consumes: 全部 20 个 `Domain` 枚举变体及 `domain_for` 路由表
- Produces: 覆盖全部 20 个域及其所有已实现方法的 `unknown_method_returns_method_not_found` 回归测试 + 全绿 `just ci`

- [ ] **Step 1: 补齐 `unknown_method_returns_method_not_found` 路由守卫表**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs` 中补齐此前遗漏的方法条目（并按域分组，同步更新注释中的总行数）：
- `Domain::Settings`：`settings/read`、`settings/write`（已在 Task 3 切到 `Domain::Settings`，移出 `Ui` 注释块单独成组）
- `Domain::Flags`：`flags/list`、`flags/set`、`build/info`
- `Domain::WebSearch`：`websearch/get`、`websearch/set`、`websearch/test`
- `Domain::Side`：`side/open`、`side/turnStart`、`side/turnInterrupt`、`side/close`
- `Domain::Mcp`：补 `mcp/set`
- `Domain::Model`：补 `model/probe`
- `Domain::Kanban`：补 `kanban/add`、`kanban/remove`、`kanban/setDeps`、`kanban/settingsRead`、`kanban/settingsWrite`
- `Domain::Thread`：补 `thread/context/read`、`thread/readItem`、`thread/group/create`、`thread/group/update`、`thread/group/setMembers`、`thread/group/delete`

- [ ] **Step 2: 静态扫描确认收口彻底**

Run:
```bash
# 1) 顶层无 *_rpc.rs
ls yi-agent-rs/crates/yi-agent-app-server/src/*_rpc.rs 2>/dev/null && exit 1 || echo "OK: no top-level *_rpc.rs"
# 2) src/rpc/ 内不应再有 write_response(state.hub, state.client, ...) 或手写 client_scope < Scope
rg 'write_response\(\s*state\.hub|state\.client_scope\s*<' yi-agent-rs/crates/yi-agent-app-server/src/rpc && exit 1 || echo "OK: zero sync boilerplate left"
# 3) src/rpc/ 内不应有 use super::*
rg 'use super::\*' yi-agent-rs/crates/yi-agent-app-server/src/rpc && exit 1 || echo "OK: no wildcard super imports"
```
Expected: 三条检查全部输出 `OK`。

- [ ] **Step 3: 跑 `cargo fmt --all` 与全量 `just ci` 门禁**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: `just ci` 全部门禁（含 `fmt-check`、`lint`、`test`、`build`、`bindings-check`、`msrv-check` 等）全绿通过。

- [ ] **Step 4: 提交 Task 7**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs
git commit -m "test(app-server): complete domain_for route coverage across all 20 RPC domains"
```
