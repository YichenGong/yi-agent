# Rust ↔ TypeScript 协议全量 `ts-rs` 化与桌面 Bridge 契约收口设计规范

日期：2026-12-13  
状态：Approved

## 1. 背景与问题

当前桌面端（TypeScript / Tauri）与 `yi-agent-app-server`（Rust）之间仍存在三类跨语言重复契约：

1. **`desktop/src/lib/protocol.ts` 仍有大量手写线类型**：
   - 虽然已有 38 个类型由 `ts-rs` 生成到 `desktop/src/lib/generated/` 并受 `just bindings-check` 保护，但 `protocol.ts:73-482` 仍保留了二十余个手写接口/联合类型。
   - **第一层（`app-server` 自有类型）**：
     - 已有 1:1 Rust 结构体但未加 `#[derive(TS)]`：`git_diff.rs` 中的 `CommitInfo`、`FileStat`、`ThreadDiff`。
     - 目前在 Rust 侧用裸 `serde_json::json!({...})` 拼装、无强类型定义：`ThreadSummary`、`SessionGroup`、`WorkspaceGroup`、`ListAllResponse`、`Workspace`、`ThreadClearParams`/`ThreadClearResult`、`ThreadCompactParams`/`ThreadCompactResult`、`DiffTextResult`、`AgentChildrenListResult`、`AgentTraceSnapshotResult`、`AgentCancelPreviewResult`、`WireUsage`、`WireTotals`、`WireSubagentTotals`。
   - **第二层（源类型位于 `yi-agent-core` / `yi-agent-tools`）**：
     - `RetryCause`、`PermissionKind`、`ApprovalRequest.params`、`Decision`、`ProcessStatus`、`ProcessInfo`（镜像 `ManagedProcessSnapshot`）、`ProcessListResult`、`ProcessReadResult`。
     - 项目既定分层约束：`ts-rs` **只**引入在 `yi-agent-app-server`，`core`/`runtime`/`tools` 不引入 `ts-rs`。

2. **桌面 Bridge 事件名双端手写**：
   - `desktop/src-tauri/src/bridge.rs:354`：`format!("app-server://{kind}/{}", slot.as_str())` 与 `"local"`。
   - `desktop/src/lib/slots.ts:14-19`：`LOCAL_SLOT = "local"` 与 `` `app-server://${kind}/${slot}` ``。

3. **远程命令闸门靠源码文本扫描守卫**：
   - `desktop/src-tauri/src/bridge.rs:1011-1374` 在 5 个 `remote_*` `#[tauri::command]` 中手写 `remote_gate()?;`，并在 `:1573` 用 `include_str!("bridge.rs")` 做脆弱的字符串查找测试。

## 2. 全局约束（Global Constraints）

- **`ts-rs` 单层依赖约束**：`ts-rs` 只保留在 `yi-agent-app-server/Cargo.toml`，绝不向 `yi-agent-core`、`yi-agent-tools`、`yi-agent-runtime` 添加 `ts-rs`。
- **线格式零破坏性变更**：所有新类型化/镜像类型的 JSON 序列化结果必须与现有服务端输出及前端既有类型完全兼容（包括 `snake_case`/`camelCase` 命名、可选字段 `skip_serializing_if = "Option::is_none"` + `#[ts(optional)]`、所有 `i64`/`u64`/`usize` 标注 `#[ts(type = "number")]` 以避免生成 `bigint`）。
- **ETag 稳定性**：`thread/listAll` 的 `compute_list_etag` 必须继续输出确定性哈希（先转为 `serde_json::Value`（底层 `BTreeMap`）再序列化计算 SHA-256）。
- **`bindings-check` 覆盖**：所有新生成的 `.ts` 文件位于 `desktop/src/lib/generated/`，由现有 `just bindings-check` 自动校验。
- **MSRV**：遵循 workspace `rust-version = "1.89"`、`edition = "2024"`。

## 3. 设计方案

### 3.1 第一层：`app-server` 自有响应全量类型化 + `#[derive(TS)]`

1. **`git_diff.rs` 直接导出**：
   - `CommitInfo`、`FileStat`、`ThreadDiff`（`#[ts(rename = "ThreadDiffResult", export_to = "...")]`）加 `#[derive(TS)]`，数值字段标 `#[ts(type = "number")]`。
2. **`protocol.rs`（或拆分 `protocol_responses.rs` 子模块，由 `protocol.rs` re-export）新增强类型线结构**：
   - `ThreadSummary`（对齐 `protocol.ts:132-197` 全部字段与 optional 语义，`permission_mode` 用已有的 `ThreadPermissionMode` 或 `String` 严格匹配现有 `ThreadMode` 联合类型）
   - `SessionGroup`、`WorkspaceGroup`、`ListAllResponse`（tagged/untagged union 对齐 `{ unchanged: true; etag?: string } | { unchanged?: false; groups; pinned?; etag?; running_subagents? }`）
   - `Workspace`
   - `ThreadClearParams`、`ThreadClearResult`
   - `ThreadCompactParams`、`ThreadCompactResult`（`status` 为强类型枚举 `"compacted" | "not_reduced" | "failed"`）
   - `DiffTextResult`
   - `AgentChildrenListResult`、`AgentTraceSnapshotResult`、`AgentCancelPreviewResult`
   - `WireUsage`、`WireTotals`、`WireSubagentTotals`
3. **RPC 处理器替换裸 `json!({...})`**：
   - `rpc/thread/content/list_all.rs`、`rpc/thread/content/diff_read.rs`、`rpc/thread/settings/mod.rs`、`rpc/workspace.rs`、`rpc/agent.rs`、`rpc/thread/content/mod.rs` 改为构造上述强类型 struct 后 `serde_json::to_value(...)` 返回。

### 3.2 第二层：`core` / `tools` 源类型在 `app-server` 建 `*Wire` 镜像 + 等价测试

沿用 `protocol.rs` 中已有的 `SideStatusWire` / `ContextUsageSourceWire` 模式：

- 在 `protocol.rs` 定义并 `#[derive(TS)]` 导出：
  - `RetryCause`（导出名 `RetryCause`）+ `From<core::RetryCause>`
  - `PermissionKind`（导出名 `PermissionKind`）+ `From<core::PermissionKind>`
  - `ApprovalRequestParams`（供 `protocol.ts` 的 `ApprovalRequest` 组合，保留前端独有的 `sourceSlot?: string`）
  - `Decision`（导出名 `Decision`）+ `TryFrom` / `Into`
  - `ProcessStatus`、`ProcessInfo`、`ProcessListResult`、`ProcessReadResult`（镜像 `yi-agent-tools` 的 `ManagedProcessSnapshot` 等）+ `From` 转换
- **防漂移守卫测试**：在 `yi-agent-app-server` 中为每个第二层镜像类型编写单元测试，分别将源类型与镜像类型 `serde_json::to_value`，断言序列化结果逐字段相等（并覆盖每个枚举变体）。

### 3.3 `desktop/src/lib/protocol.ts` 收敛

- 将全部服务端线类型替换为 `export type { ... } from "./generated/..."`。
- `protocol.ts` 仅保留：
  1. 纯前端归一化视图态类型：`Usage`、`UsageTotals`、`SubagentTotals`、`NO_SUBAGENTS` 及 `wire*To*` / `hasSubagentUsage` 转换函数；
  2. 带客户端路由戳的组合类型：`export interface ApprovalRequest { id: string; sourceSlot?: string; params: ApprovalRequestParams }`。

### 3.4 桌面 Bridge 事件名契约与 `remote_gate` 编译期收口

1. **事件名共享契约**：
   - 新增单一契约文件 `desktop/bridge-events.json`（或 `desktop/src/lib/bridgeContract.json`），定义：
     ```json
     {
       "scheme": "app-server://",
       "localSlot": "local",
       "kinds": ["message", "request", "status"]
     }
     ```
   - `desktop/src/lib/slots.ts` 直接 import 该 JSON（Vite 原生支持），`LOCAL_SLOT`、`SlotEventKind`、`eventName()` 全部派生自该契约。
   - `desktop/src-tauri/src/bridge.rs` 用 `include_str!("../../bridge-events.json")`（在 `LazyLock` / 单元测试中校验 `EVENT_SCHEME`、`LOCAL_SLOT` 与 `EventKind` 枚举全部与 JSON 一致），彻底消除双端手写漂移。
2. **`remote_gate` 编译期令牌收口**：
   - 引入私有零大小令牌 `struct RemoteGateToken(());`，唯一构造入口为 `fn remote_gate() -> Result<RemoteGateToken, String>`。
   - 所有需闸门的 `remote_*` 命令体逻辑抽成接收 `_gate: RemoteGateToken` 的私有 helper（或统一通过 `macro_rules! gated_remote_command!` 声明），使"漏调闸门"成为**编译错误**而非字符串测试失败。
   - 替换 `bridge.rs:1572` 的 `include_str!("bridge.rs")` 文本审计测试为行为级单元测试（关闭开关时调用每个远程命令均返回拒绝错误；清理命令 `remote_disconnect`/`kill_remote_slots`/`remote_enabled` 保持放行）。

## 4. 非目标（Non-Goals）

- 不重构前端状态管理（另有独立卡 `2026-12-13-desktop-state-architecture`）。
- 不引入 OpenAPI / JSON-RPC 全量方法注册表代码生成（仅覆盖现有 `ts-rs` 类型链路与 `bridge.rs` 契约）。

## 5. 验证标准

- `cd yi-agent-rs && just bindings-check` 退出 0（生成物与提交物完全一致）。
- `yi-agent-app-server` 全部单测（含新增的 `*Wire` 序列化等价测试与 `listAll` ETag 回归测试）通过。
- `desktop/src-tauri` 全部 `cargo test` 通过（含事件契约一致性与远程闸门行为测试）。
- `cd desktop && npx tsc --noEmit && npm test && npm run build` 全部通过。
- `cd yi-agent-rs && just ci` 全绿。
