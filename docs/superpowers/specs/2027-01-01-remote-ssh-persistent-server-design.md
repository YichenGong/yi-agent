# Remote SSH 远端常驻 App-Server 设计

> 日期：2027-01-01
> 状态：已确认，待实现
> 范围：将 Remote SSH 远端执行模型从「一条 SSH = 一个 `stdio` 进程（本地 Desktop 关闭即退）」演进为「远端 Unix Domain Socket 常驻 `app-server` + SSH 按需 `attach`」，并支持 0 客户端挂起审批、重连自动恢复弹窗、版本切换平滑替换与显式停止远端服务。

---

## 1. 背景与目标

当前 Remote SSH 连接通过 `ssh ... 'exec "$HOME/.yi-agent/bin/<version>/yi-agent" app-server --listen stdio://'` 启动远端进程（[argv.rs](desktop/src-tauri/src/remote/argv.rs)）。一旦本地 Desktop 关闭或被 `kill -9`，SSH `stdin` 管道立即触发 EOF，远端 `app-server` 随之优雅退出，正在进行的普通对话 turn、在途 `bash` 工具进程、MCP server 以及默认托管后台进程都会被中止。

**目标**：
1. **远端常驻运行**：关闭或强杀本地 Desktop 后，远端 `app-server` 进程持续存活，所有在途普通会话、MCP server、托管后台进程不被中断，直到用户显式停止、版本升级替换或服务器重启。
2. **0 客户端挂起审批与重连恢复**：当所有客户端已离线，远端在途会话触发人工工具审批（非 YOLO 模式）时不中断、不触发 5 分钟自动拒绝，保持 `AwaitingApproval` 等待状态；Desktop 重连后自动重放未决审批请求并弹出审批卡片，用户决策后回合继续执行。
3. **穿透力与安全性不变**：继续复用纯 SSH `stdio` 通道（不依赖远端 `sshd_config` 的 `AllowTcpForwarding` / `AllowStreamLocalForwarding`，不开放 TCP 端口，不引入额外配对 token），靠用户私有 Unix Domain Socket（权限 `0600`）天然继承 SSH 身份并授予 `Scope::Admin`。
4. **运维语义清晰**：区分「断开连接（只断本地 SSH，远端继续跑）」与「停止远端服务（优雅停止远端常驻进程）」；版本变更或强制重装时自动平滑替换旧常驻进程，并保护正在运行的版本目录不被清理脚本误删。

### 非目标（Out of Scope）

- 不引入 `systemd` / `launchd` 系统服务注册（常驻进程由 `yi-agent` 自身通过 `setsid()` 脱离 SSH 会话拉起）。
- 不改动本地槽位（`local`）的 `stdio` 侧车生命周期，也不改变本地 `stdio` 模式下既有的审批超时与断连语义。
- 不支持 Windows 作为远端 SSH 服务器（Remote SSH 仅支持 3 个 Unix 架构：`x86_64-unknown-linux-gnu`、`aarch64-apple-darwin`、`x86_64-apple-darwin`）。
- 不改动 `remote.json` v2 Schema。

---

## 2. 总体架构

```text
本地 Desktop (Tauri Sidecar / bridge.rs)
  └── ssh [ControlMaster] <host> 'exec "$HOME/.yi-agent/bin/<ver>/yi-agent" app-server attach [--replace]'
          │  (stdin/stdout NDJSON 管道，与现状完全一致)
          ▼
远端服务器（Linux / macOS）
  ├── yi-agent app-server attach   (极轻量双向转发进程，随 SSH 断连即退出)
  │       │  (Unix Domain Socket, 0600)
  │       ▼
  └── yi-agent app-server --listen unix://$HOME/.yi-agent/remote-app-server.sock
          (setsid() 独立会话常驻进程，脱离 SSH 生命周期，管理该服务器全部项目与会话)
```

### 2.1 远端文件布局

全部位于远端用户的 `$HOME/.yi-agent/`（目录权限 `0700`）：

| 文件 | 作用 |
|---|---|
| `remote-app-server.sock` | 常驻 `app-server` 监听的 Unix Domain Socket，绑定后 `chmod 0600`（仅同用户可连） |
| `remote-app-server.lock` | 独占 `flock` 文件锁（复用 `yi-agent-paths::flock`），保证同一实例根最多只有一个常驻 UDS `app-server`；进程崩溃或 `kill -9` 后由内核自动释放 |
| `remote-app-server.start.lock` | 短时启动互斥锁，防止并发 `attach` 同时派生两个常驻进程 |
| `remote-app-server.meta.json` | 原子落盘的 JSON 元数据：`{ "pid": u32, "version": String, "socket_path": String, "started_at": i64 }` |
| `logs/remote-app-server.log` | 常驻进程 `stderr` 重定向目标（启动前若超过 10 MiB 则截断/轮转一份 `.1` 备份，防止日志无限膨胀） |

---

## 3. 远端常驻 `app-server` 与管理子命令设计

### 3.1 `yi-agent-app-server`：Unix Domain Socket 传输模式（`serve_unix`）

在 `yi-agent-app-server` 中新增 Unix 平台专用的 `unix` 传输模块（`src/unix.rs`），与现有 `ws.rs` 共享同一个 `serve()` 主循环：

1. **监听与权限**：
   - 仅 `#[cfg(unix)]` 编译；非 Unix 平台在 CLI 解析阶段直接报错。
   - 绑定 `tokio::net::UnixListener` 前，先获取 `remote-app-server.lock` 独占锁（失败则立即返回错误，避免覆盖活着的实例）；随后清理残留旧 socket 文件、绑定 listener 并立即将 socket 文件权限设为 `0600`。
   - 写入 `remote-app-server.meta.json`（使用原子写临时文件 + rename）。
2. **多客户端接入与权限**：
   - `ClientId` 新增构造函数 `ClientId::unix(uuid: uuid::Uuid) -> Self`（格式 `unix-<uuid>`）。
   - 每条接入的 UDS 连接按行（NDJSON，复用 `MessageReader` / `MessageWriter`）读写 JSON-RPC 帧：
     - 在 `Broadcaster` 注册该 `ClientId`（默认 `Feed::All`），在 `client_scopes` 写入 `Scope::Admin`（无需配对 token，权限等价于桌面 `stdio`）；
     - 读端 EOF 或写端失败时仅注销该 `ClientId`（清理其 `client_scopes`、`initialized` 与私有旁支会话），**绝不关闭共享 `inbound` channel，绝不退出主循环**。
3. **无客户端存活**：
   - 调用 `serve()` 时传入 `stdio_eof = None`，且 `hub` 中没有 `ClientId::local()`，因此 `local_required == false`；
   - `inbound` 发送端由 UDS accept 循环持续持有，0 客户端时主循环、定时 tick、在途 turn 均持续运行；
   - 仅当收到 `SIGTERM` / `SIGINT` 时跳出主循环，依次执行 `active_ledger.freeze_for_teardown()`、`teardown_threads()`、释放 `remote-app-server.lock` 并清理 `remote-app-server.sock` / `remote-app-server.meta.json`。

### 3.2 `yi-agent` CLI 扩展

在 `Command::AppServer`（[config.rs](yi-agent-rs/crates/yi-agent/src/config.rs)）增加可选子命令与 `--listen unix://` 支持：

1. **`--listen unix://<path>`**：
   - `Listen` 枚举新增 `Unix(PathBuf)`，`AppServerMode` 新增 `Unix(PathBuf)`；
   - 路径必须非空；启动 `yi_agent_app_server::serve_unix(...)`。
2. **`yi-agent app-server attach [--socket <path>] [--replace]`**：
   - 默认 socket 路径为 `<instance_home>/remote-app-server.sock`。
   - **就绪探测与启动流程**（在持有 `remote-app-server.start.lock` 期间完成）：
     1. 检查现有实例：读取 `remote-app-server.meta.json` 并尝试连接 socket，同时非阻塞探测 `remote-app-server.lock` 是否被持有。
     2. **已在运行且版本匹配且 `!replace`**（`meta.version == current_binary_version` 且可连接）：直接复用，释放启动锁，进入转发循环。
     3. **已在运行但版本不匹配或 `replace == true`**：向 `meta.pid` 发送 `SIGTERM`，轮询等待 `remote-app-server.lock` 释放（上限 5s）；若超时仍未退出，发送 `SIGKILL` 并再等最多 2s；确认锁已释放后继续下一步。
     4. **未运行**（或已停止旧实例）：使用与 `yi-agent-supervisors/src/daemon.rs` 同款的 `pre_exec(libc::setsid())` + `stdin/stdout = Stdio::null()` + `stderr = remote-app-server.log` 派生 `current_exe() app-server --listen unix://<path>`；丢弃 `Child` 句柄不等待；轮询尝试连接 socket（每 50ms 一次，上限 10s）直到就绪，释放启动锁。
   - **双向转发**：
     - 将本进程 `stdin` 转发到 UDS 写端、UDS 读端转发到本进程 `stdout`（基于 `tokio::io::copy` 或按行转发，确保无缓冲延迟）；
     - 任意一端遇到 EOF 或 IO 错误时立即结束两端转发并退出 `attach`（退出码：正常 stdin EOF 为 `0`，UDS 异常断连为非 `0`）。
3. **`yi-agent app-server stop [--socket <path>]`**：
   - 获取 `remote-app-server.start.lock`；
   - 若 `remote-app-server.lock` 未被任何进程持有，清理残留的 `sock` / `meta.json` 并幂等返回成功（退出码 `0`）；
   - 否则读取 `remote-app-server.meta.json` 中的 `pid`，发送 `SIGTERM` 并等待 `remote-app-server.lock` 释放（上限 5s，超时发 `SIGKILL` 再等 2s），清理残留文件后返回 `0`。

---

## 4. 无客户端挂起审批与重连恢复

### 4.1 服务端审批策略（`yi-agent-app-server`）

引入传输级配置项 `ApprovalDisconnectPolicy`（随 `serve()` 传入 `TurnDriver`）：
- `AbortOnDisconnectWithTimeout`：现有默认行为（`stdio` 与 `ws` 保持不变，确保全部既有单测零回归）。
- `PersistUntilResolved`：常驻 UDS 模式启用。

在 `PersistUntilResolved` 模式下（[turn_driver.rs](yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs)）：
1. **0 客户端不中断**：广播 `item/toolCall/requestApproval` 后，跳过 `if !hub.is_connected(client)` 的中止分支，直接进入 `ThreadStatus::AwaitingApproval` 并更新 `active_ledger`。
2. **不设 5 分钟自动拒绝**：等待循环中取消 `PERMISSION_TIMEOUT` 分支，只等待三种事件：
   - 客户端发回审批决定（`drx`）；
   - 收到本轮中断指令（`interrupt_rx`，即用户点停止）；
   - 服务端关停（`cancel_token` / `teardown_threads`）。

### 4.2 待审批快照与重连重放

1. 将进程级 `PendingApprovals` 从 `HashMap<String, oneshot::Sender<Decision>>` 升级为：
   ```rust
   pub(crate) struct PendingApproval {
       pub(crate) tx: oneshot::Sender<Decision>,
       pub(crate) thread_id: String,
       pub(crate) frame: serde_json::Value,
   }
   ```
   在 `turn_driver.rs` 序列化出 `item/toolCall/requestApproval` 反向请求 `frame` 后将其一并写入 `pending`（序列化失败时照旧清理退出）。
2. **重放时机**：
   - 客户端完成 `initialize` 后：若该客户端为 `Feed::All`（如 Desktop UDS 客户端），遍历 `pending` 中所有条目，按 `perm_id` 递增顺序通过 `hub.send_to(&client, entry.frame.clone())` 重放；
   - 客户端调用 `thread/subscribe` 订阅会话集合后：遍历 `pending` 中 `thread_id` 属于新订阅集合的条目并重放给该客户端。
3. **去重与收口**：
   - 任意客户端发回审批响应后，现有 `route_client_response` 从 `pending` 移除该条目并广播 `item/toolCall/approvalResolved`；重复/过期回复自动忽略。

### 4.3 前端断连与重连恢复（`desktop/src/`）

- 远端槽位断连只推送 `app-server://status/<slot>`（`state: "disconnected"`），不触发本地 `exited` 事件，因此**不会**把远端运行中或待审批会话误标为 `interrupted (sidecar_exited)`。
- 前端需核查 `notificationRouter.ts` / `handshakeRecovery.ts` 中针对远端槽位断连与重连的清理逻辑：
  - 断连进入 `disconnected` 时，仅清理本地未决的瞬态审批弹窗句柄（防止用户在离线状态下误点无响应的旧弹窗），**不**把线程状态覆写为中断；
  - 重连 `initialize` 成功后，服务端重放的 `item/toolCall/requestApproval` 与 `thread/listAll` 返回的 `running` / `awaiting_approval` 状态重新填充界面；正在跑的会话走既有 `running_read`（`thread/subscribe` + `thread/readItems` 合并 uncommitted partial）无缝接回流式输出。

---

## 5. 桌面端桥接、版本升级与运维控制

### 5.1 SSH 命令与强制替换（`desktop/src-tauri/src/remote/argv.rs` & `bridge.rs`）

1. `remote_argv_with_mux` 改为生成：
   ```text
   exec "$HOME/.yi-agent/bin/<version>/yi-agent" app-server attach
   ```
   新增 `remote_argv_with_options(server, version, mux, replace: bool)`，当 `replace == true` 时拼接 `app-server attach --replace`。
2. 新增 `remote_stop_argv_with_mux(server, version, mux)`，生成：
   ```text
   exec "$HOME/.yi-agent/bin/<version>/yi-agent" app-server stop
   ```
3. `bridge.rs`：
   - `connect_remote` 在 `force_reinstall == true` 时，把本次首次拉起的 `replace` 标志设为 `true`（仅首轮生效，后续监督循环自动重连恢复为 `false`，避免网络闪断触发无谓的常驻进程重启）。
   - `remote_disconnect` 语义明确为「仅断开本地 SSH 连接，保留远端常驻服务」。
   - 新增 Tauri 命令 `remote_stop_server(server_id: String)`（受 `remote_gate()` 保护，纳入静态审计测试）：
     1. 先执行与 `remote_disconnect` 相同的本地断开（`unmark_desired` → `kill_sidecar` → `remove_slot` → `Disconnected`）；
     2. 解析目标服务器版本与 mux 路径，执行一次带超时（15s）的短生命周期 SSH 运行 `app-server stop`（若远端未安装对应版本二进制，可回退检查 `remote-app-server.meta.json` 指向的版本或按未运行幂等返回 `Ok(())`）。
   - `lib.rs` 的 `invoke_handler` 注册 `remote_stop_server`，并更新 `capabilities/default.json`（如涉及）及 `every_remote_command_is_gated_or_is_cleanup` 审计测试。

### 5.2 远端旧版本目录清理保护（`desktop/src-tauri/src/remote/transfer.rs`）

修改 `remote_prune_old_versions_cmd(keep_version)`，在 POSIX `sh` 循环中读取 `$HOME/.yi-agent/remote-app-server.meta.json` 里的 `version` 字段为 `RUNNING`：
```sh
RUNNING=$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$HOME/.yi-agent/remote-app-server.meta.json" 2>/dev/null | head -n 1)
```
遍历 `$HOME/.yi-agent/bin/` 时增加 `[ -n "$RUNNING" ] && [ "$d" = "$RUNNING" ] && continue;`，确保正在运行的常驻进程二进制目录不会被清理脚本删除。

### 5.3 设置页 UI（`desktop/src/RemoteSettings.tsx` & i18n）

- 在已连接或已配置的服务器操作区增加「停止远端服务」按钮（调用 `invoke("remote_stop_server", { serverId })`），文案明确区分「断开」（仅断开本地连接，远端任务继续运行）与「停止服务」（停止远端常驻进程）。
- 同步补齐 `desktop/src/lib/i18n/messages/zh/settings.ts` 与 `en/settings.ts` 对应文案。

---

## 6. 验收标准与测试计划

1. **远端 UDS 常驻与存活**（`yi-agent-app-server`）：
   - 多客户端连接同一 UDS，全部断开后主循环不退出；
   - 0 客户端期间在途 turn 完整跑完并落盘。
2. **CLI `attach` / `stop` 生命周期**（`yi-agent`）：
   - 首次 `attach` 通过 `setsid()` 派生常驻进程（验证新 session / 进程组），关闭 `attach` 的 `stdin` 后常驻进程继续存活；
   - 二次 `attach` 复用同一常驻 PID；
   - 并发两个 `attach` 只拉起一个常驻进程；
   - `--replace` 或版本变更时旧 PID 收到 `SIGTERM` 优雅退出并由新进程接管；
   - `stop` 优雅停止常驻进程并释放锁与 socket，重复调用幂等成功。
3. **0 客户端挂起审批与重连重放**（`yi-agent-app-server`）：
   - `PersistUntilResolved` 模式下，客户端断开后在途 turn 触发审批不中断，状态停在 `AwaitingApproval`；
   - 新客户端连接并完成 `initialize` 后自动收到重放的 `item/toolCall/requestApproval`；回复 `Allow` 后广播 `approvalResolved` 且 turn 正常完成。
   - 原有 `stdio` / `ws` 审批测试全部保持通过。
4. **桌面桥接与清理保护**（`desktop/src-tauri`）：
   - `argv.rs` 单测覆盖 `attach`、`attach --replace` 与 `stop`；
   - `transfer.rs` 单测验证 `remote_prune_old_versions_cmd` 保留 `meta.json` 中正在运行的版本；
   - `bridge.rs` 单测覆盖 `remote_stop_server` 闸门审计与 `force_reinstall` 首轮 `replace` 标志。
5. **前端重连与设置页**（`desktop/src`）：
   - 远端槽位断连不将运行中/待审批会话标记为 `sidecar_exited`；重连收到重放审批请求后正确渲染弹窗；
   - `RemoteSettings.test.tsx` 覆盖「停止远端服务」按钮交互。
