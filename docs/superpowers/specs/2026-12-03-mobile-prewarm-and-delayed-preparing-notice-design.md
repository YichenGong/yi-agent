# 手机端输入静默预热与「运行环境正在准备」延迟提示设计

## 1. 背景与问题

手机端为了秒开历史记录与节省流量，在第二阶段优化（`2026-11-28-mobile-connect-stage2-design.md`）改为「冷开只读尾部、发送时懒激活」：点开一条旧会话时只发 `thread/readItems`，直到用户点「发送」才在 `send()` 里发起 `thread/resume({ threadId, skipHistory: true })`。

这个设计带来两个高频体验摩擦：

1. **每次冷态首发送必等唤醒**：打开旧会话打字、或手机切后台断线重连（重连会把所有远端会话的 `runtimeState` 保守重置为 `"cold"`）后发第一条消息，都要在点「发送」之后才开始唤醒，触发等待条：
   「运行环境正在准备，完成后发送；切换会话或修改草稿将取消本次发送」。
2. **短唤醒也立刻闪出提示条**：即使唤醒只需要几十到一两百毫秒，`send()` 也会同步把上述长提示写入 `session.lastError` 并触发一次渲染，唤醒完成后又立刻清掉，视觉上频繁闪烁。

## 2. 目标与非目标

**目标：**
- 在用户开始输入非空草稿或选择图片附件时，后台静默触发轻量激活（`ensureRuntimeActive`），把唤醒开销前置到打字/上传阶段，点击发送时大概率已经就绪。
- 点击发送时若唤醒仍在途，延迟 **400ms** 再显示「运行环境正在准备，完成后发送；切换会话或修改草稿将取消本次发送」；400ms 内就绪则完全不弹提示。
- 后台静默预热失败时不打扰用户打字、不因后续击键反复重试；用户点发送时仍按既有规则重试或报错。

**非目标：**
- 不改动点开/切换会话的只读策略：纯翻看旧会话不触发唤醒，保持零运行环境开销。
- 不改动服务端协议（`thread/resume({ skipHistory: true })` 行为不变）。
- 不改动 `send()` 的取消语义：等待期间切换会话或修改草稿仍取消本次发送，不误发。
- 不改动桌面端冷开行为（桌面端仍由 `selectThread` 激活；但共用 `send()` 等待块的 400ms 延迟提示逻辑）。

## 3. 设计方案

### 3.1 后台静默预热（`maybePrewarmRuntime`）

在 `desktop/src/App.tsx` 中新增小型辅助函数 `maybePrewarmRuntime(id: string): void`，统一收口所有静默预热触发点的护栏。

#### 触发条件（全部满足才发 `ensureRuntimeActive(id)`）

1. `isRemoteClient()` 为 `true`（仅远端/手机端；桌面端已由 `selectThread` 激活）。
2. 当前在线且列表已对账：`!offline && listSyncedRef.current && clientRef.current !== null`。
3. 目标会话视图存在且满足：
   - `view.runtimeState === "cold"`（已在激活中或已激活不重复触发；`pendingResumes` 本身也有并发去重，这里提前早退避免多余调用）。
   - `view.activationError == null`（**防重试风暴**：若上次后台静默预热失败并记录了 `activationError`，后续继续打字不再反复发起 `thread/resume`；用户点击「发送」或断线重连清掉 `activationError` 后再重试）。
   - `view.status !== "running" && view.status !== "awaiting_approval"`（服务端已持有运行环境）。
   - `view.syncState !== "syncing" && view.syncState !== "failed"`（会话尚未加载完或加载失败时不预热）。

#### 触发点

1. **主会话输入草稿（`changeDraft`）**：
   - `text.trim().length > 0` 时调用 `maybePrewarmRuntime(id)`。
   - 清空输入框或仅输入空白字符不触发。
   - 旁支对话（`sideSessionRef.current.setDraft`）不走 `changeDraft`，不触发。
2. **手机端选择图片附件（`pickImagesOnRemote`）**：
   - `pickImageFiles()` 返回非空文件列表（`files.length > 0`）后、进入逐个预检与分片上传循环之前，调用 `maybePrewarmRuntime(id)`。
   - 使电脑端唤醒与图片分片上传并行执行。
   - 不在 `pickImageFiles()` 之前调用，避免干扰 iOS 用户手势链路。

#### 静默失败与重连恢复

- `ensureRuntimeActive(id)` 失败时**仅写 `view.activationError`，不写 `view.session.lastError`**（当前实现已满足这一性质），因此后台预热失败不会弹出任何横幅打扰用户打字。
- 当用户随后点击「发送」时，`send()` 在冷态分支会先清 `view.activationError = null` 再调用 `ensureRuntimeActive(id)`，从而自然完成重试。
- **断线重连后清旧错**：`ThreadStore.resetAllRuntimeStates(state)` 在把所有视图重置为 `"cold"` 时，同步将 `v.activationError = null`（或在 `onTraceConnection` 的远端重连分支清除），确保重连前的一次预热失败不会永久锁死新连接上的后台预热。

### 3.2 发送等待 400ms 延迟提示

在 `desktop/src/App.tsx` 的 `send()` 等待块（`if (activating)`）中引入常量：

```ts
export const PREPARING_NOTICE_DELAY_MS = 400;
```

（可在 `desktop/src/App.tsx` 或独立小模块导出，供测试直接引用或使用 `vi.useFakeTimers()` 控制。）

#### 状态流转

进入 `if (activating)` 后：

1. 记录快照：`target = store.peek(id)`、`revision = selectionRevision.current`、`submittedDraft = target?.draft`、`noticeShown = false`。
2. 定义统一的有效性校验 `isStillWaiting()`：
   `clientRef.current === c && selectionRevision.current === revision && store.currentId === id && store.peek(id) === target && target?.draft === submittedDraft && sideSessionRef.current.active === null`。
3. **不立刻写入 `target.session.lastError = preparing`**，而是启动延迟定时器：
   ```ts
   let noticeShown = false;
   const noticeTimer = window.setTimeout(() => {
     if (!isStillWaiting() || !pendingResumes.current.has(id)) return;
     if (target) {
       target.session.lastError = preparing;
       noticeShown = true;
       force((v) => v + 1);
     }
   }, PREPARING_NOTICE_DELAY_MS);
   ```
4. 与原逻辑一致，等待 `Promise.race([activating.activation, timeoutPromise])`。
5. `Promise.race` 返回后，**立即** `window.clearTimeout(noticeTimer)` 与 `window.clearTimeout(waitTimer)`：
   - **超时（`activated === "timeout"`）**：
     若 `store.peek(id) === target` 且（`target.session.lastError === preparing` 或 `!noticeShown` 且当前仍处于有效等待态），写入 `"运行环境仍未就绪，本次发送已取消；草稿已保留，请稍后重新发送"` 并 `force`，返回 `false`。
   - **已显示过提示（`noticeShown && target?.session.lastError === preparing`）**：
     清空 `target.session.lastError = null` 并 `force`。
   - **激活失败（`activated === false`）**：
     若 `isStillWaiting()` 且 `target?.activationError` 存在，写入 `` `运行环境未就绪：${target.activationError}；请重新选择此会话以重试` ``（或沿用统一错误口径：远端冷态点击发送可直接重试）并 `force`，避免 400ms 内激活失败时既没弹等待条也没给错误反馈、让用户觉得点发送毫无反应。
   - **激活成功但期间切会话 / 改草稿 / 断连 / 进旁支**：
     按原校验返回 `false`，不发 `turn/start`，保留草稿。
   - **激活成功且仍有效**：
     继续往下执行原有发送逻辑（400ms 内完成时，全程未触发过 `preparing` 提示）。

#### 400ms 延迟对既有测试的影响

检查现有测试中依赖「同步立刻出现 `运行环境正在准备`」的用例：
- `desktop/src/App.test.tsx:7862`（`"desktop does not auto-send after navigating away and back during activation"`）在点击发送后立即断言 `expect(document.body.textContent).toContain("运行环境正在准备")`。
- 该测试需更新为推进 400ms（或使用 fake timers / waitFor 超过 400ms）后再断言提示出现，同时补充「400ms 内不出现、400ms 后出现」的专门测试。

## 4. 风险与边界

| 场景 | 行为 | 风险控制 |
|---|---|---|
| 用户快速连续打字（几十次击键） | 第 1 次非空击键发起 `thread/resume({ skipHistory: true })`，`runtimeState` 立刻变为 `"activating"`，后续击键全部早退 | 最多发 1 次 RPC |
| 后台预热失败后用户继续打字 | `activationError` 非空，后续击键不再触发预热；不弹 `lastError` | 无请求风暴、无弹窗打扰 |
| 后台预热失败后用户点发送 | `send()` 清 `activationError` 并重新 `ensureRuntimeActive`，走正常发送等待/报错流 | 不阻塞用户发送 |
| 断线重连后再次打字 | `resetAllRuntimeStates("cold")` 同时清 `activationError`，重连后打字可重新预热 | 不被旧连接的失败锁死 |
| 400ms 内激活失败 | 取消 `noticeTimer`，若仍在当前会话且未改草稿则写入 `lastError` 提示失败，保留草稿 | 不会出现「点发送毫无反应」 |
| 400ms 内用户切走或改草稿 | `noticeTimer` 到期时 `isStillWaiting()` 为 `false`，不写提示；激活完成后 `send()` 返回 `false` | 不闪过时提示、不误发 |
| 选图后取消系统相册 | `files.length === 0` 早退，不触发预热 | 无多余唤醒 |

## 5. 验证策略

在 `desktop/` 下使用 `npm test`（vitest）验证：

1. **后台静默预热**：
   - 远端冷开后，仅浏览不触发 `thread/resume`；输入空白字符不触发；输入非空文字立即触发 1 次 `thread/resume({ skipHistory: true })`，继续输入不重复触发。
   - 预热完成后点击发送直接发 `turn/start`，不再发 `thread/resume`，且不出现「运行环境正在准备」。
   - 预热失败时 `lastError` 为空（不打扰打字），继续打字不重试；点击发送后清错重试并成功发送。
   - 断线重连后 `activationError` 被清空，再次输入非空文字可重新触发预热。
   - 远端选图返回非空文件时，在 `image/upload/*` 完成前即触发 `thread/resume({ skipHistory: true })`；取消选图不触发。
2. **400ms 延迟提示**：
   - 使用 fake timers：点击发送时唤醒未完成，在 `399ms` 时页面不含「运行环境正在准备」；若在 `200ms` 完成唤醒，直接发 `turn/start`，全程不出现该提示。
   - 超过 `400ms` 仍未完成时出现「运行环境正在准备…」；完成后自动消失并发出 `turn/start`。
   - `400ms` 内切换会话或修改草稿，推进到 `400ms` 后不出现该提示，唤醒完成后也不发 `turn/start`。
   - `400ms` 内唤醒失败时，不出现「运行环境正在准备」，但显示失败提示并保留草稿。
3. **回归检查**：
   - 跑通 `desktop/` 全量测试与类型检查（`npm test` / `npx tsc --noEmit`）。
