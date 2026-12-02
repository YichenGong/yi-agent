# 桌面端内存占用治理设计（项 1 / 项 2 / 项 3）

- 日期：2026-12-02
- 范围：`desktop/` 前端渲染与会话内存状态管理（不含 `yi-agent-rs` 侧车内存与 Tauri 壳原生改造）
- 状态：设计已确认

## 1. 背景与问题

在正常使用多会话的桌面端场景下，WKWebView（`WebContent` + `Networking` + `GPU`）的常驻内存容易随打开过的会话数和翻阅深度线性膨胀，单实例实测可达 300 MB 以上。经排查，主要原因集中在三处：

1. **项 1：非当前会话的 transcript 正文长期滞留 JS 堆**
   - `ThreadStore`（`desktop/src/lib/threadStore.ts`）维护 `Map<string, ThreadView>`，每次切换打开新会话都会把完整 `Session.items` 装进内存，但从未对不活跃的旧会话做回收。
   - 用户在一个运行周期内点开过 20～50 个会话后，所有会话的完整消息列表、工具调用输出、思考块都会留在内存里，只能靠重启桌面端释放。
   - 与此同时，桌面端已经具备 `contentStore`（IndexedDB 正文快照，切走即 `flushContent(prevId)`）以及服务端 `thread/resume` / `thread/readItems` 补齐能力，因此非当前会话的正文完全不需要无限期常驻 JS 堆。

2. **项 2：当前会话的 DOM 挂载窗口上限偏高**
   - `DEFAULT_LIMITS`（`desktop/src/lib/transcriptWindow.ts`）目前为 `initialSize: 60`、`pageSize: 200`、`maxMounted: 400`。
   - 一旦用户在长会话里向上翻页两三次，窗口就会顶满到 400 条 `ChatItem` DOM（含 Markdown AST、代码高亮 `<span>` 树、工具卡片、附件图片），使 WebKit 的 Layout Tree、RenderObject、光栅化缓存大幅膨胀。
   - 实际上，保持 `initialSize: 60` 不变，把 `pageSize` 降到 100、`maxMounted` 降到 160，即可将单会话最坏 DOM 节点数直接压减约 60%，同时仍能覆盖多屏快速翻阅。

3. **项 3：低成本合成层与缓存微调**
   - `desktop/src/index.css` 中 `.rolling-strip` 常驻 `will-change: transform`，导致状态栏的每一位数字带（10 个以上独立元素）在静止时也长期各自占用 WebKit GPU 独立合成层。
   - `desktop/src/lib/useImageData.ts` 的 `IMAGE_CACHE_LIMIT = 60` 偏高：每张截图的 Blob URL 在淘汰前都钉在内存里，60 张大图可占数十至上百 MB；降到 24 张足以覆盖当前视口与上下翻阅，且已有 `liveRefs` / `deferredRevoke` 保护正在显示的图片不被误杀。
   - `desktop/src/components/ChatView.tsx` 的消息容器未使用 `content-visibility: auto`，但该属性若对消息行草率开启会干扰 `measureTranscript` / `HeightBook` / `findAnchor` 的精确几何测量与滚动补偿，需审慎处理（见 §3.3）。

## 2. 目标与非目标

### 目标

- **有界的非当前会话内存**：在 `ThreadStore` 中引入 LRU 正文回收策略，只保留当前会话 + 活跃/受保护会话 + 最近访问的少量冷会话的正文；超限的非当前空闲会话只清空其 `Session.items`（保留元数据），下次切回时透明重拉。
- **更紧凑的 DOM 挂载窗口**：将 `DEFAULT_LIMITS` 的 `pageSize` 调整为 `100`、`maxMounted` 调整为 `160`（`initialSize: 60` 与 `buffer: 20` 保持不变），并同步更新所有依赖旧常量的单元测试与浏览器验收脚本。
- **消除静态 GPU 合成层浪费与收紧图片缓存**：`.rolling-strip` 仅在动画进行期间启用 `will-change: transform`，静止时释放合成层；将 `IMAGE_CACHE_LIMIT` 收紧至 `24`。
- **零回归保障**：不破坏后台运行中会话的流式累积、不丢用户输入草稿、不丢未读红点/审批态/置顶/权限模式、不破坏远端（手机）客户端的分页与缓存策略。

### 非目标

- 不重构 `ChatView` 的虚拟化模型（仍保持 spacer + 窗口化架构）。
- 不改动 `yi-agent-rs` 侧车内存、不做 sidecar 空闲回收。
- 不给 `ChatItem` 盲目加 `content-visibility: auto`（避免破坏 `getBoundingClientRect` / `HeightBook` / 锚点恢复不变量；仅在 §3.3 明确记录取舍）。
- 不修改远端客户端的 `REMOTE_HISTORY_LIMITS`（`initialSize: 10`, `pageSize: 20`）。

## 3. 详细设计

### 3.1 项 1：非当前会话正文 LRU 回收（`ThreadStore` + `App.tsx`）

#### 核心原则：只清正文，不动元数据

被淘汰的会话**不是** `store.drop(id)`，而是「脱水（evict transcript）」：

- **清空的内容**：
  - `view.session.evictTranscript()`（新增方法，见下）：清空 `items`、重置 `openReasoning`、`lastServerItemId`、`replayIds` / `replayOrder` / `replaySeen`、`epochInvalidated`、`textVersion`、`structuralVersion` 递增（确保若意外仍被引用不会命中旧 memo）。
  - 重置分页态：`store.resetPagination(id)`（`hasOlder = false`, `oldestItemId = null`, `loadingOlder = false`, `olderError = null`），因为内存里已经没有消息，旧游标无意义。
  - 从 `warm.current` 中移除 `id`（调用方负责），确保下次切回时走冷开路径（先从 `contentStore` 预填缓存，再走 `thread/resume` 或 `thread/readItems` 补齐）。
- **必须保留的元数据（绝不清空）**：
  - `status`、`unread`、`lastReadAt`、`lastCompletedAt`
  - `approval`、`awaitingSince`
  - `info`、`mode`、`reasoningEffort`
  - `draft`（用户未发送的草稿）
  - `compacting`、`runtimeState`、`delegationWarning`
  - `session.usage`、`session.usageTotals`、`session.subagentTotals`（可选保留或随下次 resume 刷新；保留不会占大内存且避免侧栏/状态栏闪烁）
  - `session.contentEpoch`（保留或置 null：置 null 更安全，因为下次切回从 `contentStore` 预填时会由 `cached.contentEpoch` 重新播种，不会误判）

#### 淘汰预算与豁免集合

引入纯逻辑的 LRU 追踪器（可独立模块 `desktop/src/lib/transcriptEviction.ts` 或内聚在 `ThreadStore` 中，推荐独立纯模块以方便单测）：

- **最大保留正文会话数**：`MAX_RESIDENT_TRANSCRIPTS = 6`（含当前会话；即除当前会话外，最多再保留 5 个最近访问的空闲会话正文）。
- **豁免条件（绝不淘汰）**：
  1. **当前正在查看的会话**：`id === currentId`
  2. **正在运行或等待审批的会话**：`view.status === "running" || view.status === "awaiting_approval" || view.session.turnActive`
  3. **正在压缩的会话**：`view.compacting === true`
  4. **正在全量回放/对账中的会话**：`inFlightResume.has(id)`
  5. **远端客户端当前订阅窗口内的会话**（仅 `isRemoteClient()` 时）：`subWindow.has(id)`（避免刚淘汰又收到订阅推送导致半截消息流）

- **淘汰顺序**：
  - 每次 `selectThread(id)` 成功切换目标会话时，把 `id` 记为最近使用（touch）。
  - 统计当前「正文非空（`view.session.items.length > 0`）」且**不在豁免集合中**的候选会话，按最近使用时间从旧到新排序。
  - 计算超额数量：当「总的有正文的会话数 > `MAX_RESIDENT_TRANSCRIPTS`」时，从最旧的非豁免候选开始逐个淘汰，直到总数 <= `MAX_RESIDENT_TRANSCRIPTS` 或没有可淘汰的候选。
  - 注意：若当前同时有 8 个会话在后台 `running`，它们全部豁免，不会被淘汰；一旦它们跑完变为 `idle`，下一次切会话（或状态变 `idle` 后）就会自然进入可淘汰候选池。

#### 与落盘缓存（`contentStore`）的顺序保证

在 `selectThread(id)` 中：

1. 先触发 `void flushContent(prevId)`（既有逻辑，切走时把上一条会话的在途内容写入 IndexedDB）。
2. 淘汰动作**不得**在 `prevId` 尚未落盘前把 `prevId` 自己清掉——事实上 `prevId` 是倒数第二个访问的会话，LRU 队列中排在最新位置，只有第 7 个最旧的会话才会被淘汰（它在更早之前切走时就已经完成 `flushContent`）。
3. 即使极端情况下 `MAX_RESIDENT_TRANSCRIPTS` 设为 1 或某会话刚被修改过，在淘汰目标 `victimId` 之前，先检查是否已有落盘记录或发起一次 `flushContent(victimId)` 后再执行脱水（或者因为桌面端本地会话的权威真相永远在 sidecar 磁盘上、重开会走 `thread/resume`，同步脱水后下次切回直接重新加载也不丢任何数据；但先 `flushContent` 并在回调或微任务前保证安全更好——为避免异步竞态把刚切回的会话清掉，**最简单且绝对无竞态的做法**是：只对 `victimId !== prevId && victimId !== currentId` 的旧会话执行同步脱水，因为它们早在之前的切换时就已落盘，且服务端有完整持久化历史）。

#### 切回被脱水会话时的恢复路径

当用户再次点击一个已被脱水的会话 `id`：

1. 因为淘汰时已把 `id` 从 `warm.current` 中移除，且 `inFlightResume.current` 不含 `id`：
2. `selectThread(id)` 会命中既有冷开路径：
   - `!warm.current.has(id) && !inFlightResume.current.has(id)` → 调用 `prefillFromCache(id)`，从 IndexedDB 瞬间垫上快照（用户零白屏）。
   - 随后桌面端走 `thread/resume`（或运行中走 `thread/readItems`），远端端按 `syncPlan` 走 `readonly_tail` / `cache_none` 补齐。
   - 恢复完成后重新加入 `warm.current`，体验与冷启动打开该会话完全一致。

#### 后台通知到达已脱水会话时的行为

- 桌面端本地模式下，所有会话都可能收到 `thread/status/updated`、`turn/completed`、`thread/readStateChanged` 等通知：
  - 元数据通知（状态、未读水位、权限模式、模型变更、审批请求）直接更新 `ThreadView` 的元数据字段，不依赖 `session.items`，完全正常。
  - 如果一个已脱水的会话在后台被其他端（例如手机）发起了新一轮 turn：
    - `thread/status/updated` 会把它标记为 `running`，从而自动进入豁免集合。
    - 它收到的流式 delta 会正常写入 `session.items`；用户点进去时，因为 `!warm.current.has(id)` 且 `running === true`，会走 `running_read` 分支做 `thread/readItems` 全量快照对齐（`App.tsx:2190` 既有逻辑），把完整历史补齐，不会出现半截对话。

#### `Session.evictTranscript()` 精确行为

在 `desktop/src/lib/session.ts` 新增 `evictTranscript(): boolean`：

- 若 `this.items.length === 0 && this.openReasoning === null && this.lastServerItemId === null`，返回 `false`（无事可做）。
- 否则清空：
  - `this.items = []`
  - `this.textVersion = 0`
  - `this.openReasoning = null`
  - `this.lastServerItemId = null`
  - `this.contentEpoch = null`
  - `this.epochInvalidated = false`
  - `this.replayIds = null`
  - `this.replayOrder = null`
  - `this.replaySeen = null`
  - `this.structuralVersion += 1`（或保留递增计数，防止旧组件复用缓存）
- 不动：`turnActive`、`lastStatus`、`lastError`、`usage`、`usageTotals`、`subagentTotals`、`returnedInterjections`。
- 返回 `true`。

---

### 3.2 项 2：收紧 `DEFAULT_LIMITS` DOM 挂载窗口

在 `desktop/src/lib/transcriptWindow.ts` 中调整：

```ts
export const DEFAULT_LIMITS: WindowLimits = {
  initialSize: 60,
  pageSize: 100,    // 原 200
  maxMounted: 160,  // 原 400
  buffer: 20,
  bufferPx: 20 * 40,
};
```

#### 不变量检查

验证 `transcriptWindow` 的所有数学不变量在新参数下均成立：

1. `initialSize (60) <= maxMounted (160)`：成立。
2. `pageSize (100) < maxMounted (160)`：成立。向上翻一页（+100）后 `60 + 100 = 160 <= maxMounted`，不会在第一次翻页就立刻触发裁剪；第二次翻页（+100 → 260 > 160）才会从远离视口的一端裁剪到 `159`（留 1 个名额给恒挂的 `LiveTail`，总 DOM <= 160）。
3. 定点开窗（`focus`）宽度：
   - `App.tsx:1474` 与 `ChatView.tsx:986` 使用 `before: DEFAULT_LIMITS.buffer (20)`, `after: 3 * DEFAULT_LIMITS.buffer (60)`，总计 `20 + 1 + 60 = 81 <= 160`，安全不越界。
   - `useTranscriptWindow.ts:278` 使用 `before = floor(pageSize / 4) = 25`, `after = pageSize - before = 75`，总计 `101 <= 160`，安全不越界。
4. `loadOlderItems`（`App.tsx:2404`）：桌面端冷开目前不走远端分页；即便走桌面裁剪缓存分页，每次拉 100 条比 200 条更轻快。需核对 `App.test.tsx:9058` 等断言并同步更新预期值。

#### 需要同步的测试与验收点

- `desktop/src/lib/transcriptWindow.test.ts`：更新依赖 `400` / `399` / `200` 字面量的断言（改为基于 `DEFAULT_LIMITS` 或更新为 `160` / `159` / `100`）。
- `desktop/src/App.test.tsx`：检查第 9058 行附近关于桌面端 `DEFAULT_LIMITS.pageSize` 的回归测试。
- `desktop/scripts/browser/transcript-window-check.mjs`：运行并验证长会话窗口滚动、锚点恢复、收敛检查全绿。

---

### 3.3 项 3：GPU 合成层优化与图片缓存收紧

#### 3.3.1 `.rolling-strip` 动态 `will-change`

现状：
- `desktop/src/index.css:615` 写死 `will-change: transform;`。
- `desktop/src/components/RollingNumber.tsx:141-148` 在每位数字静止时设置 `transition: "none"`（`state.ms === 0`），滚动时设置 `state.ms > 0`，滚动结束后 `onTransitionEnd` 触发 `settle(index)` 将 `ms` 归零。

改造：
1. 从 `desktop/src/index.css` 的 `.rolling-strip` 中移除常驻的 `will-change: transform;`。
2. 在 `desktop/src/components/RollingNumber.tsx` 的 `.rolling-strip` 内联 `style` 中按动画状态动态设置：
   ```ts
   willChange: state.ms > 0 ? "transform" : "auto",
   ```
   - 静止时（挂载首帧、未变化的位、`settle` 之后）：`willChange: "auto"`，WebKit 释放独立 GPU 合成层。
   - 翻滚时（`state.ms > 0`）：`willChange: "transform"`，提前提升合成层保证 60fps 流畅动画，动画结束触发 `settle` 后立刻降回 `"auto"`。
3. 单元测试（`desktop/src/components/RollingNumber.test.tsx`）：
   - 挂载首帧：所有 `.rolling-strip` 的 `style.willChange` 为 `"auto"`。
   - 数值变化触发滚动时：发生变化的位 `style.willChange === "transform"`，未变化的位仍为 `"auto"`。
   - 触发 `transitionEnd`（`settle`）后：对应位恢复为 `"auto"`。

#### 3.3.2 `IMAGE_CACHE_LIMIT` 收紧

现状：
- `desktop/src/lib/useImageData.ts:30`：`export const IMAGE_CACHE_LIMIT = 60;`

改造：
- 收紧为 `export const IMAGE_CACHE_LIMIT = 24;`。
- 更新注释说明：24 张足以覆盖当前视口与近期翻阅的图片；超出后无人显示的 Blob URL 立即 `revokeObjectURL`，仍在显示的由既有 `liveRefs` + `deferredRevoke` 保护直到卸载。
- 检查 `desktop/src/lib/useImageData.test.ts` 中是否直接引用 `IMAGE_CACHE_LIMIT` 或硬编码 `60`，确保单测通过。

#### 3.3.3 关于 `content-visibility: auto` 的显式取舍

不给 `.chat-item` 加 `content-visibility: auto`。原因：
- `ChatView` 已经通过 `useTranscriptWindow` 将挂载项严格控制在 160 条以内（已做窗口化卸载）。
- `ChatView` 的 `measureTranscript`、`HeightBook`、`findAnchor`、`scrollCompensation` 依赖已挂载节点的真实 `getBoundingClientRect()` 高度；对已挂载节点加 `content-visibility: auto` 会让视口外已挂载节点回退到 `contain-intrinsic-size` 估算高度，引发锚点漂移和滚动补偿抖动。

## 4. 风险与应对

| 风险 | 影响 | 应对措施 |
|---|---|---|
| 淘汰了正在后台流式输出的会话 | 丢失实时流式输出或变成半截消息 | 豁免集合硬性检查 `status === "running" \|\| status === "awaiting_approval" \|\| session.turnActive \|\| compacting \|\| inFlightResume.has(id)` |
| 淘汰了 `prevId` 导致其尚未写完 IndexedDB | 下次切回无缓存瞬显，多一次等待 | 仅在 `victimId !== currentId && victimId !== prevId` 时同步淘汰（`prevId` 在 LRU 队头，6 个名额下不会被选中） |
| 远端客户端淘汰了订阅窗口内的会话 | 订阅推送继续到达被清空的 session | 远端模式把 `subWindow.has(id)` 加入豁免集合 |
| 减小 `maxMounted` 导致快速滚动时频繁翻页或收敛异常 | 出现收敛错误提示或滚动跳动 | 保证 `initialSize (60) + pageSize (100) === maxMounted (160)`，且通过 `vitest` + `test:browser:transcript-window` 真实浏览器验收 |
| `RollingNumber` 动画卡顿或 `transitionEnd` 未触发 | `willChange` 残留或掉帧 | `onTransitionEnd` 已有既有单测覆盖；即使未触发也仅影响单一位直到下次更新，不会比原常驻更差 |

## 5. 验证标准

1. **单元测试全绿**：`cd desktop && npm test` 全部通过，包含：
   - 新增 `transcriptEviction` 单元测试（LRU 顺序、上限截断、全部豁免条件、重复 touch、清理/重置）。
   - 新增 `Session.evictTranscript()` 单元测试（清空正文、保留元数据、递增 structuralVersion、空会话幂等）。
   - `App.test.tsx` 新增集成测试：连续切换超过 `MAX_RESIDENT_TRANSCRIPTS` 个会话后，最旧的空闲会话正文被清空、元数据（draft/unread/mode）保留、切回时重新加载；正在 `running` 的旧会话不被淘汰。
   - `transcriptWindow.test.ts` 适配新 `DEFAULT_LIMITS`（60 / 100 / 160）并通过。
   - `RollingNumber.test.tsx` 覆盖动态 `willChange` 生命周期。
   - `useImageData.test.ts` 通过 `IMAGE_CACHE_LIMIT = 24`。
2. **类型检查与构建全绿**：`cd desktop && npm run build`（`tsc && vite build`）零错误。
3. **浏览器真实布局验收全绿**：`cd desktop && npm run test:browser:transcript-window` 通过。
4. **视觉无回归**：如有需要，用 `npm run shot` 对 `session-view` / `transcript-window` 截图目检，确认状态栏数字与聊天列表无视觉差异。
