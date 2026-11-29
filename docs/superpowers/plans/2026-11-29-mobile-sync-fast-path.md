# 手机端同步快路径（WS 帧压缩 + 大 toolCall 截断 + 首屏并行预取）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将手机端经跨境中继（`wss://relay.yi-agent.top`）打开会话时的「正在同步…」耗时从 8.5–13.5 秒降至 ~1.5–2.5 秒，同时保持桌面端与老客户端零破坏向后兼容。

**Architecture:**
三条正交优化、按后端到前端顺序渐进落地：
1. **端到端 WS 帧 gzip 压缩**：客户端在 `initialize` 参数声明 `compression: ["gzip"]`，`app-server` 对该 WS 客户端的出站大帧（`>= 1024 B`）用 `flate2` gzip 压缩后以 `Message::Binary` 发送（中继服务器已透明转发 `Binary` 帧，无需改动）；前端 `wsTransport` 通过 `DecompressionStream("gzip")` 透明解压，并用轻量入站串行链保证异步解压不会导致后续小 `Text` 帧乱序超车。
2. **大 `toolCall` 列表截断 + 按需拉取全文**：`protocol::Item::ToolCall` 新增可选字段 `truncated: bool`（`skip_serializing_if = "Not::not"`）；`thread/readItems` 新增可选参数 `compactToolCalls: true`，对大 `input`/`result` 按 2 KiB 阈值安全截断并保留标题摘要键；新增只读 RPC `thread/readItem({ threadId, itemId })` 按 SQLite `(thread_id, item_id)` 索引返回完整单条 `Item`；手机端所有 `thread/readItems` 携带 `compactToolCalls: true`，`ToolCallCard` 展开时若 `truncated === true` 按需调用 `thread/readItem` 原地替换。
3. **首屏 `readItems` 与 `thread/listAll` 并行预取**：手机端在 `useHandshakeRecovery` `initialize` 成功后、发起 `thread/listAll` 的同一拍，若本地已知上次选中 `threadId` 且不在 `syncPlan` 的 `drop` 中，立即并发发起 `thread/subscribe` + `thread/readItems({ limit: 10, compactToolCalls: true })`；若预取先于 `listAll` 返回则立刻渲染首屏结束「正在同步…」，`listAll` 返回后复用该预取 Promise 不重复请求，若目标已被删则静默回落列表第一条。

**Tech Stack:** Rust (`yi-agent-app-server`, `flate2`, `rusqlite`, `ts-rs`, `axum`), TypeScript/React (`desktop/src`, Vitest, `DecompressionStream`).

**Spec:** `docs/superpowers/specs/2026-11-29-mobile-sync-fast-path-design.md`

---

## 文件改动清单

### 后端（`yi-agent-rs/crates/yi-agent-app-server/`）
- Modify: `Cargo.toml` — 将 `flate2 = "1"` 从 `[dev-dependencies]` 移至 `[dependencies]`
- Modify: `src/broadcast.rs` — 新增 `OutboundCompression` 枚举与 `Broadcaster::set_compression` / `compression_for` 方法
- Modify: `src/ws.rs` — WS 出站泵读取客户端压缩配置，对 `>= 1024 B` 帧用 `flate2` fast gzip 压缩为 `Message::Binary`；补充单元测试
- Modify: `src/server/transport/mod.rs` — `initialize` 解析 `params.compression`，命中 `"gzip"` 时对非本地客户端启用出站压缩并回显 `capabilities.frame_compression_gzip: true`
- Modify: `src/protocol.rs` — `Item::ToolCall` 新增 `truncated: bool`（`#[serde(default, skip_serializing_if = "std::ops::Not::not")]`、`#[ts(optional)]`）
- Modify: `src/thread_db.rs` — 新增 `read_item_by_id(&self, thread_id: &str, item_id: &str) -> io::Result<Option<Item>>`
- Modify: `src/thread_store.rs` — 新增 `ReadItemLookup` 枚举与 `ThreadStore::read_item`（先查未提交 `.partial.json` 再查 SQLite）
- Modify: `src/rpc/thread/content/mod.rs` —
  - `thread/readItems` 解析 `compactToolCalls: bool`，开启时对结果集做 `compact_tool_calls` 截断
  - 新增 `thread/readItem` RPC（加入 `owns()`），经 `spawn_blocking` 调用 `ThreadStore::read_item`

### 前端（`desktop/src/`）
- Generated: `src/lib/generated/Item.ts` — 通过 `just bindings` 重新生成（包含 `truncated?: boolean`）
- Modify: `src/wsTransport.ts` — 设置 `socket.binaryType = "arraybuffer"`，支持 gzip `ArrayBuffer`/`Blob` 透明解压 + 严格保序入站队列
- Create/Modify: `src/wsTransport.test.ts` — 覆盖 gzip 解压、非 gzip 兜底、大压缩帧+小文本帧严格保序
- Modify: `src/components/ToolCallCard.tsx` — 新增可选 `onLoadFullItem?: (itemId: string) => Promise<void>`，展开截断卡片时按需加载全文（loading 提示 + 失败重试）
- Modify: `src/components/ToolCallCard.test.tsx` — 覆盖截断卡片展开加载、加载态、失败重试、替换全文
- Modify: `src/components/ChatView.tsx` — 透传稳定的 `onLoadFullItem` 给 `ToolCallRow` / `ToolCallCard`
- Modify: `src/App.tsx` —
  - 手机端所有 `thread/readItems` 请求携带 `compactToolCalls: true`
  - 新增稳定 `useCallback` `loadFullToolItem(itemId)` 调用 `thread/readItem` 并 `session.upsertItems([res.item])`
  - `selectThread` 支持可选参数 `prefetched` 复用握手阶段在途预取的 `readItems` Promise
- Modify: `src/hooks/useHandshakeRecovery.ts` —
  - 手机端 `initialize` 参数附带 `compression: supportsGzipDecompression() ? ["gzip"] : undefined`
  - 阶段 2 并发发起首屏 `thread/readItems` 预取（纯函数 `planTailPrefetch` 决定不预取/尾部/增量），先返回则提前落地渲染，后由 `listAll` 复用或静默回落
- Modify: `src/hooks/useHandshakeRecovery.test.ts` & `src/App.test.tsx` — 补充压缩协商、并行预取、早返回渲染、目标被删回落、桌面端不受影响等单测

---

## Task 1: 后端 `Broadcaster` 与 `ws.rs` 端到端 gzip 帧压缩

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`

- [ ] **Step 1: 将 `flate2` 提升为正式依赖**
  - 检查 `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml`，将 `flate2 = "1"`（或 `flate2.workspace = true`，遵循文件现有写法）从 `[dev-dependencies]` 移至 `[dependencies]`。
  - 运行 `cd yi-agent-rs && cargo check -p yi-agent-app-server` 确认无新依赖拉取且可编译。

- [ ] **Step 2: 在 `broadcast.rs` 为每个客户端增加压缩状态**
  - 定义 `#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)] pub enum OutboundCompression { #[default] None, Gzip }`。
  - 在 `struct Client` 增加 `compression: OutboundCompression`（默认 `None`）。
  - 在 `Broadcaster` 新增：
    - `pub fn set_compression(&self, id: &ClientId, mode: OutboundCompression)`
    - `pub fn compression_for(&self, id: &ClientId) -> OutboundCompression`
  - 写 1 个单测验证默认 `None`、`set_compression` 后返回 `Gzip`、未知 `ClientId` 返回 `None`。

- [ ] **Step 3: 在 `ws.rs` 实现出站大帧 gzip 压缩**
  - 新增纯函数 `fn encode_ws_frame(json_text: String, compression: OutboundCompression) -> Message`：
    - `const GZIP_MIN_BYTES: usize = 1024;`
    - 若 `compression == OutboundCompression::Gzip && json_text.len() >= GZIP_MIN_BYTES`：
      - 用 `flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast())` 写入 `json_text.as_bytes()` 并 `finish()`。
      - 若压缩成功且 `compressed.len() < json_text.len()`，返回 `Message::Binary(compressed.into())`。
    - 否则返回 `Message::Text(json_text.into())`。
  - 在 `handle_ws` 的出站写循环中，发帧前查询 `hub.compression_for(&id)` 并调用 `encode_ws_frame(text, mode)`。
  - 编写单元测试：
    - 小帧（< 1024 B）即使开启 `Gzip` 也返回 `Message::Text`。
    - 大帧（重复 JSON >= 1024 B）开启 `Gzip` 返回 `Message::Binary`，前两字节为 `[0x1f, 0x8b]`，用 `flate2::read::GzDecoder` 解压与原文逐字节相等。
    - `OutboundCompression::None` 大帧仍返回 `Message::Text`。

- [ ] **Step 4: 在 `server/transport/mod.rs` 的 `initialize` 中完成压缩协商**
  - 解析 `req.params.get("compression").and_then(|v| v.as_array())`，检查是否包含 `"gzip"`。
  - 仅当 `client != ClientId::local()` 且包含 `"gzip"` 时：
    - 在响应 `capabilities` 中加入 `"frame_compression_gzip": true`。
    - **先** `write_response(&hub, &client, ok_response(id, response)).await?`（保证 `initialize` 响应本身以普通 `Text` 帧送出），**随后**调用 `hub.set_compression(&client, OutboundCompression::Gzip)`。
    - 注意：因为 `write_response` 只是将 `Value` 入队 `mpsc::Sender`，为防止 WS 写循环读出 `initialize` 响应时看到已被改写的 `Gzip`（虽然 `initialize` 响应 < 1024 B 不会触发 gzip，但显式保持清晰），可在注释中说明 `initialize` 响应约 300 B < `GZIP_MIN_BYTES`，永远走 `Text`。
  - 在 `ws.rs` 现有集成测试中新增一条端到端 WS 测试：客户端发送 `initialize({ compression: ["gzip"] })`，验证收到 `capabilities.frame_compression_gzip == true`，随后服务端发一条 > 2 KB 的响应或通知，客户端收到 `Message::Binary` 且 gzip 解压后为合法 JSON。

- [ ] **Step 5: 验证后端压缩测试通过并 commit**
  - 运行 `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(ws) | test(broadcast) | test(compression)'`。
  - `cargo fmt --all`，提交：`feat(app-server): negotiate gzip binary frame compression on ws initialize`。

---

## Task 2: 后端大 `toolCall` 截断与 `thread/readItem` RPC

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`
- Regenerate: `desktop/src/lib/generated/Item.ts`

- [ ] **Step 1: 给 `protocol::Item::ToolCall` 增加 `truncated: bool` 字段**
  - 在 `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` 的 `Item::ToolCall` 中增加：
    ```rust
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(optional)]
    pub truncated: bool,
    ```
  - 补齐 workspace 内所有构造 `Item::ToolCall { .. }` 的地方（默认 `truncated: false`），用 `cargo check --workspace --all-targets --all-features` 确认零漏项。
  - 运行 `cd yi-agent-rs && just bindings` 同步更新 `desktop/src/lib/generated/Item.ts`，并运行 `just bindings-check` 验证。

- [ ] **Step 2: 在 `thread_db.rs` 与 `thread_store.rs` 实现单条读取 `read_item`**
  - `thread_db.rs` 新增：
    ```rust
    pub fn read_item_by_id(&self, thread_id: &str, item_id: &str) -> io::Result<Option<Item>>
    ```
    执行 `SELECT item_json FROM thread_items WHERE thread_id = ?1 AND item_id = ?2 LIMIT 1` 并反序列化为 `Item`。
  - `thread_store.rs` 新增：
    ```rust
    pub enum ReadItemLookup {
        UnknownThread,
        NotFound,
        Found(Item),
    }
    pub fn read_item(&self, thread_id: &str, item_id: &str) -> io::Result<ReadItemLookup>
    ```
    逻辑：校验 `valid_id(thread_id)`；若 `!self.thread_known(thread_id)?` 返回 `UnknownThread`；先检查 `uncommitted_partial(thread_id)?` 中是否匹配 `crate::server::item_id(it) == Some(item_id)`；否则 `ensure_migrated(thread_id)?` 后调用 `self.db().read_item_by_id(thread_id, item_id)?`。
  - 编写单元测试覆盖 4 种路径（SQLite 命中、未提交 partial 命中、未知 thread、未知 item）。

- [ ] **Step 3: 实现 `compact_tool_call` 截断纯函数与 `thread/readItems` 集成**
  - 在 `rpc/thread/content/mod.rs` 新增常量与纯函数：
    - `const COMPACT_TOOL_RESULT_MAX_BYTES: usize = 2048;`
    - `const COMPACT_TOOL_INPUT_MAX_BYTES: usize = 2048;`
    - `const COMPACT_SUMMARY_VALUE_MAX_BYTES: usize = 256;`
    - `fn truncate_utf8(s: &str, max_bytes: usize) -> &str`（按 `is_char_boundary` 向下取整，保证绝不切在多字节中文中间）。
    - `fn compact_tool_call_item(item: Item) -> Item`：
      - 非 `Item::ToolCall` 原样返回。
      - `result`：`Some(s)` 且 `s.len() > COMPACT_TOOL_RESULT_MAX_BYTES` → 截断并标记 `truncated = true`。
      - `input`：`serde_json::to_string(&input).map(|s| s.len()).unwrap_or(0) > COMPACT_TOOL_INPUT_MAX_BYTES`：
        - 若为 `Value::Object(map)`：仅保留白名单键 `["command", "path", "pattern", "url", "query"]`，对字符串值超出 `COMPACT_SUMMARY_VALUE_MAX_BYTES` 的按 UTF-8 截断；标记 `truncated = true`。
        - 若非 Object：替换为 `Value::String(truncate_utf8(&serialized, COMPACT_SUMMARY_VALUE_MAX_BYTES).to_string())`；标记 `truncated = true`。
  - 在 `thread/readItems` handler 中解析 `compact_tool_calls = req.params.get("compactToolCalls").and_then(|v| v.as_bool()).unwrap_or(false)`；为 `true` 时在返回前对 `page.items` 映射 `compact_tool_call_item`。
  - 编写单元测试：
    - 大 `result`（含中文多字节字符边界）正确截断且 `truncated == true`。
    - 大 `input`（如 `write` 含 `path` + 50 KB `content`）截断后保留 `path`、移除 `content`、`truncated == true`。
    - 小 `toolCall`（< 2 KB）保持原样且序列化 JSON 不包含 `"truncated"` 键。
    - 不传 `compactToolCalls` 时大 `toolCall` 原样返回。

- [ ] **Step 4: 新增 `thread/readItem` RPC handler**
  - 在 `rpc/thread/content/mod.rs` 的 `owns()` 加入 `"thread/readItem"`。
  - 实现 `"thread/readItem"` 分支：
    - 读取必填参数 `threadId`、`itemId`（缺失返回 `RpcError::invalid_params`）。
    - 经 `tokio::task::spawn_blocking` 调用 `store.read_item(&thread_id, &item_id)`。
    - `Found(item)` → `ok_response(id, json!({ "item": item }))`。
    - `UnknownThread` → `err_response(id, RpcError::unknown_thread(&thread_id))`。
    - `NotFound` → `err_response(id, RpcError::invalid_params(format!("unknown item: {item_id}")))`。
  - 编写 RPC 单元测试覆盖正常返回完整未截断 `Item`、未知 thread、未知 item、缺参 4 种情况。

- [ ] **Step 5: 验证并 commit**
  - 运行 `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(read_item) | test(compact_tool)'` 及 `just bindings-check`。
  - `cargo fmt --all`，提交：`feat(app-server): support compactToolCalls truncation and thread/readItem RPC`。

---

## Task 3: 前端 `wsTransport` gzip 透明解压与保序队列

**Files:**
- Modify: `desktop/src/wsTransport.ts`
- Modify/Create: `desktop/src/wsTransport.test.ts`

- [ ] **Step 1: 在 `wsTransport.ts` 导出能力检测与解压工具**
  - 新增 `export function supportsGzipDecompression(): boolean`：返回 `typeof DecompressionStream === "function"`。
  - 新增 `isGzipHeader(bytes: Uint8Array): boolean`：检查 `bytes.byteLength >= 2 && bytes[0] === 0x1f && bytes[1] === 0x8b`。
  - 新增 `async function decodeBinaryFrame(data: ArrayBuffer | Blob): Promise<string>`：
    - 若为 `Blob` 则先 `await data.arrayBuffer()`。
    - `const bytes = new Uint8Array(buf)`。
    - 若 `isGzipHeader(bytes)`：用 `new Response(new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"))).text()` 解压为 UTF-8 字符串。
    - 否则：`new TextDecoder().decode(bytes)`。

- [ ] **Step 2: 配置 `binaryType = "arraybuffer"` 并维护严格保序入站链**
  - 在 `wsTransport` 创建 `socket` 后立即设置 `socket.binaryType = "arraybuffer"`。
  - 维护 `let pendingInbound = 0; let inboundChain: Promise<void> = Promise.resolve();`：
    - 抽出 `dispatchJsonText(raw: string)`（原 `onmessage` 的 JSON.parse + 分类派发逻辑）。
    - `socket.onmessage = (e) => { ... }`：
      - 若 `typeof e.data === "string"`:
        - 若 `pendingInbound === 0`，直接同步调用 `dispatchJsonText(e.data)`（零微任务开销，保持现有同步测试行为）。
        - 否则挂入保序链：`pendingInbound++; inboundChain = inboundChain.then(() => { dispatchJsonText(e.data); }).finally(() => { pendingInbound--; });`。
      - 若 `e.data instanceof ArrayBuffer || (typeof Blob !== "undefined" && e.data instanceof Blob)`:
        - `pendingInbound++;`
        - `inboundChain = inboundChain.then(async () => { try { const text = await decodeBinaryFrame(e.data); dispatchJsonText(text); } catch { /* 损坏帧丢弃，不阻断后续链 */ } }).finally(() => { pendingInbound--; });`

- [ ] **Step 3: 编写 `wsTransport.test.ts` 单元测试**
  - 用 Node `zlib.gzipSync` 构造真实 gzip `ArrayBuffer` 帧：
    1. 验证 gzip 压缩后的响应帧被正确解压并交给 `onMessage`。
    2. 验证非 gzip 的 UTF-8 `ArrayBuffer` 帧正常解码。
    3. **保序测试**：连续推送 1 帧 gzip `ArrayBuffer`（`{ method: "a" }`）+ 1 帧未压缩 `Text`（`{ method: "b" }`），验证 `onMessage` 收到的顺序严格为 `["a", "b"]`。
    4. 验证损坏的 gzip 帧不会卡死或抛出未捕获异常，后续正常 `Text` 帧仍能正常派发。

- [ ] **Step 4: 验证并 commit**
  - 运行 `cd desktop && npx vitest run src/wsTransport.test.ts`。
  - 提交：`feat(desktop): transparent gzip binary frame decompression with ordered delivery in wsTransport`。

---

## Task 4: 前端 `ToolCallCard` 展开按需拉取全文 & 手机端启用 `compactToolCalls`

**Files:**
- Modify: `desktop/src/components/ToolCallCard.tsx`
- Modify: `desktop/src/components/ToolCallCard.test.tsx`
- Modify: `desktop/src/components/ChatView.tsx`
- Modify: `desktop/src/App.tsx`

- [ ] **Step 1: 改造 `ToolCallCard.tsx` 支持 `truncated` 按需加载**
  - `ToolCallCard` 新增可选 prop：`onLoadFullItem?: (itemId: string) => Promise<void>`。
  - 内部维护 `const [loadingFull, setLoadingFull] = useState(false)` 与 `const [loadError, setLoadError] = useState<string | null>(null)`。
  - 新增 `triggerLoadFull()`：
    - 若 `!item.truncated || !onLoadFullItem || loadingFull` 则直接返回。
    - `setLoadingFull(true); setLoadError(null);`
    - `try { await onLoadFullItem(item.id); } catch (err) { setLoadError(err instanceof Error ? err.message : String(err)); } finally { setLoadingFull(false); }`
  - 点击展开按钮时：若即将变为 `open === true` 且 `item.truncated === true`，调用 `void triggerLoadFull()`。
  - 展开区域顶部：
    - 若 `loadingFull`：展示「正在加载完整内容…」。
    - 若 `loadError`：展示错误文案 + 「重试」按钮（点击再调 `triggerLoadFull()`）。
    - 若 `!loadingFull && !loadError && item.truncated`：展示「内容已截断」提示与「加载完整内容」按钮（防止未传入回调外的异常边缘态）。

- [ ] **Step 2: 经 `ChatView.tsx` 透传稳定 `onLoadFullItem` 到 `ToolCallCard`**
  - 在 `ChatViewProps` 新增可选 `onLoadFullItem?: (itemId: string) => Promise<void>`，透传至 `ToolCallRow` → `ToolCallCard`（确保 `ToolCallRow` 的 `React.memo` 不被内联函数破坏）。

- [ ] **Step 3: 在 `App.tsx` 实现 `loadFullToolItem` 并在手机端 `readItems` 携带 `compactToolCalls: true`**
  - 新增稳定 `useCallback` `loadFullToolItem(itemId: string)`：
    - 从 `sess.currentIdRef.current` 取当前 `threadId`，从 `clientRef.current` 取连接。
    - 调用 `client.request<{ item: Item }>("thread/readItem", { threadId, itemId })`。
    - 成功后调用 `store.view(threadId).session.upsertItems([res.item])` 并 `force((v) => v + 1)`。
  - 检查 `desktop/src/App.tsx` 中所有 6 处 `thread/readItems` 调用：
    - 凡是手机端（`isRemoteClient()`）发出的请求，统一附带 `compactToolCalls: true`。
    - 桌面端（非 remote）**不带** `compactToolCalls`，保持桌面现有测试和行为不变。
  - 检查 `desktop/src/App.test.tsx` 中是否对 `thread/readItems` 的 `params` 做了精确 `toEqual` 断言（例如 `toEqual({ threadId: "t1", limit: 10 })`），按手机端预期同步更新断言，确保桌面端用例不受影响。

- [ ] **Step 4: 编写 `ToolCallCard.test.tsx` 单元测试**
  - 截断卡片折叠态只展示工具名和摘要，不触发 `onLoadFullItem`。
  - 点击展开时调用 `onLoadFullItem(item.id)` 并显示「正在加载完整内容…」。
  - `onLoadFullItem` reject 时显示错误提示与「重试」按钮；点击「重试」再次调用并成功。
  - `truncated` 变为 `false`（由父组件替换 item）后不再显示截断/加载提示，渲染完整 `Input`/`Result`。
  - 未截断卡片展开时不调用 `onLoadFullItem`。

- [ ] **Step 5: 验证并 commit**
  - 运行 `cd desktop && npx vitest run src/components/ToolCallCard.test.tsx src/components/ChatView.test.tsx`。
  - 提交：`feat(desktop): request compactToolCalls on mobile and lazy-load full toolCall on expand`。

---

## Task 5: 前端 `initialize` 协商压缩 + 首屏 `readItems` 与 `listAll` 并行预取

**Files:**
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`
- Modify: `desktop/src/App.test.tsx`

- [ ] **Step 1: `initialize` 请求协商 gzip 压缩**
  - 在 `useHandshakeRecovery.ts` 阶段 1 `initialize` 请求中，当 `remote === true` 且 `supportsGzipDecompression()` 为 `true` 时，在参数里附带 `compression: ["gzip"]`（与现有 `resumeHints` 合并）。
  - 桌面端（`remote === false`）保持 `{}` 不变。

- [ ] **Step 2: 抽出纯函数 `planTailPrefetch` 并实现首屏并发预取**
  - 在 `useHandshakeRecovery.ts` 定义并导出纯函数与类型：
    ```ts
    export interface PrefetchedTail {
      threadId: string;
      mode: "tail" | "after";
      promise: Promise<ReadItemsResponse>;
    }
    export function planTailPrefetch(args: {
      remote: boolean;
      targetId: string | null;
      syncAction: SyncAction | undefined;
      hasCachedItems: boolean;
      lastServerItemId: string | null;
      limit: number;
    }): { threadId: string; mode: "tail" | "after"; params: Record<string, unknown> } | null
    ```
    规则：
    - `!remote || !targetId` → `null`
    - `syncAction === "drop"` → `null`
    - `syncAction === "none" && hasCachedItems && lastServerItemId` → `{ threadId: targetId, mode: "after", params: { threadId: targetId, afterItemId: lastServerItemId, limit, compactToolCalls: true } }`
    - 其余 → `{ threadId: targetId, mode: "tail", params: { threadId: targetId, limit, compactToolCalls: true } }`
  - 在 `useHandshakeRecovery.ts` 阶段 2（与 `listAllP` 同一拍）：
    - 计算 `targetId = sess.currentIdRef.current ?? readSelectedThread()`。
    - 若 `planTailPrefetch(...)` 返回非空 `plan`：
      - 同步发一条 `void client.request("thread/subscribe", { threadIds: [plan.threadId] }).catch(() => {})`（提前让实时流就位）。
      - 发起 `const prefetchP = client.request<ReadItemsResponse>("thread/readItems", plan.params)`，包装 `prefetchedTail: PrefetchedTail = { threadId: plan.threadId, mode: plan.mode, promise: prefetchP }`。
      - 为 `prefetchP` 挂一个防 unhandledRejection 的早落地回调：若 `prefetchP` 在 `listAll` 之前成功返回、且 `!isStale()`、且当前目标仍是 `plan.threadId`：
        - 立即应用到 `store.view(plan.threadId)`（`upsertItems` / `applyReadItemsResult`、写 usage/totals/paging、置 `syncState = "synced"`、标 `warm`），并 `force()` 刷新界面。
      - 若 `prefetchP` 失败，早落地分支静默吞掉（绝不触发握手失败/重连）。
  - 在 `listAll` 返回并选定目标 `pickId` 后：
    - 若 `prefetchedTail && pickId === prefetchedTail.threadId`：传给 `selectThread(pickId, { prefetched: prefetchedTail })`。
    - 在 `App.tsx` 的 `selectThread` 中：
      - 若传入 `prefetched` 且该 `threadId` 已被早落地标为 `warm`/`synced`：直接跳过重复 `thread/readItems`。
      - 若传入 `prefetched` 且仍在途：`await prefetched.promise` 复用同一个请求（失败时按原有失败态处理）。
      - 若 `pickId !== prefetchedTail?.threadId`（原目标已被删）：直接走常规 `selectThread(pickId)`。

- [ ] **Step 3: 编写单元测试覆盖所有并发与竞态场景**
  - `useHandshakeRecovery.test.ts`：
    1. `planTailPrefetch` 纯函数表驱动测试（桌面返回 `null`、`drop` 返回 `null`、`none`+缓存返回 `after`、冷开返回 `tail` 且含 `compactToolCalls: true`）。
    2. 手机端 `initialize` 携带 `compression: ["gzip"]`（当 `DecompressionStream` 存在时）；桌面端不携带。
    3. 手机端 `listAll` 挂起未返回时，`thread/readItems` 已并发发出；若 `readItems` 先返回，视图提前变为 `synced` 且渲染消息；随后 `listAll` 返回后不再发第二次 `thread/readItems`。
    4. 预取的 `threadId` 不在 `listAll` 列表里（或预取返回 `-32011 unknown_thread`）：握手不报错、平滑回落到列表第一条。
  - `App.test.tsx`：验证端到端冷开首屏不重复请求 `thread/readItems`。

- [ ] **Step 4: 全量前后端验证并 commit**
  - 前端：`cd desktop && npm test && npm run build`。
  - 后端：`cd yi-agent-rs && cargo fmt --all && just ci`。
  - 同步更新 `docs/project-management/` 对应模块进度（按 CLAUDE.md 规则）。
  - 提交：`feat(desktop): negotiate ws gzip and prefetch initial thread items in parallel with listAll`。

---

## 验收检查清单（实现完成后逐项核对）

- [ ] 后端 `cd yi-agent-rs && just ci` 24 项门禁全绿（含 `bindings-check`、`fmt-check`、`lint`、`msrv-check`）。
- [ ] 前端 `cd desktop && npm test && npm run build` 全绿。
- [ ] 真机/中继回归（可选手工复测）：手机端打开同一账号会话，对比「正在同步…」耗时明显缩短（预期从 8.5–13.5 s 降至 1.5–2.5 s），展开截断的 `ToolCallCard` 可加载完整 `Input`/`Result`。
