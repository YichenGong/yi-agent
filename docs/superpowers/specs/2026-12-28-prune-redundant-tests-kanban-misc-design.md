# Kanban、基础 Crate 与脚本/集成测试低价值与冗余清理设计

- 日期：2026-12-28
- 范围：
  - Kanban 三层：`yi-agent-kanban-core`、`yi-agent-kanban-ipc`、`yi-agent-kanban-runner`
  - 基础 4 crate：`yi-agent-flags`、`yi-agent-paths`、`yi-agent-power`、`yi-agent-relay`
  - 仓库脚本与集成测试：`scripts/test_*.sh`、`integrations/magpie-agent-yi-agent/tests/agent.test.mjs`
- 前置依赖：因看板上已有 `2026-12-28-kanban-ipc-envelope-and-service-split` 正在排队合并（会拆分 `kanban-runner/src/service.rs` 与调整 `kanban-ipc`），本卡通过 `--depends-on` 排在其合并完成后再执行，避免大面积冲突。
- 目标：在零行为回归的前提下，精简约 250–300 个高度冗余、测 Mock 自身、源码解析或文案耦合的测试。

---

## 1. 背景与问题

上述模块共 881 个 Rust 测试、~117 条脚本断言、18 个 JS 集成测试，冗余占比全仓最高（26%–32%）：

1. **源码/文档解析与硬编码元数据（约 25 个）**：
   - `kanban-runner/src/cli.rs`（5 个：`the_self_described_manifest_matches_the_shipped_reference`、`the_skill_documents_every_cli_verb`、`the_release_docs_list_exactly_the_cli_verbs`、`the_skill_names_every_card_state_that_list_can_print`、`the_skill_description_covers_merge_and_status_work_too`）：用 `include_str!` 甚至 `split_once("pub enum CardState {")` 静态解析源码与 Markdown 措辞。
   - `kanban-runner/src/drain.rs:302`、`managed.rs:299`、`readiness.rs:346`、`dispatch.rs:2851,2879`：多处跨目录读 JSON/schema 做重复校验。
   - `kanban-ipc/src/wire.rs:258`（`assert_eq!(MAX_FRAME_BYTES, 1_048_576)` 纯常量自证）。
   - `integrations/magpie-agent-yi-agent/tests/agent.test.mjs:27,69`：硬编码 `pkg.version === "0.3.0"` 与固定 GitHub raw URL。
   - `scripts/test_nightly_workflow.sh`、`test_audit_deps.sh`、`test_rebuild_global_link.sh`：大量脆弱中文提示文案/YAML 字面量 grep；`test_test_magpie_agent_yi_agent.sh:56-61` 重复全量跑外层已跑脚本。
2. **测 Mock 自身 / 无断言冒烟 / 常量自证（约 25 个）**：
   - `yi-agent-power/src/assertion.rs:266,276,289`：3 个用例全程仅操作测试内 `FakeAssertion`，未经过任何生产实现。
   - `yi-agent-power/src/probe.rs:979`（无断言调用真实系统探针）、`supervisor.rs:283`（仅断言 `!is_holding()` 与测试名不符）、`policy.rs:469`（常量别名自证）。
   - `yi-agent-paths/src/process_util.rs:75-100`：Win32 常量自证与 2 条无断言 `*_is_callable` 冒烟。
   - `yi-agent-relay/src/server.rs:146`：仅测标准库 `str::parse()`。
3. **跨层与单文件大量复制粘贴（约 200+ 个可压缩）**：
   - `kanban-core`：`card.rs`（10 条旧 JSON 反序列化默认值样板→1-2 张表）、`card_id.rs`（5→1）、`layout.rs`（3→1）、`calendar.rs`（窗口与往返表驱动）、`inbox.rs`（10 条字段携带/省略→2 张表）、`board.rs`（`set_depends_on_rejects_*` 6 条与 derive 状态 10 条合并为 2 张表）。
   - `kanban-ipc`：编解码与 socket 路径规则在 `wire.rs`、`client.rs`、`daemon_socket.rs`、`socket.rs`、`tests/status_budget.rs`、`tests/daemon_socket_contract.rs` 4–6 处重复；`status_io.rs` deadline 分支参数化。
   - `kanban-runner`：在拆分后的 `service`（`merge_recovery_*`/`merge_resume_*`/`standalone_merge_*`/`kanban_observation_*`/`async_worktree_*`/`lifecycle_*`）、`dispatch.rs`（与 core/service 重复参数校验）、`cli.rs`（重复参数组合）中把同构场景收口为表驱动（预计净减 115–135 条）。
   - `yi-agent-flags`：`registry.rs` 6 个 `*_is_not_a_flag` 合并为 1 张表，4 个 `*_is_registered` 合并为 1 张表；`lib.rs` 日期格式去重与默认 build_kind 删除。
   - `yi-agent-paths`：`lib.rs` 来源优先级与平台分支合并为表驱动。
   - `yi-agent-power`：`policy.rs` 窗口/宽限边界合并为 2 张表，`clock.rs` `is_suspicious` 3→1，`probe.rs` sockaddr v4/v6 跨平台去重。

---

## 2. 红线（严禁触碰）

- `kanban-core`：`board.rs` 队列/终端状态/归档/环检测（三节点环与菱形图）、`calendar.rs` 边界独占、`switch.rs` 两层优先级与损坏文件修复。
- `kanban-ipc`：`tests/daemon_socket_contract.rs` 真实 socket 路径/非 UTF-8/长度向量、`tests/status_budget.rs` 真实 deadline/drip-feed/截断/HUP、`server.rs` 并发与写失败回调。
- `kanban-runner`：核心状态机启动/租约/合并锁/并发死锁、`inbox.rs` 同 tick 回滚与循环依赖、`tick.rs` shell 引号注入、`merge.rs` 真实 git 合并冲突。
- `yi-agent-flags`：全局不变量（`every_flag_defaults_to_off`、`no_flag_is_past_its_expiry_date`、`names_are_unique_and_snake_case`、`expiry_dates_are_iso_formatted`）与 `store.rs` build-kind 门控。
- `yi-agent-power`：`assertion.rs` 的 `!Send`/`!Sync` 编译期静态证明、`supervisor.rs` 迁移边沿 FFI 调用次数与 drop 释放、`clock.rs:318`（macOS 单调钟测试）。
- `yi-agent-relay`：`lib.rs` 全部 12 条路由/背压/重连、`bridge.rs` 3 条端到端、`tls_provider.rs`。
- `scripts/`：所有退出码、文件系统状态、`--no-fetch` 调用事实、`test_check_secrets.sh` 全部分支与 `test_test_magpie_agent_yi_agent.sh` 的 no-node exit 2。
- `integrations/`：`createHarness` 驱动的连接/同步/断开用户配置保留测试与 `pickApiStyle` 边界表。

---

## 3. 验收标准

1. `cd yi-agent-rs && cargo fmt --all -- --check` 通过。
2. 7 个 Rust crate 逐一运行 `just test-crate <crate>` 全绿，最终运行 `just ci-fast` 全绿。
3. 全部脚本测试（`scripts/test_*.sh`）与 `node --test integrations/magpie-agent-yi-agent/tests/agent.test.mjs` 全绿。
4. 合计净减少 230–280 个 Rust 用例及 24–31 条脚本/JS 冗余断言，0 生产代码行为变更。
