# CES Demo 服务端取消推理（Server-Side Stop）设计

## 1. 背景与目标

CES 现场对外展示的单机推理服务（xLMServer，例如 `http://10.79.11.79:12345/v1` 上的 `qwen3_8_flash_next_125b`）为**单并发**架构：同一时刻只能执行一个推理请求。

当前问题：
- 用户在对话生成中途点击 **Stop** 时，YiAgent 仅取消本地 `CancellationToken` 并直接丢弃 HTTP 连接。
- xLMServer 的模型 Worker 仍会继续跑完剩余解码；此时用户立刻发送下一条请求，服务端会返回 `429 rate limited`，体验中断。

xLMServer 已实现服务端取消接口（见《xLMServer HTTP 接口说明》第 10 章），并在 `10.79.11.79:12345` 上实测通过：
- 发起推理请求时携带唯一 `X-Request-Id: <id>`，服务端生成的完整响应 ID 按协议固定带前缀：
  - Chat Completions（`/v1/chat/completions`）：`chatcmpl-<id>`
  - Responses（`/v1/responses`）：`resp_<id>`
  - Anthropic Messages（`/v1/messages`）：`msg_<id>`
- 另开 HTTP 连接发送 `POST <origin>/abort_requests`，Body 为 `{"request_ids":["<wire_id>"]}`，返回 `204 No Content`。
- 原连接须在取消期间**保持打开并读取至结束**（不要先断开原连接）；实测约 1.0–1.3 秒内原 SSE 提前 EOF（无 `[DONE]`）或返回 `409` / `response.failed`，随后立即发起新请求返回 `200 OK` 无 `429`。

目标：
1. **仅在 CES Demo 模式（`ces_demo_enabled`）开启时激活**，非 CES 模式保持零额外请求、零额外请求头、0ms Stop 响应。
2. **自动探测服务端取消能力**并按 `base_url` 进程级缓存，无需用户手动配置。
3. **Stop 同步等待短超时确认（方案 A）**：点击 Stop 后立即冻结 UI 输出、保活原连接、发起 `POST /abort_requests` 并继续静默 drain 原流，最多等待 3 秒；确认取消或超时后再断开连接并结束 turn。

---

## 2. 架构与模块边界

改动跨越 3 个 crate，严格保持现有单向依赖（`yi-agent-runtime` → `yi-agent-llm` → `yi-agent-core`）：

```
yi-agent-runtime (bootstrap::build_provider)
   │ 注入 只读开关 Arc<dyn Fn() -> bool + Send + Sync>
   │ 绑定 crate::ces_demo_gate::is_process_ces_demo_enabled
   ▼
yi-agent-llm (OpenaiProvider / AnthropicProvider + server_abort.rs)
   │ 1) 开关开启且未判为 Unsupported 时，附加 X-Request-Id 并登记 inflight[id -> wire_id]
   │ 2) 实现 Provider::abort_request(&self, request_id) -> bool
   │ 3) 按 base_url 维护进程级 AbortCapability 缓存 (Unknown / Supported / Unsupported)
   ▼
yi-agent-core (ProviderRequest, Provider trait, agent.rs::consume_think_stream)
   │ 1) 每次 think 调用生成唯一 request_id (yi-<uuid_v4>)
   │ 2) 监听 cancel_token 时：停止向 UI 推送 + 保活原连接 + abort_request + 短超时静默 drain
```

### 2.1 `yi-agent-core`
- `ProviderRequest` 新增可选字段：
  ```rust
  pub request_id: Option<String>,
  ```
- `Provider` trait 新增带默认实现的方法：
  ```rust
  /// 向支持服务端取消的推理端点发送中止指令。
  ///
  /// 返回 `true` 表示确实向服务端发出了取消请求且服务端已受理（2xx），调用方应短暂
  /// 保活原连接并静默 drain 至 EOF 以等待服务端释放并发槽位；
  /// 返回 `false` 表示未发送（未开启开关、端点不支持、请求不在途或网络/状态异常），
  /// 调用方可立即断开原连接，零额外延迟。
  async fn abort_request(&self, _request_id: &str) -> bool {
      false
  }
  ```
- `agent.rs`：
  - 新增常量 `SERVER_ABORT_DRAIN_TIMEOUT: Duration = Duration::from_secs(3)`。
  - 在 `build_think_request`（或 `consume_think_stream` 入口）为每次逻辑请求生成唯一 `request_id`（`format!("yi-{}", uuid::Uuid::new_v4())`）。
  - 在 `consume_think_stream` 的两个 `tokio::select!` 取消分支（等待响应头阶段 & 流式接收阶段）编排服务端取消与短超时 drain。

### 2.2 `yi-agent-llm`
- 新增独立模块 `src/server_abort.rs`，封装全部服务端取消状态与 HTTP 逻辑：
  - `AbortCapability` 枚举：`Unknown`、`Supported`、`Unsupported`。
  - 进程级缓存：`AbortCapabilityCache = &'static Mutex<HashMap<String, AbortCapability>>`（与 `openai::channel::channel_cache()` 同构，键为归一化后的 `base_url`）。
  - `InflightTracker`：每个 Provider 实例一份，用 `Arc<Mutex<HashMap<String, String>>>` 记录在途的 `request_id -> wire_id` 映射；配合流包装器（`InflightGuardStream`）在流结束或 drop 时自动清理，避免泄漏。
  - `ServerAbortConfig` / 开关类型：`pub type ServerAbortGate = Arc<dyn Fn() -> bool + Send + Sync>;`。
  - `abort_requests_url(base_url: &str) -> String`：推导 `<root>/abort_requests`。
  - `send_abort_request(...) -> bool`：发 `POST <root>/abort_requests`（短超时 2 秒），携带与主请求完全一致的鉴权头，按响应码更新进程级能力缓存。
- `OpenaiProviderOpts` 与 `AnthropicProviderOpts` 各新增可选字段：
  ```rust
  pub server_abort_enabled: Option<crate::server_abort::ServerAbortGate>,
  ```
  未传入时默认为 `None`（视作关闭，CLI/单测零副作用）。

### 2.3 `yi-agent-runtime`
- `bootstrap::build_provider` 在构造 `OpenaiProvider` 与 `AnthropicProvider` 时传入：
  ```rust
  server_abort_enabled: Some(Arc::new(crate::ces_demo_gate::is_process_ces_demo_enabled)),
  ```
- 因为每次请求与取消实时读取该原子开关，用户在桌面端设置页热切换 CES Demo 时立即生效，无需重启或重建 Provider。

---

## 3. 关键行为与协议细节

### 3.1 端点 URL 推导规则
`abort_requests_url(base_url)`：
1. 去掉 `base_url` 尾部所有 `/`；
2. 若以 `/v1` 结尾，剥离 `/v1`；
3. 拼接 `/abort_requests`。

示例：
- `http://10.79.11.79:12345/v1` → `http://10.79.11.79:12345/abort_requests`
- `http://10.79.11.79:12345/v1/` → `http://10.79.11.79:12345/abort_requests`
- `http://10.79.11.79:12345` → `http://10.79.11.79:12345/abort_requests`
- `http://10.79.11.79:12345/proxy/v1` → `http://10.79.11.79:12345/proxy/abort_requests`

### 3.2 请求头与 `wire_id` 映射
当且仅当满足以下三个条件时，主请求附加 `X-Request-Id: <id>` 并登记在途 `wire_id`：
1. `server_abort_enabled` 为 `Some(gate)` 且 `gate()` 返回 `true`；
2. 当前 `base_url` 在进程级缓存中的能力不是 `AbortCapability::Unsupported`；
3. `req.request_id` 为 `Some(id)` 且非空。

各通道对应的 `wire_id` 前缀（与 xLMServer 文档第 10.1 节及实测一致）：
- `OpenaiProvider` + `Channel::Chat` → `chatcmpl-{id}`
- `OpenaiProvider` + `Channel::Responses` → `resp_{id}`
- `AnthropicProvider` → `msg_{id}`

重试与回退处理：
- `OpenaiProvider::dispatch` 中若发生 `Auto` 通道回退（`/responses` → `/chat/completions`）、网关瞬时拒绝重投或 `reasoning_effort` 剥离重投，每次调用 `post_channel` 前都会以当次实际通道重新写入 `inflight[id] = wire_id`。
- `post_channel` 返回 `Err` 时不挂接流守卫；若整个 `call_stream` 最终返回 `Err`，在返回前清理 `inflight[id]`。

### 3.3 自动探测与状态缓存
`Provider::abort_request(&self, request_id: &str) -> bool` 执行步骤：
1. 若开关未开启或 `gate() == false` → 立刻返回 `false`（不发 HTTP 请求）。
2. 若当前 `base_url` 缓存已是 `Unsupported` → 立刻返回 `false`。
3. 从 `inflight` 查找 `request_id` 对应的 `wire_id`（不提前删除，保留给流 drop 清理）；若未找到 → 返回 `false`。
4. 使用短超时（`Duration::from_secs(2)`）向 `abort_requests_url(&self.base_url)` 发送：
   - Method: `POST`
   - Headers: `content-type: application/json` + 对应鉴权头（OpenAI 用 `crate::auth::openai_bearer`，Anthropic 用 `crate::auth::anthropic_headers`）
   - Body: `{"request_ids": [wire_id]}`
5. 响应判定与缓存更新：
   - `2xx`（含 `204 No Content`）：缓存写为 `AbortCapability::Supported`，返回 `true`。
   - `404` / `405` / `501`（无取消路由或 Worker 返回 `cancel_not_supported`）：缓存写为 `AbortCapability::Unsupported`，打 `tracing::info`，返回 `false`（后续请求不再附带 `X-Request-Id`，也不再发取消请求）。
   - 其他状态码（`400`/`401`/`403`/`500`/`502`）或网络/超时错误：打 `tracing::warn`，**保持原缓存状态不误判为 `Unsupported`**，返回 `false`。

### 3.4 `agent.rs` Stop 编排时序（方案 A）

`consume_think_stream` 中的两个取消点：

1. **阶段一：等待响应头（`call_stream` in-flight，例如长 prompt prefill 阶段）**
   - 用 `let call_fut = ctx.provider.call_stream(req.clone()); tokio::pin!(call_fut);` 持有请求 future。
   - `tokio::select!` 命中 `cancel_token.cancelled()` 时：
     - **不 drop `call_fut`**。
     - 若 `req.request_id` 存在，在 `SERVER_ABORT_DRAIN_TIMEOUT`（3 秒）总预算内调用 `ctx.provider.abort_request(id).await`。
     - 若返回 `true`：在剩余预算内继续等待 `call_fut` 返回（服务端会返回 `409 request_cancelled` 或 `200` 提前 EOF 流）；若返回 `Ok(mut stream)`，继续在剩余预算内静默 drain `stream` 至 EOF（丢弃全部事件，不向 `tx` 发送任何事件）。
     - 若返回 `false`：立刻结束等待（0ms 额外延迟）。
     - 记录 `tracing::info`（包含阶段与结果 `drained` / `rejected` / `timed_out` / `skipped`），然后 drop future，执行 `clock.complete` 与 `abort_run`，返回 `ConsumeOutcome::Stopped`。

2. **阶段二：流式接收中（`accumulate_provider_stream`）**
   - 将 `accumulate_provider_stream` 的参数改为借用 `stream: &mut BoxStream<'static, ProviderEvent>`（内部通过 `stream.by_ref()` 消费，确保 `select!` 取消时 `stream` 仍保留在调用方栈帧中、不提前断开 TCP）。
   - `tokio::select!` 命中 `cancel_token.cancelled()` 时：
     - `accumulate_provider_stream` future 被丢弃，**立即停止向 `tx` 发送任何增量事件**（UI 立刻冻结）。
     - 若 `req.request_id` 存在，在 `SERVER_ABORT_DRAIN_TIMEOUT`（3 秒）总预算内调用 `ctx.provider.abort_request(id).await`。
     - 若返回 `true`：在剩余预算内循环 `while stream.next().await.is_some() {}` 静默 drain 原流直至 EOF 或超时。
     - 若返回 `false`：立刻结束等待（0ms 额外延迟）。
     - 随后 drop `stream`（触发 `InflightGuardStream` 清理），执行 `clock.complete` 与 `abort_run`，返回 `ConsumeOutcome::Stopped`。

---

## 4. 错误处理与边界约束

- **绝不因取消失败阻塞或报错**：`abort_request` 内部吞掉一切 HTTP/网络/超时错误并记录日志，永远不返回 `Err`，不影响原有 `abort_run` 流程与会话历史策略。
- **非 CES 模式零回归**：开关默认 `false`，不加 `X-Request-Id`，不写 `inflight`，`abort_request` 返回 `false`，Stop 保持 0ms 瞬时完成。
- **不污染 UI 与重试预算**：Stop 后静默 drain 期间收到的任何残留 chunk、`response.failed`、`event: error` 或 `409` 均直接丢弃，不向 `tx` 发事件、不触发 `handle_think_retry`。
- **并发与锁安全**：`inflight` 与进程级 `AbortCapabilityCache` 只在同步读写 `HashMap` 时短暂持锁，绝不跨 `.await` 持锁；锁中毒时降级恢复（`unwrap_or_else(|e| e.into_inner())`）。
- **开发期不依赖板子**：所有自动化测试使用 `wiremock` 与 mock `Provider` 在本地完成，不访问 `10.79.11.79:12345`；最终真机验收由用户手动在板子上完成。

---

## 5. 测试与验收标准

### 自动化测试（全程本地，不连真实服务）
1. `yi-agent-llm`（`just test-crate yi-agent-llm`）：
   - `abort_requests_url` 各形态 URL 归一化单测。
   - Chat / Responses / Anthropic 三条通道在开关开启时发送 `X-Request-Id`，调用 `abort_request` 时向 `/abort_requests` 发送精确的 `chatcmpl-` / `resp_` / `msg_` wire ID 与对应鉴权头。
   - 开关关闭时不带 `X-Request-Id`，`abort_request` 不发 HTTP 且返回 `false`。
   - 自动探测缓存：`204` → `Supported`；`404` / `405` / `501` → `Unsupported` 且后续请求不再带头/发取消；`502` / 超时 → 保持 `Unknown` 不误杀。
   - `Auto` 回退（Responses 404 → Chat 200）后取消命中 `chatcmpl-<id>`。
2. `yi-agent-core`（`just test-crate yi-agent-core`）：
   - 流式接收中 Stop：调用 `abort_request`，期间不发新 `TextDelta`，原流保活直到 drain 至 EOF。
   - 等待响应头阶段 Stop：保活 `call_stream` future，调用 `abort_request` 并等待 `call_stream` 返回 409 或提前结束。
   - 默认 `abort_request` 返回 `false` 时 Stop 立即退出（无 3 秒等待）。
   - 服务端取消后原流不关闭（hang）时，在 3 秒超时窗口内退出，不卡死。
3. `yi-agent-runtime`（`just test-crate yi-agent-runtime`）：
   - `build_provider` 正确接线 `ces_demo_gate::is_process_ces_demo_enabled`，验证热切换生效。
4. 全量 CI：`cargo fmt --all` 与 `just ci` 全绿。

### 手动真机验收（由用户执行）
- 在桌面端开启 CES Demo 模式，连接 `http://10.79.11.79:12345/v1`（`qwen3_8_flash_next_125b`）：
  1. 发送长输出请求，在生成中途点击 Stop，确认界面立即停止输出并在 ~1–2 秒内结束 turn；
  2. 立刻发送下一条对话请求，确认服务端正常返回回复，不再出现 `rate limited`（429）；
  3. 在关闭 CES Demo 模式时对普通模型点 Stop，确认保持瞬时停止、无额外延迟。
