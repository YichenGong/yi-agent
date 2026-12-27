# Windows CLI 子 Agent runtime 弹窗与双字符输入修复设计

- **日期**：2026-12-27
- **状态**：Draft
- **依赖卡片**：`2026-12-27-windows-optimization-design-2026-12-27-windows-optimization`（正在运行，已包含主循环与 `input_routing` 的 `KeyEventKind::Release` 过滤、Windows SQLite `busy_timeout` 及 Named Pipe / `runtime.lock` 修复）

---

## 1. 问题背景与根因结论

用户反馈 Windows 版本 CLI 存在两个问题：

### 问题 1：启动时出现「子 Agent runtime」弹窗画面

- **代码核查结论**：
  1. 旧版「启动本地 Agent Runtime?」选择框（`tui/runtime_prefs.rs`、`RuntimeStartupIntent::Prompt`、`/runtime` 命令）已于 `452b0516`（2026-11-29，`v0.1.18`）在**全平台**彻底删除；Windows 发行版从 `v0.1.23`（2026-12-20）起才引入，因此当前仓库及所有已发布的 Windows 版本均不存在旧的选择界面代码。
  2. 但 TUI 中**仍然保留了唯一一个与旧选择框视觉造型完全一致的居中浮层**：`render_runtime_notice_popup`（`yi-agent-rs/crates/yi-agent/src/tui/app/popups.rs:654-694`，注释明确标注 `Deliberately the same shape as the startup dialog`），标题为 `子 Agent runtime 未启用（按任意键继续）`，正文为 `子 Agent runtime 未能启用；重启 yi-agent 后即可用（当前版本 ...）`。
  3. 触发链路：`main.rs:3332` `attach_tui_runtime` 失败返回 `TuiRuntimeSession::Unavailable { reason }` -> 发送 `AgentEvent::SubagentRuntimeUnavailable` -> `tui/app/mod.rs:1382` 设置 `self.popups.runtime_notice_popup = Some(...)` -> `frame.rs:548` 居中绘制浮层。
  4. 在 Windows 上，`attach_tui_runtime` 更容易因 SQLite `SQLITE_BUSY`、Named Pipe 竞争或首次启动无 API key 等原因返回 `Unavailable`，从而在启动瞬间弹出该居中浮层，给用户造成“Windows 仍保留子 Agent runtime 选择画面”的直接观感。
  5. 实际上，`tui/history.rs:1204-1207` 已经把 `AgentEvent::SubagentRuntimeUnavailable` 渲染为一条非阻塞的会话历史提示行（`HistoryCell::Separator`），既能告知降级状态，又不会遮挡屏幕或打断首次输入。

### 问题 2：输入框输入一个字符跳出两个（例如 `hi` 变成 `hhii`）

- **根因**：
  1. `CrosstermEventSource::poll`（`yi-agent-rs/crates/yi-agent/src/tui/app/state.rs:228-234`）直接透传 `crossterm::event::read()?`。
  2. 主事件循环 `tui/app/mod.rs:1576` 处理 `Some(Event::Key(key))` 时**未过滤 `key.kind`**。
  3. Windows 控制台下 `crossterm` 读取 Win32 `KEY_EVENT_RECORD`，每次按键同时产生 `KeyEventKind::Press` 与 `KeyEventKind::Release`（长按还会产生 `KeyEventKind::Repeat`）；而 Linux/macOS 默认只上报 `Press`。
  4. 未忽略 `KeyEventKind::Release` 导致每个字符写入两次（`h` Press + `h` Release -> `hh`，`i` Press + `i` Release -> `ii`），同时单次 `Ctrl+C` 也会因 `Press` + `Release` 连续触发 `decide_exit_key` 而直接退出 TUI。
- **与现有卡片的边界**：
  - 看板上正在运行的 `2026-12-27-windows-optimization`（Task 5）已在主循环 `tui/app/mod.rs` 与 `tui/app/input_routing.rs` 中加入 `KeyEventKind::Release` 过滤；
  - 但仍缺少：
    1. 旁支对话按键入口 `tui/app/side_flow.rs::handle_side_key` 的 `KeyEventKind::Release` 守卫；
    2. 端到端 `TuiTestHarness` 回归测试（模拟 Windows `Press + Release` 序列输入 `h`/`i`/`Enter`，断言提交内容为 `"hi"` 而非 `"hhii"`；以及旁支对话 `Press + Release` 输入不重复）。

---

## 2. 设计方案

### 2.1 移除启动期 `runtime_notice_popup` 居中浮层，统一使用非阻塞历史提示

1. **删除居中浮层状态与渲染**：
   - `yi-agent-rs/crates/yi-agent/src/tui/app/popups.rs`：删除 `PopupStack.runtime_notice_popup` 字段及 `render_runtime_notice_popup` 函数。
   - `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`：处理 `AgentEvent::SubagentRuntimeUnavailable { stage, cause }` 时保留 `tracing::warn!` 日志，不再设置 `self.popups.runtime_notice_popup`。
   - `yi-agent-rs/crates/yi-agent/src/tui/app/frame.rs`：删除 `if let Some(text) = &self.popups.runtime_notice_popup` 渲染分支。
   - `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs`：删除 `popup_stack.runtime_notice_popup = None;` 清除逻辑与相关注释。
2. **保留非阻塞降级提示**：
   - `tui/history.rs:1204-1207` 保持不变：`AgentEvent::SubagentRuntimeUnavailable` 继续向 transcript 写入一条 `runtime_restart_notice()` 分隔提示行（含当前版本号），不阻断、不遮挡、不弹出任何居中浮层。
   - `tui/subagents.rs` 中的 `RUNTIME_RESTART_NOTICE`、`runtime_restart_notice_text()`、`runtime_restart_notice()` 继续供 `history.rs` 使用。
3. **测试更新**：
   - 更新 `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`：
     - 保留 `runtime_failure_alert_does_not_swallow_the_dismissing_key`（改断言：收到 `SubagentRuntimeUnavailable` 后**不出现** `子 Agent runtime 未启用（按任意键继续）` 弹窗边框，历史区出现重启提示，且用户输入 `hi` + `Enter` 直接提交 `"hi"`）。
     - 删除仅针对 `render_runtime_notice_popup` 居中浮层布局的两个旧测试（`the_failure_alert_is_rendered_into_the_viewport`、`the_failure_alert_keeps_the_version_on_the_remedys_line`），改为通过 `TuiTestHarness` 端到端验证 `SubagentRuntimeUnavailable` 在历史区渲染出重启提示与版本号且无居中弹窗。

### 2.2 补齐 Windows `KeyEventKind::Release` 旁支路径守卫与端到端防回归测试

1. **旁支对话守卫**：
   - `yi-agent-rs/crates/yi-agent/src/tui/app/side_flow.rs`：`handle_side_key` 入口增加：
     ```rust
     if key.kind == crossterm::event::KeyEventKind::Release {
         return KeyOutcome::None;
     }
     ```
     确保无论经过主循环还是直接单测/复用调用，旁支输入都不会处理 `Release` 事件。
2. **端到端 TUI 回归测试**：
   - 在 `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs` 中新增测试：
     - `windows_key_release_events_do_not_duplicate_typed_characters`：通过 `TuiTestHarness` 注入 Windows 风格的 `(Press, Release)` 事件对（`h` Press/Release、`i` Press/Release、`Enter` Press/Release、`Ctrl+Q` Press），断言 `input_rx` 收到的消息严格等于 `"hi"`。
     - `windows_ctrl_c_release_does_not_immediately_quit`：通过 `TuiTestHarness` 注入一次 `Ctrl+C` Press + `Ctrl+C` Release，再输入普通字符 + `Enter` + `Ctrl+Q`，断言首次 `Ctrl+C` 不会因为 `Release` 直接退出，后续输入仍可正常提交。
     - `side_flow_ignores_key_release_events`：直接调用 `handle_side_key` 传入 `h` Press + `h` Release + `i` Press + `i` Release，断言 `side.input.buffer == "hi"`。

---

## 3. 验收标准

1. TUI 收到 `AgentEvent::SubagentRuntimeUnavailable` 时，不再弹出任何居中浮层（屏幕不包含 `子 Agent runtime 未启用（按任意键继续）`），仅在历史区以非阻塞 `Separator` 提示并保留版本号。
2. 模拟 Windows `KeyEventKind::Press` + `KeyEventKind::Release` 序列输入 `hi` 时，主输入框与旁支输入框结果均为 `"hi"`（不再出现 `"hhii"`），且单次 `Ctrl+C`（Press + Release）不会立即退出 TUI。
3. `cargo fmt --all` 与 `just ci` 全绿。
