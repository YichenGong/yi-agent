# 跨渠道占用会话的激活提示修复（Thread Busy Activation Notice）

- **日期**：2026-12-24
- **状态**：Draft
- **涉及模块**：`yi-agent-rs/crates/yi-agent-app-server`、`desktop/src`

---

## 1. 背景与问题

当同一条会话已被另一个渠道或进程（如 CLI、飞书渠道或另一桌面实例）打开时，用户在桌面端（或远端前端）切换进该会话，会看到一条具有误导性的错误横幅：

> `运行环境未就绪：激活失败；请重新选择此会话以重试`

用户看到“运行环境未就绪：激活失败”会误以为本地运行环境损坏、配置异常或 sidecar 崩溃，反复重新点击会话依然报错，完全无法得知真正原因是**该会话正被另一端占用**，也不知道应该**先关闭另一端再重试**。

### 根因链路（已实测定位）

1. **跨进程写锁互斥**：`acquire_thread_lock` 在 `<root>/<thread-id>.lock` 上加排他 `flock`（`yi-agent-rs/crates/yi-agent-app-server/src/thread_store/lock.rs:132-165`）。已有 writer 持有锁时返回 `ThreadLockError::Busy(ThreadBusy)`，默认文案为 `"会话 {thread_id} 正被另一个 yi-agent 实例使用"`。
2. **服务端未区分结构化错误码**：桌面本地打开会话发送 `thread/resume({ threadId, historyFirst: true, historyToken })`。服务端在 `src/rpc/thread/lifecycle/resume.rs:206-229` 先完成历史回放并发出 `thread/historyReady`，随后在 `:375-386` 申请写锁；遇到 `ThreadLockError::Busy(busy)` 时仅返回泛化的 `RpcError::internal(busy.to_string())`（JSON-RPC `-32603`，无 `data.code`）。
3. **前端本地分支吞错 + 统一包装**：
   - `desktop/src/hooks/useThreadSelection.ts:740-754` 收到 `thread/historyReady` 后将 `reconciled = true`。
   - `:826-835` 捕获 `thread/resume` 拒绝后，因桌面本地 `localPreparation` 为 `true`，直接丢弃原始错误 `e` 并传入固定文案 `tr("app.activationFailed")`（`"激活失败"`）。该分支原本是为了防止内部诊断信息（例如 `rootcap1:private-failure`）直接泄露到 UI。
   - `activationFailed`（`:732-739`）再包一层 `tr("app.runtimeNotReady", { reason })`，最终拼出 `"运行环境未就绪：激活失败；请重新选择此会话以重试"`。
   - 用户在已加载的历史视图上点击发送时，`desktop/src/hooks/useComposerActions.ts:565-572`、`629-635` 同样拿 `activationError` 套用 `app.runtimeNotReady`。
   - 远端模式 `ensureRuntimeActive`（`useThreadSelection.ts:1069-1085`）虽保留 `formatError(e)`，但也会被 `useComposerActions.ts` 包进 `"运行环境未就绪：会话 xxx 正被另一个 yi-agent 实例使用…"`，前缀仍然具有误导性。

---

## 2. 目标与非目标

### 目标

1. **服务端协议层明确区分写锁占用**：`thread/resume` 因写锁被另一实例持有而拒绝时，返回稳定的结构化 RPC 错误码与 `data.code`，同时保留原有可读 `message` 以兼容旧客户端和现有测试。
2. **前端准确识别并展示可操作提示**：无论是桌面本地打开会话、在占用态下点击发送，还是远端 `ensureRuntimeActive` 触发写锁冲突，均展示清晰的“被其他渠道/窗口占用、当前仅可查看历史、关闭另一端后重新选择”提示，**不再套用“运行环境未就绪”前缀**。
3. **向后兼容旧服务端**：前端优先按结构化错误码识别，同时保留对旧服务端 `-32603` 文本的兜底识别，确保客户端先升级、服务端未升级时依然有效。
4. **保持原有安全不变量**：除明确的 `thread_busy` 外，桌面本地的其它未知激活失败仍必须继续展示固定的 `运行环境未就绪：激活失败；请重新选择此会话以重试`，绝不透出内部错误细节（如 `App.test.tsx` 中的 `rootcap1:private-failure` 用例）。

### 非目标

- **不改变会话写锁互斥机制**（不引入跨进程并发双写或强制抢锁）。
- **不修改只读历史回放行为**（`historyFirst: true` 仍先回放历史，让用户能查看记录，但禁止发送新 turn）。
- **不新增跨进程“查看是谁占用 / 一键踢掉另一端”的协议能力**（锁文件目前仅在锁内写 PID，跨渠道身份透传属于独立需求）。
- **不改动 `thread/fork` 路径的写锁语义**（`delete.rs:187-191` 的 fork 写锁冲突可保持现有行为，不在本次范围内扩大改动面）。

---

## 3. 设计方案

### 3.1 服务端协议：`RpcError::thread_busy`

在 `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` 中，沿用 `-32025`（`model_not_found`）、`-32026`（`stale_context`）、`-32027`（`model_not_configured`）的错误码分配序列，新增：

- **方法签名**：`pub fn thread_busy(thread_id: &str) -> Self`（或接受 `impl Into<String>`，同时确保 `message` 与 `ThreadBusy::fmt` 一致）
  - 为避免文案分叉，`resume.rs` 直接把 `busy.to_string()` 或 `thread_id` 传入：`RpcError::thread_busy(busy.to_string())`（或者 `RpcError::thread_busy(&thread_id)`，其内部格式为 `format!("会话 {thread_id} 正被另一个 yi-agent 实例使用")`）。推荐 `pub fn thread_busy(message: impl Into<String>) -> Self`，由调用方传入 `busy.to_string()`，保证与 `ThreadBusy` 的 `Display` 单一真源，零重复文案。
- **错误结构**：
  - `code`: `-32028`（紧跟 `-32027 model_not_configured`，避开 `-32030..=-32044` 旁问错误段）
  - `message`: `message.into()`（对 `resume.rs` 即 `"会话 {thread_id} 正被另一个 yi-agent 实例使用"`）
  - `data`: `Some(serde_json::json!({ "code": "thread_busy" }))`
- **调用点改动**：`yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs:378-381`
  - 将 `RpcError::internal(busy.to_string())` 改为 `RpcError::thread_busy(busy.to_string())`。

### 3.2 前端错误识别与 i18n

1. **`desktop/src/lib/errorMessage.ts`**
   - 新增常量与判定函数：
     - `THREAD_BUSY_RPC_CODE = -32028`
     - `isThreadBusyError(e: unknown): boolean`
   - 判定规则（按优先级）：
     1. 若 `e` 为对象且 `e.data` 为对象且 `(e.data as { code?: unknown }).code === "thread_busy"` → `true`。
     2. 若 `e` 为对象且 `(e as { code?: unknown }).code === -32028` → `true`。
     3. 兜底兼容未升级服务端：`formatError(e)` 包含 `"正被另一个"`（匹配历史 `ThreadBusy` 的中文 `Display` 文案 `"会话 {id} 正被另一个 yi-agent 实例使用"`）→ `true`。
     4. 其余一律返回 `false`。

2. **i18n 文案（`zh/shell.ts` 与 `en/shell.ts` 对称新增）**
   - `app.threadBusy`：
     - `zh`: `"此会话正在其他渠道或窗口中使用，当前仅可查看历史；请先关闭另一端的会话，再重新选择此会话以继续"`
     - `en`: `"This session is open in another channel or window (read-only view). Close it there and reselect this session to continue."`
   - 保留 `app.activationFailed` 与 `app.runtimeNotReady` 不变，继续服务真正的运行环境激活失败。

### 3.3 前端状态与渲染出口

为了避免多处硬编码拼接或靠比对翻译文本来判断是否该套 `app.runtimeNotReady`，在 `ThreadView` 上显式记录激活失败的语义类别：

1. **`desktop/src/lib/threadStore.ts`**
   - 新增类型：`export type ActivationErrorKind = "thread_busy";`
   - `ThreadView` 新增可选字段：`activationErrorKind?: ActivationErrorKind | null;`
   - `setRuntimeState(id, state, activationError?, activationErrorKind?)`：
     - 当 `activationError !== undefined` 时，写入 `v.activationError = activationError`；
     - 若 `activationErrorKind !== undefined`，写入 `v.activationErrorKind = activationErrorKind`；若 `activationError === null` 且未显式传 `activationErrorKind`，同步清零 `v.activationErrorKind = null`（避免残留旧类型）。
   - `resetAllRuntimeStates(state)`：
     - 跳过条件同步检查 `v.activationErrorKind == null`（即 `if (v.runtimeState === state && v.activationError === null && v.activationErrorKind == null) continue;`）；
     - 重置时同步清零 `v.activationError = null; v.activationErrorKind = null;`。

2. **统一渲染 helper（可放在 `desktop/src/lib/errorMessage.ts` 或 `desktop/src/lib/threadStore.ts`）**
   - `formatActivationError(tr, reason: string, kind?: ActivationErrorKind | null): string`：
     - 当 `kind === "thread_busy"` 时，直接返回 `reason`（即 `tr("app.threadBusy")`），**不再外包** `tr("app.runtimeNotReady", { reason })`；
     - 否则返回 `tr("app.runtimeNotReady", { reason })`。
   - 统一接入全部 3 处展示出口：
     1. `desktop/src/hooks/useThreadSelection.ts` 中的 `activationFailed(reason, kind?)`
     2. `desktop/src/hooks/useComposerActions.ts` 发送前闸门（读取 `view.activationError` / `view.activationErrorKind`）
     3. `desktop/src/hooks/useComposerActions.ts` 等待在途激活失败分支（读取 `target.activationError` / `target.activationErrorKind`）

3. **写入与清零路径（`desktop/src/hooks/useThreadSelection.ts`）**
   - **写入点 1（`selectThread` 的 `catch` 分支，`:832-844`）**：
     - 当 `reconciled || !replayStarted`：
       - 若 `isThreadBusyError(e)`：调用 `activationFailed(tr("app.threadBusy"), "thread_busy")`。
       - 否则保持原逻辑：`activationFailed(localPreparation ? tr("app.activationFailed") : formatError(e))`（`kind` 为 `null`）。
   - **写入点 2（`ensureRuntimeActive` 的 `catch` 分支，`:1075-1079`）**：
     - 若 `!timedOut && isThreadBusyError(e)`：调用 `store.setRuntimeState(id, "cold", tr("app.threadBusy"), "thread_busy")`。
     - 否则保持原逻辑：`store.setRuntimeState(id, "cold", timedOut ? tr("app.activationTimeout") : formatError(e), null)`。
   - **清零点**：
     - `selectThread` 冷开重置（`:705-710`）：清 `view.activationError = null` 时同步清 `view.activationErrorKind = null`。
     - `ensureRuntimeActive` 成功分支（`:1060-1066`）：清 `updated.activationError = null` 时同步清 `updated.activationErrorKind = null`。
     - `App.tsx:2333` 连接重建写入 `v.activationError = tr("app.connectionRebuilt")` 时同步设 `v.activationErrorKind = null`。
     - `useComposerActions.ts:562` 远端冷态重试调用 `store.setRuntimeState(id, cold.runtimeState, null)` 时由 `setRuntimeState` 自动清零 `activationErrorKind = null`。

---

## 4. 边界情况与不变量

1. **普通本地激活失败不泄露内部错误**：当 `localPreparation === true` 且 `thread/resume` 抛出普通错误（如 `{ code: -1, message: "rootcap1:private-failure" }`）时，`isThreadBusyError(e)` 返回 `false`，UI 依然渲染 `"运行环境未就绪：激活失败；请重新选择此会话以重试"`，不暴露原始 `message`。
2. **只读历史不受破坏**：`historyFirst: true` 收到 `thread/historyReady` 后，`syncState` 已进入 `"synced"`，消息列表完整可读；仅 `activationError` 与 `session.lastError` 展示占用提示，且发送被拦截时草稿完整保留。
3. **关闭另一端后重新选择可恢复**：用户关闭另一端后，再次点击会话触发 `selectThread`，冷开清零 `activationError` 与 `activationErrorKind`，`thread/resume` 成功拿到写锁，恢复正常对话。
4. **重连 / 切换模式无状态残留**：`resetAllRuntimeStates` 与 `setRuntimeState(..., null)` 均同步清零 `activationErrorKind`，不会把旧的 `"thread_busy"` 误带入后续其他激活错误。
5. **协议向后兼容**：旧客户端收到 `-32028` 时仍能展示可读 `message`；新客户端连接旧服务端（仍返 `-32603`）时通过 `isThreadBusyError` 的文案兜底仍能识别并展示正确提示。

---

## 5. 验证策略

1. **后端单测与集成测试（`yi-agent-app-server`）**：
   - `protocol.rs`：新增 `thread_busy` 稳定错误码（`-32028`）、`data.code == "thread_busy"` 及与现有错误码无冲突单测。
   - `server/tests/thread_index.rs`：在现有 `writer_lock_rejects_second_writer` 用例中断言响应错误码为 `-32028`、`data["code"] == "thread_busy"` 且 `message` 仍包含 `"正被另一个"`。
2. **前端单测（`desktop`）**：
   - `errorMessage.test.ts`：覆盖 `isThreadBusyError`（`data.code`、`-32028`、旧服务端 `-32603` 中文文案兜底、普通错误返回 `false`）及 `formatActivationError`。
   - `threadStore.test.ts`：覆盖 `activationErrorKind` 在 `setRuntimeState` 与 `resetAllRuntimeStates` 中的写入与清零行为。
   - `App.test.tsx`：
     - 保留现有 `shows a fixed activation failure on the session and keeps the draft` 用例通过（回归不变量）。
     - 新增桌面本地 `thread/resume` 在 `historyReady` 后返回 `-32028 / thread_busy` 的用例：历史可见、展示 `app.threadBusy` 且不含 `运行环境未就绪`、点击发送仍提示占用且保留草稿。
     - 新增旧服务端 `-32603` 文本兜底用例。
     - 新增远端冷开后点击发送触发 `ensureRuntimeActive` 返回 `-32028 / thread_busy` 的用例：展示 `app.threadBusy` 且不含 `运行环境未就绪`，草稿保留。
   - `i18nCoverage.test.ts`：确认 `zh` 与 `en` 键集合对称。
3. **全量门禁**：
   - `cd desktop && npm test`
   - `cd yi-agent-rs && cargo fmt --all && just ci`
