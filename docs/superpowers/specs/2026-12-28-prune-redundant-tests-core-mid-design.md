# Rust 核心与中层 Crate 低价值与冗余测试清理设计

- 日期：2026-12-28
- 范围：
  - 核心 3 crate：`yi-agent`、`yi-agent-core`、`yi-agent-runtime`
  - 中层 7 crate：`yi-agent-store`、`yi-agent-tools`、`yi-agent-llm`、`yi-agent-mcp`、`yi-agent-skills`、`yi-agent-subagent`、`yi-agent-supervisors`
- 目标：在零行为回归、完整保留安全边界与并发恢复防线的前提下，清理约 400–480 个不必要、脆弱或高度冗余的测试用例，并消除 `yi-agent-store` 集成测试之间的 fixture 复制。

---

## 1. 背景与问题

上述 10 个 crate 共计约 4,046 个测试（核心 3 crate 2,376 + 中层 7 crate 1,670），存在 5 类清晰可清理的冗余：

1. **源码静态文本扫描型（18 个）**：
   - `yi-agent/src/main.rs:4555-7830`：15 个 `include_str!("main.rs")` 切片生产函数体再做字面量与先后位置比对，重构即假红。
   - `yi-agent/src/tui/theme.rs:731`：`probe_failure_writes_nothing` 中 prong 2 扫描源码禁令字面量（保留 prong 1 运行时断言）。
   - `yi-agent-supervisors/src/supervisor.rs:850`：`no_plugin_name_is_hardcoded_in_the_layout` 用 `include_str!` 扫自身源码。
   - `yi-agent-store/tests/daemon_socket_contract.rs:66`：`root_vector_and_fixture_schema_are_pinned` 自证 fixture schema（精简为保留向量与路径长度对照）。
2. **空测试、重言式、测 Mock / derive / 常量（约 150 个）**：
   - `yi-agent-store/src/repository/mod.rs:759`：`recycle_events_round_trip_through_name_and_parse` 为空函数体 `{}`；`:1390` 硬编码字面量 `21` 且与 `schema_compat.rs:130` 重复。
   - `yi-agent-core`：`provider.rs` 构造字段自比与 trait 默认空实现、`agent.rs` 5 个 `*_is_constructible`/默认字段检查、`tests/tool_stream.rs:39` 枚举自 `matches!`、`autonomy.rs` 4 个 `Arc<AtomicBool>` 合并为 1、`message.rs` 7 个 serde derive 合并为 1、`tool.rs` 纯构造器 getter、`permission.rs` 2 个 `Default` 派生测试。
   - `yi-agent`：`config.rs` clap derive 默认值合并为 1 个矩阵、`tui/notify/osc9.rs` & `bel.rs` 合并为 1 个 golden 字节测试。
   - `yi-agent-llm`：`openai/channel.rs`（`Copy+Eq` 与透传 `as_str`）、`http.rs`（仅测不 panic）、两处重复的 `DEFAULT_TIMEOUT_SECS == 300` 合并为 1。
   - `yi-agent-tools`：`web/bocha.rs`（`new_still_works` 不 panic）、`context.rs` 3 个 getter/setter 合并为 1。
   - `yi-agent-mcp`：`config.rs` Default/None 样板、`reload_tool.rs:640` 与 `tool.rs:132,139` 重复测同一 helper 默认值。
3. **未表驱动化的复制粘贴族（约 170–220 个可压缩）**：
   - `yi-agent`：`tui/app/tests.rs` 权限弹窗按键 8→1、slash popup 滚动 2→1、`tui/markdown.rs` 围栏边界 7→2-3、`tui/title.rs` 5→2。
   - `yi-agent-core`：`permission.rs` `apply_decision` 13→4-5、`agent.rs` `auto_compact_skipped_*` 4→1、`provider.rs` `TokenUsage` 重复 2→1。
   - `yi-agent-runtime`：`config.rs` 默认与环境优先级 16→2、`settings.rs` `parse_env_line` 13→2-3（保留与 2027-01-01 退役计划对齐）。
   - `yi-agent-store`：`paths.rs`（8）与 `scope.rs`（5）重复测同一委托规则（`paths.rs` 仅留 1 条委托冒烟）；`terminal.rs` 6 个 None/空变体→2；`ipc/protocol.rs` 4 个 `#[serde(default)]`→1；`tests/runtime_ipc.rs`（126）与 `tests/runtime_coordinator.rs`（130）抽共享 `tests/common/` 并合并重复基础冒烟与旧库迁移用例。
   - `yi-agent-tools`：`shell/blocklist.rs` 删除与 `rstest` 版重复的 10 个 classic fn；`shell/windows.rs` sentinel 12→2；`fs/path_util.rs` 矩阵表驱动（减 15–20）；`web/fetch.rs` `strip_html_comments_*` 6→1；`fs/edit.rs` & `write.rs` 换行变体各合为 2。
   - `yi-agent-llm`：`openai/types.rs`、`anthropic/types.rs`、`openai/responses/types.rs` serde 形状表驱动（减 10–15）；`openai/error.rs` 仅合并 2 条重复 transient 规则（保留全部线上回归样例）。
   - `yi-agent-mcp`：`manager.rs` `needs_reload_*`/`needs_registry_refresh_*`/`map_result` 状态矩阵表驱动；`cache.rs` 过期/保存成对用例合并；`tests/registration.rs` 3→2。
   - `yi-agent-skills`：`loader.rs` 11→6；`system.rs` 删 8 处逐词 `SKILL.md` 正文 `contains` 断言，改为断言文件存在且可被 loader 解析（并与 `tests/integration.rs` 去重）。
   - `yi-agent-subagent`：`binding.rs` 错误分类矩阵表驱动；`attach_lifecycle.rs` 与 `src/attach.rs` 少量重叠精简。
   - `yi-agent-supervisors`：`refresh/describe/tests.rs` 与 `tests/supervisor.rs` 近似用例合并；`manifest.rs` 精简 fixture 自证。

---

## 2. 红线（严禁触碰）

- `yi-agent-runtime/src/migrate.rs` 的 33 个测试（已标注 2027-01-01 随迁移层整体退役，本轮不动）。
- `yi-agent-llm/tests/integration.rs`（Anthropic）与 `tests/openai_integration.rs`（OpenAI）虽同名多但覆盖不同 provider，严禁当作重复删除；`openai/error.rs` 线上网关/effort 回归样例全部保留。
- `yi-agent/src/tui/app/tests.rs` 的布局/CJK 折行/鼠标滚动、`tui/markdown.rs` 与 `tui/wrap.rs` 的 `prop_*`、`tui/theme.rs` 对比度与 OSC 11 测试、`yi-agent/tests/` 端到端测试。
- `yi-agent-core/src/agent.rs` 重试预算/取消/并行工具/工具对修复、`permission.rs` 黑名单覆盖 YOLO、`tests/subagent_*` 并发与租约测试。
- `yi-agent-store` 的 `schema_compat.rs` 未来版本零字节写入、`repository_decisions.rs`、`live_admission.rs`、`runtime_coordinator.rs` 恢复与取消级联。
- `yi-agent-tools` 的 `sandbox.rs`、`path_util.rs` 逃逸与 Windows 安全边界、`process_group.rs`/`bash.rs` 进程组回收。
- `yi-agent-runtime/src/models.rs` watcher 热更新与四级优先级、`live_settings/binding.rs`。

---

## 3. 验收标准

1. `cd yi-agent-rs && cargo fmt --all -- --check` 通过。
2. 逐 crate 运行 `just test-crate <crate>` 全部 PASS，最终在 `yi-agent-rs/` 运行 `just ci-fast` 全绿。
3. 10 个 crate 合计净减少 380–460 个独立测试函数，0 生产代码行为变更。
