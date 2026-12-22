# 修复活跃会话中 `/side` 误报「当前对话还没有内容」设计文档

## 1. 问题现象

在看板（kanban）会话已经产出大量内容（包括多轮思考、工具调用、助手回复）的情况下，用户输入 `/side` 打开旁问时，系统仍拒绝并提示：

> 当前对话还没有内容，请先发送一条消息后再使用旁支

该报错对应 `yi_agent_runtime::side_conversation::SideErrorReason::ParentNotStarted`（常量 `PARENT_NOT_STARTED_MESSAGE`）。

## 2. 根因分析

排查调用链（`side/open` → `WorkspaceResolver::resolve` → `LiveSideParents::get` → `SideSourcePublisher::snapshot`）确认根因位于 `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/live_parents.rs` 中的 `LiveParentSource::refresh`：

1. **初始安装是共享 live session**：`LiveParentSource::install` 调用 `source_from_live_agent`，构造的 `EffectiveSideSource.session` 持有 `agent.snapshot_bindings().session`——即运行中父 `Agent` 正在写入的同一个 `Arc<Mutex<Session>>`。当用户敲 `/side` 时，`SideSourcePublisher::snapshot()` 短暂加锁读取 `forkable_messages(&guard)` 并深拷贝为旁支自己的独立 `Session`。
2. **`refresh()` 切断了共享关系**：2026-11-30 的重构提交 `2440ff60` 为了不在持有父 `Session` 锁期间做序列化预算测量，在 `LiveParentSource::refresh` 中先克隆了一份 `history: Vec<Message>` 在锁外调用 `measure_messages`，但随后的 `source_from_history` 把新发布的 `EffectiveSideSource.session` 赋成了：
   ```rust
   session: Arc::new(std::sync::Mutex::new(
       yi_agent_core::Session::from_messages(history),
   ))
   ```
   这把已发布的来源从「指向运行中父 `Agent` 的共享 `Arc<Mutex<Session>>`」替换成了「一份脱离父 `Agent` 的静态历史拷贝」。
3. **为何看板会话必现（普通会话首轮进行中也同样受影响）**：
   - 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` 第 565–582 行，每轮调用 `agent.run_tracked_blocks(...)` **之前**，若发生 MCP 刷新或 skills catalog 刷新（项目存在 skills catalog 时首轮必然触发），都会调用 `source.refresh(&agent)`。
   - 首轮开跑之前 `agent` 的 `Session` 是空的，`refresh(&agent)` 便把一个永远为空的静态 `Session` 写进了 `SideSourcePublisher`。
   - 看板会话启动后立即进入第一轮执行整张卡片（可能持续数十分钟、包含大量工具调用与输出，但在 `turn_driver` 视角下仍处于同一个 turn 中）。在整轮结束（`turn_driver.rs` 第 1264 行再次 `refresh`）之前，无论父 `Agent` 已经向自己的 `Session` 提交了多少消息，`LiveParentSource` 始终握着开跑前那份空拷贝。
   - 因此期间任何 `/side` 请求在 `SideSourcePublisher::snapshot()` 里看到的 `forkable_messages` 都是空的，直接返回 `SideErrorReason::ParentNotStarted`。
   - 同样，在非首轮运行期间，也会导致本轮已经提交的新进展对 `/side` 不可见。

对比参照：TUI 侧 `yi-agent-rs/crates/yi-agent/src/main.rs` 的 `publish_side_source`（第 2786–2824 行）与 `app-server` 侧 `source_from_live_agent`（`side_conversation/source.rs` 第 306–354 行）均直接发布 `bindings.session`，不存在此断联问题。

## 3. 设计目标与方案

### 3.1 目标

1. `LiveParentSource::refresh(&self, agent)` 发布后的 `EffectiveSideSource.session` 必须继续持有 `agent.snapshot_bindings().session`（与运行中 `agent` 共享同一个 `Arc<Mutex<Session>>`），使运行中提交的任何可分叉消息都能被随后的 `/side` 实时看到。
2. 保留「不持 `Session` 锁执行序列化预算测量」的并发保证：测量前短暂加锁克隆 `history`，释放锁后再调用 `measure_messages`。
3. 保持所有既有语义不变：
   - 历史为空时仍允许发布，`snapshot()` 阶段返回 `ParentNotStarted`（不回退冷读磁盘）；
   - 清空（`/clear`）或压缩（`/compact`）后 `refresh` 发布新 `agent` 的 `bindings.session`，不保留旧内容；
   - 历史超预算时仍 `mark_unavailable(SideErrorReason::SnapshotTooLarge)`；
   - 旁支 `snapshot()` 内部仍会深拷贝 `forkable_messages` 放进全新 `Arc<Mutex<Session>>`，旁支写入绝不污染父会话。
4. 顺带消除 `source_from_live_agent` 中「注释写着在锁外测量、代码实际仍在锁内测量」的不一致，统一改为锁内克隆 `messages().to_vec()`、锁外 `measure_messages`。

### 3.2 代码改动范围

- `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/live_parents.rs`
  - 调整 `LiveParentSource::refresh` 与 `source_from_history`（或改为直接复用 `source_from_live_agent`）：在锁外用克隆出来的 `history` 完成 `measure_messages` 预算校验，构造 `EffectiveSideSource` 时将 `session` 设为 `bindings.session` 而非 `Session::from_messages(history)`。
  - 新增单测，覆盖：
    1. 空历史 `install` → 首轮开跑前 `refresh(&agent)`（模拟 skills catalog / MCP 刷新）→ `agent` 在本轮中向 `session_handle()` 写入用户与助手消息 → **不再次调用 `refresh`**，直接调用 `publisher.snapshot().await` 必须成功并包含新提交的消息（不能返回 `ParentNotStarted`）。
    2. 已有历史 `install` → `refresh(&agent)` → `agent` 在本轮中追加新消息 → 不再次 `refresh`，`snapshot().await` 必须包含追加的消息。
    3. 既有 `an_empty_parent_publishes_but_snapshots_as_not_started` 保持通过（清空后换新 `agent` 再 `refresh`，`snapshot()` 仍报 `ParentNotStarted`）。
- `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source.rs`
  - 将 `source_from_live_agent` 中测量逻辑改为锁内克隆 `messages`、锁外调用 `measure_messages`，与注释及 `refresh` 保持一致；`LiveParentSource::refresh` 可直接调用 `source_from_live_agent(&agent, self.primary.clone())`，消除重复装配代码。

### 3.3 不在本次范围内

- 不修改 `SideSourcePublisher::snapshot()` 或 `forkable_messages()` 规则（未配对尾部 `tool_use` 仍按既有规则裁剪，防止发给 provider 非法消息序列）。
- 不修改冷父路径（`ThreadStoreResolver` / `cold_source_from_loaded`）与前端 `/side` 命令处理。
- 不修改 `turn_driver.rs` 中 `refresh` 的调用时机（skills/MCP 刷新仍需更新 `provider` / `effective_config`，只是不再把 `session` 换断）。

## 4. 验收标准

1. 新增的回归测试在修复前复现失败（返回 `SideErrorReason::ParentNotStarted`），修复后通过。
2. `yi-agent-app-server` 全量单测通过（`just test-crate yi-agent-app-server`）。
3. `cargo fmt --all` 无差异，且 `just ci` 全绿。
