# 手机端连接与加载优化第三阶段：前台切回探活 + 电脑端对账轻量化 + 会话列表缓存

**状态：** 设计待审阅
**日期：** 2026-11-28
**前置阶段：**
- 第一阶段：`docs/superpowers/specs/2026-11-28-mobile-connect-stage1-design.md`（握手并发化、连接态与加载解耦、元数据同步索引，已合入 `main`）
- 第二阶段：`docs/superpowers/specs/2026-11-28-mobile-connect-stage2-design.md`（按屏只读历史、裁剪缓存复用、懒激活运行环境，已在看板排队）

## 1. 背景与目标

前两个阶段分别解决了首次连接握手串行与长会话全量回放的问题。第三阶段收口剩余两类高频卡顿：

1. **手机前台切回一律销毁重连**：`connectionLifecycle.ts` 的 `onForegroundWake` 在 `visibilityState === "visible"` 时，无论连接是否仍然健康，一律调用 `reconnectNow()` / `reconnectSlot()` 销毁所有现有 `RpcClient` 并重走完整握手。用户只是短暂切去微信/锁屏几秒回来，就要再等一轮建连与握手、界面状态闪烁。
2. **电脑端 `initialize` 对账与 `thread/listAll` 磁盘开销过大**：
   - `initialize` 在事件主循环里同步处理最多 20 条 `resumeHints`，对每条都先调用 `store.load(id)`（完整读取并反序列化整份 `.jsonl` 聊天日志）再调用 `store.contains_item_id(id, anchor)`（把同一份 `.jsonl` **再读一遍并完整反序列化**）。20 个长会话等于在主循环上做 40 次全量日志解析，同时阻塞其它请求。
   - `thread/listAll` 每次调用都全量遍历所有工作区目录下的 `.meta.json` 文件并逐个打开反序列化，多项目多会话时每次握手/前台刷新都要重复做大量文件读取。

### 第三阶段目标

- **前台切回秒恢复**：先发一次 1.5s 超时的轻量 `ping` 探活；连接仍健康则不销毁、不重连，仅静默刷新列表和当前会话尾部；探活失败或超时才按原逻辑重建连接。兼容老电脑端（收到 `-32601 method not found` 同样证明连接活着）。
- **电脑端 `initialize` 对账零冗余读盘且不阻塞主循环**：先只读 `.meta.json` 比对 `content_epoch`；版本号一致时优先用 `meta.last_item_id` 快路径命中，未命中时再流式轻量扫描 `.jsonl` 仅提取 item id（不反序列化大正文）；整段对账移出主循环（`spawn_blocking`）。
- **电脑端 `thread/listAll` 按文件 mtime + size 增量缓存**：未变更的 `.meta.json` 直接复用内存缓存，仅重读新增或修改过的文件；零脏缓存风险，无需维护分散的失效钩子。

### 非目标

- 不改动中继协议或 WebSocket 底层传输层。
- 不改变 `onForegroundWake` 在真断连（半开连接、超时、连接错误）时的兜底重连语义。
- 不改变 `thread/listAll` 的返回格式与排序/分组规则。

---

## 2. 后端设计（`yi-agent-app-server`）

### 2.1 新增轻量探活 RPC `"ping"`

**文件：** `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`

- 在 `match method.as_str()` 中（`initialize` 同级）新增分支 `"ping"`：
  - 零磁盘 IO、零锁竞争、不依赖 `threads` 或 `workspaces`。
  - 直接回复 `ok_response(id, json!({ "ok": true }))`。
- 位于 `!client_initialized` 门控之后：若连接在服务端已被重置为未初始化，客户端收到 `-32010 not_initialized` 会触发重连/重新握手，符合预期。

---

### 2.2 `initialize` 的 `resumeHints` 对账轻量化与异步化

**文件：**
- `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`

#### 2.2.1 `ThreadStore::contains_item_id` 轻量化

现状 `contains_item_id` 调用 `self.read_log(id)`，把整份 `.jsonl` 的所有 `Item`、`Message`、`TurnUsage` 全量反序列化进内存 `Vec`，只为找一个字符串 id。

改造为两级快路径：

1. **快路径（零日志读盘）**：若调用方已读出 `meta` 且 `meta.last_item_id.as_deref() == Some(anchor)`，直接判定 `anchor_present = true`（因为 `last_item_id` 由正常回合落盘写入，命中即说明锚点就是最新落盘项，无需开 `.jsonl`）。
2. **慢路径（轻量流式扫描，按行只解析 item id）**：
   - 使用 `BufReader::new(File::open(log_path))` 逐行读取 `.jsonl`。
   - 定义极轻量的反序列化投影结构：
     ```rust
     #[derive(serde::Deserialize)]
     struct IdOnlyItem {
         id: Option<String>,
     }

     #[derive(serde::Deserialize)]
     #[serde(tag = "type", rename_all = "snake_case")]
     enum IdOnlyTurnLine {
         Turn {
             #[serde(default)]
             items: Vec<IdOnlyItem>,
         },
     }
     ```
   - 先做子串快筛（`if !line.contains(anchor) { continue; }`）：不包含目标 `anchor` 字符串的行直接跳过，连 JSON 解析都省掉。
   - 仅对包含 `anchor` 子串的行用 `serde_json::from_str::<IdOnlyTurnLine>(line)` 精确校验 `items.iter().any(|i| i.id.as_deref() == Some(anchor))`，避免消息正文里偶然出现同串造成误判。
   - 一旦命中立即返回 `Ok(true)`（早退）；扫描结束仍未命中时，再检查 `.partial.json`（若存在且未提交）里的 items 是否包含 `anchor`。
   - 语义与旧实现完全等价，但内存占用与 CPU 开销降低 1~2 个数量级。

#### 2.2.2 `initialize` 对账改为只读 meta + `spawn_blocking`

在 `transport/mod.rs` 的 `"initialize"` 分支中：

1. 当 `hints.is_empty()` 时，保持零开销同步返回（桌面端与无缓存客户端零额外任务开销）。
2. 当 `!hints.is_empty()` 时：
   - 先在主循环快照每个 hint 对应的 `store`（通过 `store_lookup` 拿到 `ThreadStore` 或其 `root: PathBuf`），以及构造响应所需的轻量字段。
   - 将整个 `plan_sync` 评估放入 `tokio::task::spawn_blocking`（与 `thread/listAll` 一致），主循环不再被 20 次磁盘 IO 卡住。
   - 对单条 hint 的评估顺序改为：
     1. 只调用 `store.read_meta(id)`（只读几百字节的 `.meta.json`，不再调用 `store.load(id)`）。
     2. 若 `meta` 为 `None`：再检查 `log_path.exists()` 兜底兼容无 meta 的极老会话（存在则按 `epoch = 0` 处理，不存在才返回 `None` 触发 `drop`）。
     3. 比对 `meta.content_epoch` 与 `hint.content_epoch`：若已不一致，`plan_sync` 会直接判 `Full`，**根本不需要检查锚点、无需打开 `.jsonl`**。
     4. 仅当 `content_epoch` 一致且 `hint.last_item_id` 为 `Some(anchor)` 时：
        - 若 `meta.last_item_id.as_deref() == Some(anchor)` → 直接 `anchor_present = true`（零 `.jsonl` 读取）；
        - 否则调用轻量化后的 `store.contains_item_id(id, anchor)`。

> 注：`plan_sync` 纯函数目前要求闭包先算好 `(server_epoch, anchor_present)`。为了让「epoch 不一致时跳过锚点读盘」自然落地，将 `plan_sync` 签名微调为或新增 `plan_sync_lazy`（传入 `meta_lookup` 与 `anchor_lookup` 两个闭包，仅在 epoch 匹配时才调用 `anchor_lookup`），同时保留原有测试覆盖。

---

### 2.3 `thread/listAll` 按文件 `mtime + len` 增量缓存

**文件：**
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`（或抽一个独立小模块 `meta_cache.rs`）

#### 缓存设计

```rust
struct CachedMetaEntry {
    modified: Option<SystemTime>,
    len: u64,
    meta: ThreadMeta,
}

/// 进程级按 `<threads_dir>` 索引的 meta 缓存：`dir_path -> (file_name -> CachedMetaEntry)`。
pub(crate) struct ThreadMetaCache {
    dirs: Mutex<HashMap<PathBuf, HashMap<String, CachedMetaEntry>>>,
}
```

#### 工作流程（`list_cached(&self, threads_dir: &Path) -> io::Result<Vec<ThreadMeta>>`）

1. `std::fs::read_dir(threads_dir)` 列出目录项，过滤 `.meta.json`。
2. 对每个文件取 `entry.metadata()` 的 `(modified().ok(), len())`：
   - 查该目录缓存：若 `file_name` 存在且 `modified.is_some()` 且 `(modified, len)` 完全相等 → **直接 clone 缓存里的 `ThreadMeta`，零文件打开、零 JSON 解析**。
   - 否则读取文件并 `serde_json::from_str::<ThreadMeta>`，成功则更新缓存条目（损坏文件照旧记 stderr 并跳过，且从缓存移除）。
3. 清理已从目录删除的文件条目（本轮 `read_dir` 未出现的 `file_name` 从该目录缓存移除）。
4. 排序规则与 `ThreadStore::list()` 完全一致：`b.updated_at.cmp(&a.updated_at).then_with(|| a.thread_id.cmp(&b.thread_id))`。
5. 若目录 `NotFound`：清理该目录在缓存中的条目并返回空 `Vec`。

#### 正确性保证

- `ThreadStore` 所有写 meta 操作都通过 `tempfile + rename` 原子替换，每次写入必然更新文件 `mtime`（且几乎总是变化 `len`）。
- 若极端文件系统无法提供 `mtime`（`modified == None`），缓存不命中，自动回退直接读盘，保证 fail-safe。
- 无需在 `rename` / `delete` / `mark_read` / `set_tag` / `touch` 等十几处写路径手动清缓存，零漏清风险。
- 当 `seed_lead` 为某空目录新创建了组长 meta 后，下一次 `list_cached` 会因新文件不在缓存里自动读取并缓存。

---

## 3. 前端设计（`desktop/src/`）

### 3.1 前台切回探活与按需重连（`connectionLifecycle.ts` & `App.tsx`）

**文件：**
- `desktop/src/hooks/connectionLifecycle.ts`
- `desktop/src/App.tsx`

#### 探活策略（`probeClientAlive`）

```ts
export const FOREGROUND_PROBE_TIMEOUT_MS = 1500;
```

当 `onForegroundWake()` 在 `document.visibilityState === "visible"` 触发时：

1. **防重入**：若当前槽位已有在途探活（`probingSlots.has(slot)`），忽略重复触发，避免用户快速连切前后台并发发出多次探活/重连。
2. **按槽位独立探活**：遍历 `registryRef.current.keys()`（无槽位时直接走 `reconnectNow()`）：
   - 取出该槽位当前 `client`。若 `client` 不存在，直接重连该槽位。
   - 向该 `client` 发送 `client.request("ping", {})`，与 `FOREGROUND_PROBE_TIMEOUT_MS`（1500ms）做 `Promise.race`：
     - **判定存活**：
       1. 请求正常 resolve；**或者**
       2. 请求 reject 且错误码为 `-32601`（`method not found`，说明是老版电脑端，但这条连接本身畅通无阻且已完成初始化）。
     - **判定失效（需要重连）**：
       1. 超时（1500ms 未回包 — 典型 iOS 后台半开连接）；
       2. 连接级错误 / 传输已关闭 / `-32010`（未初始化）等其它错误。
   - 校验探活期间 `disposed()` 未置位且该槽位 `client` 未被其它路径替换。
3. **存活后的静默刷新（仅活动槽位）**：
   - **不销毁连接、不重置 `status`、不闪烁 UI、不重走 `initialize`**。
   - 对当前活动槽位调用注入的 `onSlotAlive(slot, client)` 回调（由 `App.tsx` 提供）：
     - 静默刷新一次 `thread/listAll`（更新侧栏列表、未读蓝点、运行态）；
     - 若当前正停留在某个会话且该会话未在同步中，静默发一次 `thread/readItems({ threadId, afterItemId })` 补齐切后台期间可能错过的尾部消息（不打断在途回合，不挂阻塞式加载态）。
     - 静默刷新失败不打断用户当前阅读，仅在连接报错时由既有断连路径接管。
4. **失效后的兜底重连**：
   - 立即按现有逻辑走 `reconnectNow()`（单槽位）或 `reconnectSlot(slot)`（多槽位），保持与现有一致的即时恢复能力。
5. **桌面端行为**：
   - 本地 stdio 进程不会因窗口切换被系统静默掐断，探活毫秒级返回存活，省掉每次切窗口都重建 stdio 连接与重握手的抖动（或仅对远端启用静默刷新，本地同样受益于免重建）。

---

## 4. 风险与边界处理

1. **老版电脑端兼容**：
   - 手机发 `"ping"` 收到 `-32601` → 明确视为连接存活，不重连，老电脑端也能享受切回前台零断连。
2. **后台期间电脑端重启或中继重建**：
   - 中继或电脑端重启后，旧 WebSocket 收到 close 或 `ping` 返回 `-32010`（`not_initialized`）或超时 → 探活判失效 → 立即走完整 `reconnectNow()` / `reconnectSlot()`。
3. **同一秒内多次修改同一 `.meta.json` 且文件长度恰好相同**：
   - macOS APFS 与现代 Linux ext4/btrfs 的 `mtime` 均为纳秒级精度；在几乎所有场景下 `modified` 都会变化。缓存键同时比对 `(modified, len)` 进一步降低碰撞概率。
4. **`contains_item_id` 遇到损坏 JSON 行或老日志格式**：
   - 轻量解析器对单行解析失败静默跳过（与旧 `read_log` 行为一致）；若存在未提交的 `.partial.json`，也按旧逻辑一并检查，确保崩溃恢复后的锚点不被误判缺失。

---

## 5. 验证与测试策略

### 5.1 后端测试（`yi-agent-app-server`）

- **`"ping"` RPC 测试**：
  - 未 `initialize` 时调用 `"ping"` 返回 `-32010`；
  - `initialize` 后调用 `"ping"` 返回 `{ "ok": true }`。
- **`contains_item_id` 与 `initialize` 对账测试**：
  - 锚点在 `.jsonl` 头部/中部/尾部时正确命中；不存在时返回 `false`；
  - 消息文本里恰好包含另一个 item 的 id 字符串（但不是真实 item id）时**不误判**为命中；
  - 未提交的 `.partial.json` 中的 item id 仍可命中；
  - `initialize` 带 `resumeHints`：`epoch` 一致且 `meta.last_item_id` 匹配时判 `none`；`epoch` 不一致时判 `full`；会话已删判 `drop`；回归现有全部 `syncPlan` 测试。
- **`ThreadMetaCache` 单测**：
  - 首次读取落缓存、二次读取在文件未改时直接命中缓存（用计数或行为验证）；
  - 修改文件后（`mtime` / `len` 变化）返回新内容；
  - 删除文件后缓存条目自动清理；
  - 目录不存在时返回空且不报错。

### 5.2 前端测试（`desktop/`，vitest）

- **`connectionLifecycle.test.ts`**：
  - `onForegroundWake` 探活 `"ping"` 成功 → **不调用** `connect` / `reconnectNow`，触发 `onSlotAlive`；
  - 老服务端返回 `-32601`（method not found）→ 同样判存活，不重连，触发 `onSlotAlive`；
  - 探活超时（1500ms）→ 触发重连；
  - 探活返回连接错误或 `-32010` → 触发重连；
  - 探活在途时重复触发 `visibilitychange` → 防重入，不并发发两次探活；
  - 多槽位时一个活、一个死 → 只重连死的那个槽位，活的保持不动。
- **`App.test.tsx`**：
  - 远端切回前台探活成功 → 不重建 client，触发一次静默 `thread/listAll` 和当前会话尾部 `thread/readItems({ afterItemId })`。
