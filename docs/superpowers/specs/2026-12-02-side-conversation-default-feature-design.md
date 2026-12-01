# 旁问（Side Conversation）从实验功能转正为默认功能设计

日期：2026-12-02

## 1. 背景与目标

旁问（`/side`、`/btw`、`/back`、`/side-close`）此前作为 dev-only 实验功能登记在 `yi-agent-flags` 注册表中（键名 `side_conversation`，默认 `false`，`build_kind != "dev"` 硬闸恒关）。目前旁问已完成核心架构瘦身（共享 `SideManager`、单一能力位 `side_conversation_v2`、前端单活 `useSideSession`）、安全快照修复（工具调用中打开旁问保留已完成历史），具备在正式版（`release`）与开发版（`dev`）默认可用的条件。

本次改造目标：

1. **移除全局实验开关**：将 `side_conversation` 从 `yi-agent-flags` 注册表删除，设置页「实验功能」Tab 自动不再出现该勾选项。
2. **正式版与开发版同等默认常开**：解除 app-server（`initialize` 能力位、`side/*` 四个 RPC）、TUI（运行期入口、`/help` 目录与上下文帮助）对 `flags.json` 与 `build_kind == "dev"` 的门控。
3. **不在设置页新增替代开关**：旁问是按需触发的交互命令（用户不输入 `/side` 或 `/btw` 即零开销、无界面占用），与 `session_search`、`superpowers_kanban` 毕业范式一致，不进「设置 → 特色功能」。
4. **保留跨版本能力协商与防御边界**：
   - 前端继续按握手回包 `capabilities.side_conversation_v2` 与 `scope` 决定是否允许发起旁问（用于兼容旧版远端宿主，以及 `observe` 只读会话限制）。
   - app-server 继续保留 `SideGate` 注入点，使现有针对「能力未开放时返回 `-32601` 且优先于 scope 校验」的防御性单测保持有效。
   - `yi-agent-runtime` 中的 `SideManager::close_all` 与 `CloseReason::FeatureDisabled` 保持原样，不破坏既有单测与协议类型。

## 2. 非目标

- 不在「设置 → 特色功能」或 `preferences.json` 中为旁问新增开关。
- 不修改其它实验开关（`lead_agent`、`remote_ssh`）及 `yi-agent-flags` 的 `build_kind == "dev"` 硬闸机制。
- 不修改旁问核心运行时（`yi-agent-core::side_context`、`yi-agent-runtime::side_conversation`）、TUI 双视图交互、或桌面 `useSideSession` 状态机。
- 不删除 `capabilities.side_conversation_v2` 能力位协商机制（前端连旧版远端宿主时仍需 fail-closed）。

## 3. 总体架构与关键决策

### 3.1 `yi-agent-flags`：遵循既有毕业规范

参照 `session_search`、`dynamic_island`、`superpowers_kanban` 毕业先例：

- 删除 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 中的 `SIDE_CONVERSATION_FLAG` 常量与 `REGISTRY` 条目。
- 将 `the_side_conversation_flag_is_registered` 替换为反向守护测试 `side_conversation_is_not_a_flag`，显式断言 `find("side_conversation").is_none()`，防止未来误重新登记成设置页死开关。
- 后端 `flags/list` 由 `REGISTRY` 动态产出，因此设置页「实验功能」Tab 自动不再渲染 `side_conversation`。

### 3.2 `yi-agent-app-server`：沿用 `kanban_gate` 毕业范式

1. **`side_gate.rs`**：
   - `from_process_environment()` 直接返回 `true`（旁问为默认功能，dev 与 release 构建恒开）。
   - 保留 `SideGate` 类型别名（`Arc<dyn Fn() -> bool + Send + Sync>`）和 `SIDE_CONVERSATION_FLAG` 常量（仅用于 `side_conversation_is_no_longer_an_experimental_flag` 断言与文档对照，不注册到 `yi-agent-flags`）。
   - 删除不再有生产或测试调用者的 `resolve_from_store` 与 `is_enabled`（避免死代码告警）。
   - 更新 `side_gate::tests`（逐条对齐 `kanban_gate.rs`）：
     - `side_conversation_is_no_longer_an_experimental_flag`：断言 `yi_agent_flags::find(SIDE_CONVERSATION_FLAG).is_none()`。
     - `the_process_environment_entry_is_always_on`：断言 `from_process_environment() == true`。
2. **`kanban_gate.rs`**：
   - 更新顶部文档注释中「side 的开关仍要求 `build_kind == "dev"`」的过时对比说明。
3. **`rpc/flags.rs`**：
   - 删除 `flags/set` 成功后触发的 `turns_side_conversation_off` 分支、`turns_side_conversation_off` 辅助函数及其单元测试（`side_conversation` 已不在注册表中，`flags/set` 会直接返回未知 flag 错误，该分支已成死代码）。
   - 清理不再使用的 `use std::sync::Arc;`（如已无其它引用，避免 clippy 警告）。
4. **`initialize` 与 `rpc/side.rs`**：
   - 生产构造点（`server/transport/scoped.rs`、`ws.rs`）继续注入 `Arc::new(crate::side_gate::from_process_environment)`，在 dev 与 release 构建下恒返回 `true`，因此：
     - `initialize` 恒广播 `capabilities.side_conversation_v2: true`；
     - `side/open`、`side/turnStart`、`side/turnInterrupt`、`side/close` 不再因实验开关返回 `-32601`，直接进入 `Scope::Control` 权限检查与业务处理。
   - 既有使用 `Harness::with_side_flag(false)` 的防御性测试无需删除，继续验证关闭门控时的 `-32601` 优先于 scope 校验契约。

### 3.3 `yi-agent`（TUI）：默认常开

1. **`main.rs`**：
   - 删除 `side_enabled_check()` 函数。
   - `run_tui_agent` 中构造 `SideRuntime` 时去掉 `.with_live_enabled(side_enabled_check)`，改为直接 `SideRuntime::new(handles.commands, handles.events)`。
2. **`tui/app.rs`**：
   - `SideRuntime::live_enabled`、`with_live_enabled` 与 `live_side_capable` 的实时开关分支仅用于读取 `side_conversation` 实验开关；检查是否有其它测试使用后，移除 `live_enabled` 字段、`with_live_enabled` 方法与 `live_side_capable` 辅助函数，统一直接用 `channels.side.is_some()` 判定 `side_capable`（测试里的 `SideRuntime::disabled()` 仍可构造 `side_capable == false` 的降级场景）。
3. **`tui/slash.rs`**：
   - 删除 `side_enabled()` 私有函数（不再引用 `yi_agent_flags::registry::SIDE_CONVERSATION_FLAG`）。
   - `help_text(target: Option<&str>)` 直接渲染包含「旁问」段与 `/side`、`/btw`、`/back`、`/side-close` 上下文帮助的完整内容；删除 `help_text_with` 与「（本版本未启用旁问）」分支。
   - 更新 `tui/slash.rs` 单测：
     - `full_help_lists_side_commands_once_without_the_alias`、`contextual_help_resolves_side_commands_but_not_the_alias_entry` 改为直接调用 `help_text(...)`（不再需要传 `true` 绕过 release 构建硬闸）。
     - 删除 `help_omits_the_side_section_when_the_flag_is_off`、`contextual_help_still_explains_a_disabled_side_command`、`help_lists_side_commands_when_the_flag_is_on` 三条实验开关专属测试。

### 3.4 `desktop` 前端：清理实验开关热同步，保留能力协商

1. **`desktop/src/App.tsx`**：
   - 删除 `flagsCall` 中 `if (written.name === "side_conversation" && isLocalRequest)` 整个分支及其注释（不再把 `flags/list` 的 `side_conversation` 回灌到 `sideCapabilityRef`，也不再调用 `sideSessionRef.current.closeSide("flag")`）。
   - 保留 `useHandshakeRecovery`、`connectionLifecycle` 与 `-32010` 自愈路径中对 `initialize` 回包调用 `sideCapabilityRef.current.set(client, parseSideCapability(initialized, scope))` 的逻辑，用于兼容旧版远端宿主与跨代重启。
2. **`desktop/src/lib/sideCapability.ts` 与 `desktop/src/lib/sideCapability.test.ts`**：
   - 删除 `SideCapabilityRegistry.updateSupported` 方法（唯一调用点就是 `App.tsx` 的 `flagsCall`）及其对应的 `describe("SideCapabilityRegistry.updateSupported", ...)` 单测。
   - 保留 `parseSideCapability`、`SideCapabilityRegistry.set/get` 及对应单测。
3. **`desktop/src/App.test.tsx`**：
   - 移除测试 mock 状态中的 `sideConversationFlagEnabled` 字段、以及 `flags/list` 与 `flags/set` 桩中关于 `side_conversation` 的条目。
   - 删除五条专门测试「在设置页实验功能拨 `side_conversation` 开关」的用例：
     - `closes the local side when the flag is turned off`
     - `enables /side immediately after turning side_conversation on in settings`
     - `blocks subsequent /side at the policy layer after turning side_conversation off`
     - `trusts authoritative flags/list over flags/set params when syncing side capability`
     - `keeps /side enabled when flags/set(false) is rejected and flags/list stays true`
   - 保留 `refreshes side capability from initialize during -32010 recovery`（去掉其中已删除的 `state.sideConversationFlagEnabled = false` 赋值），继续守护重握手刷新能力位的契约。

### 3.5 文档与项目进度同步

同一实现 PR/合并内同步更新：

- `docs/project-management/yi-agent-flags.md`：登记 `side_conversation` 已从注册表毕业（2026-12-02），参照 `superpowers_kanban` 毕业条目格式。
- `docs/project-management/yi-agent-app-server.md`：更新旁问门控说明（`side_gate::from_process_environment` 恒开，不再受 `flags.json` / `build_kind` 限制）。
- `docs/project-management/yi-agent-tui.md`：更新 `/side` 帮助与入口说明（默认常开，不再受实验开关隐藏）。
- `docs/project-management/desktop.md`：标注实验开关热同步已随 `side_conversation` 毕业移除，保留握手能力协商。
- `docs/project-management/README.md`：如有计数变化同步更新。

## 4. 数据流与边界场景

| 场景 | 预期行为 |
|---|---|
| 正式版（`release`）或开发版（`dev`）启动 app-server | `initialize` 恒返回 `capabilities.side_conversation_v2: true`；`side/*` 四个 RPC 正常受理（仍校验 `Scope::Control`） |
| 正式版或开发版启动 TUI | `/help` 目录包含「旁问」段；`/help side`、`/help btw`、`/help back`、`/help side-close` 展示完整说明；`/side`、`/btw` 直接可用 |
| 正式版或开发版桌面「设置 → 实验功能」 | 开发版不再出现 `side_conversation`；正式版仍不显示「实验功能」Tab |
| 桌面连接旧版远端宿主（握手未返回 `side_conversation_v2: true`） | `parseSideCapability` 返回 `supported: false`，`/side` 在前端策略层提示「当前宿主不支持旁问」且不发 `side/open` |
| 手机/桌面 `observe` 权限连接 | `parseSideCapability` 返回 `canControl: false`，无法发起旁问 |
| 经中继发生 `-32010` 自愈重握手 | 用新 `initialize` 回包刷新 `sideCapabilityRef` |
| 其它实验开关（`lead_agent` / `remote_ssh`） | 行为零变化，`release` 硬闸仍生效 |
| 既有用户 `~/.yi-agent/flags.json` 里残留 `"side_conversation": true/false` | `yi-agent-flags` 读时自动忽略未注册键，不报错不阻断启动 |

## 5. 验证策略

- Rust 侧（在 `yi-agent-rs/` 下）：
  - `cargo test -p yi-agent-flags`
  - `cargo test -p yi-agent-app-server --lib side_gate`
  - `cargo test -p yi-agent-app-server --lib rpc::flags`
  - `cargo test -p yi-agent --bin yi-agent help`
  - `cargo test -p yi-agent --bin yi-agent side`
  - `cargo fmt --all` 与 `just ci` 全绿
- 前端侧（在 `desktop/` 下）：
  - `npx tsc --noEmit`
  - `npx vitest run src/lib/sideCapability.test.ts`
  - `npx vitest run src/App.test.tsx -t "refreshes side capability from initialize"`
  - `npx vitest run` 全绿
  - `npm run build` 成功
