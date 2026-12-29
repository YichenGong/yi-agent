# 会话互聊（Session Messaging）从实验功能转正为默认功能设计

日期：2026-12-29

## 1. 背景与目标

普通会话跨项目异步互聊（`list_sessions` / `send_to_session`）此前作为 dev-only 实验功能登记在 `yi-agent-flags` 注册表中（键名 `session_messaging`，默认 `false`，`build_kind != "dev"` 硬闸恒关）。目前该能力已完整交付工具注册边界、主循环串行投递、`PeerExchangeGuard` 双向防循环熔断、桌面端工具卡片摘要与收到消息的气泡渲染，具备在正式版（`release`）与开发版（`dev`）默认常开的条件。

本次改造参照旁问（`side_conversation`，2026-12-02）从实验功能毕业的既定范式，目标如下：

1. **移除全局实验开关**：将 `session_messaging` 从 `yi-agent-flags` 注册表删除，开发版设置页「实验功能」Tab 自动不再出现该勾选项。
2. **正式版与开发版同等默认常开**：在 `yi-agent-app-server` 生产装配入口（`server/startup.rs::production_attachments`）将 `peer_gate` 从 `flag_gate(SESSION_MESSAGING_FLAG)` 切换为 `always_on()`，解除对 `flags.json` 与 `build_kind == "dev"` 的门控。
3. **不在设置页新增替代开关**：会话互聊是按需触发的普通会话工具能力（仅普通会话注册，不含组长与看板卡片会话），不进「设置 → 特色功能」，也不写 `preferences.json`。
4. **保留可注入的 `FeatureGate` 闭包边界**：
   - `server/driver/single_project.rs`（无头单项目看板驱动宿主）没有主循环 `peer_rx` 消费端，继续显式注入 `feature_gates::constant(false)`，不开放无人消费的信箱。
   - 工具侧与主循环 `PeerActionCtx::handle_peer_message` 继续保留 `feature_gates::is_enabled` 防御判定，使既有针对「门控关闭时拒绝注册与投递」的防御性单测保持有效。
5. **清理残留「实验功能」文案与注释**：将关闭态错误文案从「会话互聊实验功能未开启。」改为「会话互聊功能未开启。」，并同步更新代码注释与 `docs/project-management/` 文档。

## 2. 前置依赖

本设计基于 `2026-12-28-batch2-backend-storage-convergence`（已将原先 7 个 `*_gate.rs` 收敛为统一的 `yi-agent-app-server/src/feature_gates.rs`，并将 3 条生产启动装配收敛至 `server/startup.rs::production_attachments`）。看板入队时通过 `--depends-on 2026-12-28-batch2-backend-storage-convergence-design-2026-12-28-batch2-backend-storage-convergence` 保证该前置卡先合入 `main`。

## 3. 非目标

- 不在「设置 → 特色功能」或 `preferences.json` 中为会话互聊新增开关。
- 不修改其它实验开关（`lead_agent`、`remote_ssh`、`persistent_mode`、`collapsible_turn_process`、`auto_resume_on_restart`）及 `yi-agent-flags` 的 `build_kind == "dev"` 硬闸机制。
- 不修改会话互聊的业务边界：组长会话与看板卡片 worktree 会话仍不注册 `list_sessions` / `send_to_session`，也不能作为 `send_to_session` 的目标；`PeerExchangeGuard` 默认上限（6 次）与用户 `turn/start` / 删除会话清零行为保持不变。
- 不删除 `single_project.rs` 中的 `feature_gates::constant(false)` 防护，也不修改现有测试 harness 默认注入 `constant(false)` 的隔离策略（除非用例显式开启）。

## 4. 详细设计

### 4.1 `yi-agent-flags`：遵循既有毕业规范

修改 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`：

- 删除 `pub const SESSION_MESSAGING_FLAG: &str = "session_messaging";` 及 `REGISTRY` 中的对应 `FlagDef` 条目。
- 在 `tests::graduated_flags_are_not_re_registered` 守护表中新增一条：
  - `("session_messaging", "graduated on 2026-12-29 to a default feature (always on in release and dev)")`
  - 防止未来被误重新登记为「实验功能」页的死开关。
- 从 `tests::registered_flags_carry_complete_metadata` 中移除 `("session_messaging", SESSION_MESSAGING_FLAG)`。
- 后端 `flags/list` 由 `REGISTRY` 动态产出，因此设置页「实验功能」Tab 自动不再渲染 `session_messaging`；历史用户 `~/.yi-agent/flags.json` 中残留的 `"session_messaging"` 键由 `yi-agent-flags` 读时自动忽略，不报错也不阻断启动。

### 4.2 `yi-agent-app-server`：`feature_gates.rs` 与 `server/startup.rs`

1. **`yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs`**：
   - 更新顶部模块文档注释：将 `SESSION_MESSAGING_FLAG` 从「`yi-agent-flags` 实验开关」移至「已转正为默认功能的历史开关」（与 `KANBAN_FLAG`、`SIDE_CONVERSATION_FLAG` 并列）。
   - 将 `pub const SESSION_MESSAGING_FLAG: &str = yi_agent_flags::registry::SESSION_MESSAGING_FLAG;` 改为字面量 `pub const SESSION_MESSAGING_FLAG: &str = "session_messaging";`，注释改为「会话互聊开关的历史键名，仅用于守住它不再回到实验注册表。」（与 `SIDE_CONVERSATION_FLAG` 同口径）。
   - 更新单元测试：
     - 在 `flags_match_the_registry_and_a_stable_build_always_reports_off` 中移除 `SESSION_MESSAGING_FLAG`（仅保留仍在实验注册表内的 `LEAD_AGENT_FLAG` 与 `PERSISTENT_MODE_FLAG`）。
     - 新增 `session_messaging_is_no_longer_an_experimental_flag`，断言 `yi_agent_flags::find(SESSION_MESSAGING_FLAG).is_none()`。
2. **`yi-agent-rs/crates/yi-agent-app-server/src/server/startup.rs`**：
   - 在 `production_attachments` 中，将：
     ```rust
     peer_gate: crate::feature_gates::flag_gate(crate::feature_gates::SESSION_MESSAGING_FLAG),
     ```
     改为：
     ```rust
     peer_gate: crate::feature_gates::always_on(),
     ```
   - `run`、`serve_stdio_with_relay`、`serve_ws`（含 `yi-agent web`）三条生产入口全部复用 `production_attachments`，修改此一处即覆盖所有生产传输通道的 `dev` 与 `release` 构建。
   - 新增单测（在 `server/startup.rs` 或 `server/tests/peer_messaging.rs`）断言 `production_attachments` 构造出的 `peer_gate` 满足 `crate::feature_gates::is_enabled(Some(&attachments.peer_gate)) == true`（不依赖 `flags.json` 或 `dev` 构建）。

### 4.3 关闭态文案与注释收敛

1. **`yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs`**：
   - 将 `ListSessionsTool::execute` 与 `SendToSessionTool::execute` 中的关闭态错误文案由 `"会话互聊实验功能未开启。"` 更新为 `"会话互聊功能未开启。"`。
   - 同步更新本文件内对应单测断言（`text_of(&list_res).contains("会话互聊功能未开启")` 与 `text_of(&send_res).contains("会话互聊功能未开启")`）。
   - 更新顶部模块注释，去掉实验开关表述。
2. **`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/peer_actions.rs`**：
   - 将 `handle_peer_message` 中实时开关关闭时的错误文案由 `"会话互聊实验功能未开启。"` 更新为 `"会话互聊功能未开启。"`。
   - 更新 `PeerActionCtx::peer_gate` 字段注释，去掉「与其余实验功能开关同形」等过时描述。
3. **`yi-agent-rs/crates/yi-agent-app-server/src/server/tests/peer_messaging.rs`**：
   - 将断言 `"会话互聊实验功能未开启。"` 的两处更新为 `"会话互聊功能未开启。"`。
4. **`yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`**：
   - 更新 `peer_gate` 参数与注册段注释，注明会话互聊为正式默认功能（生产注入 `always_on()`，无头单项目驱动与防御测试可注入 `constant(false)`）。
5. **`desktop/src/lib/toolSummary.ts`**：
   - 更新 `LIST_SESSIONS` / `SEND_TO_SESSION` 上方注释，删除 `（session_messaging 实验开关）`。

### 4.4 项目进度文档同步

同一实现分支内同步更新：

- `docs/project-management/yi-agent-flags.md`：记录 `session_messaging` 于 2026-12-29 从实验开关注册表毕业（对齐 `side_conversation` 毕业条目格式）。
- `docs/project-management/yi-agent-app-server.md`：更新「普通会话跨项目异步互聊」段落，记录 `session_messaging` 已转正为默认常开功能（`startup.rs::production_attachments` 注入 `feature_gates::always_on()`，`dev` 与 `release` 同等默认开启）。
- `docs/project-management/README.md`：更新 `yi-agent-app-server` / `yi-agent-flags` 行计数与本次 spec/plan 链接。

## 5. 边界场景矩阵

| 场景 | 预期行为 |
|---|---|
| 正式版（`release`）或开发版（`dev`）启动 app-server（stdio / relay / ws） | `production_attachments` 注入 `feature_gates::always_on()`；普通会话默认注册 `list_sessions` 与 `send_to_session`，跨项目发现与异步投递开箱即用 |
| 组长会话或看板卡片 worktree 会话 | 仍不注册 `list_sessions` / `send_to_session`，也不能作为 `send_to_session` 目标 |
| 无头单项目看板驱动宿主（`single_project.rs`） | 显式注入 `feature_gates::constant(false)`，不注册工具也不开放无人消费的信箱 |
| 开发版桌面「设置 → 实验功能」 | 不再显示 `session_messaging`；正式版仍不显示「实验功能」Tab |
| 既有用户 `~/.yi-agent/flags.json` 残留 `"session_messaging": true/false` | `yi-agent-flags` 读时自动忽略未注册键，不报错、不阻断启动 |
| 既有防御性单测注入 `constant(false)` 或运行时翻转 `AtomicBool` 为 `false` | 装配期不注册两工具；已注册工具与主循环 `handle_peer_message` 立即返回 `"会话互聊功能未开启。"` |
| 其它实验开关（`lead_agent` / `remote_ssh` / `persistent_mode` / `collapsible_turn_process` / `auto_resume_on_restart`） | 行为零变化，`release` 硬闸仍生效 |

## 6. 验证策略

- Rust 侧（在 `yi-agent-rs/` 下）：
  - `cargo nextest run --all-features -p yi-agent-flags`
  - `cargo nextest run --all-features -p yi-agent-app-server -E 'test(feature_gates) | test(peer_messaging) | test(production_attachments)'`
  - `cargo fmt --all` 与 `just ci-fast`
  - 合并前完整 `just ci` 全绿
- 桌面端（若改了 `desktop/src/lib/toolSummary.ts` 注释）：
  - `cd desktop && npx vitest run src/lib/toolSummary.test.ts`
