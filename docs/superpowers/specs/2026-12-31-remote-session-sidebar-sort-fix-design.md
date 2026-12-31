# 远端服务器会话发言后左侧栏未置顶排序修复设计

## 1. 背景与问题

桌面端在统一多槽位侧栏（本机工作区与已连接的远端 SSH 服务器工作区同时显示在左侧会话栏）下，服务端以 `ThreadMeta::sort_key()`（优先 `last_input_at`，旧数据回落 `updated_at`）降序返回 `thread/listAll`，侧栏按服务端顺序渲染会话。

实际使用中出现明确缺陷：**用户在远端服务器（SSH）的会话里发送消息后，该会话在左侧会话栏中未排序到所属工作区的最前面**。

经源码逐层追踪，问题由四处相互叠加的缺陷导致（在本机低 RTT + 单槽位 + APFS 纳秒 mtime 环境下极难暴露，但在远端 SSH + 多槽位 + Linux 服务器环境下高发）：

1. **前端 `refreshThreads` 并发去重直接吞掉最新刷新（高 RTT 下高发）**
   - `desktop/src/hooks/useSessionState.ts:480-483` 中，若槽位已有在飞的 `thread/listAll`（如新建远端会话后 `newThread` 触发的非阻塞 `void sess.refreshThreads()`、或此前通知触发的刷新），后续 `refreshThreads(slot)` 直接 `return inFlight.promise` 而不记录「需尾随重拉」。
   - 远端 SSH 链路 RTT 明显高于本机，当 `turn/start` 落盘 `last_input_at` 后立即触发刷新时，极易撞上旧的在飞 `thread/listAll`，导致本次刷新被静默吞掉、最终落入 `groupsBySlot[slot]` 的是 `mark_input` 之前的旧顺序。
2. **发送消息与新建会话的列表刷新未绑定目标槽位**
   - `desktop/src/hooks/useComposerActions.ts:972` 在 `await c.request(method, ...)` 成功后调用无参 `void sess.refreshThreads()`；`desktop/src/hooks/useThreadMutations.ts:353` 在 `thread/start` 后同样调用无参 `void sess.refreshThreads()`。
   - 在远端 RPC 飞行期间，若用户切回本机或另一台服务器的会话，`activeSlotRef.current` 已改变，无参刷新会错误地刷新新活动槽位，而真正发生发言的远端槽位未刷新。
3. **非活动槽位的起轮/新建/收尾通知被 `ownsThreadView` 拦截，统一侧栏无法更新远端排序**
   - `desktop/src/hooks/notificationRouter.ts:435-462` 仅在 `ownsThreadView` 之前处理 `thread/listChanged` / `thread/groupsChanged`；而 `thread/status/updated`（`status === "running"`，L630）、`thread/started`（L651）与 `turn/completed`（L816）均位于 `ownsThreadView` 之后且调用无参 `sess.refreshThreads()`。
   - 一旦当前活动槽位不是该远端服务器（如发消息后切回本机，或他端/组长/看板在远端起轮），远端推来的列表刷新信号会被全部丢弃；同时点击远端会话走的 `focusSlot`（`useSlotSwitching.ts:228-262`）也不刷新列表，导致旧顺序长期滞留。
4. **服务端 `ThreadMetaCache` 指纹缺失 `(dev, ino)` 且 `turn/interject` 未广播列表变更**
   - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs:134-142` 仅以 `(mtime, len)` 判断 `.meta.json` 是否变化。`mark_input` 将 `last_input_at` 从一个 13 位毫秒戳更新为另一个 13 位毫秒戳时，文件字节数 `len` 完全不变；在 Linux 服务器粗粒度时钟（如 `CONFIG_HZ=250` 的 4ms 粒度或秒级文件系统）下，短时间内两次写入落在同一 `mtime` 槽内会命中旧缓存，并由 `list_all.rs` 计算出相同 ETag 返回 `unchanged: true`。
   - `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs:236-240` 的 `turn/interject` 在 `mark_input` 后不触发 `thread/status/updated(running)` 也不广播 `thread/listChanged`，他端或后台槽位无法感知插话带来的排序变化。

## 2. 范围与非目标

### 范围
- 服务端 `yi-agent-app-server`：
  - `meta_cache.rs` 在 Unix 平台将 `(dev, ino)` 纳入文件指纹（零额外 syscall）。
  - `rpc/turn.rs` 在 `turn/interject` 成功执行 `mark_input` 后广播 `Notification::ListChanged {}`。
- 前端 `desktop/src/`：
  - `useSessionState.ts`：`refreshThreads` 升级为「每槽位 single-flight + trailing rerun」，并暴露 `groupsBySlotRef`、`pinnedBySlotRef`。
  - `notificationRouter.ts`：在 `ownsThreadView` 之前，按来源 `slot` 对 `thread/status/updated(running)`、`thread/started`（该槽位未知 id）、`turn/completed` 触发 `sess.refreshThreads(slot)`，同时不破坏非活动槽位的视图隔离。
  - `useComposerActions.ts`、`useThreadMutations.ts`、`App.tsx`：发送消息与新建会话在发包前捕获 `targetSlot`，回调刷新显式传入 `targetSlot`。

### 非目标
- **不改左侧栏工作区之间的排序逻辑**：本机工作区与远端工作区的分区位置（本机在上、远端在 `data-remote-workspaces`）保持不变，本次只修复远端工作区内会话未按 `last_input_at` 排序到最前的问题。
- **不改 `ThreadMeta::sort_key()` 口径**：仍以 `last_input_at > 0 ? last_input_at : updated_at` 降序、同键按 `thread_id` 升序。
- **不修改 `focusSlot` 为阻塞刷新**：通过事件驱动与槽位绑定确保侧栏数据始终最新，不增加切槽延迟。
- **不改 ETag 协议格式**：保持 `v1:<16hex>` 与 `ifNoneMatch` 语义不变。

## 3. 核心设计

### 3.1 服务端：Unix `(dev, ino)` 缓存指纹（`meta_cache.rs`）

`ThreadStore` 的所有 `.meta.json` 写入均经 `write_atomic`（`File::create` 新建临时文件 + `replace_file_atomic` 替换目标路径）。在 Unix 上，每次原子替换都会产生新的 inode（或不同 `dev`）。

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs` 中：
- 抽取文件指纹结构 `FileFingerprint`：
  ```rust
  #[derive(Clone, Copy, PartialEq, Eq)]
  struct FileFingerprint {
      modified: SystemTime,
      len: u64,
      #[cfg(unix)]
      dev: u64,
      #[cfg(unix)]
      ino: u64,
  }
  ```
- 由 `entry.metadata()` 直接构造 `Option<FileFingerprint>`（无额外 `stat` syscall；无 `mtime` 时仍返回 `None`，维持 fail-safe 直接读盘且不缓存）。
- `CachedEntry` 改为持有 `fingerprint: FileFingerprint`，`same_fingerprint` 直接比较 `self.fingerprint == other.fingerprint`。
- 结果：即便在秒级或 4ms 粗粒度 `mtime` 的 Linux 文件系统上，只要 `write_atomic` 落盘了新 `.meta.json`（哪怕 `mtime` 与 `len` 完全相同），`ino` 变化也会立即使缓存失效并读出最新的 `last_input_at`。

### 3.2 服务端：`turn/interject` 后广播 `thread/listChanged`（`rpc/turn.rs`）

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs` 的 `"turn/interject"` 分支中：
- `session.store.mark_input(&thread_id)` 返回 `Ok(Some(_))`（记录排序键成功）后，向 `state.hub` 广播 `&Notification::ListChanged {}`（`Delivery::List`，所有订阅端均可见）。
- 仅在 `mark_input` 成功后广播；若 `tx.send(...)` 失败或 `mark_input` 返回 `Err` / `Ok(None)`，不广播。
- 客户端已有对 `thread/listChanged` 的全槽位处理（位于 `ownsThreadView` 之前，且走 per-slot ETag 与 single-flight 去重），广播后无论当前活动槽位是否为该远端服务器，侧栏都会立刻重排。

### 3.3 前端：`refreshThreads` 的 single-flight + trailing rerun（`useSessionState.ts`）

在 `desktop/src/hooks/useSessionState.ts` 中改造 `inFlightRefreshRef` 与 `refreshThreads(slot?: Slot)`：

- 每槽位的在飞条目增加尾随重拉标记与延迟解析能力：
  ```ts
  type InFlightRefreshEntry = {
    client: RpcClient;
    promise: Promise<WorkspaceGroup[] | null>;
    rerunNeeded: boolean;
    followUpPromise: Promise<WorkspaceGroup[] | null> | null;
    resolveFollowUp: ((res: WorkspaceGroup[] | null) => void) | null;
  };
  ```
- 调用 `refreshThreads(slot)` 时：
  1. 定位 `targetSlot = slot ?? resolveActiveSlot()` 与 `c = getClientForSlot(targetSlot)`；若 `!c` 返回 `Promise.resolve(null)`。
  2. 检查 `const inFlight = inFlightRefreshRef.current[targetSlot]`：
     - 若存在且 `inFlight.client === c`：
       - 设置 `inFlight.rerunNeeded = true`。
       - 若 `inFlight.followUpPromise === null`，创建一个 deferred promise 存入 `inFlight.followUpPromise` / `inFlight.resolveFollowUp`。
       - 返回 `inFlight.followUpPromise`（**不**返回可能携带旧排序的 `inFlight.promise`）。
  3. 发起本次 `thread/listAll` 请求；在 `finally` 中：
     - 若 `inFlightRefreshRef.current[targetSlot] === entry`，先删除该槽位条目。
     - 若 `entry.rerunNeeded` 为 `true`：
       - 若 `getClientForSlot(targetSlot) === c`：立即再调用 `refreshThreads(targetSlot)`，并将结果转发给 `entry.resolveFollowUp?.(next)`。
       - 否则（连接已切换或断开）：调用 `entry.resolveFollowUp?.(null)`，避免挂起。
- 性质保证：
  - 同一槽位最多 1 个在飞请求 + 1 次合并后的尾随重拉，不会产生请求风暴；
  - 任何在旧 `thread/listAll` 发出之后发生的 `mark_input` 或通知触发的 `refreshThreads`，**必然**触发一次在其之后发出的新 `thread/listAll`，绝不会再被旧请求吞掉。
- 同时在 `useSessionState` 的返回对象中暴露 `groupsBySlotRef` 与 `pinnedBySlotRef`（只读 ref），供 `notificationRouter.ts` 判断非活动槽位的 `thread/started` 是否为未知会话。

### 3.4 前端：非活动槽位列表刷新前移（`notificationRouter.ts`）

在 `desktop/src/hooks/notificationRouter.ts` 中，紧接 `thread/listChanged` / `thread/groupsChanged` 之后、`if (!ownsThreadView(slot, activeSlotRef.current, n.method)) return;` **之前**，增加按来源 `slot` 触发的列表刷新判断（**不提前 return**）：

1. `n.method === "thread/status/updated" && n.params.status === "running"`：
   - 调用 `void sess.refreshThreads(slot);`。
2. `n.method === "thread/started"`：
   - 检查该 `slot` 自己的 `groupsBySlotRef.current[slot]` 与 `pinnedBySlotRef.current[slot]`（兼容旧单测未注入 `groupsBySlotRef` 时回退 `groupsRef`/`pinnedRef`）：若两者均不含 `n.params.thread_id`，调用 `void sess.refreshThreads(slot);`。
3. `n.method === "turn/completed"`：
   - 调用 `void sess.refreshThreads(slot);`。

随后照常执行 `if (!ownsThreadView(slot, activeSlotRef.current, n.method)) return;`：
- **非活动槽位**：只刷新自己的 `groupsBySlot[slot]`（`refreshThreads` 内部已有 `if (targetSlot === resolveActiveSlot())` 守卫，不 seed 当前 `store`、不改 `runningSubagents`、不写本地列表缓存），随后在 `ownsThreadView` 处返回，严格满足多槽位视图隔离（不把 A 槽位的 `turn/*` 写入 B 槽位视图）。
- **活动槽位**：照常继续向下执行 `store.applyNotification`、预览台广播、持久化等既有逻辑；并删除 `ownsThreadView` 之后原 L630-640、L651-661、L816 三处重复的无参 `sess.refreshThreads()` 调用。

### 3.5 前端：发送与新建会话显式绑定 `targetSlot`（`useComposerActions.ts` / `useThreadMutations.ts` / `App.tsx`）

1. `desktop/src/hooks/useComposerActions.ts`：
   - `Deps` 中将 `sess` 类型更新为 `{ refreshThreads: (slot?: Slot) => Promise<unknown> }`，并新增可选字段 `activeSlotRef?: { current: Slot }`。
   - `sendInner` 在发包前捕获 `const targetSlot = activeSlotRef?.current;` 并传给 `runSendAttempts`。
   - `runSendAttempts` 在 `await c.request(method, withAnchor(method))` 成功后调用 `void sess.refreshThreads(targetSlot)`。
   - `/fork` 命令在 `await c.request("thread/fork", ...)` 前同样捕获 `targetSlot` 并传入 `await sess.refreshThreads(targetSlot)`。
2. `desktop/src/App.tsx`：
   - 向 `useComposerActions(...)` 传入 `activeSlotRef: connectionContext.activeSlotRef`。
3. `desktop/src/hooks/useThreadMutations.ts`：
   - `newThread` 在 `await c.request("thread/start", ...)` 前捕获 `const targetSlot = activeSlotRef.current;`，成功后调用 `void sess.refreshThreads(targetSlot)`。

## 4. 边界条件与行为矩阵

| 场景 | 预期行为 |
|---|---|
| 远端会话发消息时，同槽位正有旧 `thread/listAll` 在飞（如新建远端草稿紧接发首条消息） | 旧请求返回后自动发起尾随 `thread/listAll`，拉回 `mark_input` 后的最新顺序，该会话排到工作区第一位 |
| 远端会话发消息后，在 RTT 返回前用户切回本机或另一台服务器 | `runSendAttempts` 仍按捕获的 `targetSlot` 刷新远端槽位；远端 `thread/status/updated(running)` / `turn/completed` 也在 `ownsThreadView` 前按 `slot` 刷新远端列表，左侧栏远端工作区立即重排且不污染本机视图 |
| 他端（手机/另一桌面）或远端组长向正在运行的远端会话发送 `turn/interject` | 服务端 `mark_input` 后广播 `thread/listChanged`，前端收到后按 `slot` 刷新远端列表并置顶 |
| Linux 服务器上两次 `.meta.json` 写入落在同一 `mtime` 槽且文件字节数 `len` 相同 | Unix `(dev, ino)` 指纹因 `write_atomic` 产生新 inode 而失效，`meta_cache` 重读磁盘最新 `last_input_at`，ETag 变化并返回新顺序 |
| 远端槽位在尾随重拉前断开连接或重连换了 `RpcClient` | `getClientForSlot(targetSlot) !== c` 拦住尾随重拉并 resolve `null`，不发无效请求、不泄漏挂起的 Promise |
| 本机单槽位既有流程 | 行为与性能完全保持一致，无重复刷新 |

## 5. 验证策略

- **Rust 单元测试（`yi-agent-rs/`）**：
  - `just test-crate yi-agent-app-server`：
    - `meta_cache` 单测：将同一路径的 `.meta.json` 通过原子替换更新 `last_input_at`（保持文件字节数相同且手动将新文件 `mtime` 设为与旧文件完全一致），验证 `list_dir` 命中新 inode 失效并读出更新后的排序。
    - `turn/interject` 集成/单测：验证插话成功后除 RPC 响应外还会收到 `thread/listChanged` 通知。
- **前端单元测试与类型检查（`desktop/`）**：
  - `npm test -- src/hooks/useSessionState.test.tsx src/hooks/notificationRouter.test.ts src/hooks/useComposerActions.test.tsx src/hooks/useThreadMutations.test.tsx`
  - `npx tsc --noEmit`
  - 重点覆盖：
    1. `useSessionState`：在飞 `thread/listAll` 期间再次调用 `refreshThreads(slot)` 会触发一次尾随 `thread/listAll` 且第二次调用的 Promise 拿到尾随结果；客户端切换/断开时尾随 Promise 安全 resolve `null`。
    2. `notificationRouter`：非活动远端槽位收到 `thread/status/updated(running)`、`thread/started`（未知 id）、`turn/completed` 时调用 `sess.refreshThreads(remoteSlot)` 且不写入 `store`；活动槽位只触发一次刷新（无重复调用）。
    3. `useComposerActions` & `useThreadMutations`：发包/建会话期间 `activeSlotRef.current` 切走后，`sess.refreshThreads` 仍以发包前的 `targetSlot` 被调用。
- **CI 门禁**：
  - 分支提交前在 `yi-agent-rs/` 跑 `cargo fmt --all && just ci-fast`，合入前跑 `just ci`。
