# 桌面端 `/compact` 交互体验与输入清稿设计

- 日期：2026-11-29
- 状态：设计已确认，待实现
- 涉及范围：`yi-agent-app-server`（`thread/compact` 响应增量统计字段）、`desktop`（`CompactCard`、`Session`、`ThreadStore`、`MessageInput`、`ChatView`、`App`）

## 1. 背景与问题

当前桌面端已经具备 `/compact` 命令功能，但存在两个明显的体验缺陷：

1. **命令外发后输入框不清空**：`App.tsx` 的 `onSlashCommand` 在 `await c.request("thread/compact", ...)` 完成之后才执行 `store.setDraft(id, "")`，`MessageInput.tsx` 的 `runSlash` 也在等待 `onSlashCommand` 返回 `true` 才清稿并关闭补全弹窗。由于 `thread/compact` 需要调用 provider 生成摘要，耗时长达数秒至十余秒，期间 `/compact` 一直停留在输入框中；如果压缩失败，命令文本甚至不会消失，用户无从判断命令是否已经发出。
2. **压缩过程与结果缺乏清晰反馈**：请求发出前没有任何进行中 UI 变化；请求返回后只插入一条普通的灰色文字胶囊（`对话已压缩` / `无需压缩：历史太短` / `压缩失败: ...`），既不展示压缩前后消息数与 token 的量化变化，也不提供失败后的快捷重试入口。

## 2. 设计目标

1. `/compact` 通过前置检查并准备发出后，**立刻清空输入框**并关闭 slash 补全弹窗，压缩期间允许用户在输入框继续草拟下一条消息而不被覆盖。
2. 在对话流内渲染一张**就地演进的 `CompactCard`**：发出时立刻显示「正在压缩上下文」与实时耗时，完成后**原地更新同一张卡片**为「上下文已压缩（带量化对比）」/「无需压缩」/「压缩失败（带重试）」。
3. 压缩锁按会话隔离：本会话压缩期间发送按钮显示「压缩中…」并禁用重复提交，其他会话的切换与发送完全不受影响。
4. 协议向后兼容：`thread/compact` 在 `status === "compacted"` 时增量返回压缩前后统计字段；老服务端未返回这些字段时，前端优雅降级为不带量化数字的完成态。

## 3. 全局约束

- **禁止 emoji**：所有 UI 文案、注释、测试断言均只使用纯文本。
- **遵循既有卡片视觉体系**：`CompactCard` 与 `ContextCard`、`UsageCard`、`ConfigCard` 共享相同边框/背景/文字语义变量（`border-line`、`bg-panel`、`bg-raised`、`text-fg`、`text-fg-muted`、`text-fg-subtle`），深浅主题均清晰可读，数字统一使用 `tabular-nums`。
- **向后兼容协议**：`thread/compact` 响应只新增可选字段，不修改或删除既有的 `status` / `error` 字段。
- **提交与验证**：Rust 改动需通过 `cargo fmt --all` 与对应 crate 测试；前端改动需通过 `npm test` 与 `npm run build`；完成后需用 `ui-screenshot` 对 `CompactCard` 四态（深/浅主题）进行视觉检查。

## 4. 交互与输入清稿时序

### 4.1 前置拦截（不清稿、不发请求、不建压缩卡）

- 当前会话有 turn 正在运行或待审批（`session.turnActive || view.status === "running" || view.status === "awaiting_approval"`）：保持现有行为，插入普通提示 `/compact 需等待当前任务结束或先 Stop`，不清稿，返回 `false`。
- 当前会话已在压缩中（`view.compacting === true`）：直接拦截，防止重复触发。
- 离线 / 未连接：不发起请求。
- 远端会话运行环境激活失败（`isRemoteClient() && !(await ensureRuntimeActive(id))`）：插入提示 `运行环境尚未就绪，压缩已取消`，不清稿，返回 `false`。

### 4.2 受理即刻响应（发出 `thread/compact` 前同步完成）

通过上述前置检查后、发出 `c.request("thread/compact", { threadId: id })` 之前：

1. **立刻清稿**：若 `store.peek(id)?.draft === submittedDraft`，立即调用 `store.setDraft(id, "")`（与现有 `App.tsx` 的按线程 + 草稿匹配规则一致）。`MessageInput` 在调用 `onSlashCommand` 后若输入已被清空或为 `/compact` 受理，关闭补全弹窗。
2. **置压缩锁**：设置 `view.compacting = true`。本会话的 `MessageInput` 收到 `compacting={true}` 时：
   - 发送按钮显示文案 `压缩中…` 并处于禁用态（点击与 Enter 提交均被拦截）；
   - `textarea` 保持可编辑，用户可提前草拟下一条消息。
3. **插入 `running` 态卡片**：调用 `session.noticeBody({ kind: "compact", phase: "running", startedAt: Date.now() })`（重试场景下复用原卡片 `id`，见 §5.4），得到卡片 `noticeId`，立即触发 `force()` 重绘。
4. **自动滚到底部**：`ChatView` 检测到末尾新增了本地 `compact` 卡片时，自动调用 `scrollToBottom()`，确保用户立刻看到「正在压缩上下文」的变化。

### 4.3 完成态就地更新

`thread/compact` 返回后，在 `finally` 中释放 `view.compacting = false`，并调用 `session.updateNoticeBody(noticeId, nextBody)` 就地更新同一张卡片，然后 `force()`：

- `r.status === "compacted"`：
  - 调用 `store.resetPagination(id)`（压缩重写了服务端历史，旧分页锚点失效）。
  - 更新卡片为 `{ kind: "compact", phase: "compacted", startedAt, finishedAt: Date.now(), stats }`（若四个统计字段均为有限非负数字则填入 `stats`，否则 `stats: undefined`）。
- `r.status === "not_reduced"`：
  - 更新卡片为 `{ kind: "compact", phase: "not_reduced", startedAt, finishedAt: Date.now() }`。
- 其他状态或请求抛错：
  - 更新卡片为 `{ kind: "compact", phase: "failed", startedAt, finishedAt: Date.now(), error }`。
- 请求完成阶段**绝不再清空草稿**（提交受理时已清过，用户等待期间新输入的草稿原样保留）。

## 5. `CompactCard` 视觉与四态设计

`CompactCard` 位于 `desktop/src/components/CompactCard.tsx`，外框采用与 `ContextCard` 一致的居中窄卡样式（`my-2 w-full max-w-md self-center rounded-lg border border-line bg-panel/80 px-3.5 py-2.5 text-xs`）。

### 5.1 压缩中（`phase: "running"`）

- 顶部状态行：左侧脉冲圆点（`h-2 w-2 rounded-full bg-sky-500 animate-pulse`）+ 标题「正在压缩上下文」；右侧实时耗时（如 `3s`，组件内 `setInterval` 每 1000ms 刷新，卸载或离开 `running` 态自动清理）。
- 说明文字：`正在整理历史对话并生成摘要，期间可继续输入下一条消息`。
- 底部极细不确定进度条：高 `2px`（`h-0.5`）圆角轨道，内部半透明蓝条循环滑动动画（CSS keyframe，纯 Tailwind + 自定义动画）。

### 5.2 已完成（`phase: "compacted"`）

- 顶部状态行：左侧绿色圆点（`bg-emerald-500`）+ 标题「上下文已压缩」；右侧总耗时（如 `6.2s`，由 `(finishedAt - startedAt) / 1000` 保留 1 位小数，不足 0.1s 显示 `<0.1s`）。
- 量化对比区（仅当 `stats` 存在时渲染）：
  - **估算 Token 行**：左标签 `估算 Token`，右数值 `<beforeTokens> → <afterTokens>` + 降幅徽标（当 `beforeTokens > 0` 且 `afterTokens <= beforeTokens` 时显示 `-<pct>%`，分母为 0 时不显示百分比，绝不出现 `NaN%`）。
  - **视觉比例条**：一条 `h-1.5` 轨道，满宽代表压缩前，填充宽代表 `min(100, (afterTokens / beforeTokens) * 100)%`，直观呈现体积缩减。
  - **消息条数行**：左标签 `消息条数`，右数值 `<beforeMessages> 条 → <afterMessages> 条`。
- 降级文案（当 `stats` 缺失、老服务端未返回统计数据时渲染）：`已完成历史摘要整理`。
- 底部说明小字：`后续对话将基于压缩后的摘要继续`。

### 5.3 无需压缩（`phase: "not_reduced"`）

- 顶部状态行：左侧中性圆点（`bg-fg-subtle`）+ 标题「无需压缩」。
- 说明文字：`当前对话历史较短，压缩不会减少上下文体积`。

### 5.4 压缩失败（`phase: "failed"`）

- 顶部状态行：左侧警示圆点（`bg-red-500`）+ 标题「压缩失败」。
- 错误详情：`text-[var(--trace-danger)] whitespace-pre-wrap break-words` 展示 `error`。
- 操作区：右对齐「重试」按钮（`type="button"`）。点击后调用 `onRetryCompact(noticeId)`，**原地将该失败卡切回 `running` 态**并重新发起 `thread/compact`，避免多次失败在对话流中堆出多张卡片。当会话处于 `compacting` 或 `turnActive` 时禁用重试按钮。

## 6. 后端协议扩展

### 6.1 `CompactStats` 与 `CompactOutcome`

在 `yi-agent-app-server/src/session.rs` 中：

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactStats {
    pub before_messages: usize,
    pub after_messages: usize,
    pub before_tokens: usize,
    pub after_tokens: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactOutcome {
    Compacted(CompactStats),
    NotReduced,
    Failed(String),
}
```

### 6.2 统计采集

在 `yi-agent-app-server/src/server/turn/command.rs` 的 `SessionCommand::Compact` 分支：

- 压缩前：
  - `let before_messages = session.messages().len();`
  - `let before_tokens = yi_agent_core::estimate_messages_tokens(session.messages());`
- 压缩成功 `Ok(Some(compacted))` 时：
  - `let after_messages = compacted.messages().len();`
  - `let after_tokens = yi_agent_core::estimate_messages_tokens(compacted.messages());`
  - 返回 `CompactOutcome::Compacted(CompactStats { before_messages, after_messages, before_tokens, after_tokens })`。

### 6.3 JSON-RPC 线形状

在 `yi-agent-app-server/src/rpc/thread/settings/mod.rs` 的 `"thread/compact"` 分支：

```rust
Ok(CompactOutcome::Compacted(stats)) => json!({
    "status": "compacted",
    "beforeMessages": stats.before_messages,
    "afterMessages": stats.after_messages,
    "beforeTokens": stats.before_tokens,
    "afterTokens": stats.after_tokens,
}),
```

前端 `desktop/src/lib/protocol.ts` 的 `ThreadCompactResult` 同步扩展可选字段：

```ts
export interface ThreadCompactResult {
  status: "compacted" | "not_reduced" | "failed";
  error?: string;
  beforeMessages?: number;
  afterMessages?: number;
  beforeTokens?: number;
  afterTokens?: number;
}
```

## 7. 前端数据结构与组件接线

### 7.1 `Session`（`desktop/src/lib/session.ts`）

- 新增类型：

```ts
export interface CompactStats {
  beforeMessages: number;
  afterMessages: number;
  beforeTokens: number;
  afterTokens: number;
}

export type CompactNoticeBody =
  | { kind: "compact"; phase: "running"; startedAt: number }
  | { kind: "compact"; phase: "compacted"; startedAt: number; finishedAt: number; stats?: CompactStats }
  | { kind: "compact"; phase: "not_reduced"; startedAt: number; finishedAt: number }
  | { kind: "compact"; phase: "failed"; startedAt: number; finishedAt: number; error: string };
```

- `NoticeBody` 联合类型加入 `CompactNoticeBody`，`CARD_KINDS` 登记 `compact: true`。
- `noticeBody(body: NoticeBody): string` 返回新建 `NoticeItem` 的 `id`。
- 新增 `updateNoticeBody(id: string, body: NoticeBody): boolean`：
  - 在 `this.items` 中按 `id` 查找 `type === "notice"` 条目；
  - 未找到（例如期间被 `/clear` 清空）返回 `false`（静默 no-op）；
  - 找到后用**新对象引用**替换 `this.items[index]`，递增 `this.structuralVersion += 1`，返回 `true`。

### 7.2 `ThreadView`（`desktop/src/lib/threadStore.ts`）

- `ThreadView` 新增 `compacting: boolean`，`create()` 中初始化为 `false`。

### 7.3 `ChatView`（`desktop/src/components/ChatView.tsx`）

- `ChatView` 新增可选 props：
  - `onRetryCompact?: (noticeId: string) => void`
  - `compactRetryDisabled?: boolean`
- `ChatItem` 在 `case "compact"` 分支渲染 `<CompactCard body={body} onRetry={...} retryDisabled={...} />`，并将 `onRetryCompact` / `compactRetryDisabled` 纳入 memo comparator（仅传递稳定回调或布尔值，不影响长列表性能）。
- 自动滚动 `useEffect` 中，将 `sentByUser` 扩展为同时识别「末尾新增本地 `compact` 卡片」（`newest?.type === "notice" && newest.body?.kind === "compact"`），触发 `scrollToBottom()`。

### 7.4 `MessageInput`（`desktop/src/components/MessageInput.tsx`）

- 新增可选 prop `compacting?: boolean`（默认 `false`）。
- `sendDisabled` 在 `compacting === true` 时为 `true`。
- `handleSendClick` 在 `compacting === true` 时直接早退，防止 Enter 键绕过按钮禁用。
- 发送按钮文案：`compacting ? "压缩中…" : "Send"`。
- `runSlash` 在执行 `onSlashCommand` 之前先关闭补全弹窗（`setPopupOpen(false)`），避免长命令等待期间弹窗悬挂；清稿逻辑仍兼容其他同步/异步命令（当 `App` 已提前清稿时，`clearSubmittedDraft` 因 `latestDraft.current.value !== submittedText` 自动 no-op，不会误清用户新草稿）。

### 7.5 `App.tsx`

- 抽出 `runCompact(threadId: string, existingNoticeId?: string): Promise<boolean>` 供 `onSlashCommand("compact")` 和失败卡的「重试」按钮共用：
  - 校验离线 / 运行中 / `view.compacting` / 远端 `ensureRuntimeActive`；
  - 若由 `/compact` 触发，立即按捕获的 `submittedDraft` 清稿；
  - 置 `view.compacting = true`；
  - 若有 `existingNoticeId` 则 `updateNoticeBody(existingNoticeId, runningBody)`，否则 `noticeBody(runningBody)` 拿到 `noticeId`；
  - `force()` 立即刷新界面；
  - `await c.request<ThreadCompactResult>("thread/compact", { threadId })`；
  - 按结果就地 `updateNoticeBody(noticeId, ...)`，在 `finally` 中 `view.compacting = false` 并 `force()`。

## 8. 边界条件

| 场景 | 预期行为 |
|---|---|
| 压缩期间切换到会话 B | 会话 B 的输入框、发送按钮完全正常；会话 A 后台完成压缩后卡片原地更新，切回 A 即见结果 |
| 压缩期间用户在会话 A 继续打字 | 新输入的草稿完整保留，压缩完成或失败均不会清空 |
| 压缩期间会话 A 被 `/clear` | `updateNoticeBody` 找不到原 `noticeId`，静默 no-op，不报错；`compacting` 在 `finally` 正常复位 |
| 压缩请求网络中断 / RPC 报错 | `catch` 捕获后卡片就地切为 `failed` 态显示错误并释放 `compacting` 锁，永不卡死 |
| 连接旧版 sidecar / 远端服务端 | 响应无 `beforeMessages` 等字段，卡片渲染完成态降级文案，无 `NaN` |
| 失败卡点击「重试」 | 同一张卡片原地切回 `running` 态重新计时，不新增重复卡片 |
| 重试时当前会话正在跑 turn | 重试按钮禁用，防止冲突 |

## 9. 测试与验证计划

1. **Rust 单测**（`yi-agent-app-server`）：
   - `thread_compact_reports_compacted_when_history_shrinks` 断言响应包含 `beforeMessages`、`afterMessages`、`beforeTokens`、`afterTokens` 且 `afterMessages < beforeMessages`、`beforeTokens > 0`。
   - `CompactOutcome` 相关单元测试更新适配新结构。
2. **前端单测**（Vitest）：
   - `session.test.ts`：`noticeBody` 返回 `id`；`updateNoticeBody` 替换对象引用、递增 `structuralVersion`、缺失 `id` 返回 `false`。
   - `CompactCard.test.tsx`：四态渲染（`running` 实时计时、`compacted` 带统计与降级无统计、`not_reduced`、`failed` 及点击重试/禁用态）。
   - `MessageInput.test.tsx`：`compacting={true}` 时显示「压缩中…」、禁用点击与 Enter 发送、文本区仍可编辑。
   - `App.test.tsx`：发 `/compact` 后请求尚未返回时输入框已清空、立刻出现「正在压缩上下文」卡片、本会话发送按钮变为「压缩中…」、期间新输入草稿不被覆盖、切到另一会话仍可发送、回包后卡片原地更新为量化对比或失败并支持重试。
3. **视觉验证**：
   - 新增或复用 `desktop` 截图 fixture，使用 `ui-screenshot` 对 `CompactCard` 四态在浅色与深色主题下截图检查。
