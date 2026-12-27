# 主会话输入框回车即时清空（同帧乐观清稿）设计规格

## 1. 背景与问题

在主会话输入框（`MessageInput`）输入内容后按 Enter（或点击 Send）提交时，当前会出现明显的视觉错位：

1. `useComposerActions.send` 在 `await c.request("turn/start" | "turn/interject")` **之前**通过 `store.mutateSession(id, sess => sess.addUserMessage(...))` 同步把用户气泡写入会话并通知 React 重渲染；
2. 输入框草稿的清空却被推迟到 `await c.request(...)` **之后**（`useComposerActions.ts:891` 的 `store.setDraftState(id, "", [])` 以及 `MessageInput.tsx:779` 的 `clearSubmittedDraft(text)`）。
3. 两者之间隔着一次完整的 RPC 往返（本地 Tauri IPC -> sidecar `prepare_turn_core` 落盘/编码 -> 响应帧回传；远端经 WS 中继更长）。用户因此看到「气泡已经出现在上方对话栏，但输入框里原文还滞留 <1s 才消失」。
4. 首页新建会话草稿态（`draftThread !== null`）在进入真正 `send` 前还要串行 `await listModels` 与 `await newThread`（`thread/start`），滞留时间更长。

## 2. 目标与非目标

### 目标

- **同帧清空**：在主会话提交普通消息并插入乐观用户气泡的同一时刻（同一次 `store.batch`），同步清空该会话的草稿文本、行内链接与待发附件，使「输入框清空」与「用户气泡上屏」在同一次 React 渲染中完成，零滞留。
- **首页草稿态即时清空**：在首页新建会话草稿态提交首条消息、通过前置校验（含目录已就绪或用户选定目录）后，在发起 `listModels` / `thread/start` 网络请求之前立即清空草稿输入框与待发附件。
- **失败无损恢复**：
  - 前置拦截（离线、connecting、syncing、failed、冷态激活失败/超时、运行中带附件、用户取消选目录）根本不进入乐观清稿阶段，草稿与附件原样保留，不闪烁。
  - 进入乐观阶段后若 RPC 失败（普通错误、`stale_context`、`newThread` 返回 `null`），回滚乐观气泡的同时，**仅当当前草稿仍为空时**恢复原草稿文本与行内链接，**仅当待发附件仍为空时**恢复原待发附件；若用户在等待期间已经键入新内容或附加新文件，绝不覆盖用户新输入。
- **内部编辑态清理**：当父级把草稿清空时，`MessageInput` 同步复位本地编辑副状态（`undoRef`、`linkPopover`、`hoveredLinkId`、`internalLinks`、相关 refs），避免旧撤销栈或链接弹层残留。

### 非目标

- 不改动旁支会话（`useSideSession`）与子代理输入框（`TraceComposer`）的提交与清稿时序（二者目前均无乐观气泡，不存在错位感）。
- 不改动斜杠命令（`onSlashCommand`）的清稿时机。
- 不改动后端协议、RPC 方法签名或 `turn/start` 服务端实现。
- 不改动 `MessageInput` 的发送防重锁（`inflight`）与 Stop 按钮在发送在途时保持可点击的既有契约。

## 3. 设计方案（方案 A：同批次乐观清稿 + 失败条件恢复）

### 3.1 主会话普通发送路径（`useComposerActions.send`）

在 `desktop/src/hooks/useComposerActions.ts` 的 `send` 中，所有前置校验（离线/connecting、`listSynced`、冷态激活等待、`syncState`、空消息检查、运行中禁发附件）全部通过后，进入乐观提交阶段：

1. **快照原始草稿与附件**（用于失败回滚）：
   - `const prevDraft = store.peek(id)?.draft ?? "";`
   - `const prevDraftLinks = store.peek(id)?.draftLinks ?? [];`
   - `const optimisticClearDraft = prevDraft === text;`（只有当前会话草稿确实等于本次提交文本时才做乐观清稿与失败恢复，避免外部程序化调用 `send("...")` 误清用户正在编辑的其他草稿）。
   - `const files = attachmentsOverride ?? pending[id] ?? [];`
   - `const optimisticClearPending = attachmentsOverride === undefined && files.length > 0;`

2. **同批次乐观上屏 + 乐观清稿**：
   ```ts
   store.batch(() => {
     store.mutateSession(id, (sess2) => {
       sess2.addUserMessage(
         text,
         documents.map((f) => ({ name: f.name, path: f.path, size: f.size })),
         wireLinks,
       );
     });
     if (optimisticClearDraft) {
       store.setDraftState(id, "", []);
     }
   });
   if (optimisticClearPending) {
     setPending((prev) => (prev[id]?.length ? { ...prev, [id]: [] } : prev));
   }
   ```
   - `store.batch` 保证订阅者只收到一次通知，React 在同一帧内同时把气泡画入消息列表、把受控 `MessageInput` 的 `value` 与 `draftLinks` 置空。
   - React 18+ 在事件回调中自动批处理 `setPending` 与 store 更新，待发附件条也在同一帧消失。

3. **RPC 成功路径**：
   - 由于草稿与待发附件已在发包前清空，成功分支不再重复写 `store.setDraftState(id, "", [])`（避免误清用户在 RPC 飞行期间键入的新草稿）。
   - 保留 `void sess.refreshThreads(); return true;`。
   - 注意：如果 `attachmentsOverride !== undefined`（来自首页草稿态递归调用 `send(text, newId, links, files)`），`pending[newId]` 此时无需被预先写入后再清，而是只在失败时写回 `pending[newId]`（见 3.2）。

4. **RPC 失败回滚路径（普通失败与 `stale_context`）**：
   抽一个局部辅助函数 `rollbackOptimistic()`，在 `stale_context` 分支与末尾普通失败分支共同调用：
   ```ts
   const rollbackOptimistic = () => {
     store.batch(() => {
       store.mutateSession(id, (sess2) => {
         sess2.dropLocalUserMessage(text);
       });
       if (optimisticClearDraft) {
         const cur = store.peek(id);
         if (cur && cur.draft === "" && cur.draftLinks.length === 0) {
           store.setDraftState(id, text, links);
         }
       }
     });
     if (files.length > 0 && (optimisticClearPending || attachmentsOverride !== undefined)) {
       setPending((prev) =>
         (prev[id]?.length ?? 0) === 0 ? { ...prev, [id]: files } : prev,
       );
     }
   };
   ```
   - 当 `optimisticClearDraft` 为 `true` 且用户在 RPC 飞行期间**没有**在输入框键入新内容（`cur.draft === "" && cur.draftLinks.length === 0`）时，恢复原 `text` 和 `links`（`links` 为本次发送时捕获的 `draftLinks ?? store.peek(id)?.draftLinks ?? []`）。
   - 若用户在 RPC 飞行期间已经开始输入新草稿（`cur.draft !== ""`），绝不覆盖用户新内容。
   - 对附件同理：仅当 `prev[id]` 当前为空时恢复 `files`，不覆盖用户新添加的附件。

### 3.2 首页新建会话草稿态路径（`draftThread !== null`）

在 `useComposerActions.ts` 的 `if (threadIdOverride === undefined && draftThread !== null)` 分支中：

1. 前置校验不变：离线/connecting、远端未 `listSynced`、文本和附件都为空、以及 `cwd === null` 时弹出目录选择器（用户取消则直接 `return false`，草稿与附件不动）。
2. **目录确定后、发网络请求之前立即乐观清稿**：
   - 捕获快照：`const submittedLinks = draftLinks ?? draftThread.links;`、`const submittedFiles = files;`、`const shouldRestoreDraftText = draftThread.text === text;`。
   - 同步清空草稿态输入框与待发附件：
     ```ts
     if (shouldRestoreDraftText) {
       updateDraft?.((d) => ({ ...d, cwd, text: "", links: [] }));
     } else {
       updateDraft?.((d) => ({ ...d, cwd }));
     }
     if (attachmentsOverride === undefined && submittedFiles.length > 0) {
       setPending((prev) =>
         prev[DRAFT_ATTACHMENT_KEY]?.length
           ? { ...prev, [DRAFT_ATTACHMENT_KEY]: [] }
           : prev,
       );
     }
     ```
   - 随后继续执行 `listModels`、`persistNewThreadDefaults`、`newThread(...)`。
3. **`newThread` 失败回滚（`!newId`）**：
   - 仅当草稿态输入框仍为空时恢复原文本与链接：
     ```ts
     if (shouldRestoreDraftText) {
       updateDraft?.((d) =>
         d.text === "" && d.links.length === 0
           ? { ...d, cwd, modelRef, reasoningEffort, text, links: submittedLinks }
           : { ...d, cwd, modelRef, reasoningEffort },
       );
     }
     if (attachmentsOverride === undefined && submittedFiles.length > 0) {
       setPending((prev) =>
         (prev[DRAFT_ATTACHMENT_KEY]?.length ?? 0) === 0
           ? { ...prev, [DRAFT_ATTACHMENT_KEY]: submittedFiles }
           : prev,
       );
     }
     return false;
     ```
4. **`newThread` 成功进入真实会话 `newId`**：
   - 不再像原来那样在调用 `send(text, newId, ...)` 之前把 `text` 预写进 `store.setDraftState(newId, text, links)`（否则新会话会闪一下旧草稿文本），也不再把 `submittedFiles` 预先塞进 `pending[newId]`（否则附件条会闪一下）。
   - 直接 `clearDraft?.()`，并调用 `send(text, newId, submittedLinks, submittedFiles)`。
   - 为了让递归调用的 `send` 在 `turn/start` 失败时也能把 `text` / `submittedLinks` / `submittedFiles` 恢复到 `newId` 的草稿里，给内部 `send` 或辅助参数增加一个显式标记（或内部选项 `restoreDraftOnFailure?: boolean`），使递归进入 `newId` 时：
     - 乐观气泡立即写入 `newId`；
     - `newId` 的草稿保持为空（不会闪现原文）；
     - 若 `turn/start` 失败且 `newId` 草稿仍为空，则恢复 `text`、`submittedLinks` 与 `submittedFiles` 到 `newId`，满足「`turn/start` 失败时文本和附件仍可恢复，重试不丢」的原有契约。

### 3.3 `MessageInput` 组件配合调整

查看 `desktop/src/components/MessageInput.tsx` 的现状：
- `handleSend`（769-783 行）目前在 `const ok = await onSend(text)` 返回 `true` 后调用 `clearSubmittedDraft(text)`。
- 在生产接线中（`MainLayout.tsx`），`onSend` 绑定的是 `useComposerActions.send`：
  - `send` 现在在 `await` 之前已经通过 `store.setDraftState(id, "", [])` 把受控 `value` 变为 `""`；
  - 当 `value` 从非空变为 `""` 时，`latestDraft.current.value` 已经变成 `""`，因此 `await onSend` 返回后 `clearSubmittedDraft(text)` 里的 `latestDraft.current.value === submittedText` 自然为 `false`，不会误清用户在等待期间输入的新文本；
  - **但是**，在独立单测或直接传 mock `onSend: async () => true` 的调用方里（如 `MessageInput.test.tsx:366-390`），父级 `onSend` 不会主动改 store，仍依赖 `clearSubmittedDraft(text)` 在 `ok === true` 后调 `onDraftChange("", threadId)` 来清稿。
- 同时，当父级通过 store 同步把 `value` 从非空变为 `""` 时，`MessageInput` 内部有几项副状态此前只由 `clearSubmittedDraft` 清理：
  - `undoRef.current.reset()`
  - `setLinkPopover(null)`
  - `setHoveredLinkId(null)`
  - `valueRef.current = ""`、`linksRef.current = []`（render 时已同步更新，但在同 tick 的事件处理器里需保持一致）
- **方案**：
  1. 在 `MessageInput` 中增加一个 `useEffect`（或扩展现有外部 `value` 同步 effect）：当 `value === ""` 且 `links.length === 0`（外部清空）时，自动执行 `undoRef.current.reset()`、`setLinkPopover(null)`、`setHoveredLinkId(null)`；
  2. 保留 `handleSend` 中的 `if (ok) clearSubmittedDraft(text)` 作为**兜底**（仅在 `latestDraft.current.threadId === threadId && latestDraft.current.value === submittedText` 时才触发，即父级未乐观清稿的场景，例如独立组件测试）。这样：
     - 生产路径（`useComposerActions.send`）：按回车瞬间由 `store.batch` 同帧清空 `value`、`draftLinks` 和 `pending`，`MessageInput` 的 effect 同步复位 `undoRef`/`linkPopover`；`await onSend` 返回时 `latestDraft.current.value` 已不等于 `submittedText`（为空或为新输入），`clearSubmittedDraft` 为安全 no-op；
     - 独立组件测试（mock `onSend`）：既有契约（`onSend` 返回 `true` 清稿、返回 `false` 保留草稿）完全向后兼容，无破坏性回归。

## 4. 关键边界与竞态分析

| 场景 | 预期行为 |
|---|---|
| 正常回车 / 点击 Send（idle 或 running 插话） | 同一帧内气泡上屏 + 输入框清空 + 附件条清空；RPC 返回后无二次闪烁 |
| RPC 飞行期间用户立即输入新文字 | 输入框显示新文字；RPC 成功时**不**清空新文字；RPC 失败时回滚乐观气泡，但**不**覆盖新文字 |
| RPC 飞行期间用户未输入，RPC 失败（普通错误 / `stale_context`） | 回滚乐观气泡，且自动恢复原草稿文本、行内链接与待发附件，用户可直接重试 |
| 离线 / connecting / syncing / failed / 运行中带附件 | 前置拦截直接 `return false`，不插气泡、不清草稿、不清附件，输入框不闪烁 |
| 远端冷态会话需要等待激活（`pendingResumes`） | 激活完成前仍在等待块中，尚未进入乐观阶段，草稿保留（符合 `isStillWaiting()` 的既有取消语义）；激活完成后进入乐观阶段，同帧气泡上屏 + 清稿 |
| RPC 飞行期间用户切换到会话 B | 会话 A 的 `store.setDraftState("A", "", [])` 只影响 A；若 A 失败回滚，恢复到 A 的草稿，不影响 B |
| 首页草稿态（已有 cwd）按回车 | 立即清空草稿态输入框与待发附件；`newThread` 成功后直接进入新会话并显示乐观气泡（输入框保持空）；若 `newThread` 失败则恢复草稿态文本/链接/附件；若 `turn/start` 失败则恢复到新会话草稿 |
| 首页草稿态（无 cwd）按回车后用户取消选目录 | 在 `ensureDraftCwd()` 处提前返回 `false`，输入框与附件原样保留，不闪烁 |
| 仅发附件（文本为空）按回车 | `optimisticClearDraft` 为 `false`，`optimisticClearPending` 为 `true`；附件条立即清空，失败且当前无新附件时恢复 |
| 带行内链接（`@文档`）按回车 | 文本与 `draftLinks` 同帧清空，`linkPopover` 关闭、`undoRef` 复位；失败且当前草稿为空时原样恢复 `text` 和 `draftLinks` |

## 5. 测试策略

在 `desktop/src/hooks/useComposerActions.test.tsx` 与 `desktop/src/components/MessageInput.test.tsx` 中用 TDD 方式覆盖以下用例：

1. **核心时序（防回归）**：挂起 `c.request("turn/start")` 不 resolve，调用 `send("hello")` 后**立刻**（在 `await` resolve 之前）断言：
   - 乐观用户气泡已写入 `session.items`；
   - `store.peek(id)?.draft === ""` 且 `draftLinks` 为 `[]`；
   - `pending[id]` 已清空。
2. **失败恢复**：挂起 `c.request("turn/start")` -> 断言已清空 -> reject -> 断言乐观气泡被移除，且 `draft`、`draftLinks`、`pending[id]` 全部恢复。
3. **飞行期间新输入不被覆盖（成功 & 失败双分支）**：
   - 挂起 `turn/start` -> 断言已清空 -> 写入新草稿 `"next"` -> resolve -> 断言 `draft` 仍为 `"next"`；
   - 挂起 `turn/start` -> 断言已清空 -> 写入新草稿 `"next"` -> reject -> 断言气泡回滚且 `draft` 仍为 `"next"`（不覆盖）。
4. **`stale_context` 失败恢复**：远端锚点失效时，若草稿仍空则恢复原草稿与链接；若已有新输入则不覆盖。
5. **前置拦截不闪烁**：离线 / syncing / 运行中带附件时，草稿与附件从未被清空。
6. **首页草稿态**：
   - 挂起 `listModels` / `newThread` 时，`updateDraft` 已立刻把 `text` 清为 `""`、`links` 清为 `[]`；
   - `newThread` 返回 `null` 时，若草稿仍空则恢复原文本/链接/附件；
   - `newThread` 成功但 `turn/start` 失败时，恢复原文本/链接/附件到新会话 `newId`。
7. **`MessageInput` 外部清稿复位**：父级将 `value` 置为 `""` 时，关闭 `linkPopover` 并清空撤销栈（按 Cmd+Z 不会把已发送内容撤回输入框）。
