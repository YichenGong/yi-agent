# Guardian-Daemon Bridge 帧同步修复与会话创建解耦设计

**日期**：2026-11-27
**状态**：Draft（待用户审阅）
**范围**：范围 A（聚焦修复 bridge 帧错位与永久卡死 + 解耦普通会话创建/恢复；不重构底层 HMAC 与多阶段握手）

---

## 1. 背景与问题

桌面端在新建或打开会话时出现如下报错，且一旦出现后同项目内**每一次** `new thread` 与 `thread/resume` 均永久失败，只能重启整个桌面应用恢复：

```text
managed subagent runtime is not ready; prepare this project and retry opening the conversation:
subagent root could not attach: root authority was refused: the runtime refused the root authorization:
InvalidRequest: the daemon answered a prepare with Challenge { nonce: "...", root_id: "...", authority_seq: 1 }
```

经排查，这是两条独立缺陷叠加的结果：

1. **私有 bridge 发生帧错位且永不自愈**：
   - guardian 与 daemon 共用一条私有 Unix socketpair（`self.bridge`）。`round_trip` 在 2 秒超时（`PREPARE_BUDGET`）后返回 `Ok(None)`，既不排空流也不重连；daemon 稍后发出的 `Challenge` 滞留在接收缓冲中，被下一次 `Prepare` 读走，因 `nonce` 不匹配落入 `InvalidData` 报错分支。
   - `AuthorityMessage::Renew` 两侧应答不对称：guardian 发完即返回（不读应答），而 daemon 在 `Renew` 失败时会回发一帧 `Denied { nonce: "" }`，直接滞留在流中污染后续请求。
   - daemon 退出或重启时，`revoke_ready_if_gone` 未清空 `self.bridge` 与 `self.root_authority`（含 `installed` 表），新 daemon 启动后 guardian 仍发 `Renew`，触发新 daemon 回发 `Denied`，再次制造残留帧。
   - `send_bridge_frame` 未显式设置阻塞模式与写超时，在首次 `round_trip` 之前对非阻塞 socket 写入可能留下半帧。
   - 同一项目下所有会话复用这一条 bridge，且 guardian 控制循环严格串行，一旦流内多出一帧，之后每一次请求都会错位一格，永久卡死。
2. **可选的 subagent 装配阻断了必需的会话创建/恢复**：
   - 桌面壳启动 sidecar 时无条件注入 `YI_AGENT_LOCAL_MANAGEMENT=1`，导致 `thread/start`、`thread/resume` 及 `driver_resume` 中 `require_managed = managed_authority.is_some()` 恒为 `true`。
   - `Activation::require_managed(true)` 位于 `thread_store.create(&meta)` 之前，只要 `attach_delegation` 产生任何 `tooling_error`，整个 RPC 直接 `bail!` 退出，用户连不涉及 subagent 的普通对话都无法新建或打开。

---

## 2. 设计原则

1. **通道可自愈**：私有 bridge 上的单次超时、迟到帧或 daemon 换代，不得导致后续请求永久错位。
2. **契约严格对称**：会回帧的消息必须读取回帧，不读回帧的单向通知绝不回帧。
3. **可选能力不阻断必需能力**：普通聊天与本地工具是核心能力，subagent 委派是可选增强能力；委派装配失败时正常开放会话，同时通过已有通知通道明确提示用户，不静默降级。
4. **保留自动化硬门禁**：明确要求注入 `extra_session_env` 的冷装配路径（如看板合并驱动）继续严格报错，避免命令在不完整环境中执行。
5. **零破坏性兼容**：不修改 SQLite schema，不破坏现有 RPC / `Notification` wire 格式，不扩大到 HMAC 与多阶段握手的底层重构（该部分留待后续独立收敛）。

---

## 3. 详细设计

### 3.1 Guardian-Daemon Bridge 帧同步与状态重置

#### 3.1.1 应答契约对称化

涉及文件：
- `yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs`
- `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/root_authority.rs`

改动：
1. **`AuthorityMessage::Renew` 改为同步一问一答（与 `Install` 对称）**：
   - daemon 侧（`ForegroundBridge::handle`）拆出 `AuthorityMessage::Renew { stamp }` 独立分支：
     - `self.authority.apply(...)` 成功 → 返回 `Some(BridgeFrame::Committed { nonce: stamp.challenge_nonce.clone(), root_id: stamp.root_id.clone(), binding_epoch: stamp.binding_epoch })`。
     - 失败 → 返回 `Some(BridgeFrame::Denied { nonce: stamp.challenge_nonce.clone(), root_id: stamp.root_id.clone(), code: code_of(&error) })`。
   - guardian 侧（`Guardian::exchange`）删除 `if matches!(message, AuthorityMessage::Renew { .. })` 的只发不读分支，使 `Install` 与 `Renew` 统一走 `round_trip` 读取应答，并严格校验 `Committed` / `Denied` / `Refused`。
2. **单向通知恒不回帧**：
   - `AuthorityMessage::RevokeOwner` 与 `AuthorityMessage::Drain` 在 daemon 侧处理后，**无论成功或失败都恒返回 `None`**（失败时记 `tracing::warn`），确保 fire-and-forget 发送路径永远不会向流中写入无人消费的帧。

#### 3.1.2 按 `nonce` 关联的读循环（丢弃滞留帧）

涉及文件：
- `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/root_authority.rs`
- `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/guardian.rs`

改动：
1. 在 `root_authority.rs` 为 `BridgeFrame` 增加辅助方法 `response_nonce(&self) -> Option<&str>`，提取响应帧携带的 `nonce`：
   - `Challenge { nonce, .. }` → `Some(nonce)`
   - `Committed { nonce, .. }` → `Some(nonce)`
   - `Denied { nonce, .. }` → `Some(nonce)`
   - `Refused { nonce, .. }` → `Some(nonce)`
   - `RecoveryAnswer(answer)` → `Some(&answer.nonce)`
   - 其他请求帧 → `None`
2. 新增 `Guardian::round_trip_for_nonce(&mut self, frame: &BridgeFrame, expected_nonce: &str) -> std::io::Result<Option<BridgeFrame>>`：
   - 在整个 `PREPARE_BUDGET`（2s）截止时间 `deadline = Instant::now() + PREPARE_BUDGET` 内先写入请求帧，再循环读取响应帧；每次 `read_frame` 前将 `SO_RCVTIMEO` 设为 `deadline.saturating_duration_since(Instant::now())`。
   - 若读到的帧 `response_nonce()` 为 `Some(got)` 且 `got != expected_nonce`（例如上一轮超时后迟到的 `Challenge` / `Committed` / `Denied` / `RecoveryAnswer`）：记录 `tracing::warn!`（包含 `expected_nonce`、`got` 与帧类型）并**丢弃该帧继续读取**，不直接返回 `InvalidData`。
   - 若读到 `got == expected_nonce`（或无 `nonce` 字段的应答帧），返回 `Ok(Some(frame))`。
   - 若到达 `deadline` 或读超时，返回 `Ok(None)`（`BridgeOutcome::TimedOut`）。
   - 为防止异常死循环，单次 `round_trip_for_nonce` 设置丢弃上限（如最多丢弃 16 帧过期帧）；超过上限返回 `InvalidData` 错误。
3. `Guardian::exchange`（`Prepare` 与 `Install`/`Renew` 两步）以及 `forward_recovery` 全部改调 `round_trip_for_nonce(&frame, &nonce)`。
4. `Guardian::exchange` 中 `Install`/`Renew` 的 `Committed` / `Denied` 匹配分支同步补全 `nonce` 校验，避免滞留帧误匹配。

#### 3.1.3 统一写路径的阻塞与超时语义

涉及文件：
- `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/root_authority.rs`

改动：
- `Guardian::send_bridge_frame` 在 `write_frame` 前与 `round_trip_for_nonce` 一致地设置 `stream.set_nonblocking(false)?` 与 `stream.set_write_timeout(Some(PREPARE_BUDGET))?`，防止首次 `round_trip` 前在非阻塞 socket 上写出半帧破坏帧边界。

#### 3.1.4 Daemon 退出与换代时清空 Bridge 与授权表

涉及文件：
- `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/guardian.rs`
- `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/root_authority.rs`

改动：
1. 在 `Guardian::revoke_ready_if_gone` 中，当确认 daemon 退出或 lifeline 断开时，除现有清理 `self.daemon` / `self.daemon_lifeline` / `self.authorizations` 外，同步执行：
   - `self.bridge = None;`
   - 清空 `self.root_authority` 的 `installed` 与 `granted` 表（新增 `RootAuthority::clear_for_daemon_reset(&mut self)`）。
2. 在 `Guardian::attach_bridge` 接入新连接时，同步清空 `self.root_authority.installed`，保证新 daemon 永远收到 `Install` 而不是针对旧代进程的 `Renew`。

---

### 3.2 会话创建与恢复解耦（降级 + 可见提示）

#### 3.2.1 移除普通会话的 `require_managed` 硬阻断

涉及文件：
- `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`

改动：
1. **`thread/start`（`server/turn/start.rs`）**：
   - 不再调用 `activation.require_managed(require_managed)?` 阻断会话创建。
   - 若 `activation.tooling_error` 为 `Some(reason)`，会话照常完成 `thread_store.create(&meta)`、`threads.insert(...)`、`thread/started` 通知与 driver 启动；随后立即广播一条 `Notification::DelegationStatusUpdated`：
     - `thread_id`: 当前新会话 id
     - `turn_id`: `""`（空串，表示会话初始化阶段尚无回合）
     - `ready`: `false`
     - `failure`: `Some(DelegationFailurePayload { code: "unavailable".into(), reason })`
2. **`thread/resume`（`rpc/thread/lifecycle/resume.rs`）**：
   - 同样移除 `activation.require_managed(require_managed)` 的硬返回分支。
   - 会话正常打开并回放历史；若 `activation.tooling_error` 为 `Some(reason)`，在会话登记完成后广播同样的 `Notification::DelegationStatusUpdated`（`ready: false, code: "unavailable", reason`）。
3. **后台冷装配（`server/driver_resume.rs`）**：
   - 移除无条件的 `activation.require_managed(require_managed)` 阻断；
   - **保留** 现有的 `if !env.is_empty() && let Some(reason) = &activation.tooling_error` 严格校验（`:282-294`），确保看板等需要注入 `extra_session_env` 的自动化路径仍在缺失环境时拒绝执行。
   - 当 `env.is_empty()` 且存在 `tooling_error` 时，同样放行冷装配并广播 `DelegationStatusUpdated { ready: false, ... }`。
4. **`Activation::require_managed`（`server/thread_index.rs`）**：
   - 如全仓已无生产调用方，移除该方法及其专用单测，避免留死代码。

#### 3.2.2 前端提示行为核验（零新增 UI）

桌面端已有完整链路：
- `desktop/src/hooks/useNotificationRouter.ts` 已对 `thread/delegationStatus/updated` 做透传；
- `desktop/src/lib/threadStore.ts` 收到该通知后调用 `delegationWarningFor(ready, failure)` 写入 `thread.delegationWarning`；
- `desktop/src/App.tsx` 直接渲染 `<DelegationWarningNotice warning={current?.delegationWarning ?? null} />`。

实现时只需核验：在 `thread/start` 发出 `thread/started` 之后再发 `thread/delegationStatus/updated`（保证前端 store 里该 thread 条目已建立），以及 `thread/resume` 路径上前端收到该通知后横幅正确展示。

---

## 4. 测试与验收标准

### 4.1 单元测试与回归测试

1. **Bridge 迟到帧自愈回归（`yi-agent-supervisors`）**：
   - 构造 mock/socketpair 场景：先往流中写入一帧带旧 `nonce` 的 `Challenge`（模拟上一次 `Prepare` 超时后迟到的应答），再写入匹配新 `nonce` 的 `Challenge` 与 `Committed`。
   - 断言本次 `exchange` 跳过过期 `Challenge` 并返回 `Ok(BridgeOutcome::Committed { .. })`，不再报 `InvalidData`。
2. **`Renew` 应答对称性测试（`yi-agent-store` & `yi-agent-supervisors`）**：
   - daemon 侧 `Renew` 成功必须返回带同 `nonce` 的 `Committed`，失败返回带同 `nonce` 的 `Denied`。
   - `RevokeOwner` / `Drain` 无论成功或失败均返回 `None`（不留残留帧）。
   - guardian 侧 `Renew` 失败后，紧接着的下一次 `Prepare` 仍正常成功，不发生帧错位。
3. **Daemon 重启清空状态测试（`yi-agent-supervisors`）**：
   - 首次安装某 root 后触发 `revoke_ready_if_gone` 与新 `attach_bridge`，断言 `root_authority.installed` 已清空，下一次 `exchange` 发送 `Install` 而非 `Renew`。
4. **普通会话解耦与降级通知测试（`yi-agent-app-server`）**：
   - 在 `managed_authority.is_some()` 且 broker 拒绝授权的条件下调用 `thread/start` 与 `thread/resume`：
     - RPC 必须返回成功，thread 正常落盘并可继续发普通 turn；
     - 客户端必须收到 `thread/delegationStatus/updated`（`ready: false, failure.code == "unavailable"`），且原因包含底层拒绝信息。
   - `driver_resume` 带非空 `extra_session_env` 且 `tooling_error.is_some()` 时仍必须返回 `RestoreFailed`。

### 4.2 端到端与 CI 验证

- 变更完成后在 worktree 内跑受影响 crate 测试（`yi-agent-store`、`yi-agent-supervisors`、`yi-agent-app-server`），再跑 `cargo fmt --all` 与 `just ci` 全绿。
- 同步更新 `docs/project-management/subagent-runtime.md` 与 `docs/project-management/README.md` 对应条目状态与验证证据。
