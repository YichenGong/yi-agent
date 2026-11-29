# 移动端 `thread/listAll` 条件请求（ETag）与前台探活超时调优设计

- 日期：2026-11-29
- 分支：`feat/mobile-list-etag`
- 范围：移动端弱网 / 高延迟公网中继场景下的两项短期代码优化：
  1. `thread/listAll` 条件请求（`ifNoneMatch` / ETag 304 语义）
  2. 前台探活超时 `FOREGROUND_PROBE_TIMEOUT_MS` 从 `1500ms` 调整为 `3500ms`

---

## 1. 背景与动机

在真机经公网中继连本机 Mac sidecar 的端到端实测中，小包 RPC 往返（手机 → 中继 → Mac → 中继 → 手机）耗时约 600ms（单程 ping 约 310ms）。在 9 个项目组、90 条会话的真实工作区规模下：

1. **会话列表重复全量拉取开销高**：`thread/listAll` 明文响应约 52–54 KB（gzip 后约 11 KB）。重连握手、从后台切回前台（`onSlotAlive`）、打开侧栏抽屉等高频路径都会触发 `thread/listAll`，即便服务端会话列表没有任何变化，也要全量回传数十 KB。在丢包乱序的公网中继链路上，单次全量拉取可长达数秒，拖慢首屏同步解除（「正在同步」阻塞发送）和切回前台后的交互恢复。
2. **前台探活超时过紧导致假死误判**：当前 `FOREGROUND_PROBE_TIMEOUT_MS = 1500`（`desktop/src/hooks/connectionLifecycle.ts`）。切回前台时探活发送 `initialize`（1 次完整双程 RTT ≈ 600ms），叠加网络抖动、iOS 恢复套接字调度或一次 TCP 重传即极易超过 1500ms。一旦误判连接假死，客户端会主动拆断健康连接并触发全量重连与握手，反而引入多轮不必要的 RTT 和传输。

本设计用两项小而独立的改动消除上述浪费，且不引入新的后台状态或破坏性协议变更：

- 为 `thread/listAll` 增加可选的 `ifNoneMatch` 条件请求，列表未变化时服务端返回 ~55 字节的 `{ "unchanged": true, "etag": "..." }`，把重连/切前台/开抽屉场景下无变化时的列表拉取从 11–54 KB 降到 1 个 RTT + 55 字节。
- 将 `FOREGROUND_PROBE_TIMEOUT_MS` 调整为 `3500` ms，消除高 RTT 中继下健康连接被误判假死的问题，同时保留对真正半开 TCP 连接的快速收敛。

---

## 2. 设计一：`thread/listAll` 条件请求（ETag）

### 2.1 协议定义

#### 请求参数

`thread/listAll` 新增可选字段 `ifNoneMatch`：

```json
{ "ifNoneMatch": "v1:a1b2c3d4e5f67890" }
```

- 缺省、`null` 或空字符串时，服务端按原有行为返回完整列表，同时附带 `etag`。
- 非空字符串时，服务端与本次构造结果计算出的 `etag` 做精确字符串比对。

#### 响应格式

两种互斥形态，均携带 `etag`：

1. **未变化（命中 `ifNoneMatch`）**：
   ```json
   { "unchanged": true, "etag": "v1:a1b2c3d4e5f67890" }
   ```
2. **全量（未传 `ifNoneMatch` 或不匹配）**：
   ```json
   { "groups": [ ... ], "pinned": [ ... ], "etag": "v1:a1b2c3d4e5f67890" }
   ```

#### 双向向后兼容

| 组合 | 行为 |
|---|---|
| 新客户端 → 旧服务端 | 旧服务端忽略未知字段 `ifNoneMatch`，照常返回 `{ groups, pinned }`（无 `etag`、无 `unchanged`）。客户端按全量路径处理，并将 `listEtagRef` 置为 `null`。 |
| 旧客户端 → 新服务端 | 旧客户端传 `{}`，新服务端返回 `{ groups, pinned, etag }`。旧客户端忽略多余的 `etag` 字段，完全兼容。 |
| 新客户端 → 新服务端 | 首次无 ETag 拉全量并记住 `etag`；后续列表无变化时命中 `unchanged: true`，零列表数据回传。 |

### 2.2 服务端实现（`yi-agent-app-server`）

文件：`yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`

1. **参数解析**：在 `handle` 入口读取 `params.get("ifNoneMatch").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string)`，传入 `tokio::task::spawn_blocking`。
2. **ETag 计算**：
   - 沿用现有 `build_list_all_response(&dirs, &workspaces, &statuses, seed_lead)` 构造完整的 `{ "groups": ..., "pinned": ... }` `serde_json::Value`。
   - 对该 `Value` 序列化后的字节（`serde_json::to_vec(&payload)`）计算 `SHA-256`（crate 已有直接依赖 `sha2 = "0.10"`，无需新增依赖），取摘要前 8 字节（16 位小写 hex），拼成格式 `"v1:<16-hex>"`。
   - **确定性说明**：`serde_json::Value::Object` 底层为 `BTreeMap`（未启用 `preserve_order`），字段键按字典序稳定输出；`groups`、`threads`、`pinned` 均按既定排序规则确定性生成。因此只要列表内容（含标题、标签、分组、运行状态、`updated_at` 等全部对外字段）未变化，ETag 严格稳定；任意字段变化（含 `status` 从 `running` 变 `idle`、标题/标签更新、分组变动、新增/删除会话）都会改变摘要，绝不会漏变更。
   - **性能说明**：本设计解决的是公网中继传输瓶颈（数秒级），服务端本地序列化 + SHA-256 约 50 KB 数据耗时在亚毫秒级，不引入额外内存缓存或失效逻辑，避免状态同步 bug。
3. **响应分支**：
   - 若 `if_none_match.as_deref() == Some(etag.as_str())`，返回 `json!({ "unchanged": true, "etag": etag })`。
   - 否则在 `payload` 的顶层对象上写入 `"etag": etag`，返回完整对象。

### 2.3 客户端缓存与状态流转（`desktop/src`）

#### 1. 列表缓存（`desktop/src/lib/sessionCache.ts`）

- `ThreadListCache` 新增可选字段 `etag?: string`，保持 `THREAD_LIST_CACHE_VERSION = 1`（现有缓存无缝兼容，缺省视为无 `etag`）。
- `parseListCache`：若原始对象中的 `etag` 为非空字符串则保留，否则省略。
- `writeListCache` 新增可选参数 `etag?: string | null`（放在既有 `key` 参数之后或通过可选尾参，不破坏现有调用点）：
  - **截断保护**：`capListCache` 在会话总数超过 `LIST_CACHE_MAX_THREADS` 时会截断列表（`truncated === true`）。此时落盘的列表只是服务端全量的真子集，**绝不能**附带 `etag` 写入缓存——否则冷启从缓存恢复截断列表后，拿着全量的 `etag` 命中 304，被截断的会话将一直无法恢复。规则：`truncated ? undefined : (etag || undefined)`。

#### 2. 状态持有与失效（`desktop/src/hooks/useSessionState.ts`）

- 新增 `listEtagRef = useRef<string | null>(initialListCache?.etag ?? null)`，并通过 hook 返回值暴露给 `useHandshakeRecovery`（与 `groupsRef` / `pinnedRef` 同风格）。
- **失效规则**（确保不会拿 A 服务端的 ETag 去问 B 服务端，或拿就地改写后的陈旧 ETag 误命中）：
  1. `pairingVersion` 变化（重配 / 切换远端主机）时，清空 `listEtagRef.current = null`。
  2. 收到全量 `thread/listAll` 响应时，更新 `listEtagRef.current = typeof r.etag === "string" && r.etag.length > 0 ? r.etag : null`。
  3. 桌面端切换槽位或本地连接切换时，若 `groups`/`pinned` 为空，防御条件自动不带 `ifNoneMatch`。
  4. **就地更新不破坏一致性**：`thread/titleChanged` 与 `thread/tagChanged` 仅通过 `applyTitleChange` / `applyTagChange` 就地修改内存中的 `groups`/`pinned`，不改变 `listEtagRef`。服务端对应数据已变更，下次携带旧 `etag` 请求必然未命中并返回新全量与新 `etag`；若在通知到达前已有请求命中 304，说明服务端尚未变，与本地状态仍一致。

#### 3. 请求前防御条件（公共规则）

在 `refreshThreads` 与 `useHandshakeRecovery` 中，发送 `thread/listAll` 前统一按以下条件决定是否携带 `ifNoneMatch`：

```ts
const hasLocalList =
  sess.groupsRef.current.length > 0 || sess.pinnedRef.current.length > 0;
const ifNoneMatch =
  isRemoteClient() && hasLocalList && sess.listEtagRef.current
    ? sess.listEtagRef.current
    : undefined;
const params = ifNoneMatch ? { ifNoneMatch } : {};
```

- 仅远端客户端（`isRemoteClient()`）启用条件请求；桌面端本地连接走 stdio，无公网传输开销，保持全量拉取，不改变任何桌面端行为。
- 仅当本地内存确实有非空列表（`groups.length > 0 || pinned.length > 0`）且 `etag` 有效时才携带 `ifNoneMatch`。若本地列表为空（首次启动、重配后、或缓存损坏），即使残留了任何标记也绝不发 `ifNoneMatch`，防止命中 304 后界面卡在空列表。

#### 4. `refreshThreads` 处理 304（`desktop/src/hooks/useSessionState.ts`）

- 响应类型扩展为联合类型：
  ```ts
  type ListAllResponse =
    | { unchanged: true; etag?: string }
    | { unchanged?: false; groups: WorkspaceGroup[]; pinned?: ThreadSummary[]; etag?: string };
  ```
- 收到响应后仍先校验 `if (rpc() !== c) return null;`。
- 若 `r.unchanged === true`：
  - 若回包带了非空 `r.etag`，同步 `listEtagRef.current = r.etag`。
  - **跳过** `setGroups`、`setPinned`、`store.seed`、`writeListCache`（避免无意义 React 重渲染与磁盘写）。
  - 直接返回 `groupsRef.current`（满足调用方对 `WorkspaceGroup[] | null` 返回值的契约）。
- 否则按全量路径更新 `groups`、`pinned`、`store.seed`、`listEtagRef.current`，并把 `etag` 传入 `writeListCache`。
- **并发合并说明**：`inFlightRefreshRef` 仍合并同一 client 上并发的 `refreshThreads()`。若某次写操作完成后调用 `refreshThreads()`，服务端数据已变化，旧 `etag` 必然不命中并拉回最新全量。

#### 5. 握手恢复处理 304（`desktop/src/hooks/useHandshakeRecovery.ts`）

- `listP` 发 `thread/listAll` 时使用上述公共条件决定是否带 `ifNoneMatch`。
- 若 `list.unchanged === true`：
  - 防御兜底：若此时 `sess.groupsRef.current` 和 `sess.pinnedRef.current` 意外均为空（极端竞态），清掉 `listEtagRef.current = null` 并立即补发一次无 `ifNoneMatch` 的全量 `thread/listAll`。
  - 正常命中：
    - 更新 `sess.listEtagRef.current`（若回包带有效 `etag`）。
    - **跳过** `sess.setGroups`、`sess.setPinned`、`writeListCache`。
    - 仍调用 `store.seed(currentGroups.flatMap((g) => g.threads))`：冷启首屏恢复时 `groups` 来自 `initialListCache`，但 `store` 可能尚未被完整 seed（特别是被缓存但未打开过的会话元信息），一次纯内存 `store.seed` 成本极低，能保证冷启 304 与全量路径在 `ThreadStore` 状态上完全等价。
    - 正常推进后续握手步骤：`perf.markList()` → `setListSynced(true)` → `resetAttempt()` → `connectRemoteTargets(client)` → `selectThread`（用当前内存的 `groups`/`pinned` 判断 `kept` 与默认选中项）→ `ensureLeadBackfill`。
- 若为全量响应：与现有逻辑一致，同时更新 `sess.listEtagRef.current` 并将 `etag` 传入 `writeListCache`。

---

## 3. 设计二：调宽前台探活超时

文件：`desktop/src/hooks/connectionLifecycle.ts`

- 将 `FOREGROUND_PROBE_TIMEOUT_MS` 从 `1500` 调整为 `3500`。
- 更新常量注释，写明取值依据：
  - 实测经公网中继单次 `initialize` 往返约 600ms，叠加上行/下行抖动或单次 TCP 重传常达 1.5–2.5s，`1500ms` 容易把健康连接误判为假死并触发全量重连。
  - `3500ms` 可覆盖高延迟中继下的正常抖动与单次重传，同时对真正的半开连接仍能在 ~3.5s 内收敛触发重连。
- 现有调用点（`desktop/src/App.tsx` 与 `desktop/src/App.test.tsx`）均直接引用 `FOREGROUND_PROBE_TIMEOUT_MS` 常量，无硬编码 `1500`，改动自动生效。

---

## 4. 测试计划

### 4.1 Rust 单元测试（`yi-agent-app-server`）

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`（或同模块测试文件）新增测试：
1. 不传 `ifNoneMatch`：返回完整 `groups`、`pinned` 与 `"v1:<16-hex>"` 格式的 `etag`，不含 `unchanged`。
2. 连续两次无变更请求：生成的 `etag` 完全一致；第二次携带该 `etag` 作为 `ifNoneMatch` 时，返回 `{ "unchanged": true, "etag": "<same>" }`，且不包含 `groups`/`pinned`。
3. 任意列表内容变化（如新增会话、改标题/标签、运行状态变化）后，携带旧 `ifNoneMatch` 请求：未命中，返回新的完整 `groups`/`pinned` 与不同的 `etag`。
4. 传入空字符串或错误格式的 `ifNoneMatch`：按未命中处理，返回完整列表与 `etag`。

### 4.2 前端单元测试（`desktop` / Vitest）

1. `desktop/src/lib/sessionCache.test.ts`：
   - 未截断时 `writeListCache` 保存 `etag`，`readListCache` 完整读回。
   - 发生截断（`truncated === true`）时 `writeListCache` **不**写入 `etag`，读回时 `etag` 为 `undefined`。
   - 兼容无 `etag` 的旧版 v1 缓存。
2. `desktop/src/hooks/useSessionState.test.tsx`：
   - 远端模式下，首次 `refreshThreads` 不带 `ifNoneMatch`，记住返回 `etag`；第二次携带 `{ ifNoneMatch }`。
   - 命中 `unchanged: true` 时返回现有 `groups`，不触发额外的 `store.seed` 或缓存覆盖。
   - `pairingVersion` 递增后清空 `etag`，下一次请求不再携带旧 `ifNoneMatch`。
   - 桌面端（非远端）不携带 `ifNoneMatch`。
3. `desktop/src/hooks/useHandshakeRecovery.test.ts`：
   - 远端冷启带初始缓存 `etag` 时，握手 `thread/listAll` 携带 `{ ifNoneMatch }`；服务端返回 `{ unchanged: true, etag }` 后，`setListSynced(true)`、`resetAttempt()`、`store.seed`、`selectThread` 均正常完成。
   - 服务端返回无 `etag` 的旧格式响应时，按全量处理且不报错。
4. `desktop/src/hooks/connectionLifecycle.test.ts` / `desktop/src/App.test.tsx`：
   - 确认 `FOREGROUND_PROBE_TIMEOUT_MS` 为 `3500`，所有既有前台探活测试全绿。

---

## 5. 不在本次范围内（后续独立推进）

- 公网中继 VPS 开启 TCP BBR（纯运维配置，不涉及本仓代码）。
- Mac 端 `/Applications/yi-agent.app` 重新构建升级以启用已合入 `main` 的 WS gzip 与 `compactToolCalls` 优化。
- 若后续仍需进一步压缩首屏或列表变更时的增量流量，再考虑增量变更接口或分页。
