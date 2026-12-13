# Test-Only Dead Code & Contradictory Legacy Cleanup Design

**Date**: 2026-12-13  
**Scope**: Remove test-only-alive dead modules/functions, contradictory legacy switch code, retired managed-plugin migration code, and stale `allow(dead_code)` exemptions across Rust crates and Desktop frontend; relocate misplaced test harness files and fix stale project-management docs.

---

## 1. Problem Statement

经过全仓（18 个 Rust crate + `desktop/src` + `desktop/src-tauri`）生产调用图与 `allow(dead_code)` 审计，当前存在一批"仅靠测试续命"的死代码与语义矛盾遗留：

1. **语义矛盾遗留**：`yi-agent-supervisors/src/switch.rs::resolve_bool` 全仓 0 生产调用，仅剩自身单元测试；它在两层偏好都缺省时返回 `false`，与当前真实生效的 `yi-agent-kanban-core/src/switch.rs::resolve`（双空默认 `Enabled`）语义相反，极易误导后续维护者。
2. **已退役的受管插件迁移代码**：`yi-agent-kanban-runner/src/migrate.rs`（748 行）与 `tests/managed_migration.rs`（353 行）是已于 2026-11-25 下线的受管插件平台的旧接管迁移层，全仓无任何 CLI/生产入口调用（生产现行的是 `service.rs::migrate_legacy_running`）。
3. **死函数与过期文件级 `allow(dead_code)`**：
   - `yi-agent-tools/src/shell/bash.rs:536` `fn truncate_output`（`#[allow(dead_code)]`，0 生产调用、0 测试调用）。
   - `yi-agent-mcp/src/manager.rs:505` `fn fingerprint_changed`（`#[allow(dead_code)]`，0 生产调用、0 测试调用）。
   - `desktop/src-tauri/src/island.rs:101` `pub fn centered_at_top`（旧签名兼容 shim，0 生产调用，仅本文件 2 条单元测试调用）。
   - `yi-agent/src/tui/subagent_tree.rs:16` 文件级 `#![allow(dead_code)]`（历史注释称"等待 `trace.rs` / `app.rs` 接入"，但如今全部公开符号均已接入生产，宽泛豁免会掩盖未来真正的死代码）。
4. **Desktop 前端死模块与错位测试工具**：
   - `desktop/src/lib/boardRefresh.ts`（+ `.test.ts`）与 `desktop/src/lib/scrollCompensation.ts`（+ `.test.ts`）均 0 生产引用；`docs/project-management/desktop.md` 仍将 `scrollCompensation.test.ts` 描述为现行生产接线覆盖。
   - `desktop/src/lib/antiFlashTestHarness.ts` 是纯测试辅助工具，却放在生产目录 `src/lib/` 中，与 `desktop/src/test/`（已有 `subagentTraceFixtures.ts`）约定不一致。

---

## 2. Explicit Non-Goals & Coordination Boundaries

以下内容明确**不纳入本次变更**：

1. **`PrefixExtractor` & `LlmPrefixExtractor`（已由前置卡片覆盖）**：已在运行中的看板卡片 `2026-12-13-dead-abstraction-cleanup-design-2026-12-13-dead-abstraction-cleanup` 中完整覆盖，本卡不重复触碰。为避免该卡改动 `yi-agent-kanban-runner/src/migrate.rs`（删 `CardsLen`）与本卡整文件删除 `migrate.rs` 发生合并冲突，本卡入队时显式声明 `--depends-on 2026-12-13-dead-abstraction-cleanup-design-2026-12-13-dead-abstraction-cleanup`。
2. **`desktop/src/lib/generated/` 下未直接导入的 `ts-rs` 绑定文件**：由 Rust `protocol.rs` 自动生成并受 `just bindings-check` 守卫，不得手工单删 `.ts`。
3. **`desktop/src-tauri` 的 19 个 `#[tauri::command]`**：经源码核验全部 1:1 注册且有前端生产调用，无死命令。
4. **`yi-agent-runtime/src/migrate.rs`**：属于现行 `.env` → `models.json` / `settings.json` 启动迁移层（已登记至 2027-01-01 退役），不在本次清理范围。
5. **主窗口防闪烁回归测试语义**：`desktop/src/lib/antiFlash.test.ts` 保护真实的 `desktop/index.html` `<head>` inline 脚本，只迁移其 harness 路径，不削弱或删除测试断言。

---

## 3. Detailed Design

### Group 1: Remove Contradictory `yi-agent-supervisors/src/switch.rs`

- **删除**：`yi-agent-rs/crates/yi-agent-supervisors/src/switch.rs`。
- **修改**：`yi-agent-rs/crates/yi-agent-supervisors/src/lib.rs` 移除 `pub mod switch;`。
- **验证边界**：全仓 grep `yi_agent_supervisors::switch` 与 `resolve_bool` 在 `yi-agent-rs/crates/` 匹配为 0；`yi-agent-supervisors` 全量单测与集成测试（`tests/supervisor.rs`）通过。
- **文档同步**：在 `docs/project-management/superpowers-kanban.md` 的毕业条目补充注明旧 `yi-agent-supervisors/src/switch.rs`（双空默认 `false`）已删除，现行开关解析唯一真相源为 `yi-agent-kanban-core/src/switch.rs`。

### Group 2: Retire `yi-agent-kanban-runner/src/migrate.rs` & `tests/managed_migration.rs`

- **删除**：
  - `yi-agent-rs/crates/yi-agent-kanban-runner/src/migrate.rs`
  - `yi-agent-rs/crates/yi-agent-kanban-runner/tests/managed_migration.rs`
- **修改**：
  - `yi-agent-rs/crates/yi-agent-kanban-runner/src/lib.rs` 移除 `pub mod migrate;`。
  - `yi-agent-rs/crates/yi-agent-kanban-runner/Cargo.toml`：核验 `toml = "0.8"` 在整个 crate 内 0 引用（`ConcurrencyCalendar::from_toml` 由 `yi-agent-kanban-core` 提供），一并移除；保留 `sha2`（`quota.rs:327` 与 `service.rs:1894` 仍在使用）。
- **验证边界**：`yi-agent-kanban-runner` 所有剩余测试（含 `service.rs::migrate_legacy_running` 生产路径）通过；全仓无 `yi_agent_kanban_runner::migrate` 引用。
- **文档同步**：在 `docs/project-management/superpowers-kanban.md` 注明旧受管插件接管迁移模块（`yi-agent-kanban-runner/src/migrate.rs` 与 `tests/managed_migration.rs`）已退役删除，与 `service.rs::migrate_legacy_running` 区分。

### Group 3: Remove Rust Dead Functions & Tighten `allow(dead_code)`

1. **`yi-agent-tools/src/shell/bash.rs`**
   - 删除第 533-547 行的 `#[allow(dead_code)] fn truncate_output(bytes: &[u8]) -> Vec<u8>` 及其过时 doc 注释。
   - 更新第 459-464 行注释，移除对已删除 `truncate_output` 的引用，直接说明由 `append_with_truncation` + `format_truncated` 共同维护截断前缀。
2. **`yi-agent-mcp/src/manager.rs`**
   - 删除第 500-513 行的 `#[allow(dead_code)] fn fingerprint_changed(&self, workdir: &Path) -> bool` 及其 doc 注释。
   - 若删除后导致 `self.config_fingerprint` 成为无调用死方法，检查其全部引用（含单测），若仅被 `fingerprint_changed` 调用则一并清理，若仍被测试或其它方法直接调用则保留。
3. **`desktop/src-tauri/src/island.rs`**
   - 删除第 99-103 行的 `pub fn centered_at_top` 及其误导注释（生产已全部改用 `position_for_notch`）。
   - 将第 892-903 行两条单测 `centres_horizontally_at_the_top_edge` 与 `clamps_to_zero_when_wider_than_the_screen` 改为直接调用 `super::position_for_notch(1440.0, 320.0)` 与 `super::position_for_notch(200.0, 320.0)`，完整保留断言语义。
4. **`yi-agent/src/tui/subagent_tree.rs`**
   - 删除第 13-16 行的过时注释与文件级 `#![allow(dead_code)]`。
   - 跑 `cargo clippy -p yi-agent --all-targets --all-features -- -D warnings` 验证；若编译暴露任何确实无生产读者的私有/内部 item，按最小粒度处理（删除或移入 `#[cfg(test)]`），禁止恢复文件级豁免。

### Group 4: Remove Desktop TS Dead Modules & Fix Docs

- **删除**：
  - `desktop/src/lib/boardRefresh.ts`
  - `desktop/src/lib/boardRefresh.test.ts`
  - `desktop/src/lib/scrollCompensation.ts`
  - `desktop/src/lib/scrollCompensation.test.ts`
- **文档纠偏**：
  - 更新 `docs/project-management/desktop.md:254`：移除对 `desktop/src/lib/scrollCompensation.ts` 与 `scrollCompensation.test.ts` 的不实/过时接线描述，注明原独立 `scrollCompensation.ts` 死模块已清理。
  - 更新 `docs/project-management/desktop.md:439`：从前端单测清单中移除已删除的 `src/lib/boardRefresh.test.ts`。

### Group 5: Relocate Test Harness Out of `desktop/src/lib/`

- **迁移**：`git mv desktop/src/lib/antiFlashTestHarness.ts desktop/src/test/antiFlashTestHarness.ts`。
- **更新导入**：
  - `desktop/src/test/antiFlashTestHarness.ts:1`：`import { SYSTEM_LIGHT_QUERY } from "../lib/theme";`（从 `"./theme"` 更新为 `"../lib/theme"`）。
  - `desktop/src/lib/antiFlash.test.ts:10`：`from "../test/antiFlashTestHarness";`（从 `"./antiFlashTestHarness"` 更新为 `"../test/antiFlashTestHarness"`）。
- **验证**：`cd desktop && npx vitest run src/lib/antiFlash.test.ts` 10 条用例全绿。

---

## 4. Verification & Acceptance Criteria

1. **符号清零验证**：
   - `yi-agent-rs/crates/` 下不再出现 `yi_agent_supervisors::switch`、`resolve_bool`、`yi_agent_kanban_runner::migrate`、`fn truncate_output`、`fn fingerprint_changed`。
   - `desktop/src-tauri/src/` 下不再出现 `centered_at_top`。
   - `desktop/src/` 下不再出现 `boardRefresh`、`scrollCompensation`，且 `desktop/src/lib/antiFlashTestHarness.ts` 不再存在。
   - `yi-agent-rs/crates/yi-agent/src/tui/subagent_tree.rs` 不再包含 `#![allow(dead_code)]`。
2. **Rust 全量 CI 门禁**：`cd yi-agent-rs && cargo fmt --all && just ci` 全部 24 项门禁通过。
3. **Desktop 全量验证**：
   - `cd desktop && npx tsc --noEmit` 通过。
   - `cd desktop && npx vitest run` 全绿（含 `src/lib/antiFlash.test.ts`）。
   - `cd desktop && npm run build` 成功。
   - `cd desktop/src-tauri && cargo test` 全绿（含 `island::tests`）。
