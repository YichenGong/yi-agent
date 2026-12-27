# 看板 IPC 协议信封单源化与 `BoardService` 拆分设计

- 日期：2026-12-28
- 范围：新建轻量协议信封 crate `yi-agent-plugin-wire`（workspace member），收口 `yi-agent-supervisors`、`yi-agent-kanban-ipc`、`yi-agent-kanban-runner` 三处 `plugin.query` 信封重复；将 `yi-agent-kanban-runner/src/service.rs`（9,854 行）按领域拆分为 `service/` 子模块目录
- 前置边界：不改变线上 JSON 帧格式与字段名（零协议破坏）；不合并 `yi-agent-store::ipc::protocol`（`PROTOCOL_VERSION = 4` 的宿主 daemon 协议）与 `plugin.query`（插件查询协议），两者职责正交；不改动 `BoardService` 的外部公开方法签名与既有锁纪律。

---

## 1. 背景与目标

当前看板子系统存在两处明确的结构性债：

1. **`plugin.query` / `plugin.result` / `plugin.error` 信封在 3 个 crate 中手写重复**：
   - `yi-agent-supervisors/src/query_client.rs:43,78-155` 手写 `MAX_FRAME_BYTES = 1MB`、`json!({"type":"plugin.query",...})` 与 `plugin.result` / `plugin.error` 解析；
   - `yi-agent-kanban-ipc/src/server.rs:68-112` 在 `evaluate_line` / `frame` / `error_frame` 再次手解 `plugin.query`、手拼 `plugin.result` / `plugin.error`；
   - `yi-agent-kanban-runner/src/cli.rs:1352-1428` 在 `query_live_daemon` / `decode_query_reply` 第三次手拼/手解同一协议。
   - **依赖约束**：`yi-agent-kanban-runner/Cargo.toml:21-23` 明确要求插件运行期不引入 `yi-agent-store`（带 `rusqlite`/`tokio`）或 `yi-agent-supervisors`（带 `tracing`/`chrono`/`yi-agent-flags`/`windows-sys`）这类重依赖；同时 `yi-agent-app-server` 依赖 `yi-agent-supervisors` 而不依赖 `yi-agent-kanban-ipc`。因此无法直接让现有某一方单向依赖另一方。
2. **`yi-agent-kanban-runner/src/service.rs` 单文件 9,854 行（生产 3,640 行，测试 6,214 行）**：
   - `BoardService` 聚合了 72 个方法（35 `pub`/`pub(crate)`，37 私有），横跨构造/配置、driver 拍循环、合并队列与结算、整机配额、认领与异步 worktree、租约对账/超时回收、生命周期与启动恢复 7 个职责域；
   - 任何局部修改都必须在近万行文件里定位，且容易误触并发锁纪律（`Inner` / `activity` / `board.lock` 三锁无跨锁顺序不变量）。

**目标**：
- 新增极薄零业务依赖 crate `yi-agent-plugin-wire`（仅依赖 `serde`、`serde_json`），成为 `plugin.query` 协议信封与 `MAX_FRAME_BYTES` 的唯一真相源，三处调用方全部改用其强类型编解码，并在 `contracts/fixtures/` 补齐共享契约测试；
- 将 `yi-agent-kanban-runner/src/service.rs` 拆分为职责清晰的 `service/` 子模块目录（零外部 API 破坏、锁纪律显式封装并保留全部并发测试）。

---

## 2. 分项设计

### 2.1 新增 `yi-agent-plugin-wire` crate 收口 `plugin.query` 信封

**位置**：`yi-agent-rs/crates/yi-agent-plugin-wire/`（加入 `yi-agent-rs/Cargo.toml` workspace members，并在 `docs/project-management/` 按规范登记）。

**依赖约束**：
- `[dependencies]` **仅允许** `serde`（derive）与 `serde_json`，禁止引入任何其他内部或第三方重依赖。
- `rust-version` 与 workspace 保持一致。

**核心类型与 API**（`src/lib.rs`）：
```rust
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PluginQueryRequest {
    #[serde(rename = "plugin.query")]
    Query {
        method: String,
        #[serde(default)]
        params: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PluginQueryReply {
    #[serde(rename = "plugin.result")]
    Result { value: serde_json::Value },
    #[serde(rename = "plugin.error")]
    Error { error: String },
}
```
提供纯函数工具（不含任何 socket / I/O）：
- `pub fn encode_request(method: impl Into<String>, params: serde_json::Value) -> Result<Vec<u8>, WireError>`（序列化并追加 `\n`，超 `MAX_FRAME_BYTES` 返回 `WireError::FrameTooLarge`）
- `pub fn decode_request(line: &[u8]) -> Result<(String, serde_json::Value), WireError>`（校验长度、裁剪尾 `\r\n`、`serde_json::from_slice`）
- `pub fn encode_result(value: serde_json::Value) -> Result<Vec<u8>, WireError>`
- `pub fn encode_error(error: impl Into<String>) -> Result<Vec<u8>, WireError>`
- `pub fn decode_reply(line: &[u8]) -> Result<PluginQueryReply, WireError>`

**共享契约夹具**：
- 新增 `yi-agent-rs/contracts/fixtures/plugin-query-protocol.json`（登记至 `contracts/README.md`），钉住 `maxFrameBytes`、`plugin.query` / `plugin.result` / `plugin.error` 样例帧，由 `yi-agent-plugin-wire` 单元测试加载校验。

**三处消费方迁移**：
1. `yi-agent-supervisors/src/query_client.rs`：
   - 依赖 `yi-agent-plugin-wire`；`pub const MAX_FRAME_BYTES: usize = yi_agent_plugin_wire::MAX_FRAME_BYTES;`（保留原公开常量不破坏下游）；
   - `query()` 改用 `encode_request` / `decode_reply`，映射到既有 `QueryError::{Protocol, Refused}`，保持全部错误消息语义与现有 5 个单测通过。
2. `yi-agent-kanban-ipc/src/server.rs`：
   - 依赖 `yi-agent-plugin-wire`；
   - `evaluate_line`、`frame`、`error_frame` 改用 `decode_request`、`encode_result`、`encode_error`（消除手写 `"type": "plugin.query"` / `"plugin.result"` / `"plugin.error"`）。
3. `yi-agent-kanban-runner/src/cli.rs`：
   - 依赖 `yi-agent-plugin-wire`；
   - `query_live_daemon`（1352-1405）与 `decode_query_reply`（1412-1428）改用 `encode_request` / `decode_reply`。

**注**：`yi-agent-kanban-ipc/src/wire.rs`（`PROTOCOL_VERSION = 4` 的 `RequestEnvelope`/`Command`/`Reply`）负责的是另一套 `yi-agent-store` 宿主 daemon 通道，已有 `contracts/fixtures/ipc-protocol.json` 双向测试，不在本卡合并范围，保持不动（`wire::MAX_FRAME_BYTES` 可引用或断言等于 `yi_agent_plugin_wire::MAX_FRAME_BYTES`）。

---

### 2.2 `yi-agent-kanban-runner/src/service.rs` 拆分为 `service/` 子模块

**位置**：将 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` 拆为目录模块 `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/`，所有原 `pub` / `pub(crate)` 类型与方法签名通过 `service/mod.rs` 原样导出，**调用方（`dispatch.rs`、`cli.rs`）零改动**。

**模块切分方案（与现有 72 个方法的自然边界 1:1 对应）**：

| 子模块 | 职责与迁入内容（对照原 `service.rs` 行号） | 预计生产行数 |
|---|---|---:|
| `service/mod.rs` | 模块级锁纪律文档；核心数据模型（`LaunchClaim`, `ThreadFacts`, `MergeRequest`, `MergeRecoverOutcome`, `MergeFinish`, `DriverAction`, `DriverCapabilities`, `DriverResult`, `Inner`, `WorktreePrep`, `WorktreePrepGuard`, `PendingAction`, `ResumeLedger`, `PendingKind`, `BoardService`）；构造/配置/开关/锁访问器（组 A: 491-647）；生命周期/迁移/inbox（组 G: 2668-2787）；状态写入/列表（组 I: 3203-3400） | ~780 |
| `service/driver_step.rs` | `impl BoardService`：拍循环与结果消费（组 B: 649-1016：`related_thread_ids`, `driver_step`, `driver_step_with_loaded`, `consume_results`, `apply_result`） | ~370 |
| `service/merge_queue.rs` | `impl BoardService` + 合并辅助函数（93-168：`can_release_merge`, `merge_source`, `thread_fact`, `cmp_merge_queue_order`, `merge_queue_ahead`, `MergeBinding`）；合并结算/重排/派发（组 C: 1018-1816）；合并请求/取消/恢复/门控释放（组 H: 2789-3201）；启动恢复与 id 分配（组 J: 3402-3581） | ~1,350 |
| `service/quota.rs` | `impl BoardService`：配额、整机并发与 activity 发布（组 D: 1818-1943：`calendar`, `board_running_count`, `launch_budget`, `machine_usage`, `quota_domain`, `publish_activity`, `instance_owner_prefix`） | ~140 |
| `service/launch.rs` | `impl BoardService` + `title_for`：认领、动作记账、异步 worktree 预建与派活（组 E: 1945-2275） | ~350 |
| `service/leases.rs` | `impl BoardService`：租约对账、超时回收、回滚与状态转换（组 F: 2277-2659） | ~390 |
| `service/tests.rs` | 原 `#[cfg(test)] mod tests`（3640-9648）与 `mod lifecycle_tests`（9649-9854），以及 2 个 `#[cfg(test)]` 辅助方法（`clear_thread_id_for_test`、`enqueue_card_for_test`）；如需要可再将 `lifecycle_tests` 单独放 `service/lifecycle_tests.rs` | 测试专用 |

**必须严格保留的并发与锁纪律不变量**（源自原 `service.rs:306-356, 426-488`）：
1. 持有 `Inner` 锁期间**禁止**任何磁盘 I/O、获取 `FileLock`、派生子进程或 `kill(pid, 0)`；
2. `activity` 是叶子锁，持 `activity` 期间不得再获取 `Inner` 或 `board.lock`；
3. `{Inner, activity, board.lock}` 三者互斥、无跨锁获取顺序，必须继续通过 `publish_activity_and_inner_operations_run_concurrently_without_deadlock` 与 `next_launch_waiting_on_board_lock_does_not_block_inner` 并发测试。

---

## 3. 风险与回退策略

- **风险 1：新增 workspace crate 触发依赖门禁（`msrv-check`、`audit`）**：
  - `yi-agent-plugin-wire` 仅依赖 workspace 已有的 `serde` / `serde_json`（复用 workspace 版本），不引入新第三方 crate、不提升 MSRV；仍需在合并前跑 `just ci-full`（含 `msrv-check` + `audit`）验证。
- **风险 2：`service.rs` 拆分时可见性或测试辅助漏搬**：
  - 所有子模块同属 `service` 模块树，`BoardService` 私有字段（`inner`, `activity`, `state_dir` 等）对子模块天然可见，无需额外放宽为 `pub(crate)`；
  - 全部 380+ 条 `service` 单元测试与 `dispatch.rs` 集成测试零删减原样运行。
- **风险 3：`plugin.query` 错误路径细微差异**：
  - 重点核对空回复、超长帧（> 1MB）、非法 JSON、未知 `type` 标签在 `query_client`、`kanban-ipc::server`、`kanban-runner::cli` 三处的既有错误分类（如 `QueryError::Protocol` vs `QueryError::Refused`），确保现有单测断言 100% 不退化。

---

## 4. 验收标准

1. `yi-agent-plugin-wire` crate 仅依赖 `serde` + `serde_json`，提供 `MAX_FRAME_BYTES`、`PluginQueryRequest`、`PluginQueryReply` 与编解码函数，且通过 `contracts/fixtures/plugin-query-protocol.json` 契约测试。
2. `yi-agent-supervisors/src/query_client.rs`、`yi-agent-kanban-ipc/src/server.rs`、`yi-agent-kanban-runner/src/cli.rs` 全部迁移至 `yi-agent-plugin-wire`，三处不再手写 `"plugin.query"` / `"plugin.result"` / `"plugin.error"` 拼装或解析代码。
3. `yi-agent-kanban-runner/Cargo.toml` 不引入任何重依赖（仍不依赖 `yi-agent-supervisors` 或运行期 `yi-agent-store`）。
4. `yi-agent-kanban-runner/src/service.rs` 已拆分为 `service/{mod,driver_step,merge_queue,quota,launch,leases,tests}.rs`（及可选 `lifecycle_tests.rs`），`dispatch.rs` / `cli.rs` 外部调用点零破坏，全部 380+ 单测与并发死锁测试全绿。
5. `docs/project-management/` 已登记新 crate `yi-agent-plugin-wire`。
6. 在 `yi-agent-rs/` 下 `cargo fmt --all`、`just ci-fast` 与 `just ci-full`（因新增 workspace member）全部通过。
