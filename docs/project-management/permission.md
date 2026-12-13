# permission

## 模块说明

yi-agent 的权限管理系统。参考 codex 的 `--yolo` 和 claude 的 `--dangerously-skip-permissions`，对需要授权的工具调用（bash、write、edit）进行确认。支持分层白名单和黑名单，通过 `.yi-agent/permissions.toml` 持久化。

## 范围边界

**做什么：**
- PermissionsConfig 数据结构（serde 持久化到 TOML）
- PermissionChecker（分层白名单：工具类型 + 命令前缀/路径模式）
- 黑名单命令（默认拒绝，用户可主动确认执行）
- Agent 集成（AgentEvent::PermissionRequest / PermissionResolved）
- CLI flag（`--yolo` / `--dangerously-skip-permissions` 跳过所有确认）
- fallback_prefix 静态前缀提取（从工具调用中提取命令前缀/路径）
- TUI 确认弹窗（Allow / Deny / AlwaysAllow）

**不做什么：**
- 不做全局权限配置（仅项目级 `.yi-agent/permissions.toml`）
- 不做权限版本迁移（YAGNI）
- 不做多用户权限共享

## Features

- [x] 权限管理设计 — 设计文档完整 — [设计](../plans/2026-07-25-permission-management-design.md)
- [x] PermissionsConfig 数据结构 — `crates/yi-agent-core/src/permission.rs:7-46` `#[derive(Serialize, Deserialize)]`
- [x] PermissionChecker — `permission.rs:80-86` 三层检查（tool-level → prefix/path → NeedConfirm）
- [x] Agent 集成 — `agent.rs:157-164` 定义 `PermissionRequest`/`PermissionResolved` 事件 + `request_permission()` 发送
- [x] CLI flag — `crates/yi-agent/src/config.rs:73-78` 定义 `--yolo` / `--dangerously-skip-permissions`
- [x] TUI 确认 UI — `tui/app.rs:532-537` 在 `pending_permission_info()` 为 Some 时弹窗
- [x] fallback_prefix 与 gaps 修复 — `permission.rs` 的 `fallback_prefix` 静态提供前缀提取 + gaps 修复落地；未接线的 `PrefixExtractor` / `LlmPrefixExtractor` 已清理（2026-12-13） — [实现](../plans/2026-07-25-permission-gaps-impl.md)
- [x] TUI 权限弹窗完整显示命令 — `tui/cell.rs` 按终端宽度换行、折叠 4 行 + `[e]` 展开，命令原文不被改写；`tui/history.rs` 按工具精简 summary；验证：`cargo test -p yi-agent --bin yi-agent tui::cell::tests::permission_` 和 `cargo test -p yi-agent --bin yi-agent tui::history::tests::permission_summary`
- [x] 运行期可翻转的 yolo 开关 — `PermissionChecker` 持有共享 `YoloSwitch`（`crates/yi-agent-core/src/permission.rs:86`），`check` 在开关为真时把工具类型层视为全开、但黑名单仍硬拒（`:123-124`）；`is_yolo()`（`:109`）供上层读取/持久化运行时模式；YOLO 开启后，其派发的 `coding` 子任务同样以 `DangerFullAccess` 运行（子任务在 spawn 时继承父的有效沙箱，见 [subagent-runtime](./subagent-runtime.md) 的「coding 子任务继承父的有效沙箱」条目），`read_only` 子任务不受影响、恒只读；验证：`cargo test -p yi-agent-core --lib permission::tests::yolo_switch_flips_decision_at_runtime` — [设计](../plans/2026-09-27-desktop-yolo-mode-design.md)
