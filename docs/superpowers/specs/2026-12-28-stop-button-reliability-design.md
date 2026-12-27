# 对话框 Stop 按钮可靠性修复设计（P1 + P2）

日期：2026-12-28
状态：待实现

## 1. 背景与问题陈述

用户在对话框中点击 Stop 按钮时，可能出现“点不动 / 点了没反应 / 按钮一直卡在 Stop / 运行中反而找不到 Stop”的现象。经全链路代码审计（前端 `desktop/src/`、服务端 `yi-agent-app-server`、`yi-agent-runtime` 与 `yi-agent-core`），排除了浮层遮挡（`ApprovalDialog` 已收窄到转录区）与 `disabled` 误置灰，确认根因由以下 8 个具体缺陷（4 个 P1 + 4 个 P2）叠加导致：

### P1 问题清单
1. **断连/重连后 `turnActive` 与 `status` 双轨不同步**：
   - Stop 按钮渲染只看 `session.turnActive`（`MainLayout.tsx:644` -> `MessageInput.tsx:1422`），而 `turnActive` 仅由 `turn/started` / `turn/completed` 与 `thread/status/updated: idle` 翻转。
   - `ThreadStore.seed()`、`setStatus()` 以及 `thread/status/updated: running | awaiting_approval` 只写 `v.status`，不联动 `v.session.turnActive`；重连清理 `forgetPushStatuses()` 也不清 `turnActive`。
   - 后果：重连后若服务端已 `idle`，Stop 仍卡在界面上；若服务端仍在 `running` / `awaiting_approval`，输入框却不显示 Stop。
2. **旁支（`/side`）`stop()` 无 `alreadyIdle` 自愈、空 `catch` 吞错、无连接静默空操作**：
   - `useSideSession.ts:326-339` 在 `target === null` 时静默 `return`；`catch {}` 吞掉所有错误；服务端 `side/turnInterrupt`（`rpc/side.rs:102-118`、`manager.rs:757-807`、`runner.rs:467-483`）只回 `{ "ok": true }`，不返回 `alreadyIdle`。
   - 后果：一旦 `side/turnCompleted` 丢失或断连，旁支 Stop 永久卡死且无反馈。
3. **主会话 `interrupt()` 在 `clientRef.current === null` 时静默空操作，且缺少请求级超时兜底**：
   - `useComposerActions.ts:1165-1183` 使用 `clientRef.current?.request(...)`，无连接时直接得到 `undefined`，既不报错也不提示；且 `rpc.ts` 的 `requestOnce` 无超时，连接半开时 Promise 永久悬挂。
4. **移动端主会话运行中带附件时 Stop 消失，变成必失败的 Send**：
   - `sideCommands.ts:153-160` 仅在 `text.trim() === "" && attachmentCount === 0` 时返回 `stop`；带附件时返回 `sendMain`，`MessageInput.tsx:1390-1419` 隐藏 Stop、展示可点的 Send，但点击 Send 会被 `useComposerActions.ts:816-819` 拒绝（运行中不允许带附件发送）。

### P2 问题清单
5. **缺少“正在停止”视觉反馈**：
   - 点击 Stop 后按钮文案与状态无任何变化。叠加后端停止耗时（如 CES server-side abort 最长 `SERVER_ABORT_DRAIN_TIMEOUT = 3s`、工具收尾或网络延迟），用户观感即“点了没反应”。
6. **服务端 `turn/interrupt` 静默忽略 `interrupt_tx.try_send` 失败，且 `turn_driver` 进入循环前 `mcp.reload` 不可打断**：
   - `rpc/turn.rs:149-162` 用 `let _ = session.interrupt_tx.try_send(turn_id)` 吞掉 `Full` / `Closed` 却仍回 `alreadyIdle: false`。
   - `turn_driver.rs:551-597` 的 `mcp.reload(...).await` 在 `select!` 之前执行，慢 MCP server 探测期间点击 Stop 无法立即打断，只能等探测结束。
7. **迟到的旧 `turn/completed` 无条件清掉新回合的 `turnActive`**：
   - `desktop/src/lib/session.ts:1220-1231` 仅对 `activeTurnId` 做了 `turn_id` 匹配保护，却无条件执行 `this.turnActive = false`。
8. **移动端软键盘未监听 `visualViewport`**：
   - `desktop/src/index.css:416-423` 依赖 `100dvh`，`MessageInput.tsx` 仅监听 `window.resize`，在部分 iOS WKWebView 软键盘弹出不缩小布局视口的情况下，底部输入工具栏可能被键盘遮挡。

## 2. 设计目标与非目标

### 目标
- 一次性修复全部 8 项 P1 / P2 缺陷，使主会话与旁支、桌面端与移动端在任意正常或异常网络/状态切换场景下，Stop 按钮可见性、可点击性、反馈与状态收敛保持一致。
- 保持向后兼容：协议新增字段（如 `side/turnInterrupt` 的 `alreadyIdle`）均为向后兼容扩展，不破坏旧客户端或旧测试。

### 非目标
- 不重做整体输入栏视觉设计，不更改桌面端“Stop 与 Send 并存、运行中可文字插话”的交互定位。
- 不修改 `SERVER_ABORT_DRAIN_TIMEOUT`（3s）等核心推理引擎取消策略，而是通过前端 `stopping` 态消除等待期间的“无响应”错觉。

## 3. 详细设计

### 3.1 前端：`turnActive` 与 `status` 单向对齐 & 旧 `turn/completed` 防护（P1-1, P2-7）

1. **`Session` 新增同步方法**（`desktop/src/lib/session.ts`）：
   - `syncTurnActiveFromStatus(status: ThreadStatus): void`：
     - `status === "idle"`：调用既有 `clearTurn()`（置 `turnActive = false`、`activeTurnId = null`、`retrying = null`）。
     - `status === "running" || status === "awaiting_approval"`：仅在 `!this.turnActive` 时置 `this.turnActive = true`（不覆写已有的 `activeTurnId` 或 `turnTimings`）。
2. **`Session.apply("turn/completed")` 保护新回合**（`desktop/src/lib/session.ts:1220-1237`）：
   - 判断 `const isStale = this.activeTurnId !== null && this.activeTurnId !== notification.params.turn_id;`
   - 若 `isStale`：只结算该旧轮 `settleTurnTiming(...)`，**不动** `this.turnActive`、`this.activeTurnId`、`this.retrying`、`this.lastStatus`、`this.lastError`，也不打断新轮的 reasoning run。
   - 若非 `isStale`：保持既有逻辑，将 `this.turnActive = false`、`this.activeTurnId = null` 等完整收尾。
3. **`ThreadStore` 全入口对齐**（`desktop/src/lib/threadStore.ts`）：
   - `seed(threads)`：当 `this.statusSource.get(t.thread_id) !== "live"` 更新 `v.status` 后，立即调用 `v.session.syncTurnActiveFromStatus(v.status)`。
   - `applyNotification("thread/status/updated")`：将 `v.status = n.params.status` 后，调用 `v.session.syncTurnActiveFromStatus(v.status)`（替代原先仅处理 `idle` 的 `if` 分支）。
   - `setStatus(id, status)`：写 `v.status = status` 后同样调用 `v.session.syncTurnActiveFromStatus(status)`。

### 3.2 前端：主会话 `interrupt()` 健壮性与 `stopping` 过渡态（P1-3, P2-5）

1. **按会话跟踪 `stopping` 状态**（`desktop/src/hooks/useComposerActions.ts`）：
   - 新增按 `threadId` 索引的 `stoppingIds: ReadonlySet<string>`（或 `Record<string, boolean>`）状态，并暴露 `stopping: boolean`（对应当前 `store.currentId` 是否正在停止）。
   - **清除时机**：
     - `turn/interrupt` 回包 `alreadyIdle: true` -> 立刻 `clearTurn()` 并清除该 `threadId` 的 `stopping`；
     - `turn/interrupt` 报错或超时 -> 写入 `store.setSessionError(id, ...)` 并清除 `stopping`（允许用户再次点击重试）；
     - 监听 `current?.session.turnActive` 变为 `false` 时自动清除该 `threadId` 的 `stopping`（例如服务端推来 `turn/completed` 或 `thread/status/updated: idle`）。
2. **无连接与超时兜底**：
   - `clientRef.current === null` 时不再静默返回，直接调用 `store.setSessionError(id, tr("input.stopUnavailable"))` 提示连接未就绪。
   - 为 `turn/interrupt` 增加请求级超时（10_000 ms，`Promise.race` + 清理 timer）：超时后清除 `stopping` 并调用 `store.setSessionError(id, tr("input.stopTimeout"))`，避免连接半开时按钮永远挂死。
3. **按钮 UI 反馈**（`desktop/src/components/MessageInput.tsx`、`MainLayout.tsx`、`i18n`）：
   - `MessageInput` 新增可选 prop `stopping?: boolean`（默认 `false`）。
   - 当 `stopping === true` 时：
     - 按钮保持可见，但禁用重复点击（`disabled={stopDisabled || stopping}`）；
     - 图标切换为环形加载动画（复用 send 按钮 `compacting` 的 `animate-spin` SVG 风格），文案显示 `t("input.stopping")`（中文 `"停止中…"` / 英文 `"Stopping…"`）；
     - 保持 `aria-busy={stopping || undefined}`。
   - i18n 在 `zh/shell.ts` 与 `en/shell.ts` 同步新增：
     - `"input.stopping"`: `"停止中…"` / `"Stopping…"`
     - `"input.stopUnavailable"`: `"当前未连接到服务，无法停止"` / `"Not connected to server; unable to stop"`
     - `"input.stopTimeout"`: `"停止请求超时，请重试"` / `"Stop request timed out; please retry"`

### 3.3 旁支（`/side`）：`alreadyIdle` 自愈、错误可见与 `stopping` 态（P1-2, P2-5）

1. **后端协议扩展**（`yi-agent-runtime` + `yi-agent-app-server`）：
   - `SideRunner::interrupt(&mut self, turn_id: &str) -> SideResult<bool>`：返回 `delivered: bool`（当 `self.active` 为 `None` 或 `turn_id` 不匹配时返回 `Ok(false)` 表示无对应活跃 turn；成功触发 cancel 或已在 `stopping` 中返回 `Ok(true)`）。
   - `SideManager::interrupt_turn(...) -> SideResult<bool>`：返回 `already_idle: bool`（`target` 为 `None` 或 `runner.interrupt` 返回 `Ok(false)` 时返回 `Ok(true)`，否则 `Ok(false)`）。
   - `SideBridge::interrupt(...) -> SideResult<bool>` 透传 `already_idle`。
   - `rpc/side.rs` 的 `"side/turnInterrupt"` 返回 `json!({ "ok": true, "alreadyIdle": already_idle })`（保留原有 `ok: true` 保证向后兼容）。
2. **前端 `useSideSession.ts` 改造**：
   - `SideView` 新增 `stopping: boolean`（初始 `false`，在 `side/turnCompleted`、`reset()`、`side/turnStart` 时置 `false`）。
   - `stop()` 流程：
     - 若 `current === null || !current.running || current.stopping` 则直接返回；
     - 若 `target === null`，设置 `error: { message: t("input.stopUnavailable"), reason: null }`，不静默吞掉；
     - 发起请求前将 `stopping` 置 `true`；
     - 带 10_000 ms 超时调用 `side/turnInterrupt`；
     - 回包 `alreadyIdle === true` 时，立刻将本地 `running: false, stopping: false` 并清空 `turnId.current`；
     - `catch (e)` 时将 `stopping: false` 并把错误信息写入 `error: { message: formatError(e), reason: null }`（不再空 `catch`）。
   - `MainLayout.tsx` 将 `stopping={conversation.kind === "side" ? conversation.view.stopping : stopping}` 传给 `MessageInput`。

### 3.4 移动端：运行中带附件保留 Stop 入口 & `visualViewport` 适配（P1-4, P2-8）

1. **策略修正**（`desktop/src/lib/sideCommands.ts`）：
   - 移动端主视图 `running === true` 时：
     - 只要 `input.attachmentCount > 0`（运行中不允许带附件发送，插话只支持纯文本），或 `input.text.trim() === ""`，均返回 `{ action: "stop" }`。
     - 仅在 `input.attachmentCount === 0 && input.text.trim() !== ""` 时返回 `{ action: "sendMain" }`（允许纯文本运行中插话）。
   - 这样移动端用户在运行中即使已选了附件，主按钮依然是可用的 Stop，不会变成必然报错的 Send。
2. **移动端软键盘 `visualViewport` 适配**（`desktop/src/hooks/useMobileViewport.ts` + `desktop/src/App.tsx` + `desktop/src/index.css`）：
   - 新增轻量 hook `useMobileViewport(enabled: boolean)`：当 `enabled`（`isMobile`）且 `window.visualViewport` 存在时，监听 `visualViewport.resize` 与 `visualViewport.scroll`，将 `--mobile-vvh: ${Math.round(vv.height)}px` 写入 `document.documentElement.style`；卸载或禁用时移除该 CSS 变量。
   - `desktop/src/index.css` 中 `[data-mobile="true"] body` 与根节点高度优先使用 `height: var(--mobile-vvh, 100dvh);`（保留 `100vh` / `100dvh` 逐级回退）。

### 3.5 后端：`turn/interrupt` 通道健壮性与 `mcp.reload` 可取消（P2-6）

1. **`rpc/turn.rs` 的 `"turn/interrupt"` 处理**：
   - 将 `let _ = session.interrupt_tx.try_send(turn_id);` 改为显式匹配：
     - `Ok(())` -> `already_idle = false`；
     - `Err(TrySendError::Closed(_))` -> driver 已退出，视为已空闲，返回 `alreadyIdle: true`（同时日志告警），避免前端永久等待一个已死 driver 的 `turn/completed`；
     - `Err(TrySendError::Full(_))` -> 通道满（说明已有 8 个未消费中断信号积压），返回明确的 JSON-RPC 错误 `RpcError::internal("interrupt queue full; retry shortly")`，而不是谎称成功，让前端退出 `stopping` 并允许重试。
   - 此外在 `turn_driver.rs` 中，收到第一个匹配当前 `turn_id` 的 `interrupt_rx` 信号后，仍保持一个低优先级/兜底消费分支把针对当前 `turn_id` 的重复中断信号排空（不重复调 `cancel_token.cancel()`），防止用户连续点击把容量 8 的通道填满。
2. **`turn_driver.rs` 中 `mcp.reload` 可被 `interrupt_rx` 打断**：
   - 在 `turn_driver.rs:551-597` 执行 `mcp.reload(&mcp_workdir, now).await` 时，用 `tokio::select!` 同时监听 `interrupt_rx.recv()`：
     - 若收到 `Some(target)` 且 `target == turn_id`：放弃本次 reload，立即向 `translator` 发送 `AgentEvent::Cancelled`（产出 `turn/completed(interrupted)`），走 `persist_and_finish_turn` 正常收尾并 `continue` 回到空闲循环，不等慢 MCP 探测完成。
     - 若收到不匹配的旧 `turn_id`：忽略并继续等待 reload。

## 4. 全局约束（Global Constraints）

- **分支规范**：实现必须在独立 worktree 中进行，严禁在 `main` 直接提交；Commit message 使用 conventional commits（首行 <= 72 字符），不加 `Co-Authored-By`。
- **i18n 双语同步**：新增文案必须同时写入 `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `en/shell.ts`，保持 key 集合完全一致。
- **向后兼容**：`side/turnInterrupt` 响应保持 `{ "ok": true, "alreadyIdle": bool }`；`turn/interrupt` 响应保持 `{ "alreadyIdle": bool }`。
- **验证门禁**：
  - 前端：`cd desktop && npm test`（Vitest）与 `npm run typecheck` 全绿；
  - 后端（在 `yi-agent-rs/` 下）：`cargo fmt --all`、`just ci-fast`，合并前与合并后各跑一次 `just ci` 全绿。
- **测试覆盖**：每一项 P1/P2 修复必须附带对应的自动化单元/集成测试，先写失败测试再实现（TDD）。

## 5. 风险与回滚

- **风险 1**：`ThreadStore.seed()` 对齐 `turnActive` 时，如果旧服务端返回缺少 `status` 字段的 `ThreadSummary`，默认按 `"idle"` 处理，不会错误激活 Stop；仅当 `statusSource !== "live"` 时才从快照对齐，不会覆盖实时推送状态。
- **风险 2**：`turn_driver.rs` 在 `mcp.reload` 期间被取消时，必须走 `persist_and_finish_turn` 以确保 `TurnEvent::Finished` 发回主循环清掉 `active_turn_id` 并清除 checkpoint，避免状态泄漏。
- **回滚**：所有改动按模块独立提交，无持久化格式破坏性变更，可安全按 commit 回滚。
