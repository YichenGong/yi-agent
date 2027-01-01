# 重启自动续跑（Auto-Resume on Restart）从实验功能转正为默认功能设计

日期：2027-01-02

## 1. 背景与目标

`auto_resume_on_restart`（app-server 意外关闭重启后自动恢复并续跑关闭前仍在运行的普通、组长与看板会话，不含等待审批中的会话）此前作为 dev-only 实验功能登记在 `yi-agent-flags` 注册表中（默认 `false`，`build_kind != "dev"` 硬闸恒关）。目前该能力已完成核心运行态账本与重启续跑调度、冷恢复架构简化与 `Busy` 线程锁退避重试、teardown 账本保护与崩溃回放误判完成修复，具备在正式版（`release`）与开发版（`dev`）默认常开的条件。

本次改造参照 `side_conversation`（2026-12-02）、`session_messaging`（2026-12-29）与 `collapsible_turn_process`（2026-12-30）的毕业范式，目标如下：

1. **移除全局实验开关**：将 `auto_resume_on_restart` 从 `yi-agent-flags` 注册表删除，开发版设置页「实验功能」Tab 自动不再出现该勾选项（`flags/list` 由 `REGISTRY` 动态产出）。
2. **正式版与开发版同等默认常开，不留设置开关**：在 `yi-agent-app-server` 生产装配入口（`server/startup.rs::production_attachments`）将 `auto_resume_gate` 切换为 `crate::feature_gates::always_on()`，解除对 `flags.json` 与 `build_kind == "dev"` 的门控；不在设置页（「通用」「特色功能」）或 `preferences.json` 新增替代开关。
3. **收敛孤立闸门模块**：删除同期并行开发留下的独立 `yi-agent-app-server/src/auto_resume_gate.rs` 模块，将其历史键名常量 `AUTO_RESUME_ON_RESTART_FLAG` 收口进统一模块 `src/feature_gates.rs`（与 `KANBAN_FLAG`、`SIDE_CONVERSATION_FLAG`、`SESSION_MESSAGING_FLAG` 同口径），消除重复 gate 抽象。
4. **保留可注入的 `FeatureGate` 闭包边界**：
   - `RuntimeAttachments.auto_resume_gate` 改为 `crate::feature_gates::FeatureGate`，生产路径注入 `feature_gates::always_on()`；
   - `run_boot_auto_resume` 的门控判读与 `initialize` 响应中的 `capabilities.auto_resume_on_restart` 保持不变（生产态恒为 `true`）；
   - 测试 harness 继续默认注入 `feature_gates::constant(false)` 隔离（避免非续跑测试意外触发冷恢复），既有针对关闭态零副作用与能力位实时翻转的防御测试全部保持有效。
5. **清理残留过时注释与同步进度文档**：清理 `turn_driver.rs`、`active_session_ledger.rs`、`server.rs`、`server/auto_resume.rs` 中过时的实验开关/写盘门控注释，并同步更新 `docs/project-management/` 文档。

## 2. 前置依赖

本设计依赖看板当前运行中的前置修复卡片：

- `2027-01-02-auto-resume-restart-false-completion-fix-design-2027-01-02-auto-resume-restart-false-completion-fix`（修复崩溃 turn 回放误判完成时间与侧边栏未读红点问题）。

看板入队时通过 `--depends-on 2027-01-02-auto-resume-restart-false-completion-fix-design-2027-01-02-auto-resume-restart-false-completion-fix` 确保该修复先合入 `main`，再向正式版默认全开。

## 3. 非目标

- 不在设置页（「通用」「特色功能」）或 `preferences.json` 中为重启自动续跑新增开关。
- 不修改桌面端（`desktop/`）代码：桌面端无硬编码的 `auto_resume_on_restart` 门控，设置页「实验功能」Tab 由后端 `flags/list` 动态渲染，注册表删除后自动消失。
- 不修改其它实验开关（`lead_agent`、`remote_ssh`、`persistent_mode`、`chatgpt_subscription_oauth`）及 `yi-agent-flags` 的 `build_kind == "dev"` 硬闸机制。
- 不修改重启自动续跑的业务规则：`AwaitingApproval` 跳过并清理、24h TTL 过期丢弃、3 次崩溃循环上限、cwd 不存在跳过、`Busy` 锁退避重试、以及 `persistent_mode` 恢复仍受 `persistent_gate` 约束等逻辑保持原样。

## 4. 详细设计

### 4.1 `yi-agent-flags`：从实验注册表毕业

修改 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`：

- 删除 `pub const AUTO_RESUME_ON_RESTART_FLAG: &str = "auto_resume_on_restart";` 及 `REGISTRY` 中的对应 `FlagDef` 条目。
- 在 `tests::graduated_flags_are_not_re_registered` 守护表中新增一条（数组长度同步从 `8` 更新为 `9`）：
  ```rust
  (
      "auto_resume_on_restart",
      "graduated on 2027-01-02 to a default feature (always on in release and dev)",
  ),
  ```
- 从 `tests::registered_flags_carry_complete_metadata` 的 `expected` 数组中移除 `("auto_resume_on_restart", AUTO_RESUME_ON_RESTART_FLAG)`。
- 删除原正向单测 `tests::auto_resume_on_restart_flag_is_registered_and_default_off`。
- 兼容行为：后端 `flags/list` 由 `REGISTRY` 动态产出，设置页「实验功能」Tab 自动不再展示该项；既有用户 `~/.yi-agent/flags.json` 中残留的 `"auto_resume_on_restart"` 键由 `yi-agent-flags` 读时自动忽略，不报错也不阻断启动。

### 4.2 `yi-agent-app-server`：收敛 `auto_resume_gate.rs` 至 `feature_gates.rs` 并生产常开

1. **删除 `yi-agent-rs/crates/yi-agent-app-server/src/auto_resume_gate.rs`**，并从 `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` 删除 `pub mod auto_resume_gate;` 及其文档注释。
2. **修改 `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs`**：
   - 更新顶部模块文档注释：将重启自动续跑（`AUTO_RESUME_ON_RESTART_FLAG`）列入「已转正为默认功能的历史开关」（与 `KANBAN_FLAG`、`SIDE_CONVERSATION_FLAG`、`SESSION_MESSAGING_FLAG` 并列）。
   - 新增历史键名常量：
     ```rust
     /// 重启自动续跑开关的历史键名，仅用于守住它不再回到实验注册表。
     pub const AUTO_RESUME_ON_RESTART_FLAG: &str = "auto_resume_on_restart";
     ```
   - 新增单元测试：
     ```rust
     #[test]
     fn auto_resume_on_restart_is_no_longer_an_experimental_flag() {
         assert_eq!(AUTO_RESUME_ON_RESTART_FLAG, "auto_resume_on_restart");
         assert!(
             yi_agent_flags::find(AUTO_RESUME_ON_RESTART_FLAG).is_none(),
             "auto_resume_on_restart graduated to a default feature and must not be in the experimental registry"
         );
     }
     ```
3. **修改 `yi-agent-rs/crates/yi-agent-app-server/src/server/startup.rs`**：
   - 在 `production_attachments` 中将：
     ```rust
     auto_resume_gate: crate::auto_resume_gate::from_process_environment(),
     ```
     改为：
     ```rust
     auto_resume_gate: crate::feature_gates::always_on(),
     ```
   - `run`、`serve_stdio_with_relay`、`serve_ws`（含 `yi-agent web`）全部共用 `production_attachments`，修改此一处即覆盖所有生产传输通道的 `dev` 与 `release` 构建。
   - 在 `server/startup.rs` 的 `tests` 模块新增单测 `production_attachments_enables_auto_resume_by_default`，断言 `crate::feature_gates::is_enabled(Some(&attachments.auto_resume_gate))` 为 `true`（不依赖 `flags.json` 或 `dev` 构建）。
4. **更新生产代码中的类型与注释引用**：
   - `src/server.rs`：`RuntimeAttachments.auto_resume_gate` 类型由 `crate::auto_resume_gate::AutoResumeGate` 改为 `crate::feature_gates::FeatureGate`，更新字段注释注明已转正为默认功能（生产注入 `feature_gates::always_on()`，测试注入 `feature_gates::constant`）。
   - `src/server/auto_resume.rs`：`use crate::auto_resume_gate::AutoResumeGate;` 改为 `use crate::feature_gates::FeatureGate;`，`BootAutoResumeCtx.auto_resume_gate` 改为 `&'a FeatureGate`，更新顶部模块注释去掉实验开关表述。
   - `src/active_session_ledger.rs`：顶部注释中的 [`crate::auto_resume_gate::AutoResumeGate`] 改为 [`crate::feature_gates::FeatureGate`]。
   - `src/server/driver/turn_driver.rs`：清理两处过时注释（`active_ledger` 字段与 `record_running` 调用处仍写着「写盘受 `auto_resume_gate` 门控（关闭时 no-op）」，实际写盘自 2026-12-30 起已无条件落盘，改为准确描述）。
5. **更新测试代码中的路径引用**：
   - `src/server/tests/mod.rs`、`src/server/tests/auto_resume.rs`、`src/server/tests/thread_index.rs`、`src/server/tests/transport.rs`、`src/server/tests/turn.rs`：将 `crate::auto_resume_gate::AutoResumeGate` 替换为 `crate::feature_gates::FeatureGate`，将 `crate::auto_resume_gate::constant` 替换为 `crate::feature_gates::constant`。
   - 保持测试 harness 默认行为不变（`Harness::new()` 仍默认注入关闭态开关以隔离普通单测；`Harness::with_auto_resume_flag(true)` / `with_auto_resume_gate` / `with_boot_auto_resume` 显式注入开启或可翻转闭包）。

### 4.3 项目进度文档同步

同一实现分支内同步更新：

- `docs/project-management/yi-agent-flags.md`：记录 `auto_resume_on_restart` 于 2027-01-02 从实验开关注册表毕业（对齐 `session_messaging` / `collapsible_turn_process` 毕业条目格式）。
- `docs/project-management/yi-agent-app-server.md`：更新重启自动续跑章节，记录 `auto_resume_on_restart` 已转正为正式默认功能、`auto_resume_gate.rs` 已收敛进 `feature_gates.rs`、`startup.rs::production_attachments` 注入 `feature_gates::always_on()`。
- `docs/project-management/README.md`：同步对应模块完成数。

## 5. 边界场景矩阵

| 场景 | 预期行为 |
|---|---|
| 正式版（`release`）或开发版（`dev`）启动 app-server（stdio / relay / ws） | `production_attachments` 注入 `feature_gates::always_on()`；`initialize` 返回 `capabilities.auto_resume_on_restart = true`；重启时自动读取 `active-sessions.json` 并续跑符合条件的会话 |
| 开发版桌面「设置 → 实验功能」 | 不再显示 `auto_resume_on_restart`；正式版仍无「实验功能」Tab |
| 既有用户 `~/.yi-agent/flags.json` 残留 `"auto_resume_on_restart": true/false` | `yi-agent-flags` 读时自动忽略未注册键，不报错、不阻断启动 |
| 中断会话处于 `AwaitingApproval` / 超 24h TTL / 达 3 次上限 / cwd 不存在 | 原有丢弃与清理规则不变 |
| 中断会话开启了持久模式（`persistent_mode: true`） | 仍需 `persistent_gate()` 为真才恢复持久模式（`persistent_mode` 仍是实验开关，不受本次影响） |
| 防御性单测注入 `feature_gates::constant(false)` 或运行时翻转 `AtomicBool` | `run_boot_auto_resume` 立即 no-op，`initialize` 的 `capabilities.auto_resume_on_restart` 实时反映闭包值 |
| 其它实验开关（`lead_agent` / `remote_ssh` / `persistent_mode` / `chatgpt_subscription_oauth`） | 行为零变化，`release` 硬闸仍生效 |

## 6. 验证策略

在 `yi-agent-rs/` 下执行：

- `cargo nextest run --all-features -p yi-agent-flags`
- `cargo nextest run --all-features -p yi-agent-app-server -E 'test(feature_gates) | test(auto_resume) | test(production_attachments)'`
- 静态检查确认无残留：`! grep -rn "auto_resume_gate::" yi-agent-rs/`
- `cargo fmt --all` 与 `just ci-fast`
- 合并到 `main` 后执行 `just ci-merge "$PRE_MERGE"`
