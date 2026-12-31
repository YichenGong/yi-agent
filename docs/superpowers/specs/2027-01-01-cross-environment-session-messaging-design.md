# 跨环境普通会话互聊设计（Cross-Environment Session Messaging）

日期：2027-01-01
状态：已确认
模块：`yi-agent-app-server`、`desktop`

---

## 1. 背景与目标

当前 `yi-agent` 的普通会话互聊（`list_sessions` / `send_to_session`）仅在单个 `app-server` 进程内生效：本机会话只能发现并联系本机其他项目的会话，远端服务器上的会话也只能联系同一台服务器上的会话，本机与服务器之间（或两台不同服务器之间）无法直接互通。

实际研发场景中，用户经常在桌面端同时打开本机项目与一台或多台远端服务器项目（例如本机改前端/脚本、远端 GPU/编译机跑训练或后端服务），希望两端会话能像同机跨项目一样直接发现并异步互发消息。

### 1.1 目标

1. **桌面端前端轻量中继（方案 1）**：复用桌面端 `ClientRegistry` 已经维护的本机（`local`）与各远端服务器（profile id）双向 JSON-RPC 连接，不新开端口、不新增守护进程、不改动 SSH 隧道与 Tauri Rust `bridge.rs` 底层转发。
2. **本机与多服务器统一互通**：本机 <-> 服务器、服务器 A <-> 服务器 B 走同一套路由，地位完全对等。
3. **工具无感统一与完全向后兼容**：
   - `list_sessions` 默认返回所有已连接环境的普通会话，并标明环境标识与名称。
   - `send_to_session` 新增可选参数 `environment`，省略或指向当前环境时完全走原进程内 `PeerInbox` 快路径。
4. **复用既有投递底座与气泡能力**：跨端投递到达目标 `app-server` 后复用现有 `PeerInbox` / `handle_peer_message`（热插话、空闲唤醒、冷启动恢复历史、拦截组长/看板卡片）；跨端来信前缀兼容并扩展前端 `IncomingSessionBubble` 的环境徽标与跨槽位跳转。
5. **优雅降级**：旧客户端或无头模式未声明 `peerRelay: true` 时，自动退化为仅当前环境互聊，零回归。

### 1.2 非目标

- 不支持桌面端关闭后的后台服务器直连/独立中继（桌面端在线是本方案前提；目标环境未连接时返回明确可读错误）。
- 不提供跨端同步阻塞等待回复模式，仍坚持异步投递语义。
- 不提供跨端直接读取对方历史消息的工具。
- 不将项目组长会话或看板卡片会话纳入跨端收发范围。

---

## 2. 架构拓扑与握手协商

### 2.1 整体拓扑

```text
[本机 app-server (slot: local)]    <-- JSON-RPC 双向通道 -->  [Desktop 前端 Hub (peerRelay)]
[服务器 A app-server (slot: srv-a)] <-- JSON-RPC 双向通道 -->          │
[服务器 B app-server (slot: srv-b)] <-- JSON-RPC 双向通道 -->          ┘
```

桌面端前端 `ClientRegistry` 已为每个已连接槽位持有独立的 `RpcClient`，`bridge.rs` 的 `rpc_respond` 命令已接收通用 `serde_json::Value`，因此 Tauri Rust 侧无需新增任何命令或状态机。

### 2.2 `initialize` 握手协商

桌面端在连接任意槽位发送 `initialize` 请求时，在 `params` 中附带可选字段：

```json
{
  "peerRelay": true,
  "slotId": "local",
  "slotLabel": "本机"
}
```

- 远端槽位对应填入该远端配置的 `profile.id` 作为 `slotId`，显示名（`profile.name` 或 `host`）作为 `slotLabel`。
- `app-server` 解析上述字段存入进程内共享的 `PeerRelayState`（`Arc<RwLock<PeerRelayConfig>>`）：
  - `enabled: bool`（缺省 `false`）
  - `slot_id: String`（缺省 `"local"`）
  - `slot_label: String`（缺省 `"local"`）
- 仅当 `enabled == true` 时，`app-server` 才会向客户端发起 `peer/listRemoteSessions` 或 `peer/forwardMessage` 反向请求。未携带 `peerRelay: true` 的旧客户端或无头模式完全退化为原有同环境行为。

---

## 3. 模型侧工具契约

### 3.1 `list_sessions`

- **入参 Schema 增量**：在原有 `project`、`limit` 基础上新增可选字段：
  ```json
  "environment": {
    "type": "string",
    "description": "Optional case-insensitive substring filter matched against environment id or label (e.g. 'local' or server name)."
  }
  ```
- **返回行增量**：每条会话对象在原有 `thread_id`、`title`、`cwd`、`project`、`status`、`updated_at` 基础上增加：
  ```json
  {
    "environment": "local",
    "environment_label": "本机",
    "is_current_environment": true
  }
  ```
- **合并与排序**：合并当前环境与桌面端汇总的其他环境结果，按 `updated_at` 倒序排列并截断至 `limit`（默认 30，上限 100）。

### 3.2 `send_to_session`

- **入参 Schema 增量**：新增可选字段 `environment`：
  ```json
  "environment": {
    "type": "string",
    "description": "Optional target environment id (from list_sessions, e.g. 'local' or remote server id). Omit or set to current environment for local delivery. When replying to a cross-environment message prefixed with '<env>:<thread_id>', pass '<env>' here."
  }
  ```
- **路由规则**：
  - `environment` 为 `None`、空串、或等于当前 `PeerRelayConfig.slot_id`：走原有本地 `PeerInbox`，行为 100% 不变。
  - `environment` 为其他值：
    - 若 `peerRelay` 未开启：直接返回错误 `"当前客户端不支持跨环境会话互聊，仅支持向当前环境内的会话发送消息。"`。
    - 否则读取当前会话标题与项目名，向客户端发 `peer/forwardMessage` 反向请求（超时 15 秒）并透传回执。

---

## 4. JSON-RPC 协议扩展

复用现有 JSON-RPC 2.0 双向通道，新增 2 个普通 RPC 与 2 个反向请求（`ReverseRequest`）。

### 4.1 Client -> Server（普通 RPC，新增 `Domain::Peer`）

#### 1) `peer/listSessions`
- **用途**：由桌面端 Hub 调用，查询目标 `app-server` 下的可对话普通会话。
- **Params**：`{ "project"?: string, "limit"?: number }`（`limit` 默认 30，范围 1..=100）。
- **Result**：
  ```json
  {
    "sessions": [
      {
        "thread_id": "thread-...",
        "title": "后端 API",
        "cwd": "/srv/app",
        "project": "app",
        "status": "idle",
        "updated_at": 1767200000
      }
    ]
  }
  ```
- **说明**：直接复用 `peer_messaging::scan_local_sessions(...)` 公共扫描函数（不排除任意 `self_thread_id`，排除组长与驱动 worktree）。若 `peer_gate` 未开启则返回空列表或明确错误。

#### 2) `peer/deliverMessage`
- **用途**：由桌面端 Hub 调用，将来自外部环境的跨端消息投递给本 `app-server` 内的目标普通会话。
- **Params**：
  ```json
  {
    "from_environment": "local",
    "from_environment_label": "本机",
    "from_thread_id": "thread-abc",
    "from_title": "前端调整",
    "from_project": "web",
    "to_thread_id": "thread-xyz",
    "message": "接口字段改好了吗？"
  }
  ```
- **Result**：`{ "receipt": "消息已投递到会话 ..." }`（成功），或 JSON-RPC error（消息为空、目标不存在、目标是组长/看板卡片、互聊未开启等）。
- **说明**：通过扩展后的 `PeerMessageRequest` 投入目标 `app-server` 的 `PeerInbox`，由主循环 `handle_peer_message` 统一校验与投递。

### 4.2 Server -> Client（反向请求 `ReverseRequest`）

`app-server` 新增独立的反向请求等待表 `PendingPeerRequests = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>>`，请求 ID 使用 `peer-req-<seq>` 前缀，与审批请求 `perm-<seq>` 完全隔离。主循环在收到 `ClientResponse` 时，若 `resp.id` 命中 `pending_peer_requests` 则直接完成对应 `oneshot`（不进入审批广播逻辑）。

#### 3) `peer/listRemoteSessions`
- **发起方**：`ListSessionsTool`（当 `peerRelay == true` 时）。
- **超时**：**5 秒**（`PEER_LIST_REMOTE_TIMEOUT`）；超时或失败时静默降级为仅返回当前环境会话（并打印 stderr 日志），不导致 `list_sessions` 整体报错。
- **Params**：`{ "project"?: string, "environment"?: string, "limit": number }`
- **Client 响应 Result**：
  ```json
  {
    "sessions": [
      {
        "environment": "prod-gpu",
        "environment_label": "GPU 服务器",
        "thread_id": "thread-xyz",
        "title": "训练任务",
        "cwd": "/data/train",
        "project": "train",
        "status": "running",
        "updated_at": 1767200100
      }
    ]
  }
  ```

#### 4) `peer/forwardMessage`
- **发起方**：`SendToSessionTool`（当目标 `environment != 当前 slot_id` 且 `peerRelay == true` 时）。
- **超时**：**15 秒**（`PEER_ACTION_TIMEOUT`）。
- **Params**：
  ```json
  {
    "from_thread_id": "thread-abc",
    "from_title": "前端调整",
    "from_project": "web",
    "to_environment": "prod-gpu",
    "to_thread_id": "thread-xyz",
    "message": "请帮我看下训练日志"
  }
  ```
- **Client 响应 Result**：
  - 成功：`{ "ok": true, "receipt": "..." }`
  - 业务失败：`{ "ok": false, "error": "目标环境 \"prod-gpu\" 未连接，请先在桌面端连接后再重试。" }`

使用 `{ ok, receipt?, error? }` 包装在 JSON-RPC `result` 中返回，这样无需改动 `bridge.rs` 的 `rpc_respond`（只发 `result` 字段），前端与 Rust 侧都极其简洁。

---

## 5. 来源前缀格式与前端气泡兼容

### 5.1 来源前缀格式

- **同环境来信**（`from_environment` 为 `None`）：保持原样不变：
  ```text
  [来自会话 <thread_id> | <title> @ <project>] <message>
  ```
- **跨环境来信**（`from_environment` 为 `Some(env)`）：首段使用 `<from_environment>:<thread_id>`：
  ```text
  [来自会话 <from_environment>:<thread_id> | <title> @ <project>] <message>
  ```
- **无歧义保证**：`ProfileKey`（`local` 或 `[a-z0-9_-]+`）与 `thread_id`（`thread-...`）均不含 `:`，前后段拆分零歧义。

### 5.2 前端解析与跨槽位跳转

- 更新 `desktop/src/lib/incomingSessionMessage.ts`：
  - `IncomingSessionOrigin` 的 `peer` 分支新增可选字段 `environment?: string`。
  - `parsePeerHeader` 检查首段 `rawId`：若包含 `:`，按首个 `:` 拆出 `environment` 与 `threadId`（两侧均非空才生效）；否则保持 `environment: undefined`。
- 更新 `desktop/src/components/IncomingSessionBubble.tsx`：
  - 若 `origin.environment` 存在，在来源徽标中展示环境名（通过可选的 `environmentLabelOf(env)` 或直接展示 `origin.environment`）。
  - `onOpenThread` 扩展为 `(threadId: string, environment?: string) => void`：点击跨环境来信的跳转按钮时，若 `environment` 与当前槽位不同，桌面端先切换到目标槽位再选中该会话。

---

## 6. 桌面端 Hub 中继与防循环熔断

在 `desktop/src/lib/peerRelay.ts` 中实现独立的纯逻辑模块 `PeerRelayHub`，由 `App` / `connectionLifecycle` 挂载：

1. **订阅所有槽位的反向请求**：
   - 放宽 `Transport.respond(id: string, result: unknown)` 类型定义（底层 `tauriTransport` 与 `wsTransport` 发送任意 JSON 对象）。
   - 在 `RpcClient` 新增通用反向请求分发（区分审批请求 `item/toolCall/requestApproval` 与跨端中继请求 `peer/listRemoteSessions`、`peer/forwardMessage`），避免中继请求误入审批弹窗列表。
2. **`handleListRemoteSessions(sourceSlot, params)`**：
   - 遍历 `clientRegistry.keys()`，跳过 `sourceSlot` 与未处于 connected 状态的槽位。
   - 若指定了 `params.environment` 过滤，先按 `slotId` / `slotLabel` 大小写不敏感子串过滤目标槽位，跳过不匹配的槽位减少无谓 RPC。
   - 用 `Promise.allSettled` 并行调用各目标槽位的 `peer/listSessions`（每槽位 3 秒内控超时），聚合成功结果并附加 `environment`、`environment_label`，按 `updated_at` 倒序返回。
3. **`handleForwardMessage(sourceSlot, params)`**：
   - 校验目标槽位存在且已连接；未连接直接返回 `{ ok: false, error: '目标环境 "<env>" 未连接，请先在桌面端连接后再重试。' }`。
   - 构造无序跨端会话对键 `pairKey(sourceSlot + ":" + from_thread_id, to_environment + ":" + to_thread_id)`，检查跨端熔断计数（上限 `PEER_MAX_AUTO_EXCHANGES = 6`）；超限直接返回 `{ ok: false, error: "已达到与目标会话的连续自动交互上限（6 次），为防止循环已暂停自动投递，请等待用户介入。" }`。
   - 由桌面端权威注入 `from_environment = sourceSlot` 与 `from_environment_label = labelOf(sourceSlot)`，调用目标槽位的 `peer/deliverMessage`。
   - 投递成功后计数 +1，返回 `{ ok: true, receipt }`；失败则不递增计数，返回 `{ ok: false, error }`。
4. **熔断重置**：
   - 用户在桌面端对 `(slot, threadId)` 发起新消息（`turn/start`）或删除该会话时，调用 `peerRelayHub.resetThread(slot, threadId)` 清除所有包含 `slot:threadId` 的计数对。

---

## 7. 边界、错误与降级矩阵

| 场景 | 行为 |
|---|---|
| 目标服务器未连接 / 刚断线 | `list_sessions` 跳过该槽位；`send_to_session` 立即返回明确“未连接”错误，不等待 15 秒超时 |
| 某台远端服务器高延迟卡住 | `list_sessions` 中单槽位 3 秒超时跳过，不阻塞其余在线环境；总体 5 秒超时降级为仅返回本地会话 |
| 目标 `app-server` 是旧版本（无 `peer/listSessions` / `peer/deliverMessage`） | `list_sessions` 忽略该槽位 `Method not found`；`send_to_session` 返回可读错误提示升级远端版本 |
| 客户端未声明 `peerRelay: true`（CLI/无头/旧桌面端） | `app-server` 不发任何反向请求，`list_sessions` 与 `send_to_session` 100% 保持原同环境行为 |
| 跨端自发（`to_environment == current_slot && to_thread_id == self`） | 走本地快路径被原自发校验拒绝：“不能向当前会话自身发送消息。” |
| 目标是组长或看板卡片会话 | 由目标 `app-server` 的 `handle_peer_message` 拦截并返回既有拒绝文案 |

---

## 8. 测试策略

1. **Rust 单测与集成测试（`yi-agent-app-server`）**：
   - `peer_messaging`：`format_peer_message_with_env` 跨端前缀与同端前缀兼容性；`scan_local_sessions` 扫描过滤；`ListSessionsTool` / `SendToSessionTool` 在 `peerRelay=false` 时不发反向请求、在 `peerRelay=true` 时正确路由本地快路径与跨端反向请求及超时降级。
   - `server/tests/peer_messaging.rs`：端到端测试 `initialize` 写入 `peerRelay`/`slotId`/`slotLabel`、`peer/listSessions`、`peer/deliverMessage`（热插话/热空闲/冷启动/拒绝组长与看板）、以及 `ClientResponse` 按 `peer-req-` 前缀路由到 `pending_peer_requests` 而不触发审批通知。
2. **前端单测（`desktop`）**：
   - `desktop/src/lib/peerRelay.test.ts`：覆盖多槽位并行汇总、单槽位超时/失败容错、`environment` 过滤、跨端转发、离线槽位立即报错、6 次熔断拦截与 `resetThread` 重置。
   - `desktop/src/lib/incomingSessionMessage.test.ts`：覆盖 `<env>:<thread_id>` 跨端前缀解析、向后兼容无冒号同端前缀、含冒号边界用例。
   - `desktop/src/lib/rpc.test.ts`：覆盖反向请求按 `method` 分发（审批仍进 `onApproval`，`peer/*` 进通用反向请求处理器而不触发审批弹窗）。
