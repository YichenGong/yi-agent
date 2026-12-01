# 远端 SSH 执行收敛设计（按服务器连接模型）

> 状态：已确认（2026-12-02）
> 范围：重构实验功能 `remote_ssh`，围绕核心诉求「在当前桌面图形界面上，操作服务器环境上的 agent」收敛为按服务器连接、桌面端端到端可用的简洁架构。
> 替代：`docs/superpowers/specs/2026-10-31-remote-ssh-execution-design.md` 中的按项目实例、远端手机中继与多路径安装降级设计。

---

## 1. 背景与目标

### 1.1 问题诊断

上一版 `remote_ssh`（v1）在实现上存在显著的结构失衡：

- **主链路断路（Underdesign）**：桌面前端 `activeSlotRef` 恒为 `"local"` 且全仓无任何赋值，侧边栏和设置页均无切换远端环境的入口，用户在 GUI 中无法实际操作远端 agent。
- **过度设计（Overdesign）**：
  - 按「单个项目」建 SSH 进程与独立 `YI_AGENT_HOME`（`~/.yi-agent-projects/<id>/.yi-agent`），导致同一台服务器有多个项目时需重复配置 SSH、重复建连接、重复配置 `models.json`。
  - 为远端进程派生手机中继 `--relay`、落盘 `remote-status.json`、在 `app-server` 暴露 `remote/relayTargets` 与重复的 `remote_session.rs`，而桌面自身主链路尚未打通。
  - 安装路径保留 4 条分支（含极简容器无 `gzip` 本机解压、无 `tar` 远端 `curl | sh` 管道）。
  - `remote.json` v1 要求用户填写从未被消费的 `local_path`，并强制填 `binary_version`（与前端“留空即用本机版本”矛盾）。
- **确定性缺陷**：
  - SSH 命令缺少 `StrictHostKeyChecking=yes` 且吞掉 `stderr`，首次连接或鉴权失败时用户看不到原因。
  - `remote_status` 仅看槽位里有没有子进程句柄，未等首帧 JSON-RPC 到达就回报 `connected`（设置页假绿灯），且设置页不订阅状态事件。
  - `remote_upsert` 为同步 Tauri command 并在内部执行两次 SSH 探测，阻塞 IPC 线程。
  - `install.rs` 缺少 `(host, version)` 互斥锁，使用固定 `/tmp/yi-agent-*` 路径且非原子 `cp`，`scp` 与 HTTP 下载均无超时。
  - 前端存在 4 处多槽位隔离缺口（审批未绑定来源槽位且缺 `ownsThreadView` 过滤、Diff 切槽位不重置、`flags/set` 与 `ui/settings/read` 未钉死本机槽位、灵动岛模型缺 `slot` 维度）。

### 1.2 核心目标

让用户在桌面 GUI 中像操作本机一样流畅操作任意 SSH 服务器上的 `yi-agent`：

1. **按服务器连接**：1 台服务器 = 1 条 SSH 通道 = 1 个远端 `yi-agent app-server` = 共享该服务器的 `~/.yi-agent/`。
2. **一等桌面体验**：侧边栏顶部提供环境切换器；切换服务器后保持后台服务器在线并行运行；顶部和状态栏清晰标识当前环境。
3. **在 GUI 内闭环**：支持远端目录浏览添加项目、支持在 GUI 内直接为远端服务器配置模型密钥（不泄露本机密钥）、支持 SSH 首次主机指纹信任。
4. **砍掉非核心负担**：本期剥离远端手机中继（保留本机手机中继），精简安装路径为 2 条，直接升级 `remote.json` 至 v2（不留 v1 兼容层）。

---

## 2. 架构与数据模型

### 2.1 整体拓扑

```text
桌面壳 (Tauri)
├── local 槽位  ──stdio──▶ 本机 yi-agent app-server (本机 ~/.yi-agent/)
├── server A    ──ssh────▶ 服务器 A yi-agent app-server (远端 ~/.yi-agent/)
│                          └── 管理服务器 A 上所有项目、会话与模型配置
└── server B    ──ssh────▶ 服务器 B yi-agent app-server (远端 ~/.yi-agent/)
                           └── 管理服务器 B 上所有项目、会话与模型配置
```

- 保持现有实验开关闸门：`remote_ssh` flag 为开且构建类型为 `dev` 时功能可用。
- 本机槽位继续支持已有的手机中继配置；远端槽位**不再**附加 `--relay` 参数。

### 2.2 `remote.json` v2 Schema

路径：`<本机 instance_home>/remote.json`。直接升级至 `version: 2`，无 v1 迁移逻辑；版本不匹配或文件损坏一律视为空列表并记一条日志。

```json
{
  "version": 2,
  "servers": [
    {
      "id": "prod-gpu",
      "label": "GPU 服务器",
      "host": "ubuntu@10.0.0.5",
      "port": 2222,
      "remote_arch": "x86_64-unknown-linux-gnu",
      "binary_version": null
    }
  ]
}
```

字段约束：

| 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|
| `id` | `string` | 是（自动生成） | 匹配 `^[a-z0-9][a-z0-9-]{0,31}$`，不可为 `"local"`。新增时由后端根据 `label`/`host` 归一化并自动去重生成，不要求用户手填。 |
| `label` | `string` | 否 | 展示名；为空时回退为 `host`。 |
| `host` | `string` | 是 | `user@host` 或 SSH config 别名，白名单 `[A-Za-z0-9._@-]`，禁止前导 `-`。 |
| `port` | `u16 \| null` | 否 | SSH 端口；`null` 时不传 `-p`，遵循 `~/.ssh/config` 或默认 22。 |
| `remote_arch` | `string \| null` | 否 | 首次连接探测后自动回写缓存；仅允许 `aarch64-apple-darwin`、`x86_64-apple-darwin`、`x86_64-unknown-linux-gnu`。 |
| `binary_version` | `string \| null` | 否 | `null` 或空串表示对齐本机版本（桌面端取 `app-server` 对应发布版本号，由编译期或构建配置注入）；非空时做字符白名单校验（`[A-Za-z0-9._-]`）。 |

移除的 v1 字段：`local_path`、`remote_path`、`instance_root`。远端进程直接使用服务器默认的 `~/.yi-agent/`，二进制固定落位于 `$HOME/.yi-agent/bin/<version>/yi-agent`。

### 2.3 本期移除的冗余模块

- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/remote.rs` 与 `src/remote_session.rs`（以及 `rpc/mod.rs`、`server/transport/mod.rs`、`lib.rs` 中对应的 `remote/relayTargets` 接线）。
- `desktop/src-tauri/src/remote/status.rs` 与 `bridge.rs` 中写 `remote-status.json` 的旁路逻辑。
- `desktop/src/lib/relayTargets.ts`、`connectionLifecycle.ts` 中的 `connectRemoteTargets`、`transportFactory.ts` 中读 `config.projects` 的死分支、`remoteConfig.ts` 中的 `projects` 字段与 `parseProjectBindings`。
- `desktop/src-tauri/src/remote/install.rs` 中的 `InstallRoute::RemoteDownload`、`needs_local_extract`、`extract_binary`、`Staging`。

---

## 3. SSH 连接、安装与进程生命周期

### 3.1 SSH 命令拼装与安全

`remote_argv` 负责拼装连接远端 `app-server` 的参数：

```text
ssh -o BatchMode=yes \
    -o ConnectTimeout=20 \
    -o StrictHostKeyChecking=yes \
    [-p <port>] \
    <host> \
    'exec "$HOME/.yi-agent/bin/<version>/yi-agent" app-server --listen stdio://'
```

- **主机指纹安全**：强制 `StrictHostKeyChecking=yes`。当 SSH 失败且 stderr 包含 `Host key verification failed` 时，返回结构化错误码 `host_key_untrusted`，同时向前端提供服务器指纹预览；用户点击「信任并重试」后，后端调用 Tauri 命令 `remote_trust_host(host, port)` 执行 `ssh-keyscan [-p <port>] <host>` 追加到本机 `~/.ssh/known_hosts`（原子/去重写入），再重新触发连接。
- **透出 SSH stderr**：监督循环保留最近一段 stderr 环形缓冲（最多 4 KiB）。当远端进程在进入 `connected` 前异常退出，将裁剪后的 stderr 尾部写入 `last_errors` 并随 `app-server://status/<slot>` 推送给前端。

### 3.2 安装路径收敛（2 条路径）

`remote_connect(server_id, from_path?)` 在异步任务中先确保远端二进制就位，再启动监督循环：

1. **路径 A（默认）**：
   - 先探测远端 `$HOME/.yi-agent/bin/<version>/yi-agent --version`；若版本匹配则跳过安装。
   - 若缺失，探测远端架构（`uname -s` + `uname -m`）并校验是否在 3 个支持架构内；若 `server.remote_arch` 为空则回写 `remote.json`。
   - 获取进程内 `(host, port, version)` 异步互斥锁，避免并发连接同一台服务器互相踩踏。
   - 本机检查缓存 `<local_instance_home>/remote-cache/<version>/<target>/yi-agent.tar.gz`，未命中则通过带超时（连接 15s、总读 120s）的 `reqwest` 下载安装包与 `.sha256` 并校验摘要。
   - 通过带超时的 `scp`（同样带 `BatchMode=yes`、`StrictHostKeyChecking=yes`、`ConnectTimeout=20`、可选 `-P <port>`）上传到远端唯一临时路径 `/tmp/yi-agent-<uuid>.tar.gz`。
   - 远端执行：`mkdir -p "$HOME/.yi-agent/bin/<version>" && tar -xzf <tmp> -C <staging> && chmod +x <staging>/yi-agent && mv -f <staging>/yi-agent "$HOME/.yi-agent/bin/<version>/yi-agent" && rm -rf <tmp> <staging>`（原子替换）。
   - 安装完成后清理旧版本本地缓存（`cache::prune`）。
2. **路径 B（手动本地文件兜底）**：
   - 用户通过设置页「手动上传二进制」传入 `from_path` 时，跳过版本短路与下载，直接带超时 `scp` 到远端唯一临时路径并原子 `mv` 到位 + `chmod +x`。

### 3.3 真状态机与 Tauri 命令契约

每个远端槽位在 `Sidecar` 内维护真实枚举状态 `SlotState`：

| 状态 | 含义 | 触发时机 |
|---|---|---|
| `disconnected` | 未连接 / 已断开 / 重试耗尽 | 初始态、`remote_disconnect`、5 次重试耗尽 |
| `installing` | 正在探测/下载/上传/解压远端二进制 | `ensure_installed` 开始（附带 `stage`: `probing`/`downloading`/`uploading`/`unpacking`） |
| `connecting` | `ssh` 子进程已启动，等待首帧合法 JSON-RPC | `spawn_remote_once` 成功，或子进程退出准备重试 |
| `connected` | 已收到至少一帧合法 JSON-RPC 协议帧 | `forward_stdout` 首次解析出合法帧 |

每次状态跃迁同步通过 `app-server://status/<slot>` 推送 `{ state, stage?, reason?, errorCode? }`。`remote_status` 查询直接返回各槽位的 `SlotState` 与 `lastError`。

Tauri 命令变化（受 `remote_gate()` 保护的命令维持静态审计 `every_remote_command_is_gated_or_is_cleanup`）：

- `remote_enabled() -> bool`（免闸门）
- `remote_list() -> { enabled, servers }`（闸门关闭时返回 `{ enabled: false, servers: [] }`）
- `remote_upsert(server) -> { id, server }`（改为 `async` 或纯本地校验落盘，**不再在保存时跑耗时 SSH 探测**，秒级返回）
- `remote_remove(server_id)`（先断开再删配置）
- `remote_connect(server_id, from_path?)`（`async`，检查闸门后置 `installing`/`connecting`，走安装 + 启动监督循环）
- `remote_disconnect(server_id)`（免闸门收尾动作，撤销 `desired`、杀进程、置 `disconnected`）
- `remote_status() -> { slots: Record<id, { status, stage?, lastError?, errorCode? }> }`
- `remote_trust_host(host, port?)`（受闸门保护，`async`，执行 `ssh-keyscan` 并写入 `~/.ssh/known_hosts`）
- `kill_remote_slots()`（免闸门收尾动作，关开关时清理全部远端槽位）

退避策略保持远端上限 60s、连续失败 5 次停止自动重试并推送 `disconnected` + `reason`。

---

## 4. 桌面 GUI、槽位隔离与远端闭环

### 4.1 环境切换器与视觉防呆

- **侧边栏顶部环境切换器**：当 `remote_enabled` 为真时渲染，默认选中「本机」。下拉列表列出「本机」及 `remote_list()` 中的全部服务器，每行显示名称、host、实时状态点（绿=`connected`、黄=`installing`/`connecting`、灰=`disconnected`、红=失败），底部提供「管理服务器...」跳转设置页。
- **并行在线**：点击某服务器时，若尚未连接则自动触发 `remote_connect` 并展示安装/连接进度；已连接则秒切。切走后原环境的 SSH 进程和前端 `RpcClient` 保持运行，不中断后台会话流式输出。
- **视觉防呆**：
  - 当前为远端环境时，窗口顶栏与底部状态栏展示醒目的远端徽章（如 `SSH: GPU 服务器 (ubuntu@10.0.0.5)`）与细色带。
  - 空状态与新建会话提示标明目标环境（如「在 GPU 服务器 上开始对话」）。
- **独立设置分区**：在 `SettingsDialog` 的 `remote_ssh` 开启时展示独立「远程服务器」分区（不再埋在「实验功能」内），支持新增/编辑/删除服务器、连接/断开、手动上传二进制兜底、一键「切换到此服务器」，以及主机指纹信任提示与实时错误展示。

### 4.2 统一 `switchSlot(slot)` 与 4 处槽位隔离修复

前端新增统一的 `switchSlot(slot: Slot)` 收口函数，负责：

1. 更新 `activeSlotRef.current = slot`、`activeSlot` React state 与 `clientRegistry.setActive(slot)`。
2. 同步 `clientRef.current`；若目标槽位尚未建连 `RpcClient`，调用 `connectSlot(slot)` 并完成 `initialize` 握手。
3. 触发视图上下文切换：刷新目标槽位的 `workspace/list`、`thread/listAll`，重置当前选中 `threadId`（或恢复该槽位上次记忆的 `threadId`）、清空/重置 Diff 面板（`resetThreadDiff()`）、刷新模型列表与远端模型就绪状态。
4. 关闭 `remote_ssh` 开关时：调用 `kill_remote_slots()`、dispose 全部远端 `RpcClient`、若当前处于远端槽位则自动 `switchSlot(LOCAL_SLOT)`。

同时修复 4 处槽位隔离缺陷：

1. **全局与环境级 RPC 严格分离**：
   - `build/info`、`flags/list`、`flags/set`、`ui/settings/read`、`ui/settings/write` 永远发往本机槽位（`forGlobalReads()` / `localClient()`）。
   - `workspace/*`、`thread/*`、`turn/*`、`model/*`、`onboarding/*`、`fs/listDir`、`agent/*`、`side/*` 发往当前活动槽位 `clientRef.current`。
2. **审批绑定来源槽位**：
   - 审批数据结构增加 `sourceSlot: Slot`。
   - `useNotificationRouter` 中 `client.onApproval` 仅当 `ownsThreadView(slot)` 时直接渲染到当前弹窗；后台槽位收到审批时记入按槽位索引的待审批队列，并在环境切换器对应服务器项上显示红点计数。
   - 用户点击批准/拒绝时，通过 `registryRef.current.get(approval.sourceSlot)` 发回响应，不再盲目使用 `clientRef.current`。
3. **Diff 状态切槽位重置**：
   - `useDiffState` 在 `switchSlot` 时强制调用 `resetThreadDiff()` 并将 `diffOwnerRef` / `viewOwnerRef` 升级为 `(slot, threadId)` 复合归属判断，避免异步返回把旧槽位 Diff 写入新槽位。
4. **灵动岛补齐 `slot` 维度**：
   - `IslandAwaiting`、`IslandRunning`、`IslandFinished` 均增加 `slot: String`（默认 `"local"`，反序列化 `#[serde(default = "default_local_slot")]` 保持兼容）。
   - `IslandSnapshot::contains(slot, thread_id)` 与 `island_open_thread(slot, thread_id)` 携带 `slot` 校验与转发。
   - 主窗口收到 `island://open-thread` 时，若 `payload.slot !== activeSlotRef.current`，先 `await switchSlot(payload.slot)` 再 `selectThread(payload.threadId)`。

### 4.3 远端目录浏览（`fs/listDir`）

在 `yi-agent-app-server` 新增只读域 `rpc/fs.rs`，提供方法 `fs/listDir`：

- 请求参数：`{ path?: string, includeHidden?: boolean }`。`path` 省略或为空时默认列举当前进程 `$HOME`。支持 `~` 展开为 `$HOME`。
- 响应：`{ path: string, parent: string | null, entries: Array<{ name: string, path: string, isDir: boolean }> }`（仅返回目录与可访问项，目录优先按名称排序；权限不足的子目录不导致整次调用失败）。
- 安全边界：只读枚举，不做任何写入或命令执行；对不存在或非目录路径返回标准 JSON-RPC invalid params 错误。
- 前端体验：在远端槽位点击「添加项目目录」时，不弹本机文件对话框，而是打开「选择服务器目录」弹窗（`RemoteDirPicker`），支持路径输入框回车跳转、双击进入子目录、返回上级，点击「选择此目录」后调用当前远端槽位的 `workspace/add`。

### 4.4 远端模型配置引导

- 当切换到某远端服务器后，前端拉取该服务器的 `model/list`（或 `thread/start` 返回 `-32027 model_not_configured`）。
- 若该服务器尚未配置任何模型：
  - 复用 `OnboardingWizard` 与 `SettingsModelsTab`，请求自动走当前远端 `RpcClient`（写入远端 `~/.yi-agent/models.json`）。
  - UI 明确提示当前配置目标为「服务器 `<label> (<host>)` 的 `~/.yi-agent/models.json`」，且**绝不**自动复制本机 API Key。
  - 保存成功回调检查当前槽位：本机槽位保留既有刷新/重启逻辑；远端槽位**不调用** `restartSidecar()`，直接刷新远端模型列表即可生效。

---

## 5. 核心验收标准（12 项）

1. **开关与门禁**：`remote_ssh` 关闭时，侧边栏不显示环境切换器、设置页不显示「远程服务器」分区；所有非清理类 `remote_*` 命令被闸门拒绝（由 `every_remote_command_is_gated_or_is_cleanup` 静态审计覆盖）。
2. **新增服务器零阻塞**：新增服务器仅需填名称、`user@host`（及可选端口），`remote_upsert` 秒级落盘 `remote.json` v2，不触发耗时 SSH 探测。
3. **首次主机信任**：连新服务器遇 `Host key verification failed` 时，UI 展示主机指纹并提供「信任并重试」，点击后写入 `known_hosts` 并成功建连。
4. **自动安装与原子落位**：远端缺少对应版本二进制时，本机下载并校验 sha256、`scp` 上传到唯一临时路径、原子 `mv` 到 `$HOME/.yi-agent/bin/<version>/yi-agent` 并推送实时安装阶段；并发连接同台主机不互踩。
5. **真实连接状态**：`remote_status` 与 `app-server://status/<slot>` 严格按 `disconnected → installing → connecting → connected` 跃迁；SSH 鉴权失败时显示 stderr 真实原因，绝不假绿灯。
6. **端到端远端对话**：在环境切换器选中已连服务器后，可看到该服务器的工作区与历史会话，新建会话并完成至少一轮真实 agent 对话（流式输出正常）。
7. **远端添加项目目录**：在远端环境下点击添加项目，弹出 `RemoteDirPicker`，通过 `fs/listDir` 浏览服务器目录并成功 `workspace/add`。
8. **远端模型引导**：对未配置 `models.json` 的新服务器，GUI 内完成模型与 Key 配置，写入远端 `~/.yi-agent/models.json` 且不触发本机 `restartSidecar()`，配置后立即可对话。
9. **多环境并行运行**：服务器 A 有会话正在流式输出时切回本机或服务器 B，切回 A 后流式内容完整、无断流、无帧串台。
10. **跨槽位审批与 Diff 隔离**：后台服务器触发权限审批时在环境切换器亮红点，不抢占当前窗口；切过去批准后正确发往来源槽位。切槽位后 Diff 面板自动重置且旧槽位异步响应不污染新槽位。
11. **灵动岛跨槽位跳转**：灵动岛记录 `(slot, threadId)`，点击后台远端会话条目能先切槽位再打开对应会话。
12. **关开关与清理**：关闭 `remote_ssh` 开关后立即杀掉全部远端 SSH 进程、dispose 前端远端客户端并自动切回本机；冗余的 `remote/relayTargets`、`remote_session.rs`、`remote-status.json` 已彻底移除且 `just ci` 与桌面前端测试全绿。
