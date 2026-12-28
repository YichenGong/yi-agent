# `yi-agent-app-server` 低价值与冗余测试清理 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 清理 `yi-agent-app-server` 中约 130–150 个脆弱、重言式或高度重复的测试用例，在零覆盖损失的前提下显著降低维护成本。

**Architecture:** 分 3 个独立任务推进：Task 1 删除 9 个 `include_str!` 源码文本测试与重言式/无断言用例；Task 2 将 gate 家族与布尔 UI 设置开关的复制模板表驱动化；Task 3 将 `protocol.rs`、`rpc/model/ops.rs`、`thread_store/tests.rs`、`translate.rs` 等近似重复族收口为表驱动。

**Tech Stack:** Rust, `cargo nextest`, `just test-crate yi-agent-app-server`, `just ci-fast`.

## Global Constraints

- 严禁修改任何生产逻辑（仅清理/重构 `#[cfg(test)]` 与测试文件；允许抽取 `#[cfg(test)]` helper 消除重复）。
- 若某个提及的文件（如 `src/git_diff.rs`）在当前 `HEAD` 已被前序卡片删除，跳过该项并在 commit 备注中说明即可，不要强行恢复。
- 严禁触碰红线测试：错误码/wire 快照、并发/取消/背压、`driver_restore_*`、安全边界、纯函数迁移测试。
- 每个 Task 提交前跑 `cargo fmt --all` 和 `just test-crate yi-agent-app-server`，全部完成后跑 `just ci-fast`。

**Spec:** `docs/superpowers/specs/2026-12-28-prune-redundant-tests-app-server-design.md`

---

### Task 1: 删除 9 个 `include_str!` 源码扫描测试与重言式/无断言用例

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/legacy_migration_tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mcp.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/runtime_settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ces_demo_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/attachments.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/side/tests.rs`

- [x] **Step 1: 删除 9 个源码文本/注释扫描测试**

1. `src/server/legacy_migration_tests.rs`：保留 L1-91 的纯函数迁移行为测试，删除 7 个使用 `include_str!` 切片生产源码的测试（`every_production_entry_runs_the_migration_at_startup`、`every_production_entry_cleans_up_the_legacy_watchman`、`the_resident_watch_loop_stays_budgeted`、`the_ws_test_seam_does_no_startup_work`、`the_startup_migration_runs_both_model_and_settings_migrations`、`the_ws_entry_runs_the_startup_migration`、`the_migration_does_not_depend_on_the_boards_crate`）及未使用的 `production_source()` helper。
2. `src/rpc/mcp.rs`：删除 `mcp_set_reloads_on_the_selected_thread_in_the_background`（L577，按源码字符串切片）。
3. `src/server/tests/runtime_settings.rs`：删除 `the_notification_pump_subscribes_between_baseline_and_catch_up`（L804，依赖注释 `// 补齐`）。

- [x] **Step 2: 清理重言式、常量函数与无断言用例**

1. `src/lead_gate.rs`：删除 `a_dev_build_without_the_file_reports_off`（测外部 `yi_agent_flags` 默认值）。
2. `src/ces_demo_gate.rs`：删除 `gate_guard_sets_and_resets_to_false`（仅测测试用 RAII guard）。
3. `src/kanban_gate.rs` & `src/side_gate.rs`：删除 `the_process_environment_entry_is_always_on`（断言恒 `true` 常量函数）。
4. `src/broadcast.rs`：合并 `compression_defaults_to_none`（L1042）与 `compression_for_an_unknown_client_is_none`（L1064）为 1 条。
5. `src/lead.rs`：删除 `ask_lead_is_read_only`（纯常量 getter）。
6. `src/attachments.rs`：删除 `removing_a_missing_thread_is_a_no_op`（无断言不 panic）；合并 `manifest_name_collapses_runs_of_spaces`（L484）到 `manifest_name_collapses_whitespace_and_is_quoted`（L468）。
7. `src/session.rs`：删除 `refusing_a_hot_apply_command_is_silent_and_does_not_panic`（无断言冒烟）。
8. `src/rpc/side/tests.rs`：移除硬编码数字 `assert_eq!(all.len(), 4)`，保留双向集合一致断言。

- [x] **Step 3: 格式化并运行 crate 测试**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-app-server
```
Expected: 全部 PASS，无未使用导入/函数 clippy 警告。

- [x] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-app-server/
git commit -m "test(app-server): remove source-text regex tests and tautological cases"
```

---

### Task 2: 收口 gate 家族与布尔 UI 设置开关的复制模板

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/peer_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/persistent_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/preview_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/runtime_settings.rs`

- [x] **Step 1: 压缩 4 个 gate 模块重复测试**

在 `lead_gate.rs`、`peer_gate.rs`、`persistent_gate.rs`、`preview_gate.rs` 中，将各自重复的 `gate_closure_reflects_live_flips` / `missing_gate_fails_closed` / `an_injected_value_wins` / `a_missing_value_means_off` / `the_flag_name_matches_the_registry` 合并为每个模块 1 条综合行为测试（覆盖默认关闭、注入覆盖、动态翻转），删除冗余副本（净减约 12–14 条）。

- [x] **Step 2: 将 `settings_store.rs` 与 `model_settings.rs` 的 4 布尔开关与 `relay_url` 表驱动化**

1. `src/settings_store.rs`：将 `dynamic_island`、`inference_telemetry`、`live_stage`、`ces_demo` 的 4×2=8 条 `defaults_to_off_and_round_trips` / `falls_back_to_off_on_broken_or_non_bool` 合并为 1 条表驱动测试；将 `saving_the_relay_url_leaves_no_temp_file_behind` 并入通用原子写临时文件清理测试；将两处同名 `missing_file_defaults_to_auto` 改名为区分类型。
2. `src/server/tests/model_settings.rs`：将 4 个布尔开关的 12 条 `ui_settings_read/write/reject` 压缩为 3 条表驱动测试（默认读、写入+广播、拒绝非布尔）；将 `relay_url` 5 条合并为 2 条；将 `thread_set_model_persists_and_reports_the_effective_model` 与 `thread_set_model_to_null_clears_the_override` 合并为 1 条生命周期测试。
3. 核对 `src/rpc/settings.rs:566` 与 `src/server/tests/runtime_settings.rs:203` 同名 `a_live_read_reports_capability_origin_and_health`，若完全重复则保留集成路径一条、删除重复项。

- [x] **Step 3: 格式化并运行测试**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-app-server
```
Expected: 全部 PASS。

- [x] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-app-server/
git commit -m "test(app-server): consolidate gate and boolean UI settings test matrices"
```

---

### Task 3: 将 `protocol.rs`、`rpc/model/ops.rs`、`thread_store/tests.rs`、`translate.rs` 近似族表驱动化

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mcp.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/onboarding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/skill.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`

- [x] **Step 1: 合并 `protocol.rs` 通知形状复制模板**

保留所有含 `delivery()`/`thread_key()` 路由语义、`None` 省略、`null` 语义、错误码防碰撞与 `deny_unknown_fields` 的测试；将约 20–25 个纯“构造 `Notification::X` → `to_value` → 断言 `method` + 单字段”用例合并为 1–2 个表驱动测试。

- [x] **Step 2: 合并 `rpc/model/ops.rs` 与 `rpc/*.rs` 负向模板**

1. `src/rpc/model/ops.rs`：将 6 条“坏输入拒绝且不落盘”（empty name、non-string api_key、unknown api_style、unknown reasoning_effort、invalid context_length、invalid input）合并为 1 条表驱动测试。
2. `src/rpc/mcp.rs`：合并 `set_rejects_a_server_scope_without_a_name` 与 `set_rejects_an_unknown_server` 为 1 条。
3. 核对 `mcp.rs`/`model/ops.rs`/`onboarding.rs`/`skill.rs` 4 处的 `unknown_method_is_method_not_found`，若为相同分发框架测试则仅保留 1 处代表或合并。

- [x] **Step 3: 合并 `thread_store/tests.rs`、`translate.rs` 与 `thread_index.rs` 近似族**

1. `src/thread_store/tests.rs`：
   - 8 条未知 thread id 负向用例（`rename`/`set_title_if_unchanged`/`set_permission_mode`/`set_pin_seq`/`set_tag`/`mark_read`/`bump_content_epoch`/`load_missing`）合并为 1 条循环测试；
   - 3 条 partial checkpoint 清理（`clear_partial`/`delete`/`truncate`）合并为 1 条；
   - 6 条纯 serde roundtrip/default 样板（`turn_usage_*`、`permission_mode_*`、`meta_without_driver_fields_*`）合并为 1–2 条参数化测试。
2. `src/translate.rs`：将 `done_end_turn`/`done_max_turns`、`tool_exit_zero`/`nonzero`/`timeout`、`usage_emits`/`missing_cache_tokens` 分别合并为表驱动测试。
3. `src/server/tests/thread_index.rs`：合并 `set_tag_persists_and_reports_in_list` 与 `set_tag_null_clears`；若 `thread_diff_read_rejects_unknown_thread` 仍存在则与 `thread_view_read_rejects_unknown_thread` 合并。

- [x] **Step 4: 格式化并跑 `just ci-fast`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: fmt、clippy、`test-affected`、`secret-check` 全部 PASS。

- [x] **Step 5: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-app-server/
git commit -m "test(app-server): table-drive protocol, rpc, thread_store, and translate suites"
```
