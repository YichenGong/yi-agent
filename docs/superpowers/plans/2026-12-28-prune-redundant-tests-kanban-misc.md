# Kanban、基础 Crate 与脚本/集成测试低价值与冗余清理 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 清理 `kanban-core`/`kanban-ipc`/`kanban-runner`、`flags`/`paths`/`power`/`relay` 以及 `scripts/`、`integrations/` 中约 250–300 个不必要、测 Mock 自身、源码解析或高度冗余的测试用例。

**Architecture:** 按 crate 边界划分为 4 个任务：Task 1 清理基础 4 crate（`flags`/`paths`/`power`/`relay`）；Task 2 清理 `kanban-core` 与 `kanban-ipc` 跨层重复与 serde/矩阵样板；Task 3 清理 `kanban-runner`（基于最新拆分后的 `service`、`dispatch`、`cli` 模块结构）的源码解析与大量同构状态机用例；Task 4 清理 `scripts/` 与 `integrations/` 的脆弱文案 grep 与硬编码版本号。

**Tech Stack:** Rust (`cargo nextest`, `just test-crate`, `just ci-fast`), Bash, Node `node:test`.

## Global Constraints

- 严禁修改任何生产代码逻辑（仅编辑 `#[cfg(test)]` 模块、`tests/` 目录、`scripts/test_*.sh` 及 `integrations/.../agent.test.mjs`）。
- 注意：执行 Task 3 时 `kanban-runner/src/service.rs` 可能已由前置卡片拆分为 `src/service/` 子模块，按实际拆分后的文件路径定位对应测试函数，不要回退拆分结构。
- 严禁触碰红线测试（全局 flags 不变量、power `!Send`/`!Sync` 与边沿 FFI、relay 全部路由/背压、kanban 真实 git 合并/socket 契约/status_budget/环检测、脚本退出码与文件系统断言）。
- 每个 Task 提交前跑对应测试；最终在 `yi-agent-rs/` 跑 `cargo fmt --all` 和 `just ci-fast`。

**Spec:** `docs/superpowers/specs/2026-12-28-prune-redundant-tests-kanban-misc-design.md`

---

### Task 1: 清理 `yi-agent-flags`、`yi-agent-paths`、`yi-agent-power`、`yi-agent-relay`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`
- Modify: `yi-agent-rs/crates/yi-agent-paths/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-paths/src/process_util.rs`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/assertion.rs`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/probe.rs`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/supervisor.rs`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/policy.rs`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/clock.rs`
- Modify: `yi-agent-rs/crates/yi-agent-relay/src/server.rs`

- [ ] **Step 1: 清理 `yi-agent-flags` 与 `yi-agent-paths`**

1. `flags/src/registry.rs`：将 6 个逐字复制的 `*_is_not_a_flag` 合并为 1 张“已毕业开关不得重新登记”表；将 4 个 `*_is_registered` 合并为 1 张“当前开关元数据”表（完整保留全部全局不变量测试）。
2. `flags/src/lib.rs`：合并 `today_is_iso_formatted` 与 `format_civil` 格式测试，删除 `an_uninjected_build_kind_is_fail_closed` 常量默认测试。
3. `paths/src/lib.rs`：将来源优先级分支与 `os_home_*` 平台分支合并为表驱动（保留多字节/UNC/canonicalize 边界测试）。
4. `paths/src/process_util.rs`：删除 `creation_flag_constants_match_win32_values` 常量自证与 2 条无断言 `*_is_callable_on_all_platforms` 冒烟（保留 `spawn_new_process_group_no_window_spawns_on_all_platforms`）。

- [ ] **Step 2: 清理 `yi-agent-power` 与 `yi-agent-relay`**

1. `power/src/assertion.rs`：删除 3 个仅测测试内 `FakeAssertion` 的用例（`acquire_then_release_flips_state`、`release_is_idempotent_when_guarded_by_is_held`、`acquire_after_release_works_again`）；保留 `!Send`/`!Sync` 编译期证明与真实平台断言。
2. `power/src/probe.rs`：删除无断言的 `the_system_probes_run_without_panicking`（L979）；去重 Windows/Unix 模块重复的 sockaddr v4/v6 字节往返。
3. `power/src/supervisor.rs`：删除与 `:209/:229` 重叠且仅断言 `!is_holding()` 的 `the_snapshot_reflects_the_injected_probes`（L283）及与 `policy.rs` 重复的宽限纯策略用例（保留接线与 FFI 调用次数测试）。
4. `power/src/policy.rs`：删除 `default_windows_match_the_historical_constants` 的常量别名自证；将网络/宽限/窗口边界合并为 2 张表驱动测试（净减 6–8 条）。
5. `power/src/clock.rs`：将 3 条 `is_suspicious` 合并为 1 条表驱动（保留 L318 macOS 单调钟测试）。
6. `relay/src/server.rs`：删除 `parse_listen_defaults_are_parseable`（L146）。

- [ ] **Step 3: 格式化并验证 4 个基础 crate**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-flags && just test-crate yi-agent-paths && just test-crate yi-agent-power && just test-crate yi-agent-relay
```
Expected: 全部 PASS。

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-flags yi-agent-rs/crates/yi-agent-paths yi-agent-rs/crates/yi-agent-power yi-agent-rs/crates/yi-agent-relay
git commit -m "test(infra): remove fake-only, constant, and duplicate tests in flags/paths/power/relay"
```

---

### Task 2: 清理 `yi-agent-kanban-core` 与 `yi-agent-kanban-ipc`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/card_id.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/layout.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/inbox.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/wire.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/client.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/daemon_socket.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/socket.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/status_io.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/tests/daemon_socket_contract.rs`

- [ ] **Step 1: 表驱动收口 `yi-agent-kanban-core`（净减 52–65 条）**

1. `src/card.rs`：将 10 条旧版 `board.json` 缺字段反序列化与默认值/round-trip 样板合并为 1–2 张表驱动测试，删除纯 derive 默认值检查。
2. `src/card_id.rs`：5 条 slug 规则合并为 1 张表驱动（保留 1 个宿主共享样例）。
3. `src/layout.rs`：3 条 `project_root` 派生合并为 1 条多输入测试。
4. `src/calendar.rs`：4 条工作日/周末窗口判定合并为 1 张表；默认值与 TOML/JSON 往返合并精简 2–3 条。
5. `src/inbox.rs`：10 条 `deliver_*` 字段携带/省略组合合并为 2 张表驱动测试。
6. `src/board.rs`：将 6 条 `set_depends_on_rejects_*` 合并为 1 张非法输入表（保留三节点环路径与菱形图测试），将 10 条 `next_startable_*`/`blocked_by_*`/`dependents_*` 合并为 1–2 张派生状态表。

- [ ] **Step 2: 消除 `yi-agent-kanban-ipc` 跨文件重复（净减 21–26 条）**

1. `src/wire.rs`：删除 `the_frame_limit_matches_the_daemon`（常量自证，行为已在 `status_budget` 覆盖）；将 5 条手写 JSON 字面量序列化往返合并为 1 张表（保留版本契约测试）。
2. `src/client.rs`、`daemon_socket.rs`、`socket.rs`：以 `tests/daemon_socket_contract.rs` 为 socket 路径规则唯一来源，删去其余 3 处重复路径测试与 `client.rs` 中与 `wire.rs`/`status_budget.rs` 重复的编解码用例。
3. `src/status_io.rs`：将 deadline/retry/EINTR 重复 socket 搭建合并为参数化超时矩阵 2–3 条。
4. `tests/daemon_socket_contract.rs`：将过载的 `root_vector_and_fixture_schema_are_pinned` 精简为夹具驱动校验，移除重复常量自证。

- [ ] **Step 3: 格式化并验证 `kanban-core` 与 `kanban-ipc`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-kanban-core && just test-crate yi-agent-kanban-ipc
```
Expected: 全部 PASS。

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-kanban-core yi-agent-rs/crates/yi-agent-kanban-ipc
git commit -m "test(kanban): deduplicate core/ipc wire, socket, and dependency test suites"
```

---

### Task 3: 清理 `yi-agent-kanban-runner` 源码解析与同构状态机用例

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/drain.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/managed.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/readiness.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`（或拆分后的 `src/service/*.rs`）

- [ ] **Step 1: 清理 `cli.rs`、`dispatch.rs`、`drain.rs`/`managed.rs`/`readiness.rs` 源码与文档静态扫描**

1. `src/cli.rs`：删除按源码 `split_once("pub enum CardState {")` 与 Markdown 措辞匹配的脆弱断言（L3500, 3564-3648），合并为 1 条 CLI 子命令集合与枚举一致性契约测试；`card_state_labels_are_the_serde_names` 去掉与 `card.rs` 重复的 serde 半边；精简与 `core`/`dispatch` 重复的参数校验用例（仅保留 CLI 字面量解析）。
2. `src/dispatch.rs`：将 L2851/2879 等多处 `plugin.json` 方法名核对合并为 1 条“清单名 = 分派分支”测试；精简与 `kanban-core` 重复的 enqueue/promote 参数校验（保留分派、账本与权限差异）。
3. `src/drain.rs`、`managed.rs`、`readiness.rs`：将重复读宿主 schema/fixture/plugin.json 的静态比对合并精简，仅保留 1 条核心契约校验。

- [ ] **Step 2: 将 `service` 模块中同构恢复/合并/观测场景表驱动化（净减 60–80 条）**

定位 `merge_recovery_*`、`merge_resume_*`、`standalone_merge_*`、`accepted_merge_after_restart_*`、`kanban_observation_*`、`async_worktree_*`、`lifecycle_*` 与 5 条重复读取同一份 driver 契约 JSON 的测试：
1. 相同 harness、仅差单个字段/动作/错误分支的同构场景改为表驱动测试（输入 snapshot/attempt/挂载状态 → 断言状态与 lease），完整保留每个状态迁移边界代表用例。
2. 5 条 driver 契约测试合并为 1 条契约快照 + 1 条旧字段兼容。

- [ ] **Step 3: 格式化并验证 `yi-agent-kanban-runner` 与 `just ci-fast`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-kanban-runner && just ci-fast
```
Expected: 全部 PASS。

- [ ] **Step 4: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-kanban-runner
git commit -m "test(kanban-runner): prune source-parsing tests and table-drive service/dispatch suites"
```

---

### Task 4: 清理 `scripts/test_*.sh` 与 `integrations/magpie-agent-yi-agent/tests/agent.test.mjs`

**Files:**
- Modify: `scripts/test_nightly_workflow.sh`
- Modify: `scripts/test_test_magpie_agent_yi_agent.sh`
- Modify: `scripts/test_rebuild_global_link.sh`
- Modify: `scripts/test_audit_deps.sh`
- Modify: `integrations/magpie-agent-yi-agent/tests/agent.test.mjs`

- [ ] **Step 1: 清理 4 个 shell 自测脚本的脆弱文案 grep 与重复执行**

1. `scripts/test_nightly_workflow.sh`：保留“缺 secret 必须失败”与“0 case 不静默”核心检查，将其余重复 YAML/文案字面量 grep 合并为 1 个精简配置清单校验。
2. `scripts/test_test_magpie_agent_yi_agent.sh`：删除与外层 CI 重复的 full-run 段落（保留 `no-node exit 2` 分支）。
3. `scripts/test_rebuild_global_link.sh`：抽取公共 symlink/二进制校验 helper 合并 5 套重复 setup+检查，将脆弱中文文案/缩进空格 grep 改为退出码 + 文件系统状态断言。
4. `scripts/test_audit_deps.sh`：保留全部 7 个分支的退出码与 `--no-fetch` 调用事实断言，将多处脆弱中文提示词 grep 收口为最多 1 条关键降级警告存在性检查。

- [ ] **Step 2: 清理 JS 集成测试中的硬编码版本与元数据重复**

`integrations/magpie-agent-yi-agent/tests/agent.test.mjs`：合并 L27 与 L69 为 1 条“agent 与 package.json 元数据字段存在且 icon 一致”冒烟测试，删除硬编码 `pkg.version === "0.3.0"` 与固定 GitHub raw URL；完整保留 `createHarness` 连接/同步/断开与 `pickApiStyle` 测试。

- [ ] **Step 3: 运行全部脚本测试与 JS 集成测试**

Run:
```bash
bash scripts/test_nightly_workflow.sh && \
bash scripts/test_test_magpie_agent_yi_agent.sh && \
bash scripts/test_rebuild_global_link.sh && \
bash scripts/test_audit_deps.sh && \
bash scripts/test_check_secrets.sh && \
node --test integrations/magpie-agent-yi-agent/tests/agent.test.mjs
```
Expected: 全部 PASS。

- [ ] **Step 4: Commit**

```bash
git add scripts/ integrations/
git commit -m "test(scripts): drop fragile copy greps and hardcoded metadata assertions"
```
