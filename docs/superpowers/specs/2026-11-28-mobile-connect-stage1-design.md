# 手机端连接与加载优化（第一阶段）设计文档

- **日期**: 2026-11-28
- **状态**: 待审阅
- **范围**: `desktop/src/` 前端连接握手编排、同步缓存元数据索引、轻量耗时打点（零后端 RPC 协议变更）

## 1. 背景与问题

手机端经公网 WSS 中继打开 App 时，用户体感「连接慢、加载慢」。代码链路排查定位到三个无需改协议即可直接解决的一阶瓶颈：

1. **握手链过度串行**：`useHandshakeRecovery` 在 `initialize` 之后串行依次等待 `build/info`、`flags/list`、`ui/settings/read`、`onboarding/status`、`workspace/list`、`thread/listAll`、`selectThread`，共 7~8 次串行 RTT，全部完成后才 `setStatus("connected")`。经公网中继时每次串行叠加一次完整 RTT。
2. **连接态与内容加载耦合**：即使底层传输与 `initialize` 早已完成，状态栏仍长时间停留在「正在连接…」，直到列表和当前会话加载完成。
3. **冷启动 `resumeHints` 抢跑**：`App.tsx` 在挂载 `useEffect` 里异步遍历 IndexedDB 填充 `cacheMetaRef`，与首次 `initialize` 并行竞争。只要建连稍快，`buildResumeHints()` 就会返回空数组，服务端返回空 `syncPlan`，客户端退化为全量 `thread/resume`，缓存快路径（`none` + 静默 `readItems` 补尾）失效。

## 2. 目标与非目标

### 目标
- 将启动握手的串行 RTT 从 7~8 轮压减为 **2 轮**（`initialize` → 并发元数据拉取）。
- `initialize` 成功后立即宣告连接就绪并将状态栏切为「已连接」，不等待列表与当前会话加载。
- 消除冷启动 `resumeHints` 抢跑，确保首次 `initialize` 同步携带完整缓存元数据清单。
- 在不引入任何 UI 改动的前提下，增加结构化控制台耗时打点，为第二、三阶段优化提供真机实测依据。
- 保持 100% 向后兼容：不改任何后端 RPC 协议，桌面本地端与旧版电脑端行为零破坏。

### 非目标（留待第二、三阶段）
- 不改动 `thread/resume` / `thread/readItems` 的分页或尾部优先协议（第二阶段）。
- 不改动 `MAX_ENTRY_BYTES` 裁剪后的全量补齐策略（第二阶段）。
- 不改动前台切回（`onForegroundWake`）的探活与复用逻辑（第三阶段）。
- 不改动电脑端 `initialize` 对账读盘实现（第三阶段）。

## 3. 架构与详细设计

### 3.1 握手三阶段编排与连接态解耦

改造 `desktop/src/hooks/useHandshakeRecovery.ts` 的执行结构，将一次握手拆为三个清晰阶段：

#### 阶段 1：串行门槛（仅 `initialize`）
1. 在第一个 `await` 之前调用 `onTraceHandshakeStart(client)` 获取本轮 `epoch`。
2. 调用 `client.request("initialize", isRemoteClient() ? { resumeHints: buildResumeHints() } : {})`。
3. 收到响应后，先检查连接是否仍有效（`isCurrentClient(client)`，防止旧连接迟到响应污染新状态）：
   - 解析 `syncPlan` 并写入 `syncPlanRef.current`。
   - 解析旁支能力并绑定 `sideStore`，异步 `sideExits.flush(sideBinding)`。
   - **立即宣告连接就绪**：
     - `resetAttempt()`（清零退避计数）
     - `onTraceHandshakeReady(client, epoch)`（保持「在 `setStatus("connected")` 之前」的顺序契约）
     - `setStatus("connected")`
     - 清除各会话过期的连接错误红条，复位 `prefs.repairDismissedRef.current = false`。

#### 阶段 2：并发元数据拉取（全部同一拍发出）
`initialize` 完成后，使用 `Promise.all` 并发发出 6 个互不依赖的只读请求，各自独立处理结果与降级：

| 请求 | 目标客户端 | 失败策略 | 落地前失效保护 |
| --- | --- | --- | --- |
| `build/info` | `globalReader` | fail-closed → `"release"` | 检查 `isCurrentClient(client)` |
| `flags/list` | `globalReader` | fail-closed → `leadOn=false, kanbanOn=false` | 检查 `isCurrentClient(client)` |
| `ui/settings/read` | `client` | 记录错误但不打断列表加载（保持默认/缓存值） | 检查 `isCurrentClient(client)` |
| `onboarding/status` | `client` | 降级为 `{ needed: false, reasons: [] }` | 检查 `isCurrentClient(client)` |
| `workspace/list` | `sess.refreshWorkspaces()` | 内部吞错，保留空/旧值 | `refreshWorkspaces` 自身校验 `rpc()` |
| `thread/listAll` | `client` | **唯一关键依赖**：失败则上报错误并 `scheduleReconnect()` | 检查 `isCurrentClient(client)` |

关键细节：
- `thread/listAll` **不需要**等待其它 5 个辅助请求全部完成才开始 `selectThread`：只要 `thread/listAll` 自身返回（且连接未失效），立即更新 `groups`/`pinned`、写列表缓存、标记 `listSynced = true`、触发 `connectRemoteTargets(client)`（不 await）与 `selectThread(...)`（不阻塞其它并发请求）。
- 组长补建（`thread/lead`）依赖 `leadOn`（来自 `flags/list`）与 `list.groups`（来自 `thread/listAll`），因此放在 `flags/list` 与 `thread/listAll` 两者都完成后异步执行（同样不 await）。

#### 阶段 3：列表未就绪期间的安全护栏（`listSynced`）
由于 `status` 在 `initialize` 后即变为 `"connected"`（`offline` 变为 `false`），在 `initialize` 完成到 `thread/listAll` 完成的短暂窗口内，需要一个显式的布尔状态 `listSynced`（按连接生命周期维护：新建连接或断开时置 `false`，当前连接的 `thread/listAll` 成功后置 `true`）：

- **侧栏状态徽标陈旧标注**：`statusStale={offline || !listSynced}`。缓存列表在服务端最新列表到达前仍标注为可能陈旧。
- **手机端未读红点隐藏**：`hideUnread = isMobile && (offline || !listSynced)`。避免列表未刷新前闪现过期未读点。
- **发送拦截**：在 `send()` 中，若 `isRemoteClient() && !listSynced`，拦截发送并提示「正在同步，请稍候」，保留草稿。避免用户在 `syncPlan` 裁决和 `selectThread` 启动前的短暂间隙对着过期缓存发出消息。
- **状态栏**：仅由 `status` 驱动，因此在 `initialize` 成功后立即显示「已连接」。

### 3.2 同步缓存元数据索引（消除 `resumeHints` 抢跑）

新增纯逻辑模块 `desktop/src/lib/contentMetaIndex.ts`，在 `localStorage` 维护一份轻量的内容缓存元数据镜像。

#### 存储契约
- **键名**：
  - 手机/远端客户端：`yi-agent.contentMetaIndex`
  - 桌面本地客户端：`yi-agent.desktop.contentMetaIndex`
- **数据结构（v1）**：
  ```ts
  export interface ContentMetaItem {
    threadId: string;
    savedAt: number;
    lastServerItemId: string | null;
    trimmed: boolean;
    contentEpoch: number | null;
  }

  export interface ContentMetaIndex {
    version: 1;
    entries: ContentMetaItem[]; // 按 savedAt 降序，上限 20 条
  }
  ```
- **体积估算**：最多 20 条记录，每条约 120B，整体约 2.4KB，同步读写耗时 < 0.5ms。
- **容错**：`parseContentMetaIndex` 严格校验结构，任何损坏/私密模式异常均静默降级为空数组，绝不抛错、绝不阻塞启动。

#### 生命周期同步点
1. **冷启动首帧（同步）**：`App.tsx` 初始化 `cacheMetaRef` 时，直接调用 `readContentMetaIndex(localStorage, key)` 同步填充。首次 `initialize` 调用 `buildResumeHints()` 时即拥有完整元数据，彻底消除与 IndexedDB 异步读取的抢跑。
2. **后台校验与首次升级迁移（异步）**：现有挂载 `useEffect` 遍历 IndexedDB 后，仍将结果合入 `cacheMetaRef` 并回写 `writeContentMetaIndex`（兼容升级后尚未写过同步索引的存量用户，且能修复索引与 IDB 的偶发漂移）。
3. **写盘同步**：`flushContent` 在 `persistContent` 返回 `written` 时更新对应条目并移除 `evicted` 条目，返回 `deleted` 时移除对应条目，随即写回同步索引。
4. **删除同步**：`deleteCachedContent` 与 `action === "drop"` 删除条目时同步更新索引。
5. **换绑与清理同步**：`cacheScope.ts` 的 `syncCacheScope`、`resetCacheScope` 在清理 `THREAD_LIST_CACHE_KEY` 与 `SELECTED_THREAD_KEY` 时一并清理 `CONTENT_META_INDEX_KEY`。

### 3.3 轻量耗时打点

新增纯工具模块 `desktop/src/lib/handshakePerf.ts`，记录一次握手的分段耗时：

```ts
export interface HandshakePerfSummary {
  remote: boolean;
  hintsCount: number;
  initMs: number;
  listMs: number;
  metaMs: number;
  slowestMeta: { name: string; ms: number } | null;
  selectMs: number | null;
  selectPath: "cache_none" | "running_read" | "full_resume" | "warm" | "empty" | "unknown";
  totalMs: number;
  ok: boolean;
}
```

- 使用 `performance.now()`（缺失时回落 `Date.now()`）计时，所有数值四舍五入为整数毫秒。
- 仅在本次握手收敛（全部并发元数据与首屏 `selectThread` 结算，或握手失败）后输出一行：`console.info("[perf:handshake]", JSON.stringify(summary))`。
- 若中途被新一轮连接取代，静默丢弃不输出，避免日志混淆。
- 零 UI 改动、零网络上报。

## 4. 错误处理与边界情况

1. **快速重连 / 前台连续唤醒**：每次 `handshake(client)` 在每个 `await` 之后检查 `isCurrentClient(client)`（对比 `registryRef.current` 或 `clientRef.current`）。过期连接的回包直接丢弃，不更新 `groups`、`settings`、`status`、`listSynced`。
2. **`initialize` 成功但 `thread/listAll` 失败**：状态栏短暂显示「已连接」后，因列表失败进入 `catch` 分支，置 `listSynced = false`、上报错误并 `scheduleReconnect()`。与原有「列表拉不到即重试」策略一致。
3. **`ui/settings/read` 失败**：不影响 `thread/listAll` 和 `selectThread` 的展示，用户仍可阅读会话；主题/字号保留本地缓存或默认值。
4. **旧版服务端兼容**：不新增任何 RPC 方法名或必选参数；`flags/list`、`build/info`、`onboarding/status` 缺失时沿用原有 fail-closed 降级。
5. **桌面本地端**：同样获得握手并发化收益；`listSynced` 的发送拦截仅针对 `isRemoteClient()`（桌面端保持既有 `status !== "connected"` + `pendingResumes` 行为）。

## 5. 测试计划

1. **`desktop/src/lib/contentMetaIndex.test.ts`**：
   - 读写往返、按 `savedAt` 降序截断 20 条、损坏 JSON / 非法字段 / 存储抛错安全降级。
   - 更新、删除、批量淘汰（`evicted`）保持一致性。
2. **`desktop/src/lib/cacheScope.test.ts`**：
   - 换绑服务端（`syncCacheScope` / `resetCacheScope`）时一并清除 `CONTENT_META_INDEX_KEY`。
3. **`desktop/src/lib/handshakePerf.test.ts`**：
   - 各阶段耗时计算、`slowestMeta` 归因、失败路径输出格式。
4. **`desktop/src/hooks/useHandshakeRecovery.test.ts`**：
   - `initialize` 成功后、在 `thread/listAll` 与 `ui/settings/read` 尚未回包前即触发 `onTraceHandshakeReady` 与 `setStatus("connected")`。
   - `initialize` 完成后，第二轮 6 个元数据请求在同一拍并发发出（不等前一个回包）。
   - 单个辅助接口（`flags/list` / `build/info` / `ui/settings/read`）失败不阻断 `thread/listAll` 与 `selectThread`。
   - 旧连接迟到的并发回包被丢弃，不覆盖新连接状态。
5. **`desktop/src/App.test.tsx`**：
   - 同步索引预置时，冷启动首次 `initialize` 立即携带非空 `resumeHints`（不等待 IndexedDB 异步遍历）。
   - `thread/listAll` 未返回前：状态栏已切「已连接」，缓存列表徽标仍为 `data-stale="true"`，且发送被拦截保留草稿。
   - 既有测试全量回归通过。
