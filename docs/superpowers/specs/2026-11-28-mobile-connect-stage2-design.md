# 手机端加载优化第二阶段：按屏只读历史 + 裁剪缓存复用 + 懒激活运行环境

**状态：** 设计待审阅
**日期：** 2026-11-28
**前置阶段：** `docs/superpowers/specs/2026-11-28-mobile-connect-stage1-design.md`（第一阶段：握手并发化、连接态与加载解耦、元数据同步索引）

## 1. 背景与目标

第一阶段解决了手机端连接握手串行与缓存索引抢跑的问题，但点开**长会话**时仍存在两大根因导致「加载慢」：

1. **点开即建运行环境并全量回放**：手机端冷开一个未在服务端内存里的会话时，直接发 `thread/resume`，服务端必须先构建完整 agent 运行环境（加载系统提示词、工具、MCP、工作区），再把整条长历史按 256 KiB / 200 条切片全量经中继回放。用户只是想看一眼最近几条消息，也要等完整初始化与全量传输。
2. **裁剪缓存被强制废弃**：本地 `ContentStore` 对大对话会裁剪头部（`trimmed: true`），但 `syncPlan` 与 `App.tsx` 存在客户端覆盖规则 `resolved === "none" && cached?.trimmed ? "full" : resolved`，导致长会话每次冷启动都被迫抛弃缓存重拉全量。

### 第二阶段目标

- **手机端冷开会话只读加载尾部**：不建运行环境，只拉取尾部一屏（60 条），首屏耗时从「环境初始化 + 全量中继回放」降到「单次尾部 JSON 查询」。
- **长会话裁剪缓存直接可用**：只要服务端确认 `content_epoch` 未失效，直接渲染本地缓存尾部并标记「前面还有更早历史」，按需向上翻页补拉。
- **运行环境按需懒激活**：手机端只在用户真正发消息（或触发依赖运行环境的操作）时才轻量激活运行环境，激活时跳过历史回放避免重复传输。
- **双向向后兼容**：新手机连老电脑端平稳降级；老手机连新电脑端行为完全不变；桌面端（stdio 本地模式）行为不受影响。

### 非目标（留给第三阶段或独立迭代）

- 不改前台切回的探活与重连策略（第三阶段）。
- 不改电脑端 `initialize` 批量对账与 `thread/listAll` 缓存（第三阶段）。
- 不改 `DEFAULT_LIMITS`（`initialSize: 60, pageSize: 200, maxMounted: 400, buffer: 20`——用户已确认的虚拟窗口参数）。
- 不在服务端做磁盘倒序索引改造；第二阶段先将 `thread/readItems` 挪出主循环（`spawn_blocking`）并完成尾部切片与分页协议。

---

## 2. 后端协议设计（`yi-agent-app-server`）

### 2.1 `thread/readItems` 分页与去阻塞

**文件：** `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`

#### 请求参数（全部新增字段可选，保持向后兼容）

```json
{
  "threadId": "thread-xxx",
  "afterItemId": "optional-string",
  "beforeItemId": "optional-string",
  "limit": 60
}
```

三种模式互斥优先顺序与语义：

1. **增量尾部模式（`afterItemId` 存在，原有语义不变）**：
   - 找到 `afterItemId` 所在位置，返回其后的所有条目；若未找到（历史被重写或锚点过旧），退化为返回全部（若同时提供 `limit`，则取尾部 `limit` 条并准确计算 `hasOlder`）。
   - `hasOlder`：仅在未命中锚点且按 `limit` 截断头部时为 `true`，其余情况为 `false`（前端在增量补齐模式下不覆盖已有的 `hasOlder` 状态）。
2. **向上翻页模式（`beforeItemId` 存在，且无 `afterItemId`）**：
   - 在完整 `loaded.items` 中定位 `beforeItemId` 的索引 `idx`。
   - 若命中：
     - 设 `page_limit = limit.unwrap_or(200).clamp(1, 500)`。
     - 计算 `start = idx.saturating_sub(page_limit)`，返回 `items[start..idx]`（保持从旧到新顺序）。
     - `hasOlder = start > 0`。
     - `oldestItemId = items.get(start).map(|i| item_id(i))`（仅当返回切片非空）。
   - 若未命中（例如期间历史被压缩/清空）：返回空数组 `items: []`，`hasOlder: false`，并附带 `anchorMissing: true`，提示前端重置分页并按尾部重新拉取。
3. **尾部窗口模式（无 `afterItemId`、无 `beforeItemId`，有 `limit`）**：
   - 设 `page_limit = limit.clamp(1, 500)`。
   - 计算 `start = total.saturating_sub(page_limit)`，返回 `items[start..total]`。
   - `hasOlder = start > 0`。
   - `oldestItemId = items.get(start).map(|i| item_id(i))`（切片非空时）。
4. **全量兼容模式（三者皆未传，老客户端路径）**：
   - 返回全部 `loaded.items`，`hasOlder: false`，行为与现有一致。

#### 响应结构

```json
{
  "items": [ /* 按时间从旧到新 */ ],
  "usage": { ... },
  "totals": { ... },
  "hasOlder": true,
  "oldestItemId": "item-123",
  "totalCount": 1420,
  "anchorMissing": false
}
```

- `hasOlder`、`oldestItemId`、`totalCount` 均为新增字段；老客户端忽略未知字段，零破坏。
- `anchorMissing` 仅在 `beforeItemId` 未命中时返回 `true`（或省略表示 `false`）。

#### 异步化（去主循环阻塞）

- 将 `thread/readItems` 里的 `store.load(&thread_id)` 包装进 `tokio::task::spawn_blocking`（与 `thread/listAll` 一致），避免读取大 `.jsonl` 阻塞 `app-server` 事件主循环。
- 磁盘读取完成后，仍在返回前做切片并一次性序列化发送响应。

---

### 2.2 `thread/resume` 轻量激活参数 `skipHistory`

**文件：** `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`

#### 请求参数新增

```json
{
  "threadId": "thread-xxx",
  "skipHistory": true
}
```

#### 行为约定

- `skipHistory` 默认 `false`（缺省时与现有逻辑完全一致）。
- 当 `skipHistory: true` 且**非** `historyFirst` 时：
  - 服务端正常执行会话查表 / 已热直接返回 / 加载存储 / `build_agent` / `attach_delegation` / 注册到 `state.threads` / 下发 `thread/started` 及 `permission_mode`、`reasoning_effort` 等响应字段。
  - **跳过 `replay_history` 广播**（不发 `history/items` 帧），也不发历史回放完成通知。
  - 若 `loaded.pending_turn == true`（崩溃残留的未收尾 turn），由于客户端可能仅看尾部已包含或即将发新消息，仍按需正常清理/收尾运行态，不重复回放整段历史。
- 当会话已经在 `state.threads` 中（已被激活）收到 `skipHistory: true`：
  - 若该会话当前有正在运行的 turn，**不打断**（先由客户端守卫避免发出；服务端也应在 `skipHistory: true` 且已热时直接返回当前配置，不走打断+重放）。
- **向后兼容**：老版电脑端忽略 `skipHistory` 字段，仍会广播 `history/items`。手机端对到达的 `history/items` 照常 `upsertItems` 去重合并，不会出错或丢数据。

---

## 3. 前端设计（`desktop/src/`，仅作用于远端客户端 `isRemoteClient()`）

> 桌面端（stdio 本地模式）保持现有 `historyFirst` 路径不变，第二阶段所有只读冷开、裁剪缓存复用与懒激活逻辑均收敛在 `isRemoteClient()` 分支或受其门控。
>
> **与第一阶段产物的衔接**：第一阶段已在 `main` 合入 `ContentMetaItem` / `contentMetaIndex`（同步元数据索引）、`SelectPath` / `handshakePerf`（控制台耗时打点）以及 `listSynced` 列表对账闸门。第二阶段直接基于这些结构演进：`cacheMetaRef` 保持 `ContentMetaItem` 形态，`persistContent` 写盘时返回的 `outcome.meta.trimmed` 会自动同步到 `localStorage` 元数据索引；`SelectPath` 新增 `"readonly_tail"` 路径值以区分第二阶段的只读尾部冷开与老的 `"full_resume"`。

### 3.1 会话模型扩展（`desktop/src/lib/session.ts` & `desktop/src/lib/threadStore.ts`）

1. **前端向头部拼接更早历史：`Session.prependItems(items: Item[])`**
   - 与 `upsertItems`（向尾部追加并推进 `lastServerItemId`）互补：
   - 按 `id` 去重（跳过已在 `this.items` 中的条目，防止翻页与实时推送/缓存边界重叠导致重复）；
   - 将去重后的新条目插到 `this.items` 头部，保持从旧到新顺序；
   - **不修改 `lastServerItemId`**（头部补拉不影响尾部游标）。
   - 若 `this.items` 此前为空（极端情况），仍需正确设置头部顺序。

2. **每个会话的分页与运行环境状态（挂在 `ThreadView` 上）**
   ```ts
   type RuntimeState = "cold" | "activating" | "active";

   // ThreadView 新增字段：
   runtimeState: RuntimeState;      // 桌面端默认 "active"；远端冷会话初始 "cold"
   hasOlder: boolean;               // 前面是否还有未加载的更早历史
   oldestItemId: string | null;     // 当前已加载最旧一条服务端 item 的 id，用于 beforeItemId
   loadingOlder: boolean;           // 是否正在翻页加载更早历史（防重入）
   olderError: string | null;       // 上次翻页失败的提示（可供用户点击重试）
   ```

3. **重置规则（统一收口）**
   - 当会话发生 `adoptEpoch`（世代变化触发清空）、`/clear`、`compact`、或 `beforeItemId` 返回 `anchorMissing: true` 时：
     - 重置 `hasOlder = false`、`oldestItemId = null`、`loadingOlder = false`、`olderError = null`。
   - 当断线重连新建 client 时：
     - 将所有远端会话的 `runtimeState` 保守重置为 `"cold"`（因为电脑端可能已重启，内存里的 `state.threads` 已清空）；下次操作按需重新轻量激活。

---

### 3.2 放开裁剪缓存复用（`desktop/src/lib/syncPlan.ts` & `desktop/src/App.tsx`）

1. **移除「裁剪即强制 full」的覆盖**
   - `syncPlan.ts` 中 `resolveSyncPlan` 移除 `if (verdict === "none" && opts.cached?.trimmed) return "full";`。
   - `App.tsx` 中 `selectThread` 对应调用点移除 `resolved === "none" && cached?.trimmed ? "full" : resolved`。
   - `syncPlan` 的 `none` / `full` / `drop` 裁决重新回归纯粹的「内容世代是否有效」语义。

2. **裁剪缓存加载后的分页状态初始化**
   - 当 `action === "none" && cached` 时：
     - 直接渲染本地缓存内容，不清空、不发全量 `thread/resume`。
     - 若 `cached.trimmed === true`：设置 `view.hasOlder = true`，`view.oldestItemId` 取缓存中第一条服务端 item 的 id。
     - 保持现有的静默尾部补齐（`thread/readItems` 带 `afterItemId`）逻辑，把离线期间的新增尾部补齐。
     - 若用户不往上翻，就永远不拉头部；向上滚到顶部时自动用 `oldestItemId` 分页补拉。

3. **写回缓存的 `trimmed` 语义对齐（联动第一阶段同步元数据索引）**
   - `ContentStore` 在持久化时，若本次写盘裁剪了头部 **或者** `view.hasOlder === true`（说明内存里本来就只有尾部），写盘标记 `trimmed = true`。
   - 第一阶段的 `persistContent` 会直接把 `entry.trimmed` 投影进返回的 `outcome.meta`（`ContentMetaItem`）并经 `syncMetaIndex()` 写回 `localStorage`，因此下次冷启时同步索引天然知道该会话头部被裁过、恢复后自动置 `hasOlder = true`。

---

### 3.3 手机冷开会话：只读尾部加载（替代 `thread/resume`）

**文件：** `desktop/src/App.tsx`（`selectThread`）

当 `isRemoteClient()` 为真且用户打开一个冷会话（不在订阅窗口内、且非 `forceResume`）：

1. 订阅实时推送：`thread/subscribe`（沿用现有订阅窗口逻辑）。
2. **判断缓存裁决**：
   - `action === "none" && cached`：按 §3.2 走缓存渲染 + 静默尾部补齐（`afterItemId`），`runtimeState` 保持 `"cold"`（除非会话正在跑）。
   - 其它情况（无缓存、或 `action === "full"`）：
     - 若 `action === "full"`，先 `adoptEpoch(epoch, null)` 清空失效内容并重置分页状态。
     - **不再发 `thread/resume`**，改为发只读 `thread/readItems({ threadId: id, limit: DEFAULT_LIMITS.initialSize })`（即 60 条）。
     - 期间设置 `syncState = "syncing"`；返回后 `upsertItems(r.items)`、采纳 `usage`/`totals`，并写入：
       - 若响应包含 `hasOlder`（新服务端）：`view.hasOlder = Boolean(r.hasOlder)`，`view.oldestItemId = r.oldestItemId ?? firstServerItemId(v.session.items)`。
       - 若响应不含 `hasOlder`（老服务端降级）：`view.hasOlder = false`，`view.oldestItemId = null`。
     - 完成后 `syncState = "synced"`，清除 `cachedAt` 标注，刷盘缓存（透传 `hasOlder`），返回 `SelectPath` 为 `"readonly_tail"` 供第一阶段 `handshakePerf` 统计。
     - `runtimeState` 置为：若此时会话状态为 `running` / `awaiting_approval` 则为 `"active"`，否则为 `"cold"`。
3. **例外：`forceResume`（`stale_context` 锚点失效强制重对账）**
   - 手机端收到 `stale_context` 时，同样走「清空 + 只读尾部 `limit: 60` 重拉」即可恢复视图；若此前已是 `active`，按需轻量激活或保持热态，不再回放全量历史。

---

### 3.4 向上滚动按需加载更早历史（`desktop/src/components/ChatView.tsx` & `desktop/src/App.tsx`）

1. **触发条件**
   - `ChatView` 接收可选 props：`hasOlder?: boolean`、`loadingOlder?: boolean`、`olderError?: string | null`、`onLoadOlder?: () => void`。
   - 保留现有 `useTranscriptWindow` 与 `DEFAULT_LIMITS`（`initialSize: 60, pageSize: 200, maxMounted: 400, buffer: 20`）不动。
   - **自动触发**：当虚拟窗口已到达当前内存数据的最头部（`window.start === 0`）、用户向上滚近顶部（`gapTopPx >= -bufferPx` 或 `scrollTop <= bufferPx`）、且 `hasOlder && !loadingOlder && !olderError` 时，调用 `onLoadOlder()`。
   - **手动兜底入口**：在列表最顶部渲染一个轻量状态条：
     - `loadingOlder` 时显示「正在加载更早消息…」；
     - `olderError` 时显示错误提示 +「重试」按钮；
     - `hasOlder && !loadingOlder` 时显示可点击的「加载更早消息」（方便短内容或未触发滚动事件时手动点开）。

2. **加载逻辑与竞态防护（`loadOlderItems(threadId)`）**
   - 防重入：若 `view.loadingOlder || !view.hasOlder || !view.oldestItemId`，直接返回。
   - 记录请求发起时的快照：`client`、`threadId`、`epoch = view.session.contentEpoch`、`cursor = view.oldestItemId`。
   - 发送 `thread/readItems({ threadId, beforeItemId: cursor, limit: DEFAULT_LIMITS.pageSize })`（200 条）。
   - 返回后校验：`clientRef.current === client`、会话仍存在、`view.session.contentEpoch === epoch`、`view.oldestItemId === cursor`。任一不符说明期间切了连接、重置了世代或已被别的流程更新，**静默丢弃**。
   - 若响应带 `anchorMissing: true`：重置分页并重新拉一次尾部 60 条。
   - 正常响应：调用 `view.session.prependItems(r.items)`，更新 `view.hasOlder = Boolean(r.hasOlder)` 与 `view.oldestItemId = r.oldestItemId ?? firstServerItemId(view.session.items)`，清空 `olderError`。
   - 若返回空数组且 `hasOlder` 为 `true`（防服务端异常死循环）：强制将 `hasOlder` 置 `false`。

3. **滚动位置锚定（防跳动）**
   - `ChatView` 在头部新增条目后，沿用现有 `findAnchor` / `planLayout` 的单一 `scrollTop` 写入路径，以插入前的首条可见元素为锚点补偿 `scrollHeight` 增量，确保用户视线停留在当前阅读位置，不跳回顶部也不跳到底部。

---

### 3.5 懒激活运行环境（`ensureRuntimeActive(threadId)`）

**文件：** `desktop/src/App.tsx`

#### 核心函数：`ensureRuntimeActive(id: string): Promise<boolean>`

- **快速路径**：非远端客户端，或 `view.runtimeState === "active"`，或会话正在 `running` / `awaiting_approval`（服务端必已激活） → 立即返回 `true`。
- **并发复用**：若 `pendingResumes.current.has(id)`（正在激活中），复用同一个 `activation` Promise，避免连点两次发出两个 `thread/resume`。
- **发起轻量激活**：
  - 置 `view.runtimeState = "activating"`，清 `activationError`，写入 `pendingResumes`（带 `allowWaitingSend: true`）。
  - 发送 `thread/resume({ threadId: id, skipHistory: true })`。
  - 超时预算复用 `SYNC_IDLE_TIMEOUT_MS`。
  - 成功返回后：应用响应里的 `permission_mode` / `reasoning_effort`、置 `view.runtimeState = "active"`、`warm.current.add(id)`、解析 `activation(true)`。
  - 失败/超时后：置 `view.runtimeState = "cold"`、记录 `view.activationError`、解析 `activation(false)`，不影响用户继续浏览只读历史。
  - **状态二次校验**：如果等待期间会话已被删除、断连或变为 `running`，安全退出不覆盖最新状态。

#### 触发点清单

| 操作 | 是否需要 `ensureRuntimeActive` | 说明 |
|---|---|---|
| `send()` 发送消息 / 附件 / `/compact` | **是** | 复用现有 `allowWaitingSend` 交互：提示「运行环境正在准备，完成后发送；切换会话或修改草稿将取消本次发送」，就绪后自动续发 |
| 打开代码 Diff 视图（`thread/diff/read`）、视图帧（`thread/view/read`）、子任务详情（`agent/*`） | **是** | 这些 RPC 在服务端带 `require_known_thread`，调用前先 `ensureRuntimeActive(id)` |
| 切换会话、浏览历史、向上翻页 | **否** | 纯只读，零运行环境开销 |
| 改标题、置顶、删除、改模型/权限/思考档位（服务端已支持冷会话持久化） | **否** | 不建运行环境 |
| 新建会话（`thread/start`） | **免激活** | 创建完成后直接置 `runtimeState = "active"` |

#### `send()` 里的交互细节

- 当 `isRemoteClient()` 且 `view.runtimeState === "cold"` 时，用户点击发送：
  1. 立即调用 `ensureRuntimeActive(id)` 启动轻量激活（写入 `pendingResumes`，`allowWaitingSend: true`）。
  2. 紧接着落入现有的 `pendingResumes` 等待块：
     - 展示「运行环境正在准备，完成后发送；切换会话或修改草稿将取消本次发送」；
     - 草稿与待发附件原样保留；
     - 激活成功后，校验未切会话、未改草稿、未断连，自动继续发出 `turn/start`；
     - 若用户期间切换了会话或改动了草稿，取消本次发送不误发；
     - 若激活失败或超时，显示错误提示，保留草稿，用户再次点击发送会自动重试激活（清除旧 `activationError` 后重新 `ensureRuntimeActive`）。

---

## 4. 风险与边界处理

1. **老版电脑端兼容**：
   - 老电脑端忽略 `limit` / `beforeItemId` → 返回全量且不含 `hasOlder` → 前端将 `hasOlder` 置 `false`，不再触发翻页，行为等同第一阶段。
   - 老电脑端忽略 `skipHistory: true` → 激活时额外广播一轮 `history/items` → 前端 `upsertItems` 幂等去重，不重复渲染、不丢消息。
2. **向上翻页遇到服务端历史变化（压缩/清空）**：
   - 若期间收到新 `contentEpoch`，翻页回调校验 `epoch` 不一致直接丢弃。
   - 若服务端 `beforeItemId` 未命中返回 `anchorMissing: true`，前端重置分页并重新拉尾部 60 条。
3. **长会话本地搜索**：
   - 当前本地搜索在已加载的 `session.items` 内进行；未翻页加载的更早历史不在本地内存里。第二阶段在搜索条（当 `hasOlder === true` 时）保持明确预期：仅搜索已加载消息，向上加载更多后自动纳入搜索范围（不阻塞第二阶段交付）。
4. **并发与打断保护**：
   - 点开正在运行的会话绝不发 `thread/resume`，直接 `runtimeState = "active"` + 只读尾部拉取 + 订阅实时流。
   - 懒激活路径中，服务端对 `skipHistory: true` 且已在 `state.threads` 的会话直接返回当前配置，不打断在途 turn。

---

## 5. 验证与测试策略

### 5.1 后端测试（`yi-agent-app-server`）

- `thread/readItems` 单元测试 / RPC 测试：
  - 尾部模式：`limit` 小于总数时只返回最后 N 条，`hasOlder == true`，`oldestItemId` 为首条 id，`totalCount` 准确；`limit >= total` 时 `hasOlder == false`。
  - 向上翻页模式：`beforeItemId` 连续翻页到顶，拼接后与全量严格一致且无重复、无遗漏；最后不足一页时 `hasOlder == false`。
  - 边界场景：空会话、`limit == 0` 钳位、超大 `limit` 钳位、`beforeItemId` 不存在返回 `anchorMissing: true`、含 `.partial.json` 崩溃残留时尾部包含残留项、不传新参数时与老行为一致。
- `thread/resume` 测试：
  - `skipHistory: true` 时正常创建/恢复运行环境并返回 `permission_mode` / `reasoning_effort`，但**不发送**任何 `history/items` 通知。
  - `skipHistory: true` 作用于已热且运行中的会话时，不打断在途 turn。
  - `skipHistory` 缺省或 `false` 时，保持原有回放行为。

### 5.2 前端测试（`desktop/`，vitest）

- `syncPlan.test.ts`：更新断言，验证 `trimmed: true` 且服务端判 `none` 时不再强制降级为 `full`。
- `session.test.ts`：`prependItems` 顺序正确、按 `id` 去重、不改写 `lastServerItemId`、`adoptEpoch` 变更后重置。
- 分页状态机与 `ChatView` 交互测试：
  - 远端冷开只发 `thread/readItems({ limit: 60 })`，不发 `thread/resume`；
  - 老服务端响应缺 `hasOlder` 时降级为 `hasOlder = false`；
  - 向上翻页连续加载直到 `hasOlder = false`、防重入、切会话/切世代丢弃过期响应、`anchorMissing` 重置；
  - 裁剪缓存复用后 `hasOlder = true`，向上翻页可补齐头部。
- 懒激活测试：
  - 冷态点击发送触发 `thread/resume({ skipHistory: true })`，成功后自动续发 `turn/start`，第二次发送不再调用 `thread/resume`；
  - 激活等待期间切换会话或修改草稿取消本次发送；
  - 激活失败后保留草稿且再次点击发送可重试；
  - 断线重连后 `runtimeState` 重置为 `"cold"`；
  - 打开 Diff / 子任务前自动触发轻量激活。

### 5.3 实测验收（配合第一阶段耗时打点）

- 在同一长会话（≥ 500 条消息）上对比优化前后：
  - 手机端冷开首屏耗时与 `thread/readItems` 响应字节数（预期从全量数 MB 降至尾部几十 KB）；
  - 首次发送时的轻量激活耗时（预期无历史回放开销）；
  - 向上滑动翻页流畅度与无跳动。
