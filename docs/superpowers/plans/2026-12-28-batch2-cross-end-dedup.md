# 第二批清理 C：跨端双份维护收口（实现 Plan）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 收口 CLI 与 `app-server` 重复的轮次落盘及 `/clear` 清理编排，并为灵动岛建立跨端共享几何常量与协议模型契约测试（不引入新 Cargo 依赖）。

**Architecture:**
- 在 `yi-agent-app-server::thread_store` 内新增无 RPC 依赖的 `turn_commit` 公共入口（`prepare_turn_record` + `ThreadStore::clear_history`），供 `app-server` 与 `yi-agent` CLI 共用，保留 `thread_store` 所在 crate 不动。
- 在 `desktop/src/lib/island/` 下新增 `geometry.json` 与 `model-contract.json`，前端 TS 通过 JSON import 消费，Rust `desktop/src-tauri/src/island.rs` 通过 `include_str!` + `serde_json` 消费与校验，并删除 `model.ts` 中零引用的 `ISLAND_WIDTH_PX` 死常量。

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent`, `desktop/src-tauri`), TypeScript / React / Vitest (`desktop/`).

**Spec:** `docs/superpowers/specs/2026-12-28-batch2-cross-end-dedup-design.md`

---

## Task 1: 在 `yi-agent-app-server::thread_store` 抽取 `prepare_turn_record` 与 `clear_history`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turn_commit.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs`

- [x] **Step 1: 编写 `turn_commit.rs` 与单元测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turn_commit.rs` 实现：
- `OpeningUserPrompt<'a>`、`TurnRecordInput<'a>`、`PreparedTurnRecord`、`prepare_turn_record(input: TurnRecordInput<'_>) -> PreparedTurnRecord`
- `ClearHistoryMetaReport` 与 `ThreadStore::clear_history(&self, thread_id: &str) -> std::io::Result<ClearHistoryMetaReport>`

在同文件 `#[cfg(test)] mod tests` 编写单测覆盖：
1. `prepare_turn_record` 正确在队首补齐 `Item::UserMessage` 并保留全部 `completed_items`；
2. `prepare_turn_record` 修复未配对 `tool_use` 并返回准确的 `repaired_unpaired_tool_uses` 计数；
3. `preserve_thinking == false` 时剥离 thinking 块，`true` 时原样保留；
4. `ThreadStore::clear_history` 顺序清空对话、`content_epoch` 递增、且 `last_item_id` 被置为 `None`。

- [x] **Step 2: 在 `thread_store/mod.rs` 注册并 re-export**

在 `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs` 增加 `mod turn_commit;` 并 `pub use turn_commit::{ClearHistoryMetaReport, OpeningUserPrompt, PreparedTurnRecord, TurnRecordInput, prepare_turn_record};`。

- [x] **Step 3: 运行定向测试验证**

```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(turn_commit)'
```

Expected: 新增单测全部 PASS。

---

## Task 2: `app-server` 的 `persist.rs` 与 `command.rs` 接入公共入口

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/persist.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs`

- [x] **Step 1: 改造 `persist.rs:116-157`**

将 `persist_and_finish_turn` 中手工构造 `Item::UserMessage`、`repair_unpaired_tool_uses`、`strip_thinking` 和拼装 `TurnLine::Turn` 的逻辑替换为调用 `crate::thread_store::prepare_turn_record`：
- 当 `user_prompt` 为 `Some(prompt)` 时，构造 `OpeningUserPrompt { item_id: format!("user-{}", turn_id.unwrap_or("session-command")), text: prompt, attachments: user_attachments.to_vec(), images: user_image_refs.to_vec(), links: user_links.to_vec() }`；
- 若 `prepared.repaired_unpaired_tool_uses > 0`，保留原有 `[app-server] repaired ...` stderr 日志；
- `let record = prepared.record;` 保持后续落盘、checkpoint、meta 记账与广播逻辑完全不变。

- [x] **Step 2: 改造 `command.rs:242-261`**

将 `SessionCommand::Clear` 中三段手写 `store.truncate` / `store.bump_content_epoch` / `store.set_last_item_id` 替换为调用 `store.clear_history(thread_id)`：
- `Err(e)` 时打印原有 `[app-server] failed to truncate thread log ...`；
- `Ok(report)` 时若 `report.bump_epoch_error` 或 `report.clear_last_item_id_error` 为 `Some(e)`，分别打印原有 stderr 日志，不中断 `/clear` 成功路径。

- [x] **Step 3: 运行 `yi-agent-app-server` 全量测试**

```bash
cd yi-agent-rs && just test-crate yi-agent-app-server
```

Expected: 全绿，零回归。

---

## Task 3: CLI 的 `turn_log.rs` 与 `session_store.rs` 接入公共入口

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/turn_log.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/session_store.rs`
- Modify (如签名微调): `yi-agent-rs/crates/yi-agent/src/main.rs`（仅检查 `append_turn` / `TurnLog::finish` 调用点）

- [x] **Step 1: 为 CLI `/clear` 补写失败测试（验证 `last_item_id` 被清空）**

在 `yi-agent/src/session_store.rs` 的测试模块中新增测试：先写入一轮并设置 `last_item_id`，调用 `session.clear()` 后读取 `ThreadMeta`，断言 `content_epoch == 1` 且 `last_item_id.is_none()`。先运行确认旧实现下失败。

- [x] **Step 2: 改造 `session_store.rs::clear` 与 `append_turn`、`turn_log.rs`**

1. `TuiSessionStore::clear` 改为调用 `self.store.clear_history(&self.thread_id)?`；若 `report.bump_epoch_error` 或 `report.clear_last_item_id_error` 有错误，返回第一个 `Err`。
2. `TurnLog::finish` 与 `TuiSessionStore::append_turn` 统一走 `yi_agent_app_server::thread_store::prepare_turn_record`：
   - 不再在 `turn_log.rs` 中重复手工构造 `Item::UserMessage`；
   - `TuiSessionStore::append_turn` 经 `prepare_turn_record` 获得 `repair_unpaired_tool_uses` 保护与一致的 `TurnLine::Turn` 构造；
   - 保留 `TurnLog::feed` 中 `Cancelled` 将 open tool 标回 `ToolStatus::Running` 的 TUI 专属逻辑。
3. 核对 `yi-agent/src/main.rs` 中 `TurnLog::finish` 与 `append_turn` 调用点（约 `:2820`、`:4316`）保持编译和行为一致。

- [x] **Step 3: 运行 `yi-agent` 全量测试**

```bash
cd yi-agent-rs && just test-crate yi-agent
```

Expected: 新增 `/clear` 测试与既有全部测试 PASS。

---

## Task 4: 灵动岛死常量清理、共享几何 `geometry.json` 与双端模型契约 `model-contract.json`

**Files:**
- Modify: `desktop/src/lib/island/model.ts`
- Create: `desktop/src/lib/island/geometry.json`
- Modify: `desktop/src/lib/island/notch.ts`
- Create: `desktop/src/lib/island/model-contract.json`
- Create: `desktop/src/lib/island/contract.test.ts`
- Modify: `desktop/src-tauri/src/island.rs`

- [x] **Step 1: 删 `model.ts` 零引用死常量**

删除 `desktop/src/lib/island/model.ts:77-87` 的 `ISLAND_WIDTH_PX = 472` 及其过时注释块。用 `grep` 确认全仓无残留引用。

- [x] **Step 2: 创建 `desktop/src/lib/island/geometry.json` 并接入 TS 与 Rust**

1. 创建 `desktop/src/lib/island/geometry.json`：
```json
{
  "earWidth": 10,
  "bodyWidth": 472,
  "compactWingWidth": 84,
  "compactNoNotchBodyWidth": 200,
  "compactMinHeight": 32,
  "expandedNoNotchTopPadding": 10
}
```
2. 修改 `desktop/src/lib/island/notch.ts`：`import geometry from "./geometry.json";`，将 6 个常量改由 `geometry` 派生，保持所有导出名与数值不变。
3. 修改 `desktop/src-tauri/src/island.rs`：
   - 定义内部 `#[derive(Deserialize)] struct IslandGeometry`（`#[serde(rename_all = "camelCase")]`）；
   - 通过 `include_str!("../../src/lib/island/geometry.json")` + `OnceLock` 提供 `fn initial_dimensions() -> (f64, f64)`，返回 `(compact_no_notch_body_width + 2.0 * ear_width, compact_min_height)`；
   - `ensure_window` 中替换原手写 `INITIAL_WIDTH` / `INITIAL_HEIGHT` 为 `let (initial_width, initial_height) = initial_dimensions();`；
   - 更新单测 `initial_width_matches_the_compact_no_notch_width` 直接断言 `initial_dimensions() == (220.0, 32.0)` 且等于 `geometry.json` 推导值。
   - 确认 `desktop/src-tauri/Cargo.toml` 无任何改动。

- [x] **Step 3: 创建 `desktop/src/lib/island/model-contract.json` 与双端契约测试**

1. 创建 `desktop/src/lib/island/model-contract.json`，含 `fullModel`、`legacyModelWithoutSlot`、`emptyModel`、`notchScreen`、`noNotchScreen`。
2. 创建 `desktop/src/lib/island/contract.test.ts`，验证 TS 侧：
   - `geometry.json` 与 `notch.ts` 导出常量完全一致；
   - `model-contract.json` 中 `emptyModel` 使 `islandModelIsEmpty` 为 `true`，`fullModel` 为 `false`；
   - `computeCompactSize(contract.notchScreen)` 与 `computeCompactSize(contract.noNotchScreen)` 返回预期尺寸。
3. 在 `desktop/src-tauri/src/island.rs` 的 `#[cfg(test)] mod tests` 新增契约测试：
   - 用 `include_str!("../../src/lib/island/model-contract.json")` 反序列化 `fullModel`、`legacyModelWithoutSlot`（断言三条目的 `slot == "local"`）、`emptyModel`（断言 `is_empty()`）、`notchScreen`、`noNotchScreen`，并验证序列化往返键名一致。

- [x] **Step 4: 运行前端与 Tauri Rust 定向验证**

```bash
cd desktop && npm test -- --run src/lib/island/ src/island.test.tsx src/components/DynamicIsland.test.tsx && npm run build
cargo test --manifest-path desktop/src-tauri/Cargo.toml island
```

Expected: Vitest、Vite build、`cargo test` 全部 PASS。

---

## Task 5: 最终门禁验证与进度文档同步

**Files:**
- Modify (如对应模块条目有需补充处): `docs/project-management/README.md` 及相关模块进度文档（若无条目变更可跳过）

- [x] **Step 1: 格式化与完整 CI**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
```

Expected: `just ci` 全绿，无 clippy 警告，无未格式化文件。

- [x] **Step 2: 最终检查 git status 与 diff**

确认无临时文件残留、`desktop/src-tauri/Cargo.toml` 未被修改、`yi-agent-paths` 仍保持零第三方依赖。
