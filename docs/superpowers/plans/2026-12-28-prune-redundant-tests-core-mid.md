# Rust 核心与中层 Crate 低价值与冗余测试清理 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 清理 Rust 核心 3 crate（`yi-agent`、`yi-agent-core`、`yi-agent-runtime`）与中层 7 crate（`store`、`tools`、`llm`、`mcp`、`skills`、`subagent`、`supervisors`）中约 400–480 个脆弱、重言式或高度冗余的测试用例。

**Architecture:** 按 crate 边界划分为 4 个互不干扰的任务：Task 1 清理核心 3 crate 的源码扫描、重言式与复制族；Task 2 清理 `yi-agent-store` 空测试/重复委托并抽取 `tests/common/` 消除集成测试重复；Task 3 清理 `yi-agent-tools` 的 `blocklist`/`windows`/`path_util`/`fetch` 矩阵重复；Task 4 清理 `llm`/`mcp`/`skills`/`subagent`/`supervisors` 的冗余与脆弱文案断言。

**Tech Stack:** Rust, `cargo nextest`, `rstest`, `just test-crate`, `just ci-fast`.

## Global Constraints

- 严禁修改任何生产代码逻辑（仅编辑 `#[cfg(test)]` 模块与 `tests/` 目录）。
- 严禁触碰 `yi-agent-runtime/src/migrate.rs`（2027-01-01 计划性退役）。
- 严禁删除 `yi-agent-llm/tests/integration.rs` 与 `openai_integration.rs` 的跨 provider 镜像测试，以及 `openai/error.rs` 线上网关回归样例。
- 每个 Task 提交前必须运行 `cargo fmt --all` 与所改全部 crate 的 `just test-crate <crate>`；最终 Task 跑 `just ci-fast`。

**Spec:** `docs/superpowers/specs/2026-12-28-prune-redundant-tests-core-mid-design.md`

---

### Task 1: 清理 `yi-agent`、`yi-agent-core`、`yi-agent-runtime` 源码扫描、重言式与重复族

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/theme.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/notify/osc9.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/notify/bel.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/markdown.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/title.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/message.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/autonomy.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/tool.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/permission.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/provider.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/tests/tool_stream.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings.rs`

- [ ] **Step 1: 删除 `yi-agent` 的 16 处源码静态扫描并收口 derive/重复族**

1. `yi-agent/src/main.rs`（L4555-7830）：删除 15 个使用 `include_str!("main.rs")` 切片函数体并断言字面量/位置的测试。
2. `yi-agent/src/tui/theme.rs:731`：`probe_failure_writes_nothing` 保留 prong 1 运行时断言，删除 prong 2 的 `include_str!("theme.rs")` 源码扫描。
3. `yi-agent/src/config.rs`：将 clap derive 标志与默认值测试合并为 1 个表驱动 `cli_flag_matrix`。
4. `yi-agent/src/tui/notify/osc9.rs` & `bel.rs`：合并转义序列拼接断言，各保留 1 条 golden 字节序列测试。
5. `yi-agent/src/tui/app/tests.rs`：将 8 个权限弹窗按键测试（`permission_key_*` / `permission_enter_*` / `permission_other_keys_*`）抽 helper 合并为 1 个表驱动测试；将 2 个 `slash_popup_*` 滚动测试按 `height` 参数化合并为 1 个。
6. `yi-agent/src/tui/markdown.rs`：围栏边界 7 个用例合并为 2–3 个表驱动测试；`tui/title.rs` 5 个状态机用例合并为 2 个。

- [ ] **Step 2: 清理 `yi-agent-core` 重言式、derive 样板与重复族**

1. `src/message.rs`：7 个 serde derive/default roundtrip 合并为 1 个表驱动测试。
2. `src/autonomy.rs`：4 个 `Arc<AtomicBool>` get/set/clone 短测合并为 1 个。
3. `src/tool.rs`：保留 `tool_result_error_constructor`，其余纯构造器/getter 合并或删除。
4. `src/permission.rs`：删除 `default_config_is_all_false_and_empty` 与 `deserialize_empty_string_gives_default`（保留 IO 路径 `load_nonexistent_returns_default`）；将 13 个 `apply_decision` 落盘测试按 `Decision × blacklisted` 合并为 4–5 个表驱动测试。
5. `src/provider.rs`：删除 `provider_request_accepts_optional_request_id` 与 `default_abort_request_returns_false`；合并 `token_usage_carries_reasoning_tokens` 与 `token_usage_with_cache_fields`（保留 3 个 `prompt_total` 公式测试）。
6. `src/agent.rs`：删除 5 个 `*_is_constructible` / `agent_config_default_*` 重言式测试；将 4 个 `auto_compact_skipped_*` 合并为 1 个参数化测试。
7. `tests/tool_stream.rs`：删除 `test_tool_event_variants`（枚举自 `matches!`）；将 `test_default_call_stream_no_events` 并入 `src/tool.rs` 单测（若文件无剩余有价值测试则移除）。

- [ ] **Step 3: 清理 `yi-agent-runtime` 重复族（不动 `migrate.rs`）**

1. `src/config.rs`：将默认 compact 阈值与环境优先级 16 个重复测试合并为优先级矩阵 1 个 + 默认值 1 个 + sandbox 提升 1 个。
2. `src/settings.rs`：将 13 个 `parse_env_line` 小测合并为 2–3 个表驱动测试。

- [ ] **Step 4: 格式化并验证 3 个核心 crate**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-core && just test-crate yi-agent-runtime && just test-crate yi-agent
```
Expected: 3 个 crate 全部 PASS。

- [ ] **Step 5: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent yi-agent-rs/crates/yi-agent-core yi-agent-rs/crates/yi-agent-runtime
git commit -m "test(core): prune source-regex, tautological, and duplicated tests in core crates"
```

---

### Task 2: 清理 `yi-agent-store` 空测试、重复委托与集成测试共享 fixture

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-store/tests/common/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/paths.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/terminal.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/daemon_socket_contract.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`

- [ ] **Step 1: 清理 `yi-agent-store` 单元测试冗余**

1. `src/repository/mod.rs`：删除空函数体 `recycle_events_round_trip_through_name_and_parse`（L759）；删除与 `tests/schema_compat.rs:130` 重复且硬编码 `21` 的 `the_schema_ceiling_matches_the_latest_migration`（L1390）。
2. `src/paths.rs`：因 `from()` 直接委托 `scope::instance_home_from_env` 且 `scope.rs` 已全覆盖，将 `paths.rs` 中重复的 8 条规则测试精简为 1 条委托冒烟测试。
3. `src/terminal.rs`：将 6 条 None/空/空白/非法 JSON 变体合并为 2 条表驱动测试（正常 + 异常）。
4. `src/ipc/protocol.rs`：将 4 条“缺字段反序列化默认 None”的 serde 样板合并为 1 条表驱动测试（保留 `the_host_speaks_the_version_the_shared_contract_declares` 协议版本契约）。

- [ ] **Step 2: 抽取 `tests/common/mod.rs` 并精简集成测试重叠**

1. `tests/daemon_socket_contract.rs`：精简 `root_vector_and_fixture_schema_are_pinned`，保留 `daemon_socket()` 向量对照与 `max_socket_path_bytes` 对照，删去对 fixture 自身 schema 字面量的自证。
2. 新建 `tests/common/mod.rs`，将 `tests/runtime_ipc.rs` 与 `tests/runtime_coordinator.rs` 重复定义的 7 个 helper（`start`、`recovery_context`、`workspace_in`、`in_place_workspace`、`read_only_workspace`、`default_workspace_service`、`durable_context`）抽至共享模块。
3. 合并 `runtime_ipc.rs` 与 `runtime_coordinator.rs` 之间重复的基础 daemon 启动/spawn 冒烟，以及与 `repository/mod.rs` 单测重叠的 5 条旧库迁移用例（集成层仅保留 1 条端到端旧库打开迁移测试）。

- [ ] **Step 3: 格式化并验证 `yi-agent-store`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-store
```
Expected: 全部 PASS。

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-store
git commit -m "test(store): remove empty/duplicate unit tests and share integration fixtures"
```

---

### Task 3: 清理 `yi-agent-tools` 重复矩阵与无断言冒烟

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/blocklist.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/windows.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/path_util.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/web/fetch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/web/bocha.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/context.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/edit.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/write.rs`

- [ ] **Step 1: 删除无断言冒烟与合并 getter/setter**

1. `src/web/bocha.rs`：删除 `new_still_works`（仅测不 panic）。
2. `src/context.rs`：将 `new_initializes_cwd_to_root`、`set_cwd_updates_cwd`、`a_context_without_env_exposes_an_empty_session_env` 3 条 getter/setter 合并为 1 条。

- [ ] **Step 2: 将 `blocklist`、`windows`、`path_util`、`fetch`、`edit`/`write` 重复矩阵收口**

1. `src/shell/blocklist.rs`：核对 10 个 classic `blocks_*` 独立测试与下方 `#[rstest]` 测试的命令集合，把独有命令补进 `#[rstest]` 表后删除重复的 classic 独立 fn。
2. `src/shell/windows.rs`：将 5 个 `windows_sentinel_*` 与 7 个 `sentinel_filter_*` 合并为 2 个表驱动测试。
3. `src/fs/path_util.rs`：在完整保留逃逸与 Windows 安全边界的前提下，将重复的 relative/nested/dotdot/roots 矩阵合并为表驱动（净减 15–20 个独立 fn）。
4. `src/web/fetch.rs`：将 6 个 `strip_html_comments_*` 合并为 1 个表驱动测试。
5. `src/fs/edit.rs` & `src/fs/write.rs`：近似的 CRLF/LF 变体各合并为 2 条表驱动。

- [ ] **Step 3: 格式化并验证 `yi-agent-tools`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-tools
```
Expected: 全部 PASS。

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-tools
git commit -m "test(tools): deduplicate blocklist and table-drive path/shell/web test matrices"
```

---

### Task 4: 清理 `llm`、`mcp`、`skills`、`subagent`、`supervisors` 冗余与脆弱断言

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/channel.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/client.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/anthropic/client.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/http.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/types.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/anthropic/types.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/responses/types.rs`
- Modify: `yi-agent-rs/crates/yi-agent-llm/src/openai/error.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/tool.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/reload_tool.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/cache.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/tests/registration.rs`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/model.rs`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/loader.rs`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/system.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/binding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/manifest.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/refresh/describe/tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/tests/supervisor.rs`

- [ ] **Step 1: 清理 `yi-agent-llm`**

1. `openai/channel.rs`：删除 `channel_is_copy_and_eq` 与 `api_style_is_reused_from_core`；`http.rs`：删除 `building_a_client_does_not_panic_for_a_normal_url`。
2. `openai/client.rs` & `anthropic/client.rs`：合并重复的 `default_stream_timeout_is_five_minutes` 仅保留 1 处，删去 `default_base_url_carries_the_version_segment` 与 `transient_rejection_retry_budget_is_bounded` 纯常量断言。
3. `openai/types.rs`、`anthropic/types.rs`、`openai/responses/types.rs`：将同类 serde 形状测试收口为表驱动（净减 10–15 条）；`openai/error.rs` 仅合并 `real_maas_rejection_is_transient` 与 `the_same_marker_is_transient_on_any_server_side_status`（严禁删其他线上回归样例）。

- [ ] **Step 2: 清理 `yi-agent-mcp` 与 `yi-agent-skills`**

1. `mcp/config.rs`：合并/删除 Default 与 None 不序列化样板；`mcp/tool.rs` 合并 L132 与 L139；`mcp/reload_tool.rs` 删除与 `tool.rs` 重复测同一 helper 默认值的 L640。
2. `mcp/manager.rs`：将 `needs_reload_*`（7）、`needs_registry_refresh_*`（6）、`call_on_disabled/unknown`（2）、`map_result` 映射（2）收口为表驱动；`mcp/cache.rs` 将成对过期/保存用例表驱动化；`mcp/tests/registration.rs` 3→2。
3. `skills/model.rs`：`valid_names`/`invalid_names` 合并为 1 条表驱动；`skills/loader.rs` 11→6；`skills/system.rs` 删除对内置 `SKILL.md` 正文逐词 `contains` 的脆弱文案断言（保留文件存在与 loader 可解析校验，并与 `tests/integration.rs` 去重）。

- [ ] **Step 3: 清理 `yi-agent-subagent` 与 `yi-agent-supervisors`**

1. `subagent/src/binding.rs`：将 liveness 错误分类矩阵合并为表驱动（净减 4–6 条）。
2. `supervisors/src/supervisor.rs`：删除 L850 `no_plugin_name_is_hardcoded_in_the_layout` 的 `include_str!` 源码扫描（已有不同目录行为断言）。
3. `supervisors/src/manifest.rs`：精简 `the_query_socket_matches_the_shared_contract`，只校验关键契约字段而非自证整个 fixture。
4. `supervisors/src/refresh/describe/tests.rs` & `tests/supervisor.rs`：合并同构 diagnostic/limits/backoff 变体（净减 10–12 条）。

- [ ] **Step 4: 格式化、逐 crate 验证并跑 `just ci-fast`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-llm && just test-crate yi-agent-mcp && just test-crate yi-agent-skills && just test-crate yi-agent-subagent && just test-crate yi-agent-supervisors && just ci-fast
```
Expected: 全部 PASS。

- [ ] **Step 5: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-llm yi-agent-rs/crates/yi-agent-mcp yi-agent-rs/crates/yi-agent-skills yi-agent-rs/crates/yi-agent-subagent yi-agent-rs/crates/yi-agent-supervisors
git commit -m "test(crates): prune redundant tests across llm, mcp, skills, subagent, and supervisors"
```
