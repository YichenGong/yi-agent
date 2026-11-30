# 移动端同局域网直连加速设计（自动发现 + Happy Eyeballs 竞速）

- 日期：2026-11-29
- 分支：`feat/mobile-lan-direct`
- 范围：手机与电脑处于同一局域网（Wi-Fi）时，自动绕过公网中继直连桌面侧车的 WebSocket 前端，将单次 RPC RTT 从 ~600ms 降至 ~5–20ms；离开局域网或电脑换 IP 时无缝回落公网中继并自动刷新缓存。

---

## 1. 背景与动机

当前手机端（iOS）所有连接均经公网中继转发：手机 → 公网中继 → 电脑侧车 → 公网中继 → 手机。在跨地域或丢包乱序的公网链路上，单次小包往返可达 ~600ms，几十 KB 的列表或对话尾部传输可达数秒。

实际上，用户日常开发场景中手机与电脑常常连在同一个 Wi-Fi 下；且桌面侧车在 `--relay` 模式下本身就已经内置了完整的 axum WebSocket 前端（`attach_ws_frontend`），具备 `?token=` 认证、`DeviceStore` 哈希校验、gzip 出站帧压缩和多客户端共享 hub 的全部能力——只是目前固定监听在 `127.0.0.1:0`，仅服务中继桥的本机回环连接。

本设计采用**中继自动发现 + 客户端 Happy Eyeballs 竞速**（方案 A）：
- 零额外配置、零新增 Rust/npm 依赖；
- 电脑换 Wi-Fi / DHCP 换 IP / 重启换端口时无感回落中继并自动刷新局域网地址；
- 不改变任何配对流程、设备凭据模型或桌面端本地 stdio 行为。

---

## 2. 架构总览

```
[电脑桌面侧车 app-server]
  ├── stdio:// ──► 本地桌面 UI (Admin)
  ├── WS Listener 0.0.0.0:19735 (冲突回退 0.0.0.0:0)
  │     ├── ◄── 本机中继桥 (ws://127.0.0.1:<port>/ws, token=relay-bridge)
  │     └── ◄── 同局域网手机直连 (ws://<lan-ip>:<port>/ws, token=yia_...)
  └── initialize 响应（仅非 local 客户端）动态附带 "lanUrls": ["ws://<lan-ip>:<port>/ws"]

[手机客户端 iOS]
  ├── RemoteConfig.lanUrls 持久化最新局域网地址列表
  ├── transportFactory（主槽位且有 lanUrls）→ racedWsTransport
  │     ├── t = 0: 拨 lanUrls（带同一枚 ?token=）
  │     ├── 250ms 内 LAN 连通 → LAN 胜出，不拨中继
  │     ├── LAN 立即失败 → 不等 250ms 立刻拨中继
  │     └── 250ms 未通 → 并发拨中继，先 open 者胜出并关闭落败 socket
  └── 握手 initialize 成功后 → updateRemoteLanUrls() 刷新持久化地址
```

---

## 3. 服务端设计（`yi-agent-app-server`）

### 3.1 监听绑定与默认端口

文件：`yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs` 及新增纯逻辑模块 `yi-agent-rs/crates/yi-agent-app-server/src/lan_direct.rs`

1. 定义固定默认端口常量 `DEFAULT_LAN_WS_PORT: u16 = 19735`。
2. 提供 `pub(crate) async fn bind_lan_ws_listener(preferred_port: u16) -> std::io::Result<tokio::net::TcpListener>`：
   - 优先尝试 `TcpListener::bind(("0.0.0.0", preferred_port)).await`；
   - 若绑定失败（如端口被另一个实例占用或权限受限），回退 `TcpListener::bind("0.0.0.0:0").await`；
   - 仅当 `0.0.0.0:0` 也失败时才向上返回错误。
3. 在 `serve_stdio_with_relay_and_binding` 中用 `bind_lan_ws_listener(DEFAULT_LAN_WS_PORT).await?` 替代原来的 `TcpListener::bind("127.0.0.1:0").await?`。
4. **中继桥地址修正**：原来 `scoped.rs:446` 用 `format!("ws://{addr}/ws")` 拼本机地址。当 `listener` 绑定 `0.0.0.0:<port>` 时，`addr.ip()` 为 `0.0.0.0`，不能直接作为连接目标；必须显式构造 `format!("ws://127.0.0.1:{}/ws", addr.port())` 给 `yi_agent_relay::run_client` 使用。
5. **安全边界**：`attach_ws_frontend` 对每个入站连接强制认证——带 token 的走 `PairingState::authenticate`（`DeviceStore` SHA-256 哈希校验），无 token 或无效 token 一律 `4401` 拒绝。唯一例外是首次配对的带外兑换：`?pair=<code>` 分支在 token 校验**之前**执行（`ws.rs` `handle_ws`），即未持有 token 的局域网主机可尝试提交配对码。绑定 `0.0.0.0` 因此把该兑换端点从「仅回环可达」扩大到「整个局域网可达」。安全依据是码本身的强度而非网络位置：码为 8 位、32 符号字母表（约 `32^8 ≈ 1.1e12` 种）、`PAIR_CODE_TTL = 300s`（`pairing.rs`）、且兑换成功即从磁盘移除（单次有效），局域网速率下暴力枚举不可行；无效码一律按 `4401` 关闭、不泄露码是否存在。如需进一步收紧，可在 `redeem` 入口加每 IP 失败计数限流（本计划不实现，作为可选加固记于此）。

### 3.2 动态局域网地址发现（零新增依赖）

文件：`yi-agent-rs/crates/yi-agent-app-server/src/lan_direct.rs`

1. 私有 IPv4 判定函数 `pub(crate) fn is_lan_ipv4(ip: Ipv4Addr) -> bool`：
   - 仅接受 RFC 1918 私有网段（`ip.is_private()`，即 `10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16`）；
   - 显式排除环回（`127.0.0.0/8`）、链路本地（`169.254.0.0/16`）、未指定（`0.0.0.0`）、多播/广播及公网地址。
2. 活跃出口 IP 探测函数 `pub(crate) fn detect_primary_lan_ipv4() -> Option<Ipv4Addr>`：
   - 使用标准库 `std::net::UdpSocket::bind("0.0.0.0:0")` → `connect("1.1.1.1:80")`（纯内核路由查询，不发送任何 UDP 包）→ 取 `local_addr()`；
   - 若为 `IpAddr::V4(v4)` 且 `is_lan_ipv4(v4)` 返回 `Some(v4)`，否则返回 `None`。
3. URL 构造纯函数 `pub(crate) fn format_lan_ws_urls(ips: &[Ipv4Addr], port: u16) -> Vec<String>`：
   - 过滤 `is_lan_ipv4`、去重并保持顺序，格式化为 `ws://{ip}:{port}/ws`。
   - 辅助入口 `pub(crate) fn discover_lan_ws_urls(port: u16) -> Vec<String>`：调用 `detect_primary_lan_ipv4()` 后交给 `format_lan_ws_urls`。
4. **仅在非环回监听时通告**：
   - 将 `lan_ws_port: Option<u16>` 传给 `serve()`（在 `scoped.rs` 中，当 `listener.local_addr()` 的 IP 不是环回地址时传入 `Some(addr.port())`，测试或纯环回模式传 `None`）。
   - 在 `server/transport/mod.rs` 的 `"initialize"` 分支中，仅当 `client != ClientId::local()` 且 `lan_ws_port` 为 `Some(port)` 时，实时调用 `discover_lan_ws_urls(port)`；若结果非空，在响应 JSON 顶层写入 `"lanUrls": urls`。
   - **动态刷新**：每次 `initialize` 实时查一次路由表（微秒级），电脑切换 Wi-Fi 后手机下次经中继握手即可自动拿到新 IP。

---

## 4. 客户端设计（`desktop/src` & iOS `Info.plist`）

### 4.1 iOS 平台权限与 ATS 配置

文件：`desktop/src-tauri/gen/apple/desktop_iOS/Info.plist`

新增两项配置：
1. `NSLocalNetworkUsageDescription`：`"用于在同一局域网下直连电脑以加速同步"`（iOS 14+ 局域网连接必需）。
2. `NSAppTransportSecurity` 字典中设置 `NSAllowsLocalNetworking = true`：Apple 官方最小范围 ATS 例外，仅允许本地私有网段明文 `ws://`，公网中继依然强制 `wss://`。

### 4.2 持久化配置（`desktop/src/lib/remoteConfig.ts`）

1. `RemoteConfig` 新增可选字段 `lanUrls?: string[]`。
2. 新增过滤函数 `parseLanUrls(raw: unknown): string[]`：
   - 仅接受数组中的字符串元素，要求以 `ws://` 或 `wss://` 开头且非空，去重并保留顺序。
   - `parseRemoteConfig` 中仅当 `parsedLanUrls.length > 0` 时写入 `lanUrls` 键（保持旧配置反序列化后再序列化逐字不变的不变量）。
3. 新增 `export function updateRemoteLanUrls(storage: StorageLike, lanUrls: string[]): void`：
   - 读取当前 `storedRemoteConfig(storage)`；若无远端配置直接返回（桌面端永不写该 key）。
   - 用 `parseLanUrls(lanUrls)` 规范化新列表；与现有 `config.lanUrls ?? []` 逐项比对，完全相同则 no-op（避免无意义磁盘写）。
   - 有变化时保留 `url`、`token`、`projects`、`scope`，仅更新/移除 `lanUrls` 后写回。
   - **重配自然失效**：重新配对走 `saveRemoteConfig(storage, { url, token, scope })`，不包含旧机器的 `lanUrls`，旧地址自动清空。

### 4.3 Happy Eyeballs 竞速传输（`desktop/src/wsTransport.ts` & `transportFactory.ts`）

1. 导出常量 `export const LAN_HEAD_START_MS = 250;`。
2. 保持既有 `wsTransport(url, token, factory)` 完全不变；抽取帧解码与 `Transport` 封装共用的辅助逻辑，新增：
   ```ts
   export interface RacedWsTransportOptions {
     factory?: WebSocketFactory;
     headStartMs?: number;
   }

   export function racedWsTransport(
     lanUrls: string[],
     relayUrl: string,
     token: string,
     opts?: RacedWsTransportOptions,
   ): Transport
   ```
3. **竞速状态机**：
   - 候选列表：先过滤去重 `lanUrls`（排除与 `relayUrl` 相同的项）。若有效 `lanUrls` 为空，直接退化返回 `wsTransport(relayUrl, token, factory)`。
   - **`t = 0`**：立即为每个有效 LAN URL 创建候选 socket（`factory(withToken(lanUrl, token))`，`binaryType = "arraybuffer"`），启动 `headStartMs`（默认 `250ms`）定时器。
   - **启动中继的两种触发（只触发一次）**：
     1. 250ms 定时器到期且尚无胜者 → 立即创建中继 socket。
     2. 所有 LAN 候选 socket 均在 250ms 内提前关闭/报错且尚无胜者 → 立即清除定时器并创建中继 socket（**不空等剩余毫秒**）。
   - **胜出判定**：
     - 首个触发 `onopen` 的候选 socket 成为 `activeSocket`；
     - 清除定时器，将所有其他已创建的候选 socket 解绑事件处理器并 `close(1000)`；
     - 唤醒所有等待 `ready()` 的 `send`/`respond` 队列；
     - 之后的 `onmessage`（含 gzip 二进制解码与入站顺序链）与 `onclose`（触发 `exited`）均绑定到 `activeSocket`。
   - **全失败**：
     - 仅当「中继已启动」且「所有已创建候选（LAN + 中继）均已关闭」且无胜者时：标记 `closed = true`，拒绝等待队列，并触发一次 `statusHandlers({ state: "exited", code: lastCloseCode })`。
     - 注意：在尚未选出胜者前，单个 LAN 候选关闭**绝不**触发 `exited`（否则会误触发外层重连循环）。
   - **`dispose()`**：
     - 置 `disposed = true`，清除定时器，清空所有回调集，关闭 `activeSocket` 与所有在途候选 socket。
4. **`transportFactory.ts` 接入**：
   - 当 `slot === LOCAL_SLOT` 且 `config.lanUrls && config.lanUrls.length > 0` 时，返回 `racedWsTransport(config.lanUrls, config.url, config.token)`；
   - 其他情况（无 `lanUrls`、或 `slot !== LOCAL_SLOT` 的远端项目子槽位）照旧返回 `wsTransport(...)`。

### 4.4 握手期刷新 `lanUrls`（`desktop/src/hooks/useHandshakeRecovery.ts`）

- 在阶段 1 `initialize` 成功且 `!isStale()` 后（紧邻 `parseSyncPlan`），若 `remote` 为真且 `Array.isArray(initialized.lanUrls)`：
  - 调用 `updateRemoteLanUrls(localStorage, initialized.lanUrls as string[])`。
- **不中断当前连接**：若本次因电脑换 IP 由中继胜出，首屏握手继续平稳完成，同时新局域网地址已落盘；下次重连或切回前台立刻走新地址直连。
- **向后兼容**：旧服务端不返回 `lanUrls` 字段时，`Array.isArray(initialized.lanUrls)` 为 `false`，客户端不做任何改动。

---

## 5. 测试计划

### 5.1 Rust 单元测试（`yi-agent-app-server`）

1. `lan_direct.rs` 单元测试：
   - `is_lan_ipv4`：覆盖 `10.0.0.1`、`172.16.0.1`、`172.31.255.254`、`192.168.1.5`（返回 `true`），以及 `127.0.0.1`、`169.254.1.1`、`172.32.0.1`、`8.8.8.8`、`0.0.0.0`（返回 `false`）。
   - `format_lan_ws_urls`：过滤非私网 IP、去重、格式为 `ws://<ip>:<port>/ws`。
   - `bind_lan_ws_listener`：优先绑定指定空闲端口；当该端口已被占用时自动回退到随机端口（`local_addr().port() != occupied_port && port > 0`）。
2. `initialize` 集成测试：
   - 经 WS 连接传入 `lan_ws_port = Some(port)` 时，`initialize` 响应包含 `lanUrls`（或无私网 IP 时不报错）；本地 stdio 连接不改变原有响应。

### 5.2 前端单元测试（`desktop` / Vitest）

1. `desktop/src/lib/remoteConfig.test.ts`：
   - `parseRemoteConfig` 解析合法 `lanUrls`、过滤非法条目、缺省时保持对象无 `lanUrls` 键。
   - `updateRemoteLanUrls` 写入/更新 `lanUrls` 且保留 `url`/`token`/`projects`/`scope`；值未变化时不重复写盘；无远端配置时 no-op。
2. `desktop/src/wsTransport.test.ts`：
   - LAN 在 `headStartMs` 内先 open → 胜出，中继从未被创建，消息正常收发（含 gzip 二进制帧）。
   - LAN 立即失败关闭 → 不等 250ms 立刻拨中继，中继 open 后正常收发，期间不触发 `exited`。
   - LAN 挂起超过 250ms → 250ms 时并发拨中继，中继先 open → 中继胜出并关闭 LAN socket。
   - LAN 在 250ms 之后、中继之前 open → LAN 胜出并关闭中继 socket。
   - LAN 与中继均失败 → 触发且仅触发一次 `exited`。
   - `dispose()` 清理定时器和所有在途 socket，不再触发 `exited`。
3. `desktop/src/transportFactory.test.ts`：
   - 主槽位带 `lanUrls` 调用 `racedWsTransport`；无 `lanUrls` 或远端项目副槽位调用 `wsTransport`。
4. `desktop/src/hooks/useHandshakeRecovery.test.ts`：
   - 远端握手 `initialize` 返回 `lanUrls` 时持久化更新 `REMOTE_STORAGE_KEY`。
   - 旧服务端不返回 `lanUrls` 时不破坏已有配置。

---

## 6. 不在本次范围内（后续可按需扩展）

- mDNS / Bonjour 无中继局域网发现（仅当公网中继完全不可达且电脑换 IP 时才需要）。
- 中继连上后的后台热切换（当前设计在下次重连/切前台时自动切回新 LAN，已足够简洁无抖动）。
- 局域网直连自签名 TLS（iOS 已通过 `NSAllowsLocalNetworking` 合规支持私网 `ws://`，且所有连接均有设备 token 认证）。
