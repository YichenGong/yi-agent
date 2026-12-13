# `yi-agent-app-server` 双层 RPC 收口与 `AppState` 响应/权限辅助设计

**日期**：2026-12-13
**状态**：待审阅
**范围**：`yi-agent-rs/crates/yi-agent-app-server`（完整收口 RPC 层）
**背景文档**：`docs/superpowers/specs/2026-11-03-refactor-wave2-app-server-design.md`

---

## 1. 问题陈述

`yi-agent-app-server` 在 Wave-2 重构时把原先堆在 `server.rs` `serve()` 里的 RPC 分派拆成了 `src/rpc/` 下的 19 个域模块。然而在 Wave-2 之前与之后，8 个域的业务实现又被放在 crate 顶层的 `src/*_rpc.rs` 中，导致 `yi-agent-app-server` 形成了**双层 RPC 结构**：

1. **双文件机械桥接**：以下 8 个域各自存在两个同名文件——顶层 `src/<name>_rpc.rs`（纯业务逻辑）与 `src/rpc/<name>.rs`（只做权限检查 + 转调 + `write_response` 转发的薄壳）：
   - `src/flags_rpc.rs` (78 生产行) ↔ `src/rpc/flags.rs` (71 生产行)
   - `src/skill_rpc.rs` (186 生产行) ↔ `src/rpc/skill.rs` (50 生产行)
   - `src/websearch_rpc.rs` (205 生产行) ↔ `src/rpc/websearch.rs` (39 生产行)
   - `src/onboarding_rpc.rs` (91 生产行) ↔ `src/rpc/onboarding.rs` (154 生产行)
   - `src/mcp_rpc.rs` (190 生产行) ↔ `src/rpc/mcp.rs` (126 生产行)
   - `src/settings_rpc.rs` (413 生产行) ↔ `src/rpc/ui.rs`（`settings/read` 与 `settings/write` 混在 `Domain::Ui` 里）
   - `src/model_rpc.rs` (633 生产行) ↔ `src/rpc/model.rs` (350+ 生产行)
   - `src/kanban_rpc.rs` (525 生产行) ↔ `src/rpc/kanban.rs` (600+ 生产行)

   全仓搜索确认：**没有任何外部 crate 或集成测试直接引用这 8 个 `*_rpc` 模块**（唯一对外公开的符号是 `lib.rs:17-20` 的 `pub mod kanban_ops`，它只是 re-export 4 个函数和 1 个结构体）。

2. **域边界错位**：`settings/read` 与 `settings/write` 路由在 `Domain::Ui` 下、寄居在 `src/rpc/ui.rs` 中，而它的实现却在独立的 `src/settings_rpc.rs`。结果 `src/rpc/ui.rs` 既管 `config/read` + `ui/settings/*`（前端外观偏好），又管运行时全局配置 `settings/*`，职责混杂。

3. **全 `src/rpc/` 重复的响应与权限样板**：19 个域（含 `src/rpc/thread/` 子树）中散落了 **~308 处** `write_response(state.hub, state.client, ok_response/err_response(...)).await?` 与 **~25 处**手写 `if state.client_scope < Scope::... { write_response(..., err_response(id, RpcError::insufficient_scope(...))).await?; return Ok(Flow::Continue); }`。每新增一个域方法都要复制 10-15 行同样的包装。

4. **路由回归测试与注释漂移**：
   - `src/server/tests/thread_index.rs:328` 的 `unknown_method_returns_method_not_found` 路由守卫表遗漏了后来新增的 `flags/*`、`build/*`、`websearch/*`、`side/*`、`mcp/set`、以及部分 `kanban/*` / `model/*` / `thread/*` 方法。
   - `src/rpc/mod.rs:276` 注释仍写“32 个字段”（实际为 42 个）；`src/server/transport/mod.rs:729` 注释仍写“16 个臂”（实际为 19 个，拆出 `Settings` 后为 20 个）。

---

## 2. 目标与非目标

### 目标
1. **消除顶层 `src/*_rpc.rs` 双层结构**：将全部 8 个顶层 `*_rpc.rs` 收编进 `src/rpc/` 对应域模块（小域直接合入单文件，大域收编为 `src/rpc/<domain>/{mod.rs, ops.rs}`），从 `src/lib.rs` 移除这 8 个顶层模块声明。
2. **独立 `Domain::Settings`**：把 `settings/read` 与 `settings/write` 从 `Domain::Ui` / `src/rpc/ui.rs` 迁出，与原 `src/settings_rpc.rs` 合并为 `src/rpc/settings.rs`。
3. **收敛响应与权限样板**：在 `AppState` 上新增 4 个轻量辅助方法（`ok` / `err` / `respond` / `require_scope`），全面替换 `src/rpc/` 全部域中的同步 `write_response` 与 `client_scope` 门禁样板。
4. **补齐路由回归测试与修正过期注释**：确保每个 `Domain` 及其全部已实现方法都在 `unknown_method_returns_method_not_found` 中有断言覆盖，并同步修正过期的字段/分支计数注释。

### 非目标
1. **不改变 JSON-RPC wire 协议与任何公开 API**：方法名、参数/响应 JSON 形状、错误码、`ts-rs` 导出绑定（`bindings-check` 必须零 diff）、`lib.rs` 的 `pub mod kanban_ops` 对外路径 100% 保持不变。
2. **不重写 `serve()` 主循环与分派机制**：严格遵守 Wave-2 spec 确立的约束——`app_state!` + `dispatch_domain!` 局部宏继续留在 `src/server/transport/mod.rs` 的 `serve()` 内，不引入 `dyn Trait` / `BoxFuture` / `HashMap<&str, Handler>` 或重型抽象框架。
3. **不改动 `src/server.rs` 的 file+dir 布局**，不改动 `ADMIN_METHODS` 拦截位置，不改动 `thread/mod.rs` 的 `owns_coverage` 基线测试逻辑。
4. **不强行抽象异步延迟回包**：`src/rpc/side.rs` 中 4 处 `side_tasks.spawn(...)` 在独立任务里捕获 `hub.clone()` / `client.clone()` 延迟回包，不属于 `AppState` 同步生命周期，保持原样。

---

## 3. 架构与详细设计

### 3.1 `AppState` 响应与权限辅助方法

在 `src/rpc/mod.rs` 的 `impl AppState<'_>` 中新增 4 个方法（均取 **`&self`** 而非 `&mut self`，避免与 handler 内对 `state.threads` / `state.cfg` 等字段的借用产生冲突；因为 `self.hub` 和 `self.client` 本身就是 `&'a` 共享引用）：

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
    /// 若权限足够，返回 `Ok(true)`（不消费 `id`，调用方继续处理请求）；
    /// 若权限不足，立即向客户端写入 `RpcError::insufficient_scope(required)` 并返回 `Ok(false)`
    /// （调用方应直接 `return Ok(Flow::Continue)`）。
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

#### 关键设计细节
- **`require_scope` 接收 `&RequestId`**：权限检查通过是热路径，不应无条件 `clone()`；仅在拒绝分支 `id.clone()` 构造错误响应。调用方写成：
  ```rust
  if !state.require_scope(&id, Scope::Control).await? {
      return Ok(Flow::Continue);
  }
  ```
- **特殊顺序语义的保持**：
  - **先回包再广播/spawn**（如 `settings/write`、`mcp/set`、`model/upsert`、`workspace/add`、`thread/*`）：使用 `state.ok(id, value).await?` 后紧接广播/spawn 逻辑，执行顺序与原先完全一致。
  - **`config/read` 的响应加工**（`src/rpc/ui.rs`）：原先是构造 `let mut resp = ok_response(id, val); annotate_live_config_view(&mut resp.result, ...); write_response(..., resp).await?`。改为直接对 `mut val: serde_json::Value`（或 `Option<Value>`）加工后再调用 `state.ok(id, val).await?`，语义完全等价（详见 3.3 节）。
  - **异步延迟回包**（`src/rpc/side.rs` 4 处 `side_tasks.spawn`）：继续使用 `write_response(&hub, &client, ...)`，不强行塞进 `AppState`。
- **所有域 handler 签名保持不变**：`pub(crate) async fn handle(state: &mut AppState<'_>, req: &RequestEnvelope, id: RequestId) -> anyhow::Result<Flow>` 与 `dispatch_domain!` 宏零改动。

---

### 3.2 8 个顶层 `src/*_rpc.rs` 的收编方案

全仓统一规则：**所有 RPC 模块收归 `src/rpc/`，crate 根不再保留任何 `*_rpc.rs`**。按规模采用两档布局（与既有的 `src/rpc/thread/` 子目录惯例保持一致）：

#### 档位一：5 个中小域直接合并为单文件

合并后原顶层纯逻辑函数保留为模块内私有或 `pub(crate)` 函数，原有单元测试随文件迁入 `#[cfg(test)] mod tests`，测试粒度与覆盖零损失。

| 原顶层文件 | 原 `src/rpc/` 文件 | 目标文件 | 合并后内部函数 / 跨模块引用变化 |
|---|---|---|---|
| `src/flags_rpc.rs` (78+50 行) | `src/rpc/flags.rs` (71+75 行) | `src/rpc/flags.rs` | 无外部引用；`handle_flags_request` 改为私有辅助函数 |
| `src/skill_rpc.rs` (186+324 行) | `src/rpc/skill.rs` (50 行) | `src/rpc/skill.rs` | 无外部引用；`handle_skill_request` 改为私有辅助函数 |
| `src/websearch_rpc.rs` (205+111 行) | `src/rpc/websearch.rs` (39 行) | `src/rpc/websearch.rs` | 无外部引用；`handle_websearch_request` 改为私有辅助函数 |
| `src/onboarding_rpc.rs` (91+161 行) | `src/rpc/onboarding.rs` (154 行) | `src/rpc/onboarding.rs` | `missing_name` 保留 `pub(crate)`；更新 `src/rpc/thread/lifecycle/mod.rs:250` 引用路径为 `crate::rpc::onboarding::missing_name` |
| `src/mcp_rpc.rs` (190+283 行) | `src/rpc/mcp.rs` (126+31 行) | `src/rpc/mcp.rs` | 无外部引用；`handle_mcp_request` 改为私有辅助函数 |

#### 档位二：`settings/*` 独立为新域 `Domain::Settings`

| 原文件 | 目标文件 | 变更要点 |
|---|---|---|
| `src/settings_rpc.rs` (413+471 行) + `src/rpc/ui.rs` 中 `settings/read` & `settings/write` 臂 | `src/rpc/settings.rs` | 新增独立域模块，承载 `settings/read`、`settings/write` 及其原 `settings_rpc.rs` 全部实现与单元测试 |
| `src/rpc/ui.rs` | `src/rpc/ui.rs` | 仅保留 `config/read`、`ui/settings/read`、`ui/settings/write`；`config/read` 调 `crate::rpc::settings::annotate_live_config_view` |
| `src/rpc/mod.rs` | `src/rpc/mod.rs` | 声明 `pub(crate) mod settings;`；`Domain` 枚举新增 `Settings`；`domain_for` 中 `"settings"` 映射到 `Domain::Settings`（不再并入 `Domain::Ui`） |
| `src/server/transport/mod.rs` | `src/server/transport/mod.rs` | `match domain` 新增 `Domain::Settings => dispatch_domain!(crate::rpc::settings::handle),` |

#### 档位三：2 个大域收编为子目录（沿用 `src/rpc/thread/` 惯例）

这两个域合计生产代码 1000+ 行、测试 1000-1500+ 行，强行拼成 2500 行单文件会损害可读性；拆成 `<domain>/{mod.rs, ops.rs}` 既消除了顶层碎片，又保持单文件体积适中。

| 原顶层文件 | 原 `src/rpc/` 文件 | 目标目录 | 跨模块引用与公开 API 同步清单 |
|---|---|---|---|
| `src/model_rpc.rs` (633+1543 行) | `src/rpc/model.rs` | `src/rpc/model/mod.rs` + `src/rpc/model/ops.rs` | `ProbeRegistry` 由 `rpc/model/mod.rs` `pub(crate) use ops::ProbeRegistry;` 暴露；同步更新 `src/rpc/mod.rs:322`、`src/server/transport/mod.rs:255`、`src/server/tests/process.rs:1289` 的导入路径为 `crate::rpc::model::ProbeRegistry` |
| `src/kanban_rpc.rs` (525+993 行) | `src/rpc/kanban.rs` | `src/rpc/kanban/mod.rs` + `src/rpc/kanban/ops.rs` | 1. **`src/lib.rs:17-20` `pub mod kanban_ops` 对外路径零变化**：内部 re-export 来源从 `crate::kanban_rpc::*` 改为 `crate::rpc::kanban::ops::{RemovalPlan, install_project, plan_removal, uninstall_project}`。<br>2. 同步更新内部引用：`src/server/transport/mod.rs:460,464,480,481`（`sweep_targets`、`sweep_orphan_manifests`、`resolve_kanban_binary`、`upgrade_added_manifests`）、`src/server/legacy_migration_tests.rs:404`（`sweep_targets`）、`src/kanban_gate.rs:46`（测试引用 `switch_key`）。 |

#### `src/lib.rs` 清理
- 移除顶层的 8 条模块声明：`flags_rpc`、`kanban_rpc`、`mcp_rpc`、`model_rpc`、`onboarding_rpc`、`settings_rpc`、`skill_rpc`、`websearch_rpc`。
- 保留 `pub mod kanban_ops`，仅更新其内部 `pub use` 来源指向 `crate::rpc::kanban::ops`。

---

### 3.3 全量样板收口清单

除上述 8 个合并/重组域同步采用 `state.ok` / `state.err` / `state.respond` / `state.require_scope` 外，其余 12 个域（含 `src/rpc/ui.rs` 剩余部分与 `src/rpc/thread/` 子树）也统一收口：

- **轻量与中量单文件域（11 个）**：
  - `src/rpc/ui.rs`（`config/read`、`ui/settings/read`、`ui/settings/write`；`annotate_live_config_view` 改为直接接受 `&mut serde_json::Value` 或保留签名并在 `config/read` 中传给 `state.ok`）
  - `src/rpc/resident.rs`
  - `src/rpc/fs.rs`
  - `src/rpc/preview.rs`
  - `src/rpc/pair.rs`
  - `src/rpc/side.rs`（仅同步回包与 `require_scope`；4 处 `side_tasks.spawn` 异步延迟回包保留原 `write_response`）
  - `src/rpc/turn.rs`
  - `src/rpc/workspace.rs`
  - `src/rpc/process.rs`
  - `src/rpc/agent.rs`
  - `src/rpc/image.rs`
- **`src/rpc/thread/` 子树（11 个含 `write_response` 的文件）**：
  - `content/{mod.rs, list_all.rs, diff_read.rs, context_read.rs}`
  - `groups/mod.rs`
  - `lifecycle/{mod.rs, resume.rs, delete.rs}`
  - `settings/{mod.rs, model.rs, effort.rs}`
  - 约束：不动 `thread/mod.rs` 的 `owns()` 集合，确保 `owns_coverage` 测试（对齐 `rpc/thread_methods_baseline.txt`）保持全绿。

清理完成后，检查各文件未使用的 `ok_response` / `err_response` / `write_response` 导入并移除（`side.rs` 等仍需异步回包的文件除外）。

---

### 3.4 路由守卫测试与注释对齐

1. **补齐 `src/server/tests/thread_index.rs` 的 `unknown_method_returns_method_not_found`**：
   - 将 `"settings/read"` 与 `"settings/write"` 的期望从 `Domain::Ui` 更新为 `Domain::Settings`。
   - 补全此前遗漏的域方法断言：
     - `flags/list`、`flags/set`、`build/info` → `Domain::Flags`
     - `websearch/get`、`websearch/set`、`websearch/test` → `Domain::Websearch`
     - `side/open`、`side/turnStart`、`side/turnInterrupt`、`side/close` → `Domain::Side`
     - `mcp/set` → `Domain::Mcp`
     - `model/probe` → `Domain::Model`
     - `kanban/add`、`kanban/remove`、`kanban/setDeps`、`kanban/settingsRead`、`kanban/settingsWrite` → `Domain::Kanban`
     - `thread/context/read`、`thread/readItem`、`thread/group/create`、`thread/group/update`、`thread/group/setMembers`、`thread/group/delete` → `Domain::Thread`
   - 更新测试上方注释中的方法总数，使其与实际列表一致。
2. **修正过期注释**：
   - `src/rpc/mod.rs:276`：`AppState` 字段计数从“32 个字段”更新为准确数量（当前 42 个）。
   - `src/server/transport/mod.rs:729`：domain 分派注释从“16 个臂”更新为“20 个域臂”。
   - 同步更新引用旧文件名 `settings_rpc` 的注释（`src/server/tests/runtime_settings.rs:3`、`src/server/rpc_io.rs:22`、`crates/yi-agent-kanban-runner/src/readiness.rs:362`）。

---

## 4. 风险与缓解

| 风险 | 影响 | 缓解措施 |
|---|---|---|
| 迁移期间 `use super::*` 隐式依赖或路径错漏 | 编译失败或符号可见性收紧过头 | 严格禁止在移动/新建文件中使用 `use super::*`，统一显式 `crate::server::X` / `crate::rpc::X`；每合并一组域立即跑 `just check-fast` 或 `just test-crate yi-agent-app-server` |
| `AppState` 辅助方法借用冲突 | 若误写为 `&mut self`，与 `state.threads` 等同时借用会报 E0502 | 4 个辅助方法全部声明为 `&self`，不触碰任何 `&mut` 字段 |
| 破坏"先回包再广播/spawn"顺序 | 桌面端/移动端收事件时序异常或测试 flaky | `state.ok(id, val).await?` 放在原 `write_response` 相同语句位置，不重排任何副作用顺序 |
| `kanban_ops` 对外路径或 `ts-rs` 绑定漂移 | `yi-agent` TUI 或桌面端构建失败 / `bindings-check` 失败 | `lib.rs` 保留 `pub mod kanban_ops` 签名不变；不改任何 `#[derive(TS)]` 协议结构体；提交前必跑 `just ci`（含 `bindings-check`、`lint`、`test`） |
| `settings/read` & `settings/write` 迁出 `Domain::Ui` 漏改路由 | 两个 RPC 静默退化为 `method_not_found` | `domain_for`、`transport/mod.rs` match 臂与 `thread_index.rs` 路由守卫表在同一提交中联动更新，并跑 `runtime_settings` 集成测试验收 |

---

## 5. 验收标准

1. **目录与模块结构**：
   - `yi-agent-rs/crates/yi-agent-app-server/src/` 顶层不再存在任何 `*_rpc.rs` 文件（`ls src/*_rpc.rs` 为空）。
   - `src/rpc/` 包含 `flags.rs`、`skill.rs`、`websearch.rs`、`onboarding.rs`、`mcp.rs`、`settings.rs`、`model/{mod.rs, ops.rs}`、`kanban/{mod.rs, ops.rs}`。
   - `src/lib.rs` 不再声明上述 8 个 `*_rpc` 模块，`pub mod kanban_ops` 对外导出路径保持不变。
2. **样板收口**：
   - `src/rpc/` 中除 `side.rs` 的 4 处 `side_tasks.spawn` 异步延迟回包外，不再有直接调用 `write_response(state.hub, state.client, ...)` 或手写 `if state.client_scope < Scope::...` 的样板代码。
3. **域拆分与路由守卫**：
   - `Domain::Settings` 独立存在，`domain_for("settings/read")` 与 `domain_for("settings/write")` 返回 `Domain::Settings`。
   - `unknown_method_returns_method_not_found` 覆盖全部 20 个域及其全部已实现方法并通过。
4. **全量门禁**：
   - `cargo fmt --all` 无格式差异。
   - 在 `yi-agent-rs/` 下执行 `just ci` 全绿（含 `lint`、`test`、`build`、`bindings-check`、`msrv-check` 等全部门禁）。
