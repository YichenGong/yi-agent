# 简化 Guardian-Daemon Root Authority 协议设计

**日期**：2026-11-28
**状态**：Draft（待用户审阅）
**范围**：简化 guardian 与 daemon 之间私有授权桥的协议与状态机，消除过度设计的两阶段握手、双分支续期与单机冗余的 tombstone 序号机制；不动 SQLite schema、外层 `RootAuthorization` 凭证格式、桌面/CLI 接入层与 `Recovery` 控制协议。

---

## 1. 背景与问题

桌面端与 CLI 在受管运行时下打开或重连会话时，持续出现如下报错：

```text
this session has no brokered authority for thread-...:
root authority was refused: the runtime refused the root authorization:
InvalidRequest: the daemon refused the install: StaleAttempt
```

根因是 guardian 与 daemon 之间私有授权桥的协议设计过度复杂，且存在直接的状态矛盾：

1. **同一客户端重复授权必撞 `StaleAttempt`**：
   - `RootAuthorityTable::authorize` 每次为同一 `root_id` 重新授权时都将 `binding_epoch` 递增（1 → 2）；
   - `Guardian::exchange` 见 `installed` 集合中已有该 `root_id`，转而发送 `AuthorityMessage::Renew`；
   - daemon 侧 `AuthorityTable::apply` 处理 `Renew` 时强校验 `authority.binding_epoch == stamp.binding_epoch`，看到 `1 != 2` 直接返回 `ForegroundError::StaleAttempt`。
2. **两阶段握手与多张并行状态表制造无意义的脆弱性**：
   - 一次授权需要两轮往返（`Prepare` → `Challenge` → `Install`/`Renew` → `Committed`），在两端同时维护 `granted`、`installed`、`reserved`、`revoked`、`challenges`、`reservations`、`pending`、`tombstones` 共八张临时状态表。
   - 这些机制最初是为了在假设异步乱序网络与跨进程恶意重放的威胁模型下防止租约延寿与旧帧复活；但实际运行环境是**单机、单条本地保序 Unix socketpair、guardian 主循环严格串行**，根本不存在网络乱序，反而因两端状态漂移反复引发 `StaleAttempt`、`OperationConflict` 与帧错位。

---

## 2. 设计原则与边界

### 2.1 保留的真实不变量

1. **前台会话防误杀**：受管前台 root 在 `foreground_root_state` 中记录为 `Managed`，不接受后台 worker 的 idle/wall-time watchdog 结算。
2. **多前端归属与退出回收**：daemon 知道每个 root 属于哪个活跃客户端（`client_run_id`）及其租约截止时间；客户端退出或租约过期时，guardian 发送 `RevokeOwner`，daemon 立即移除该客户端名下所有 root 的准入。
3. **活跃归属保护**：若某个 root 当前已属于未过期的活跃客户端 A，客户端 B 申请授权仍被拒绝（`AuthorityDenied`）；但**同一客户端 A 重复申请**永远幂等成功。
4. **私有通道隔离与帧同步卫生**：授权仍只经由 guardian 启动 daemon 时建立的私有 Unix socketpair 下发；保留按 `nonce` 丢弃超时迟到帧的读循环（上限 16 帧）、统一阻塞写超时，以及单向通知恒不回帧的契约。

### 2.2 明确砍掉的冗余复杂度

1. 砍掉两阶段 `Prepare` / `Challenge` 握手（`BridgeFrame::Prepare`、`BridgeFrame::Challenge`），以及 daemon 侧 `challenges`、`reservations`、`pending` 三张临时表与 `CHALLENGE_TTL`。
2. 砍掉 `Install` / `Renew` 双分支（`AuthorityMessage::Renew`）与 guardian 侧 `installed`、`reserved` 集合，合并为单一幂等 `Install`（upsert 语义）。
3. 砍掉 `tombstones`、`authority_seq`、`requested_seq`、`last_authority_seq`（以及 guardian 侧 `revoked` 集合）。单机保序通道 + 串行主循环下，撤销直接删除内存条目即可。
4. 砍掉同一活跃客户端重复授权时的 `binding_epoch` 自增。

### 2.3 非目标（本次不动）

- 不改 SQLite schema 与 `foreground_root_state` 表结构（`binding_epoch`、`driver_epoch` 列原样保留）。
- 不改外层 `RootAuthorization` 凭证结构、attach ledger、桌面壳与 CLI 的 `authorize_root` 调用方式。
- 不改 `BridgeFrame::Recovery` / `RecoveryAnswer` 恢复控制协议与 `ForegroundFence` 的既有语义。

---

## 3. 详细设计

### 3.1 简化后的 Wire 类型（`yi-agent-lifecycle`）

涉及文件：`yi-agent-rs/crates/yi-agent-lifecycle/src/foreground.rs`

1. **`AuthorityStamp`** 精简为：
   - 保留：`scope_key: String`、`generation: String`、`owner: String`、`root_id: String`、`binding_epoch: u64`、`nonce: String`（原 `challenge_nonce` 更名，用于一问一答帧关联）、`remaining_lease_ms: u64`、`authority_scope: RootAuthorityScope`、`workspace: std::path::PathBuf`（原从 `Prepare.intent.workspace` 传入，现随 `Install` 一次带齐）。
   - 移除：`authority_seq`、`challenge_nonce`。
2. **`AuthorityMessage`** 精简为三个变体：
   - `Install { stamp: AuthorityStamp, authorization: Box<RootAuthorization> }`（请求-响应，幂等 upsert）。授权体装箱是必须的：它比其它变体宽约四倍，而不装箱会让每个变体、以及包着它们的 `BridgeFrame` 都按最宽的那个对齐，撑大这条每帧都要过一次的内核通道消息。
   - `RevokeOwner { owner: String, generation: String }`（单向通知，恒不回帧）
   - `Drain { generation: String }`（单向通知，恒不回帧）
   - 移除：`Renew`。
3. **`BridgeFrame`** 精简为：
   - `Authority(AuthorityMessage)`
   - `Committed { nonce: String, root_id: String, binding_epoch: u64 }`
   - `Denied { nonce: String, root_id: String, code: ForegroundErrorCode }`
   - `Recovery(Box<BridgeRecovery>)`
   - `RecoveryAnswer(Box<BridgeRecoveryAnswer>)`
   - 移除：`Prepare`、`Challenge`、`Refused`。

### 3.2 Daemon 侧：`AuthorityTable` 与 `ForegroundBridge`（`yi-agent-store`）

涉及文件：
- `yi-agent-rs/crates/yi-agent-store/src/ipc/authority.rs`
- `yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs`
- `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`

1. **`AuthorityTable`** 内部只保留两项状态：
   - `generation: String`
   - `authorities: HashMap<String, InstalledAuthority>`
   - 移除 `challenges`、`tombstones`、`reservations`、`nonce_seq`、`bridge`，以及 `issue_challenge`、`consume_challenge`、`reserve`、`abandon_reservation`、`reservation_matches`、`next_authority_seq`、`tombstone_seq` 等全部辅助方法。
   - `InstalledAuthority` 保留：`client_run_id`、`scope_key`、`binding_epoch`、`scope`、`workspace: Option<PathBuf>`、`capability_digest: [u8; 32]`、`expires_at: Instant`（移除 `authority_seq`）。
2. **`AuthorityTable::apply` 处理规则**：
   - `Install { stamp, authorization }`：
     1. 校验 `stamp.generation == self.generation`，不匹配返回 `Err(ForegroundError::StaleAttempt)`；
     2. 校验 `authorization` 的 `root_id` / `client_run_id` / `scope_key` 与 `stamp` 一致，不一致返回 `Err(ForegroundError::AuthorityDenied)`；
     3. 若 `stamp.remaining_lease_ms == 0`，返回 `Err(ForegroundError::ConfirmationExpired)`；
     4. 若 `self.authorities.get(&stamp.root_id)` 存在且 `existing.expires_at > now` 且 `existing.client_run_id != stamp.owner`，返回 `Err(ForegroundError::AuthorityDenied)`（拒绝跨活跃客户端抢占）；
     5. 其余情况（首次安装、原条目已过期、或**同一客户端重复安装**）：直接覆盖写入 `InstalledAuthority`，过期时间设为 `now + Duration::from_millis(stamp.remaining_lease_ms)`。
   - `RevokeOwner { owner, generation }`：
     - `generation != self.generation` 返回 `Err(ForegroundError::StaleDriver)`；
     - 否则直接 `self.authorities.retain(|_, a| a.client_run_id != *owner)`。
   - `Drain { generation }`：
     - `generation != self.generation` 返回 `Err(ForegroundError::StaleDriver)`；
     - 否则 `self.authorities.clear()`。
3. **`ForegroundBridge`**：
   - 移除 `pending: HashMap<String, PendingPrepare>` 与 `prepare(...)`。
   - `handle` 收到 `AuthorityMessage::Install { stamp, authorization }` 时：
     1. 若 `self.closed`，返回 `Some(BridgeFrame::Denied { nonce: stamp.nonce, root_id: stamp.root_id, code: ForegroundErrorCode::AuthorityDenied })`；
     2. 调用 `self.authority.apply(...)`；
     3. 若 `stamp.authority_scope == RootAuthorityScope::RecoveryOnly`：校验 `repository.persisted_foreground_root(&root)` 存在（不存在返回 `RecoveryAuthorityMissing`），不改写持久化行；
     4. 若 `stamp.authority_scope == RootAuthorityScope::Business`：若 `repository.task_exists(&root)` 且尚未写入 `foreground_root_state`，写入初始 `PersistedForegroundRoot`（`classification: Managed, binding_epoch: stamp.binding_epoch, driver_epoch: 0, owner_client_id: Some(stamp.owner), admission: Closed`）；若该 root 的持久化行已存在（同客户端重复授权场景），不覆盖已有 `driver_epoch` 与 `admission` 状态，直接放行；若 `tasks` 中尚无该行，保持现有机制在 attach 时通过 `classify_installed_root` 延迟落盘；
     5. 成功返回 `Some(BridgeFrame::Committed { nonce: stamp.nonce, root_id: stamp.root_id, binding_epoch: stamp.binding_epoch })`；失败返回 `Some(BridgeFrame::Denied { nonce: stamp.nonce, root_id: stamp.root_id, code: code_of(&error) })`。
   - `handle` 收到 `RevokeOwner` / `Drain`：执行 `self.authority.apply`，失败仅打 `tracing::warn`，恒返回 `None`。
   - `bridge_eof`：设 `self.closed = true` 并清空 `self.authorities`。
   - `bridge_reconnected`：设 `self.closed = false`。
4. **`RuntimeCoordinator::serve_bridge_frame`**：
   - 保持现有行为：`Install` 返回 `Committed` 后顺手调用 `apply_authority_update(Bind(authorization))`，关闭 attach ledger 的竞态窗口。
   - 清理 `runtime.rs` 中测试/内部辅助路径里残留的 `Prepare` / `Challenge` 样板代码，直接发 `Install`。

### 3.3 Guardian 侧：`RootAuthorityTable` 与 `Guardian::exchange`（`yi-agent-supervisors`）

涉及文件：
- `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/root_authority.rs`
- `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/guardian.rs`

1. **`RootAuthorityTable`** 精简为单张表 `granted: HashMap<String, GrantedRoot>`：
   - 移除 `revoked`、`reserved`、`installed` 三张集合，以及 `is_installed`、`mark_installed`、`clear_installed`、`reservation`、`reservation_workspace`、`answer_challenge`、`handle_bridge_frame`。
   - `GrantedRoot` 移除 `last_authority_seq`。
   - `authorize`：
     - 若已有 `existing_owner` 且 `existing_owner != client_run_id`，拒绝；
     - 若 `self.granted.get(root_id)` 存在且 `existing.client_run_id == client_run_id`：保持 `binding_epoch = existing.binding_epoch` 不变；否则 `binding_epoch = 1`；
     - 生成新 `capability`，写入 `self.granted`。
   - `revoke_owner(client_run_id)`：直接从 `self.granted` 移除该客户端所有条目，返回移除掉的 root id 列表（`Vec<String>`），供 `RevokeOwner` 只做一次通知用。
   - `AuthorizeRequest` 删除 `intent` 字段：两阶段方案里它只被用来把 `workspace` 存进 `reserved`，单步之后根 id 与 workspace 都由调用方直接带进 `Install`，表里不再有第二个消费者，留着只会诱使后续实现又把它当状态用。
   - `clear_for_daemon_reset()`：直接 `self.granted.clear()`。
2. **`Guardian::exchange`** 简化为单次往返：
   - 若 `self.bridge.is_none()`，返回 `Ok(BridgeOutcome::NoBridge)`；
   - 生成 `nonce`，直接构造 `BridgeFrame::Authority(AuthorityMessage::Install { stamp, authorization })`；
   - 调用现有的 `self.round_trip_for_nonce(&sent, &nonce)`（保留 2s 超时与最多丢弃 16 帧旧 `nonce` 滞留帧的自愈逻辑）；
   - 匹配 `Committed { nonce, root_id, binding_epoch }` → `Ok(BridgeOutcome::Committed { binding_epoch })`；
   - 匹配 `Denied { nonce, code, .. }` → `Ok(BridgeOutcome::Denied { code })`；
   - 超时 → `Ok(BridgeOutcome::TimedOut)`；其他异常帧 → `Err(InvalidData)`。
3. **`serve_authorize_root`（`guardian.rs`）**：
   - `root_id` 直接通过 `derive_root_id(&guardian.scope.key, &intent.thread_key)` 确定性计算，不再查询 `reservation`。
   - 若 `exchange` 返回非 `Committed` 或出错，调用 `guardian.roots_mut().forget(&root_id)` 回滚（仅当本次为新插入条目，或保持当前已提交条目不受影响——实现上仅在首次授权失败时 `forget`，避免一次临时超时清掉已生效的归属）。
4. **`attach_bridge`**：
   - 接入新桥时直接 `self.root_authority.clear_for_daemon_reset()`，确保新 daemon 永远从干净状态开始。
5. **`BridgeOutcome`**：
   - 移除不再产生的 `BridgeOutcome::Refused` 变体（以及 `AuthorityRefusal` 枚举若全仓无其他引用一并清理）。

---

## 4. 验证与验收标准

### 4.1 单元测试（覆盖新契约与核心回归）

1. **`yi-agent-lifecycle`**：更新 `control_codec` 测试，覆盖精简后的 `BridgeFrame::Authority(Install / RevokeOwner / Drain)`、`Committed`、`Denied` 编解码往返。
2. **`yi-agent-store`**：
   - 同客户端对同一 `root_id` 连续两次 `Install`（相同或不同 `capability`）均返回 `Committed`，且最新 capability 生效、过期时间刷新、持久化 `foreground_root_state` 不被重置；
   - 不同活跃客户端对同一未过期 `root_id` 发 `Install` 返回 `Denied(AuthorityDenied)`；
   - 原授权过期后，新客户端 `Install` 成功；
   - 跨代 `generation` 不匹配的 `Install` 返回 `Denied(StaleAttempt)`；
   - `RevokeOwner` / `Drain` 立即移除内存授权且恒返回 `None`（不写回帧）；
   - `bridge_eof` 关闭准入后 `Install` 返回 `Denied(AuthorityDenied)`。
3. **`yi-agent-supervisors`**：
   - 同一客户端连续两次 `authorize_root` + `exchange` 保持 `binding_epoch == 1` 且两次均 `Committed`（直接回归本次 `StaleAttempt` 缺陷）；
   - 不同活跃客户端对同一 `root_id` 调用 `authorize_root` 被拒；
   - 迟到旧 `nonce` 帧在 `round_trip_for_nonce` 中被跳过，新 `Install` 正常 `Committed`；
   - daemon 重启/新桥接入清空 `granted`，下一次 `Install` 正常成功。

### 4.2 集成测试与全量门禁

- 更新测试夹具中模拟 daemon bridge 的 mock（`foreground_root_lifecycle.rs`、`thread_root.rs`、`runtime.rs` 等），使其直接响应 `AuthorityMessage::Install`。
- 运行受影响 crate 测试：`yi-agent-lifecycle`、`yi-agent-store`、`yi-agent-supervisors`、`yi-agent-subagent`、`yi-agent`。
- 跑 `cargo fmt --all` 与 `just ci` 全绿。
- 同步更新 `docs/project-management/subagent-runtime.md` 与 `docs/project-management/README.md` 对应条目。
