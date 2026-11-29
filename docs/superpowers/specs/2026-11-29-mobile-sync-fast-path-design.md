# 手机端同步快路径：WS 帧压缩 + 大 toolCall 按需截断 + 首屏 readItems 并行

**状态：** 设计待审阅
**日期：** 2026-11-29
**前置工作：**
- `docs/superpowers/specs/2026-11-28-mobile-connect-stage1-design.md`（握手并发化）
- `docs/superpowers/specs/2026-11-28-mobile-connect-stage2-design.md`（按屏只读尾部）
- `docs/superpowers/specs/2026-11-28-mobile-connect-stage3-design.md`（前台探活 + listAll 缓存）
- `docs/superpowers/specs/2026-11-29-im-sqlite-thread-storage-design.md`（SQLite 分页存储 + 手机首屏 10 条）

## 1. 背景与实测瓶颈

2026-11-29 真机链路（`wss://relay.yi-agent.top` → 本机 `yi-agent app-server`）实测数据：

- 本地 SQLite 读尾部 10 条仅 **0.43 ms**，本地存储已不再是瓶颈。
- 跨境中继链路实测 RTT ~300 ms 且存在丢包，有效吞吐约 **15–25 KB/s**。
- 在该链路上，手机端「正在同步…」需要 **8.5–13.5 秒**，由三项代码层因素叠加造成：
  1. **传输层无压缩**：`thread/listAll`（~59 KB）和 `thread/readItems(limit=10)`（~51–67 KB）以纯文本 JSON 裸传；实测 gzip 压缩比达 **4.26x**（69.5 KB → 16.3 KB）。
  2. **10 条消息内包含超大 `toolCall`**：9 个会话中有 7 个的尾部 10 条在 36–67 KB，主要来自单条 30–110 KB 的 `write` `input` 或 `bash` `result`。用户在消息流中默认折叠 `ToolCallCard`，却必须在首屏等待完整载荷传输。
  3. **首屏串行瀑布流**：`useHandshakeRecovery` 必须等 `thread/listAll`（5–8 s）完整返回后，才触发 `selectThread` → `thread/readItems`（2.3–4.5 s），两段大包耗时完全串行叠加。

## 2. 目标与非目标

### 目标

1. **端到端应用层 gzip 帧压缩（不改动中继二进制）**：`app-server` WS 出口对大帧（`>= 1024 B`）自动用 gzip 压缩后以 WebSocket `Binary` 帧发送（中继服务端按原样透明转发 `Binary` 帧），手机端 `wsTransport` 通过 Web 标准 `DecompressionStream("gzip")` 透明解压。经由客户端显式协商启用，老客户端/桌面端零影响。
2. **大 `toolCall` 列表响应截断 + 展开按需拉取全文**：
   - `thread/readItems` 新增可选参数 `compactToolCalls: true`（手机端默认携带，桌面端不带）。
   - 开启时，对每个 `Item::ToolCall` 保留标题摘要所需字段，超出阈值的 `input` 与 `result` 截断并标记 `truncated: true`。
   - 新增只读 RPC `thread/readItem`（`{ threadId, itemId }`），按 `(thread_id, item_id)` 索引 O(1) 返回单条完整 `Item`。
   - `ToolCallCard` 展开时若检测到 `truncated === true`，按需调用 `thread/readItem` 加载全文，加载期间显示「正在加载完整内容…」，失败时提供「重试」。
3. **首屏 `readItems` 与 `thread/listAll` 并行预取**：
   - 手机端 `initialize` 完成后，若本地已知目标 `threadId`（`sess.currentIdRef.current ?? readSelectedThread()`），且该会话未命中有效缓存（或处于冷开/需尾部同步态），**不等 `thread/listAll` 返回**，立刻与 `listAll` 并发发出首屏 `thread/readItems({ threadId, limit: 10, compactToolCalls: true })`。
   - `listAll` 返回后复用该在途预取结果（不发第二次 `readItems`）；若目标会话已被删则静默丢弃并回落列表第一条。

### 非目标

- 不改中继服务器代码或部署配置（`yi-agent-relay` 已透明转发 `Message::Binary`，无需升级中继二进制）。
- 不改桌面端（stdio 本地模式）的行为：桌面端不协商 WS 压缩、不传 `compactToolCalls`、不改变 `DEFAULT_LIMITS`（60/200）。
- 不压缩客户端上行小帧（请求体通常 < 500 B，压缩收益为负）。
- 不改变 `threads.db` 表结构（`thread_items` 已有 `(thread_id, item_id)` 索引，直接复用）。

---

## 3. 设计详解

### 3.1 模块一：端到端 WebSocket 帧压缩（`app-server` ↔ `wsTransport`）

#### 3.1.1 为什么选应用层 Binary gzip 而非 RFC 7692 `permessage-deflate`

- 链路经过两跳独立 WS 连接（`手机 ↔ Caddy/yi-agent-relay ↔ 电脑 relay::client ↔ 本地 app-server`），`permessage-deflate` 需要在中继和 `tokio-tungstenite` 两端同时支持扩展协商并重编部署中继服务器。
- `yi-agent-relay` 已经原样转发 `axum::extract::ws::Message::Binary` 帧，无需改动中继即可端到端生效。
- Rust 侧 `flate2` 已在 `Cargo.lock`（1.1.9），iOS Safari 16.4+ / WKWebView 原生支持 `DecompressionStream("gzip")`。

#### 3.1.2 协议协商与帧格式

- **协商方式（URL query + `initialize` 能力声明双保险，取最简 URL query）**：
  - 手机端 `wsTransport` 在支持 `typeof DecompressionStream === "function"` 时，在连接 URL 上附带 query 参数 `compress=gzip`（`withToken` 旁边由 `withCompression` 附加）。
  - 电脑端 `yi-agent-relay::client` 建立本地回环连接 `ws://127.0.0.1:<port>/ws?token=...` 时：
    - 由于中继把电脑端和手机端桥接成单条本地 WS 连接，电脑端 `ws.rs` 无法从本地回环 URL 知道手机端是否支持 gzip。
    - **因此协商必须走 JSON-RPC `initialize` 参数**（而非 URL query），这样既覆盖直连 WS 也覆盖经中继的多手机场景。
- **确定采用 `initialize` 参数协商**：
  - 客户端在 `initialize` 请求中附带可选字段：
    ```json
    {
      "compression": ["gzip"]
    }
    ```
  - 服务端（`server/transport/mod.rs`）处理 `initialize` 时：
    - 若该连接是 WS 客户端（`client != ClientId::local()`）且 `params.compression` 包含 `"gzip"`，在 `Broadcaster` 中标记该客户端启用 `OutboundCompression::Gzip`（通过 `hub.set_compression(&client, OutboundCompression::Gzip)`），并在 `initialize` 响应的 `capabilities` 中回显 `"frame_compression_gzip": true`。
    - **重要时机**：`initialize` 响应本身以普通 `Text` 帧发送（响应仅 ~300 B，且老客户端/恢复握手逻辑不需在收到 `initialize` 前切状态），**在写入 `initialize` 响应之后**再启用该客户端的出站压缩。
    - **多手机经同一中继共享一条电脑 WS 连接的安全性**：若有一台老手机和一台新手机同时连入同一 relay session，老手机不认 `Binary` gzip 帧。因此 `wsTransport` 对**非压缩连接**也具备兼容检查：只有当 `wsTransport` 自己在发 `initialize` 时声明了 `compression: ["gzip"]` 才会期望 `Binary` 帧；但为了避免「新手机开压缩后，中继扇出 `Binary` 帧导致同 session 的老手机丢帧」，**仅对带 `id` 的定向响应与单播帧、或全部出站帧统一压缩？**
      - 分析：当前 relay 拓扑下每台用户设备通常是同一人的 iPhone（单设备），且 `wsTransport` 只要收到 `Binary` 帧，若前两字节是 gzip magic `0x1f 0x8b` 就走 `DecompressionStream("gzip")`，否则按 UTF-8 JSON 解码。这样即便未来有双设备，只要版本支持就能解。
      - `initialize` 响应之后，服务端 WS 出口泵（`ws.rs` `pump` task）检查该客户端是否开启 gzip：
        - 序列化后的 UTF-8 字节长度 `< 1024`（`GZIP_MIN_BYTES = 1024`）：仍发 `Message::Text`（零额外 CPU/头部开销）。
        - 字节长度 `>= 1024`：使用 `flate2::write::GzEncoder`（`Compression::fast()`，压缩率与 default 差 < 3% 但速度快 3 倍）压缩为标准 gzip 流，若压缩后字节数 `< 原长度`，发送 `Message::Binary(compressed)`；否则回退 `Message::Text`。
  - **前端解压（`desktop/src/wsTransport.ts`）**：
    - `socket.binaryType = "arraybuffer"`（避免 `Blob` 异步转换开销）。
    - `socket.onmessage` 收到 `ArrayBuffer`（或 `Blob` 兼容兜底）时：
      - 检查前两字节是否为 `0x1f, 0x8b`（gzip magic）。
      - 是 gzip：通过 `decompressGzip(buf)`（基于 `new DecompressionStream("gzip")`）解压为 UTF-8 字符串再 `JSON.parse`。
      - 否：按 `TextDecoder` 解码为 UTF-8 字符串再 `JSON.parse`。
    - **保序保证（关键约束）**：因为 `decompressGzip` 是异步的（`Promise<string>`），而后续可能紧跟着一条未压缩的小 `Text` 帧（例如 `history/items` 大包压缩后紧跟着 `history/complete` 小包未压缩），如果直接异步解压而不串行排空，小 `Text` 帧会**超车**大 `Binary` 帧，导致 `RpcClient` 收到乱序消息！
    - **解法**：在 `wsTransport` 内部维护一条轻量入站保序链 `inboundChain: Promise<void>`（仅当有异步解压在途时排队，普通同步 `Text` 帧在队列为空时同步分发零延迟；队列非空时把后续帧挂到 `inboundChain.then(...)` 尾部），确保交付给 `onMessage` / `onRequest` 的顺序严格等于 WebSocket 收帧顺序。

#### 3.1.3 依赖与 MSRV 检查

- `flate2 = "1"` 在 `yi-agent-app-server/Cargo.toml` 中目前位于 `[dev-dependencies]`，需提升到 `[dependencies]`。
- `Cargo.lock` 中 `flate2` 已锁定为 `1.1.9`（无新增外部 crate，不影响 MSRV 1.89）。

---

### 3.2 模块二：大 `toolCall` 列表截断 + 按需拉取全文

#### 3.2.1 截断规则（纯函数，后端 `thread_store` / `rpc/thread/content`）

- **触发条件**：仅当 `thread/readItems` 请求携带 `"compactToolCalls": true` 时触发。不传或为 `false` 时，响应与现有行为逐字节一致。
- **常量阈值**：
  - `COMPACT_TOOL_RESULT_MAX_BYTES: usize = 2048`（2 KiB）
  - `COMPACT_TOOL_INPUT_MAX_BYTES: usize = 2048`（2 KiB）
- **对单条 `Item::ToolCall` 的截断逻辑**：
  1. **`result` 字段**：若 `result` 为 `Some(s)` 且 `s.len() > COMPACT_TOOL_RESULT_MAX_BYTES`：
     - 按 UTF-8 字符边界安全截断到不超过 `COMPACT_TOOL_RESULT_MAX_BYTES` 字节（复用/实现 `truncate_utf8(s, max_bytes)`）。
     - 标记 `truncated = true`。
  2. **`input` 字段**：计算 `serde_json::to_string(&input)` 长度（仅在对象/数组/长字符串时）：
     - 若序列化长度 `> COMPACT_TOOL_INPUT_MAX_BYTES`：
       - 若 `input` 是 JSON Object，**优先保留摘要键**（供前端 `toolCallSummary` 展示折叠标题）：`"command"`, `"path"`, `"pattern"`, `"url"`, `"query"`（单键值若超过 256 字节也按 UTF-8 截断），其余字段移除，确保折叠态标题不丢失。
       - 若 `input` 非 Object（如超大字符串），截断为 `Value::String(preview)`。
       - 标记 `truncated = true`。
  3. **`truncated` 标记**：
     - 在 `protocol::Item::ToolCall` 上新增可选布尔字段：
       ```rust
       #[serde(default, skip_serializing_if = "std::ops::Not::not")]
       #[ts(optional)]
       truncated: bool,
       ```
     - 默认 `false`，序列化时 `false` 省略（`skip_serializing_if`），因此对所有未截断项、持久化存储（`threads.db`）和老客户端零增量、零破坏。
     - 同步运行 `ts-rs` 绑定生成，更新 `desktop/src/lib/generated/Item.ts`。

#### 3.2.2 新增只读 RPC：`thread/readItem`

- **归属**：`yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`（加入 `owns()`）。
- **请求**：
  ```json
  {
    "threadId": "thread-xxx",
    "itemId": "item-turn-xxx-12"
  }
  ```
- **实现**：
  - 在 `ThreadDb` 新增 `read_item_by_id(&self, thread_id: &str, item_id: &str) -> io::Result<Option<Item>>`：
    ```sql
    SELECT item_json FROM thread_items WHERE thread_id = ?1 AND item_id = ?2 LIMIT 1
    ```
    （`thread_items` 已有 `(thread_id, item_id)` 索引，实测 < 0.2 ms。）
  - 在 `ThreadStore` 新增 `read_item(&self, thread_id: &str, item_id: &str) -> io::Result<Option<Item>>`：
    - 校验 `valid_id` 与 `thread_known`（未知 thread 返回 `Ok(None)` 区分或由上层返回 `unknown_thread`；更清晰：返回 `io::Result<ReadItemLookup>` 枚举 `UnknownThread | NotFound | Found(Item)`）。
    - 先查未提交的 `.partial.json`（处理进行中 turn 的工具调用），未命中再 `ensure_migrated` 后查 `db().read_item_by_id`。
  - RPC handler 放入 `tokio::task::spawn_blocking` 执行，不阻塞事件主循环。
- **响应**：
  - 命中：`{ "item": { /* 完整未截断 Item，truncated 省略/false */ } }`
  - 线程不存在：标准 `RpcError::unknown_thread(&thread_id)`（`-32011`）。
  - 条目不存在：`RpcError::invalid_params("unknown item")`（`-32602`）。

#### 3.2.3 前端配合（`desktop/src/`）

- **请求侧**：手机端（`isRemoteClient()`）所有 `thread/readItems` 请求（冷开首屏、上翻历史 `loadOlderItems`、增量补齐 `catchingUp`/`silentTopUp`、前台探活 `onSlotAlive`）统一附加 `compactToolCalls: true`。
- **展开按需加载（`ToolCallCard.tsx` + `ChatView.tsx` + `App.tsx`）**：
  - `ToolCallCard` 新增可选 prop `onLoadFullItem?: (itemId: string) => Promise<void>`（由 `App.tsx` 注入稳定 `useCallback`，不破坏 `ToolCallRow` 的 `React.memo` 浅比较）。
  - 用户点击展开卡片时，若 `item.truncated === true` 且尚未在加载中：
    - 立即展开卡片并显示「正在加载完整内容…」提示（同时仍展示已有的截断预览）。
    - 调用 `onLoadFullItem(item.id)` → 发起 `thread/readItem({ threadId, itemId })` → 成功后通过 `session.upsertItems([res.item])` 原地替换该 item（此时 `truncated` 为 `undefined`/`false`，卡片无缝切换为完整 `Input` + `Result`）。
    - 失败时展示行内错误与「重试」按钮，不卡死加载态。
  - 若服务端为老版本（不认识 `compactToolCalls`），不会返回 `truncated: true`，卡片直接显示完整内容，天然向后兼容。

---

### 3.3 模块三：首屏 `readItems` 与 `thread/listAll` 并行预取

#### 3.3.1 现状问题

`useHandshakeRecovery.ts` 阶段 2 目前把 `build/info`、`flags/list`、`ui/settings/read`、`onboarding/status`、`workspace/list`、`thread/listAll` 并发发出，但首屏 `selectThread` 必须等 `listAll` 完整返回后才触发 `thread/readItems`。

#### 3.3.2 并行预取设计

- **触发时机**：在 `useHandshakeRecovery.ts` 阶段 1 `initialize` 成功后、阶段 2 并发发起 `listAll` 的**同一拍**，仅当 `remote === true` 时：
  1. 确定预取目标 `prefetchId = sess.currentIdRef.current ?? readSelectedThread()`。
  2. 检查该 `prefetchId` 是否需要冷开尾部拉取：
     - `prefetchId !== null`
     - 且本地尚未对其做过有效 `warm`（或 `syncPlanRef.current` 对该 id 未判为可跳过且视图尚未同步）。
     - 更具体：检查 `shouldPrefetchTail(prefetchId, syncPlan, hasCachedItems, lastServerItemId)` 纯函数：
       - 若 `syncPlan` 判为 `"drop"`：不预取（服务端已告知会话不存在）。
       - 若 `syncPlan` 判为 `"none"` 且有本地缓存且 `lastServerItemId` 非空：发增量预取 `{ threadId: prefetchId, afterItemId: lastServerItemId, limit: REMOTE_HISTORY_LIMITS.initialSize, compactToolCalls: true }`。
       - 其他情况（冷开、无缓存、或 `syncPlan` 判 `"full"`）：发尾部预取 `{ threadId: prefetchId, limit: REMOTE_HISTORY_LIMITS.initialSize, compactToolCalls: true }`。
  3. 同步发一条 `thread/subscribe`（仅订阅 `[prefetchId]`）+ 发起上述 `thread/readItems`，将 `(prefetchId, paramsKind, promise)` 记入本次握手作用域内的 `prefetchedTail`（或传给 `selectThread` 的可选参数 `prefetched`）。
  4. 同时将当前视图（若 `store.peek(prefetchId)` 已在屏上且非静默补齐）的 `syncState` 标为 `"syncing"`（已在屏上时用户不会多等一拍才看到状态）。
- **落地与复用**：
  - **快速渲染路径**：若 `prefetchedTail` 比 `thread/listAll` 更早返回（大概率！压缩+截断后的 `readItems(10)` 仅 ~3–5 KB，比 `listAll` 的 ~15 KB 快得多），且 `prefetchId === (sess.currentIdRef.current ?? readSelectedThread())` 且 `!isStale()`：
    - 立即将 `items`、`usage`、`totals`、`hasOlder`、`oldestItemId` 写入 `store.view(prefetchId)`，将 `v.syncState = "synced"` 并触发 `force()` 刷新界面。
    - **效果**：用户甚至在 `thread/listAll` 还没回来前，屏幕上的「正在同步…」就已经消失、最新 10 条消息已经可读！
  - **`listAll` 返回后的对账**：
    - 若 `prefetchId` 在 `listAll` 的列表里：调用 `selectThread(prefetchId, { prefetched })`，`selectThread` 发现该 `threadId` 的预取已命中（已完成或正在途），**直接复用该 Promise，不再重复发 `thread/readItems`**。
    - 若 `prefetchId` 不在 `listAll` 的列表里（已被别端删除）：忽略预取结果（预取若返回 `-32011 unknown_thread` 静默吞掉，绝不触发握手失败或重连），正常回落列表第一条并走常规 `selectThread`。
- **错误与竞态隔离**：
  - 预取 `readItems` 失败（如 `-32011`、超时、网络错）**绝不**导致整个握手失败或触发重连；由 `selectThread` 接管失败态或回落。
  - 若握手期间用户手动切换了其他会话或连接已被新连接替代（`isStale()`），预取结果直接丢弃。

---

## 4. 预期收益（基于 2026-11-29 实测数据推算）

| 指标 | 优化前 | 优化后 |
|---|---:|---:|
| `thread/listAll` 传输字节 | ~59 KB | **~14 KB**（gzip 4.2x） |
| `thread/readItems(10)` 传输字节 | ~51–67 KB | **~3–5 KB**（toolCall 截断 + gzip） |
| 首屏 `readItems` 发起时机 | 等 `listAll` 完（+5–8 s） | 与 `listAll` **并行**（+0 s） |
| 首屏「正在同步…」体感耗时（当前 300ms RTT 弱网） | **8.5–13.5 秒** | **~1.5–2.5 秒** |

---

## 5. 测试与验收策略

1. **后端单元测试（`yi-agent-app-server`）**：
   - `ws.rs`：验证 `initialize` 带 `compression: ["gzip"]` 后，出站大帧（>= 1024 B）以 `Binary` gzip 发送且可正确解压，小帧（< 1024 B）仍走 `Text`；未声明压缩的客户端始终走 `Text`。
   - `thread_store.rs` & `thread_db.rs`：验证 `read_item` 命中 SQLite / 命中未提交 `.partial.json` / 未知 thread / 未知 item 四种路径；验证 `compact_tool_call` 对大 `result`、大 `input`（保留摘要键 + 安全 UTF-8 截断）、小 `toolCall`（不设 `truncated`）的行为。
   - `rpc/thread/content/mod.rs`：验证 `thread/readItems` 带/不带 `compactToolCalls: true` 的输出差异，以及 `thread/readItem` RPC 完整契约。
2. **前端单元测试（`desktop/`）**：
   - `wsTransport.test.ts`：验证 gzip `ArrayBuffer` 帧透明解压、非 gzip `ArrayBuffer` 兜底、以及「大 gzip 帧后紧跟小 Text 帧」的严格保序。
   - `ToolCallCard.test.tsx`：验证 `truncated: true` 展开时触发 `onLoadFullItem`、加载中状态、加载失败重试、以及替换后渲染完整内容。
   - `useHandshakeRecovery.test.ts` & `App.test.tsx`：验证手机端 `initialize` 带 `compression: ["gzip"]`；验证 `readItems` 与 `listAll` 并行发出且不重复请求；验证预取先返回时提前结束「正在同步…」；验证目标会话被删或预取报错时平滑回落列表第一条；验证桌面端（非 remote）不发预取、不带 `compactToolCalls`。
3. **CI 门禁**：
   - 后端：`just ci`（含 `bindings-check` 验证 `Item.ts` 同步生成）。
   - 前端：`cd desktop && npm test && npm run build`。
