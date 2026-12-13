# Rust ↔ TypeScript 协议全量 `ts-rs` 化与桌面 Bridge 契约收口 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 `desktop/src/lib/protocol.ts` 中全部服务端线类型纳入 `yi-agent-app-server` 的 `ts-rs` 生成链路与 `just bindings-check` 保护，消除 `bridge.rs` 与 `slots.ts` 的事件名双端手写，并用编译期零大小令牌 `RemoteGateToken` 替代 `include_str!("bridge.rs")` 源码扫描。

**Architecture:** `ts-rs` 严格留在 `yi-agent-app-server` 单层；第一层直接类型化 `app-server` 自有响应并 `#[derive(TS)]`，第二层为 `core`/`tools` 源类型建 `*Wire` 镜像 + `serde_json::to_value` 等价单测；桌面端新增单一 JSON 事件契约文件 `desktop/bridge-events.json`，并在 `bridge.rs` 用私有令牌在编译期强制远程命令过闸。

**Tech Stack:** Rust (`ts-rs 11`, `serde`, `serde_json`, Tauri), TypeScript, Vite, Vitest/npm test.

## Global Constraints

- **`ts-rs` 单层依赖约束**：`ts-rs` 仅存在于 `yi-agent-app-server/Cargo.toml`，绝不引入到 `core`/`tools`/`runtime`。
- **线格式零破坏性变更**：JSON 字段名、大小写、可选语义（`skip_serializing_if = "Option::is_none"` + `#[ts(optional)]`）与数值类型（`#[ts(type = "number")]`）必须与现有协议 100% 兼容。
- **ETag 稳定性**：`thread/listAll` 的 `compute_list_etag` 必须继续先转为 `serde_json::Value`（`BTreeMap` 有序键）再计算 SHA-256。
- **`bindings-check` 覆盖**：全部生成文件输出到 `desktop/src/lib/generated/`，`just bindings-check` 必须退出 0。
- **MSRV**：`rust-version = "1.89"`、`edition = "2024"`。

---

### Task 1: 第一层——`git_diff` 与 `app-server` 自有响应类型化并接入 `ts-rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/git_diff.rs:26-65`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` (声明并 `pub use protocol_responses::*;`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/diff_read.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/settings/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/workspace.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/agent.rs`

**Interfaces:**
- Consumes: `protocol.rs` 已有 `ThreadStatus`、`AgentChild`、`AgentTraceRow` 与 `ts-rs` 导出路径约定。
- Produces: `desktop/src/lib/generated/` 新增 `CommitInfo.ts`、`FileStat.ts`、`ThreadDiffResult.ts`、`DiffTextResult.ts`、`ThreadSummary.ts`、`SessionGroup.ts`、`WorkspaceGroup.ts`、`ListAllResponse.ts`、`Workspace.ts`、`ThreadClearParams.ts`、`ThreadClearResult.ts`、`ThreadCompactParams.ts`、`ThreadCompactResult.ts`、`AgentChildrenListResult.ts`、`AgentTraceSnapshotResult.ts`、`AgentCancelPreviewResult.ts`、`WireUsage.ts`、`WireTotals.ts`、`WireSubagentTotals.ts`。

- [ ] **Step 1: 为 `git_diff.rs` 结构体加 `#[derive(TS)]` 并在 `protocol_responses.rs` 定义第一层响应结构与序列化快照测试**

- `git_diff.rs`：`CommitInfo`、`FileStat`、`ThreadDiff`（`#[ts(rename = "ThreadDiffResult")]`）加 `#[derive(TS)]`、`#[ts(export, export_to = "...")]`，`timestamp`/`additions`/`deletions` 加 `#[ts(type = "number")]`。
- `protocol_responses.rs`：逐字段按 `desktop/src/lib/protocol.ts` 定义上述 16 个响应/参数 struct/enum，确保 optional 字段带 `#[serde(skip_serializing_if = "Option::is_none")]` + `#[ts(optional)]`，数值字段带 `#[ts(type = "number")]`。
- 编写单元测试断言每个新 struct 的 `serde_json::to_value` 输出与既有 JSON 形状（含 `ListAllResponse` 命中/未命中 `ifNoneMatch` 两个分支）完全一致。

- [ ] **Step 2: 将各 RPC 处理器中的裸 `json!({...})` 替换为强类型 struct**

逐个替换 `list_all.rs`（保留 `compute_list_etag` 对 `serde_json::Value` 求摘要的确定性）、`diff_read.rs`、`settings/mod.rs`（`thread/compact`）、`workspace.rs`、`agent.rs`（`agent/children/list`、`agent/trace/read`、`agent/cancel/preview`）、`content/mod.rs`（`WireUsage`/`WireTotals`/`WireSubagentTotals`）。

- [ ] **Step 3: 导出 TS 绑定并运行 Rust 测试**

Run:
```bash
cd yi-agent-rs
cargo nextest run --all-features -p yi-agent-app-server export_bindings
just test-crate yi-agent-app-server
```
Expected: 生成新 `.ts` 文件且全部测试通过。

- [ ] **Step 4: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/generated
git commit -m "feat(app-server): type and export first-layer RPC response shapes via ts-rs"
```

---

### Task 2: 第二层——`core`/`tools` 源类型 `*Wire` 镜像、等价守卫测试与 `protocol.ts` 收敛

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/process.rs`
- Modify: `desktop/src/lib/protocol.ts`
- Modify: `desktop/src/lib/generated/*.ts`

**Interfaces:**
- Consumes: `yi_agent_core`（`RetryCause`、`PermissionKind`、`Decision` 等）、`yi_agent_tools`（`ManagedProcessSnapshot`、`ProcessStatus` 等）。
- Produces: `desktop/src/lib/generated/` 新增 `RetryCause.ts`、`PermissionKind.ts`、`ApprovalRequestParams.ts`、`Decision.ts`、`ProcessStatus.ts`、`ProcessInfo.ts`、`ProcessListResult.ts`、`ProcessReadResult.ts`；`desktop/src/lib/protocol.ts` 仅保留纯前端视图态类型与 helper。

- [ ] **Step 1: 在 `protocol_responses.rs` 编写第二层镜像与序列化等价测试（TDD）**

- 定义镜像类型并加 `#[derive(TS)]`（保持 `export_to` 到 `desktop/src/lib/generated/`）：
  - `RetryCauseWire`（`#[ts(rename = "RetryCause")]`）
  - `PermissionKindWire`（`#[ts(rename = "PermissionKind")]`）
  - `ApprovalRequestParams`
  - `DecisionWire`（`#[ts(rename = "Decision")]`）
  - `ProcessStatusWire`（`#[ts(rename = "ProcessStatus")]`，内部标记 `#[serde(tag = "state", rename_all = "snake_case")]`）
  - `ProcessInfoWire`（`#[ts(rename = "ProcessInfo")]`）、`ProcessListResult`、`ProcessReadResult`
- 实现对应 `From<SourceType>`，并编写单元测试 `wire_mirrors_match_source_json_exactly`：覆盖每个枚举变体与结构体，断言 `serde_json::to_value(source) == serde_json::to_value(Wire::from(source))`。

- [ ] **Step 2: 导出绑定并收敛 `desktop/src/lib/protocol.ts`**

- 运行 `export_bindings` 生成第二层 `.ts` 文件。
- 更新 `desktop/src/lib/protocol.ts`：
  - 将全部服务端线类型替换为 `export type { ... } from "./generated/..."`。
  - 仅保留前端归一化视图态 `Usage`、`UsageTotals`、`SubagentTotals`、`NO_SUBAGENTS`、`hasSubagentUsage`、`wireTotalsToTotals`、`wireSubagentTotalsToTotals`、`wireUsageToUsage`，以及带 `sourceSlot?: string` 的 `ApprovalRequest` 组合接口。

- [ ] **Step 3: 校验 `bindings-check` 与前端类型检查、单测、构建**

Run:
```bash
cd yi-agent-rs && just bindings-check && just test-crate yi-agent-app-server
cd ../desktop && npx tsc --noEmit && npm test && npm run build
```
Expected: PASS

- [ ] **Step 4: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/protocol.ts desktop/src/lib/generated
git commit -m "refactor(protocol): generate all server wire types with ts-rs and slim protocol.ts"
```

---

### Task 3: 桌面 Bridge 事件名共享契约与 `RemoteGateToken` 编译期收口

**Files:**
- Create: `desktop/bridge-events.json`
- Modify: `desktop/src/lib/slots.ts`
- Modify: `desktop/src-tauri/src/bridge.rs:350-360,1010-1385,1565-1625`

**Interfaces:**
- Consumes: `desktop/bridge-events.json`（`{ "scheme": "app-server://", "localSlot": "local", "kinds": ["message", "request", "status"] }`）。
- Produces:
  - `desktop/src/lib/slots.ts` 保持既有导出 `LOCAL_SLOT`、`SlotEventKind`、`eventName` 签名不变。
  - `bridge.rs` 引入私有 `struct RemoteGateToken(());` 与 `fn remote_gate() -> Result<RemoteGateToken, String>`。

- [ ] **Step 1: 创建 `desktop/bridge-events.json` 并接入 `slots.ts`**

创建 `desktop/bridge-events.json`：

```json
{
  "scheme": "app-server://",
  "localSlot": "local",
  "kinds": ["message", "request", "status"]
}
```

更新 `desktop/src/lib/slots.ts` 直接 import `../../bridge-events.json`，由其派生 `LOCAL_SLOT`、`SlotEventKind` 与 `eventName(kind, slot)`。

- [ ] **Step 2: 在 `bridge.rs` 接入事件名契约校验与 `RemoteGateToken` 编译期闸门**

- 定义 `const EVENT_SCHEME: &str = "app-server://";`、`const LOCAL_SLOT: &str = "local";` 及 `enum EventKind { Message, Request, Status }`，新增单测 `bridge_event_constants_match_shared_json_contract` 解析 `include_str!("../../bridge-events.json")` 并断言三项完全一致。
- 引入私有 `struct RemoteGateToken(());`，修改 `fn remote_gate() -> Result<RemoteGateToken, String>`。
- 将 5 个受闸门保护的 `remote_*` 命令核心实现拆为接收 `_gate: RemoteGateToken` 的私有 helper（或统一由 `macro_rules! gated_remote_command!` 包装），使漏调闸门直接成为编译错误。
- 用行为级单测替换 `bridge.rs:1572` 的 `include_str!("bridge.rs")` 源码扫描测试：验证 `remote_gate()` 关闭时所有远程操作返回预期错误，且 `remote_disconnect` / `kill_remote_slots` / `remote_enabled` 仍可调用。

- [ ] **Step 3: 运行桌面 Rust + 前端测试与工作区 `just ci` 并提交**

Run:
```bash
cargo test --manifest-path desktop/src-tauri/Cargo.toml
cd desktop && npx tsc --noEmit && npm test && npm run build
cd ../yi-agent-rs && cargo fmt --all && just ci
```
Expected: PASS

```bash
git add desktop/bridge-events.json desktop/src/lib/slots.ts desktop/src-tauri/src/bridge.rs
git commit -m "refactor(desktop): share bridge event contract and enforce remote_gate at compile time"
```
