# iOS 会话列表实时同步与加速修复设计

日期：2026-11-28

## 1. 背景与问题

用户在 iOS 端远程连接电脑端 app-server 时，观察到会话列表没有自动更新（或需要等待很久才更新）。根因排查确认这是四处链路缺口叠加的结果：

1. **服务端列表变更广播缺失**
   - `thread/rename` 写盘成功但未广播 `Notification::TitleChanged`（目前只有首轮 LLM 自动生成标题时才广播）。
   - `thread/delete`、`thread/fork`、`thread/setPinned`、`thread/reorderPinned`、`workspace/add`、`workspace/remove` 写盘成功但均未广播任何列表变更通知。
   - 桌面端能立刻看到变化，是因为发起端自己在 RPC 返回后主动调用了 `sess.refreshThreads()`；其它在线客户端（尤其是 iOS）完全收不到任何信号，只能停留在旧列表，直到某个不相关的事件（例如某条对话 `turn/completed` 或前后台切换）顺带触发重拉。
2. **客户端收到 `thread/started` 未刷新列表**
   - `thread/start` 会广播 `Delivery::List` 的 `thread/started` 通知，但 `useNotificationRouter` 只把它交给了 `ThreadStore.applyNotification` 写入 `v.info`，未对未知会话触发 `sess.refreshThreads()`。因此桌面端新建会话后，手机端不会立刻出现新会话，必须等到 `thread/status/updated(running)` 或 `turn/completed`。
3. **手机端打开会话列表抽屉时未静默刷新**
   - 移动端会话列表默认收起在抽屉中，点击打开按钮（`setSidebarOpen(true)`）时只展示已有 state，没有顺手触发一次静默 `refreshThreads()` 兜底。
4. **服务端 `collect_pinned` 绕过 `ThreadMetaCache`**
   - 第三阶段为 `thread/listAll` 引入了进程级 `ThreadMetaCache`（按 `(mtime, len)` 跳过未变更文件的读盘与反序列化），但同一次 `thread/listAll` 末尾调用的 `collect_pinned(workspaces)` 仍然直接走 `ThreadStore::new(path).list()` 全盘重读所有 `.meta.json`，导致每次列表刷新都多做一遍全量磁盘扫描，拖慢手机端列表响应。

## 2. 设计目标与非目标

### 目标

- 任意端执行会话列表变更操作（新建、删除、重命名、置顶/取消置顶、置顶重排、分叉、添加/移除工作区），其它在线端（含 iOS 远端订阅客户端）均能自动、近实时更新会话列表。
- 手机端打开会话列表抽屉且当前已连接时，静默刷新一次列表作为兜底，不阻塞 UI、不闪断状态。
- `collect_pinned` 复用 `ThreadMetaCache`，消除 `thread/listAll` 中重复的全盘扫描。
- 保持向后兼容：不破坏既有 RPC 响应形状，不引入破坏性协议变更；老电脑端连新手机端仍可受益于抽屉打开静默刷新。

### 非目标

- 不改动前后台切换 1.5s 探活超时策略（由阶段三 spec 定义，需单独评估网络误判率）。
- 不引入增量 diff 协议替代 `thread/listAll`：当前通知以「轻量就地更新（title/tag）+ 轻量提示重拉（listChanged）」组合，配合 `ThreadMetaCache` 已足够快且无对账漂移风险。

## 3. 协议与架构设计

### 3.1 新增服务端列表层通知：`thread/listChanged`

在 `yi-agent-app-server/src/protocol.rs` 的 `Notification` 中新增变体：

```rust
/// 会话列表结构发生变化（删除、分叉、置顶/重排、工作区增删），提示客户端重拉 `thread/listAll`。
#[serde(rename = "thread/listChanged")]
ListChanged {},
```

- `thread_key(&self)` 返回 `None`。
- `delivery(&self)` 返回 `Delivery::List`（走 `write_notification` 恒推给所有客户端，包含 `Feed::Only(...)` 的远端订阅客户端，且受 load-bearing 背压保护不轻易丢帧）。
- 需同步重新生成 TypeScript 绑定（`desktop/src/lib/generated/Notification.ts` 与 `NotificationEnvelope.ts`，通过 `just bindings` / `cargo test --lib export_bindings`）。

### 3.2 服务端各写路径广播矩阵

| RPC 方法 | 广播通知 | 广播时机 | 说明 |
|---|---|---|---|
| `thread/rename` | `Notification::TitleChanged { thread_id, title }` | 写盘且 `write_response(ok)` 之后 | 复用已有通知，客户端已支持就地更新，零额外 `listAll` |
| `thread/delete` | `Notification::ListChanged {}` | 删除成功且 `write_response(ok)` 之后 | 仅在真正删除成功分支广播；`needs_confirmation` 与错误分支不广播 |
| `thread/fork` | `Notification::ListChanged {}` | fork 成功且 `write_response(ok)` 之后 | 其余端立刻拉出新分叉会话 |
| `thread/setPinned` | `Notification::ListChanged {}` | 置顶修改成功且 `write_response(ok)` 之后 | 置顶区顺序与分组过滤同时刷新 |
| `thread/reorderPinned` | `Notification::ListChanged {}` | 重排全部写盘成功且 `write_response(ok)` 之后 | 同步置顶排序 |
| `workspace/add` | `Notification::ListChanged {}` | 添加成功且 `write_response(ok)` 之后 | 同步新项目组 |
| `workspace/remove` | `Notification::ListChanged {}` | 移除成功且 `write_response(ok)` 之后 | 同步移除项目组 |
| `thread/start` | 已有 `Notification::ThreadStarted` | 已有 | 无需改服务端，由客户端处理未知会话 |

**注意**：所有广播均放在 `write_response` 之后且忽略单次广播错误（`let _ = write_notification(...).await;`），避免影响主请求的应答语义，与 `thread/setTag`、`thread/markRead` 保持一致。

### 3.3 客户端通知路由（`desktop/src/hooks/useNotificationRouter.ts` & `desktop/src/lib/threadStore.ts`）

1. **`thread/listChanged` 处理**：
   - 在 `useNotificationRouter` 中（`ownsThreadView` 检查之后），收到 `n.method === "thread/listChanged"` 时调用 `void sess.refreshThreads(); return;`。
   - 在 `ThreadStore.applyNotification` 顶部护栏中加入 `n.method === "thread/listChanged"` 早返回 `false`，避免无 `thread_id` 帧落入兜底分支。
2. **`thread/started` 处理**：
   - 在 `useNotificationRouter` 中，收到 `n.method === "thread/started"` 且 `n.params.thread_id` 当前不在 `sess.groupsRef.current` 也不在 `sess.pinnedRef.current` 时，调用 `void sess.refreshThreads()`。
   - **重要**：不提前 `return`，继续让 `store.applyNotification(n)` 写入 `v.info` 并重渲染，与 `thread/status/updated(running)` 的处理方式完全一致。
   - 已知会话（例如 `thread/resume` 重新触发的 `thread/started`，或本端已刷入列表的会话）不重复触发 `refreshThreads()`，避免无谓请求。

### 3.4 手机端打开会话列表抽屉静默刷新（`desktop/src/App.tsx`）

- 在移动端点击左上角会话列表按钮（`onClick` 打开抽屉）时：
  - 执行 `sess.setSidebarOpen(true)`。
  - 若当前处于已连接状态（`clientRef.current !== null && status === "connected"`），顺手触发 `void sess.refreshThreads()`。
- `refreshThreads()` 内部已有并发/归属保护（`if (rpc() !== c) return null;`）与静默吞错逻辑，不会把 `listSynced` 打回 `false`，不会闪烁，也不会打断当前对话。

### 3.5 `collect_pinned` 复用 `ThreadMetaCache`（`yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`）

- 将 `collect_pinned` 内部列举目录的方式从 `ThreadStore::new(path).list()` 改为 `crate::rpc::thread::content::meta_cache::global_meta_cache().list_dir(store.root())`。
- 语义与排序（`pin_seq` 降序、`updated_at` 降序、`thread_id` 升序）完全不变，且与 `scan_workspace_metas` 共享同一进程级缓存。
- 当目录已被 `scan_workspace_metas` 刚扫过时，`collect_pinned` 对所有未变更 `.meta.json` 做到 **0 次文件读取与 JSON 解析**。

## 4. 验收标准与测试计划

### Rust 侧（`yi-agent-app-server`）

1. `protocol` 单元测试：`Notification::ListChanged {}` 序列化为 `{"method":"thread/listChanged","params":{}}`，`delivery()` 为 `Delivery::List`，`thread_key()` 为 `None`。
2. 服务端 RPC 测试：
   - `thread/rename` 成功时向订阅客户端广播 `thread/titleChanged`。
   - `thread/delete` 成功时广播 `thread/listChanged`（`needs_confirmation` 不广播）。
   - `thread/fork`、`thread/setPinned`、`thread/reorderPinned`、`workspace/add`、`workspace/remove` 成功时各广播一次 `thread/listChanged`。
3. `collect_pinned` 缓存复用测试：连续两次或紧跟 `scan_workspace_metas` 之后调用 `collect_pinned`，命中 `ThreadMetaCache` 不重复读盘，且结果排序与置顶变更后的失效行为完全正确。
4. TS 绑定一致性校验：`just bindings-check` 通过。

### 前端侧（`desktop`）

1. `useNotificationRouter.test.ts`：
   - 收到 `thread/listChanged` 触发 `sess.refreshThreads()`。
   - 收到未知会话的 `thread/started` 触发 `sess.refreshThreads()`，同时继续交给 `store.applyNotification`。
   - 收到已知会话的 `thread/started` 不重复触发 `sess.refreshThreads()`。
2. `ThreadStore` 单元测试：`applyNotification({ method: "thread/listChanged", params: {} })` 安全返回 `false` 不抛错。
3. `App.test.tsx`：移动端已连接状态下点击「会话列表」打开抽屉时，自动触发一次 `thread/listAll`；离线时不发请求。

### 合并前门禁

- 在 worktree 内跑 `cargo fmt --all`、`just ci`（Rust 侧全门禁）以及 `cd desktop && npm test`。
- 合回 `main` 后再跑一次验证并清理 worktree 与分支。
