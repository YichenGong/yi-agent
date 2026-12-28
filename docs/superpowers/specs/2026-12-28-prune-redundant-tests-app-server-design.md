# `yi-agent-app-server` 低价值与冗余测试清理设计

- 日期：2026-12-28
- 范围：`yi-agent-rs/crates/yi-agent-app-server/`
- 目标：在零行为回归、完整保留协议契约与并发/持久化防线的前提下，清理约 130–150 个不必要、脆弱或高度冗余的测试用例。

---

## 1. 背景与问题

`yi-agent-app-server` 现有 107 个测试文件、1,803 个测试。整体协议与并发测试扎实，但有 4 类明显冗余：

1. **源码文本 / 注释匹配型（9 个，最脆弱）**：
   - `src/server/legacy_migration_tests.rs`（7 个：L138, 182, 251, 276, 304, 327, 339）：`include_str!` 切片生产源码后查调用名与局部变量字面量。
   - `src/rpc/mcp.rs:577`（`mcp_set_reloads_on_the_selected_thread_in_the_background`）：按源码字符串切片断言代码结构。
   - `src/server/tests/runtime_settings.rs:804`（`the_notification_pump_subscribes_between_baseline_and_catch_up`）：直接依赖源码中的中文注释 `// 补齐`。
2. **重言式 / 测外部 crate / 测测试 helper / 无断言冒烟（约 15 个）**：
   - `src/lead_gate.rs:115`（测外部 `yi_agent_flags` 默认值）、`src/ces_demo_gate.rs:47`（测测试专用 RAII guard）、`src/kanban_gate.rs:53` & `src/side_gate.rs:43`（断言恒 `true` 的常量函数）、`src/lead.rs:968`（常量 getter）、`src/broadcast.rs:1042,1064`（两个 `None` getter 合并）、`src/attachments.rs:376` & `src/session.rs:407`（无断言不 panic 冒烟）、`src/rpc/settings.rs:566` vs `src/server/tests/runtime_settings.rs:203` 同名重复。
3. **同构 gate 与布尔开关设置模板复制（约 40 个）**：
   - `lead_gate.rs`、`peer_gate.rs`、`persistent_gate.rs`、`preview_gate.rs` 四份拷贝同一套闭包转发逻辑（约 12–14 个可提取公共宏/helper 收口）。
   - `src/settings_store.rs:937-1055`：4 个布尔开关（`dynamic_island`、`inference_telemetry`、`live_stage`、`ces_demo`）各写 2 条同构测试（8→1 表驱动）。
   - `src/server/tests/model_settings.rs:1752-1913`：同 4 个布尔开关各写 read/write/reject 3 条（12→3 表驱动），外加 `relay_url` 5→2、`thread_set_model` 2→1。
4. **Protocol / RPC / Store / Translate 近似重复族（约 65–85 个可压缩）**：
   - `src/protocol.rs`：约 25 个“构造 `Notification::X` → `to_value` → 断言 `method` + 单字段”的复制模板合并为 1–2 个表驱动测试。
   - `src/rpc/model/ops.rs`：6 条“坏输入不落盘”模板合并为 1 条表驱动；`unknown_method_is_method_not_found` 在 `mcp.rs`/`model/ops.rs`/`onboarding.rs`/`skill.rs` 4 处重复。
   - `src/thread_store/tests.rs`：8 条未知 thread id 负向用例合并为 1 条循环；3 条 partial checkpoint 清理合并为 1 条；6 条纯 serde default/roundtrip 样板合并为 1–2 条。
   - `src/translate.rs`（done/tool_exit/usage 近似族）、`src/server/tests/thread_index.rs`、`src/rpc/mcp.rs`（L348/360）、`src/attachments.rs`（L468/484）、`src/git_diff.rs`（若仍存在，`resolve_base` 3 条合并；若已被前序合并移除则跳过）。

---

## 2. 红线（严禁触碰）

- `src/protocol.rs` 的错误码防碰撞、`None` 省略与 `null` 语义、`Side*` `deny_unknown_fields`、`delivery()`/`thread_key()` 路由语义。
- `src/protocol_responses.rs` 全部 wire 快照测试。
- `src/server/tests/turn.rs`、`reliability.rs`、`compact_blocking.rs`、`thread_lifecycle.rs`、`src/broadcast.rs` 慢消费者与背压测试。
- `src/thread_store/tests.rs` 的 `driver_restore_*`、partial turn 崩溃恢复、并发与锁测试。
- `src/attachments.rs` 路径穿越与 manifest 注入、`image_upload.rs`、`session_sandbox.rs`、`pairing.rs`、`legacy_migration_tests.rs:1-91` 纯函数迁移测试。
- `src/rpc/side/tests.rs`（仅删硬编码长度数字 `assert_eq!(all.len(), 4)`，保留双向集合一致校验）与 `src/rpc/thread/mod.rs:76` 数据基线校验。

---

## 3. 验收标准

1. `cd yi-agent-rs && cargo fmt --all -- --check` 通过。
2. `cd yi-agent-rs && just test-crate yi-agent-app-server` 与 `just ci-fast` 全绿。
3. 测试用例总数净减少 120–150 个，0 生产代码行为变更。
