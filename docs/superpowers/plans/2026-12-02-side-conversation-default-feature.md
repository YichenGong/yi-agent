# Side Conversation 转正为默认功能 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将旁问（`side_conversation`）从 `yi-agent-flags` 实验功能转正为正式版与开发版默认常开功能，不新增设置开关，并保留跨版本能力协商与防御性注入点。

**Architecture:** 沿用 `superpowers_kanban`（2026-11-30）毕业范式：从 `yi-agent-flags` 删除 `side_conversation` 注册项并添加反向守护测试；`yi-agent-app-server` 保留 `SideGate` 注入点但将 `from_process_environment()` 改为恒返回 `true` 并移除 `rpc/flags.rs` 的关闭分支；`yi-agent` TUI 移除运行期 flag 校验与 `/help` 隐藏分支；`desktop` 前端移除 `flagsCall` 中的开关热同步及 `SideCapabilityRegistry.updateSupported`，保留 `initialize` 能力位协商。

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-app-server`, `yi-agent`), TypeScript / React / Vitest (`desktop`).

## Global Constraints

- 所有代码改动在隔离 worktree 中完成，禁止在 `main` 分支直接修改。
- 提交前必须执行 `cargo fmt --all`（在 `yi-agent-rs/` 下）与 `just ci` 全绿，前端必须 `npx tsc --noEmit`、`npx vitest run`、`npm run build` 全部通过。
- Commit message 使用 conventional commits 风格，首行 `<=72` 字符，不含 `Co-Authored-By: Claude ...`。
- 不修改其它实验开关（`lead_agent`、`remote_ssh`）和 `yi-agent-flags` 的 `build_kind == "dev"` 硬闸机制。
- 不在「设置 → 特色功能」或 `preferences.json` 新增旁问开关。
- 不删除 `capabilities.side_conversation_v2` 握手协商，不删除 `yi-agent-runtime` 中的 `SideManager::close_all` 或 `CloseReason::FeatureDisabled`。
- 同一实现内同步更新 `docs/project-management/` 相关模块文件。

---

### Task 1: 从 `yi-agent-flags` 注册表毕业 `side_conversation`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

**Interfaces:**
- Consumes: `yi_agent_flags::registry::{find, REGISTRY}`
- Produces: 删除 `yi_agent_flags::registry::SIDE_CONVERSATION_FLAG` 常量与 `REGISTRY` 条目；`find("side_conversation")` 恒返回 `None`。

- [ ] **Step 1: 删除 `SIDE_CONVERSATION_FLAG` 与 `REGISTRY` 条目，并将正向测试替换为反向守护测试**

修改 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`：

1. 删除 `SIDE_CONVERSATION_FLAG` 常量定义及其在 `REGISTRY` 中的 `FlagDef` 条目（只保留 `LEAD_AGENT_FLAG` 与 `REMOTE_SSH_FLAG`）。
2. 将 `the_side_conversation_flag_is_registered` 替换为：

```rust
    /// `side_conversation` 已于 2026-12-02 从实验功能毕业为默认功能：
    /// 正式版与开发版同等默认常开，不再受 `flags.json` 与 `build_kind == "dev"`
    /// 门控。若有人重新登记，会在「实验功能」页里造出一个无效的死开关。
    #[test]
    fn side_conversation_is_not_a_flag() {
        assert!(
            find("side_conversation").is_none(),
            "side_conversation graduated to a default feature; do not re-register it"
        );
    }
```

- [ ] **Step 2: 运行 `yi-agent-flags` 测试**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags`
Expected: PASS，含 `side_conversation_is_not_a_flag`。

- [ ] **Step 3: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): graduate side_conversation out of experimental registry"
```

---

### Task 2: `yi-agent-app-server` 解除 `side_conversation` 门控并清理 `rpc/flags.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs`

**Interfaces:**
- Consumes: Task 1 中 `yi_agent_flags::find("side_conversation").is_none()`
- Produces:
  - `yi_agent_app_server::side_gate::SideGate`（类型不变：`Arc<dyn Fn() -> bool + Send + Sync>`）
  - `yi_agent_app_server::side_gate::SIDE_CONVERSATION_FLAG`（`"side_conversation"`）
  - `yi_agent_app_server::side_gate::from_process_environment() -> bool` 恒返回 `true`

- [ ] **Step 1: 重写 `side_gate.rs` 为默认恒开（对齐 `kanban_gate.rs`）**

将 `yi-agent-rs/crates/yi-agent-app-server/src/side_gate.rs` 替换为：

```rust
//! 旁问功能的开关判定。
//!
//! 形状与 [`crate::kanban_gate`] 一致，**已无实验开关**：旁问从 2026-12-02 起转为
//! 默认功能，`side_conversation` 已从 `yi-agent-flags` 的实验注册表移除（见
//! `side_conversation_is_no_longer_an_experimental_flag`）。因此生产入口
//! [`from_process_environment`] 恒返回 `true`，dev 与 release 构建一致。
//!
//! 为什么仍保留可注入的 [`SideGate`] 闭包：`rpc/side.rs` 与 `initialize` 保留了
//! 「能力未开放时返回 `-32601` 且优先于 scope 校验」的防御性契约，既有集成测试通过
//! 注入 `Arc::new(|| false)` 验证该边界。

use std::sync::Arc;

/// 旁问开关的历史键名，仅用于守住它不再回到实验注册表。
pub const SIDE_CONVERSATION_FLAG: &str = "side_conversation";

/// 每请求判定旁问是否可用。
///
/// 保持闭包形态以便测试注入 `false` 验证关闭态契约。
pub type SideGate = Arc<dyn Fn() -> bool + Send + Sync>;

/// 生产入口：恒为开。
///
/// 旁问已是默认功能，不再受 `build_kind` 或 `flags.json` 门控。返回 `bool`
/// 而非常量值，与 `SideGate` 签名直接对齐。
pub fn from_process_environment() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_conversation_is_no_longer_an_experimental_flag() {
        assert!(
            yi_agent_flags::find(SIDE_CONVERSATION_FLAG).is_none(),
            "side_conversation graduated to a default feature and must not be in the experimental registry"
        );
    }

    #[test]
    fn the_process_environment_entry_is_always_on() {
        assert!(
            from_process_environment(),
            "side conversation is a default feature in all build kinds"
        );
    }
}
```

- [ ] **Step 2: 更新 `kanban_gate.rs` 顶部过时注释**

修改 `yi-agent-rs/crates/yi-agent-app-server/src/kanban_gate.rs` 顶部注释，删除第 14-16 行关于「side 的开关仍要求 `build_kind == "dev"`」的过时对比说明，避免误导后续读者。

- [ ] **Step 3: 清理 `rpc/flags.rs` 中的 `turns_side_conversation_off` 分支与单测**

修改 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs`：

1. 在 `"flags/set"` 成功分支中，删除 `if turns_side_conversation_off(&req.params) { ... }` 整个代码块。
2. 删除 `turns_side_conversation_off` 函数。
3. 删除 `tests` 模块中测试 `turns_side_conversation_off` 的单测函数。
4. 检查顶部 `use std::sync::Arc;` 是否还有其它使用；若无则一并删除，避免 unused import 警告。

- [ ] **Step 4: 运行 `yi-agent-app-server` 相关测试**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-app-server --lib side_gate && cargo test -p yi-agent-app-server --lib rpc::flags && cargo test -p yi-agent-app-server --lib kanban_gate && cargo test -p yi-agent-app-server --lib side
```
Expected: 全部 PASS，无编译或 clippy 告警。

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/side_gate.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/kanban_gate.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs
git commit -m "feat(app-server): make side conversation always enabled in all builds"
```

---

### Task 3: `yi-agent` TUI 移除实验开关门控并默认展示 `/help` 旁问段

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`

**Interfaces:**
- Consumes: Task 1 删除了 `yi_agent_flags::registry::SIDE_CONVERSATION_FLAG`
- Produces:
  - `crate::tui::app::SideRuntime::new(commands, events)` 默认即表示旁支可用（`channels.side.is_some()`）
  - `crate::tui::slash::help_text(target: Option<&str>) -> String` 无条件包含旁问目录与 `/side`、`/btw`、`/back`、`/side-close` 上下文帮助

- [ ] **Step 1: 更新 `main.rs` 移除 `side_enabled_check`**

修改 `yi-agent-rs/crates/yi-agent/src/main.rs`：

1. 删除 `fn side_enabled_check() -> bool` 及其文档注释（约 2964-2971 行）。
2. 在 `run_tui_agent` 中（约 3208-3209 行），将：
```rust
        let side_runtime = crate::tui::app::SideRuntime::new(handles.commands, handles.events)
            .with_live_enabled(side_enabled_check);
```
改为：
```rust
        let side_runtime = crate::tui::app::SideRuntime::new(handles.commands, handles.events);
```

- [ ] **Step 2: 清理 `tui/app.rs` 中的 `live_enabled` 钩子**

修改 `yi-agent-rs/crates/yi-agent/src/tui/app.rs`：

1. 检查全仓是否还有 `with_live_enabled` / `live_enabled` / `live_side_capable` 的引用（预期仅在本文件内部）。
2. 从 `SideRuntime` 结构体删除 `pub live_enabled: Option<fn() -> bool>` 字段，并从 `SideRuntime::disabled()`、`SideRuntime::new()` 中删除 `live_enabled: None`。
3. 删除 `SideRuntime::with_live_enabled` 方法与 `fn live_side_capable(...)` 辅助函数。
4. 在 `run_loop_with_side` 中移除对 `live_enabled` 的解构，并将 `let side_capable = live_side_capable(&channels.side, live_enabled);` 简化为 `let side_capable = channels.side.is_some();`。

- [ ] **Step 3: 简化 `tui/slash.rs` 中的 `help_text` 并更新单测**

修改 `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`：

1. 删除 `fn side_enabled() -> bool` 与 `pub fn help_text_with(target: Option<&str>, side_enabled: bool) -> String`。
2. 将 `pub fn help_text(target: Option<&str>) -> String` 直接实现为无条件包含旁问命令说明与「旁问:」目录段：
   - `Some((usage, description)) => format!("/{usage}\n{description}")`（不再有「（本版本未启用旁问）」分支）。
   - `None` 分支中无条件追加 `\n旁问:\n` 与 `super::side::SIDE_HELP_ENTRIES`。
3. 更新 `tests` 模块（约 1509-1567 行）：
   - `full_help_lists_side_commands_once_without_the_alias` 改为调用 `help_text(None)`。
   - `contextual_help_resolves_side_commands_but_not_the_alias_entry` 改为调用 `help_text(Some(...))`。
   - 删除 `help_omits_the_side_section_when_the_flag_is_off`、`contextual_help_still_explains_a_disabled_side_command`、`help_lists_side_commands_when_the_flag_is_on`。

- [ ] **Step 4: 运行 `yi-agent` TUI 测试**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent help && cargo test -p yi-agent --bin yi-agent side
```
Expected: 全部 PASS，且 `full_help_lists_side_commands_once_without_the_alias` 与 `contextual_help_resolves_side_commands_but_not_the_alias_entry` 在默认 release test 构建下直接通过。

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent/src/main.rs \
        yi-agent-rs/crates/yi-agent/src/tui/app.rs \
        yi-agent-rs/crates/yi-agent/src/tui/slash.rs
git commit -m "feat(tui): enable side conversation and /help entries by default"
```

---

### Task 4: `desktop` 前端移除 `side_conversation` 实验开关同步，保留握手能力协商

**Files:**
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/lib/sideCapability.ts`
- Modify: `desktop/src/lib/sideCapability.test.ts`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: 后端 `initialize` 回包中的 `capabilities.side_conversation_v2`；`flags/list` 不再返回 `side_conversation`。
- Produces:
  - `SideCapabilityRegistry` 仅保留 `set(client, cap)` 与 `get(client)`；移除 `updateSupported`。
  - `App.tsx` 的 `flagsCall` 不再处理 `side_conversation`。

- [ ] **Step 1: 从 `desktop/src/App.tsx` 删除 `flagsCall` 中的 `side_conversation` 分支**

修改 `desktop/src/App.tsx`（约 1269-1295 行）：删除 `if (written.name === "side_conversation" && isLocalRequest) { ... }` 及其上方说明注释。保留紧随其后的 `remote_ssh` 清理分支，并保留 `useHandshakeRecovery`、`connectionLifecycle` 及 `-32010` 自愈路径中对 `sideCapabilityRef.current.set(...)` 的调用。

- [ ] **Step 2: 从 `desktop/src/lib/sideCapability.ts` 与 `sideCapability.test.ts` 删除 `updateSupported`**

1. 在 `desktop/src/lib/sideCapability.ts` 中删除 `SideCapabilityRegistry.updateSupported` 方法及其 JSDoc 注释。
2. 在 `desktop/src/lib/sideCapability.test.ts` 中删除 `describe("SideCapabilityRegistry.updateSupported", ...)` 测试块以及不再使用的 `fakeClient`、`SideCapabilityRegistry` 导入（若 `SideCapabilityRegistry` 无其它测试引用，可保留或新增一条 `set`/`get` 测试确保无 unused import）。

- [ ] **Step 3: 清理 `desktop/src/App.test.tsx` 中的 `side_conversation` 实验开关桩与测试**

修改 `desktop/src/App.test.tsx`：

1. 删除 mock 状态中的 `sideConversationFlagEnabled` 字段定义、重置赋值（`state.sideConversationFlagEnabled = true`）、`flags/list` 桩中的 `side_conversation` 条目、以及 `flags/set` 桩中的 `if (name === "side_conversation") ...` 分支。
2. 删除以下 5 条专门验证在设置页「实验功能」拨 `side_conversation` 开关的测试：
   - `closes the local side when the flag is turned off`
   - `enables /side immediately after turning side_conversation on in settings`
   - `blocks subsequent /side at the policy layer after turning side_conversation off`
   - `trusts authoritative flags/list over flags/set params when syncing side capability`
   - `keeps /side enabled when flags/set(false) is rejected and flags/list stays true`
3. 保留 `refreshes side capability from initialize during -32010 recovery`，删除其中 `state.sideConversationFlagEnabled = false;` 这一行。

- [ ] **Step 4: 运行前端类型检查、单元测试与构建**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run src/lib/sideCapability.test.ts && npx vitest run src/App.test.tsx -t "refreshes side capability from initialize" && npx vitest run && npm run build
```
Expected: 全部 PASS，无 TS 报错，`npm run build` 退出码 0。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/App.tsx \
        desktop/src/lib/sideCapability.ts \
        desktop/src/lib/sideCapability.test.ts \
        desktop/src/App.test.tsx
git commit -m "feat(desktop): remove side_conversation experimental flag sync"
```

---

### Task 5: 同步项目管理文档与全量门禁验证

**Files:**
- Modify: `docs/project-management/yi-agent-flags.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/yi-agent-tui.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`（若条目计数变化）

**Interfaces:**
- Consumes: Task 1–4 的最终代码落点与验证命令输出
- Produces: 与代码现状一致的项目管理文档与全绿的 `just ci` 验证证据

- [ ] **Step 1: 更新 `docs/project-management/` 相关模块文件**

1. `docs/project-management/yi-agent-flags.md`：
   - 将原 `side_conversation 进注册表` 条目标注「已于 2026-12-02 毕业，见下条」，并新增毕业条目（参照 `superpowers_kanban` 毕业条目格式，写明 `side_conversation_is_not_a_flag`、`side_gate::from_process_environment` 恒开、TUI 默认常开、前端移除开关热同步及可验证判据）。
2. `docs/project-management/yi-agent-app-server.md`：
   - 更新旁问门控条目，写明 `side_gate::from_process_environment` 恒返回 `true`（dev/release 一致），删除 `rpc/flags.rs` 的关闭触发分支。
3. `docs/project-management/yi-agent-tui.md`：
   - 更新 `/side` 帮助与启动装配条目，写明旁问已默认常开、`/help` 无条件展示旁问段。
4. `docs/project-management/desktop.md`：
   - 更新原「设置页切换 `side_conversation` 开关实时同步旁问能力位」与「实验功能里可关旁问」条目说明，标明随 2026-12-02 毕业已移除实验开关热同步，保留 `initialize` 与 `-32010` 自愈的能力位协商。
5. 如新增了 `[x]` 条目，同步更新 `docs/project-management/README.md` 对应模块的「完成 / 总计」计数。

- [ ] **Step 2: 格式化并跑全量 CI 门禁**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: `just ci` 全部门禁全绿退出码 0。

- [ ] **Step 3: 确认前端再次全绿（若文档修改外无变动可确认工作区干净）**

Run: `git status -sb`
Expected: 只有 `docs/project-management/` 的变更待提交。

- [ ] **Step 4: 提交**

```bash
git add docs/project-management/
git commit -m "docs: record side_conversation graduation to default feature"
```
