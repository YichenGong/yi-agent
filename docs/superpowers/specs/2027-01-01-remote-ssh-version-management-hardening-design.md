# Remote SSH 远端版本管理加固设计

> 日期：2027-01-01
> 状态：设计完成，待实现

## 1. 背景与目标

当前 Remote SSH 的远端组件更新策略采用“强绑定版本 + 按需连接探测 + 缺失即安装 + 差分传输”：
- `DEFAULT_BINARY_VERSION`（[profile.rs](desktop/src-tauri/src/remote/profile.rs)）与 [tauri.conf.json](desktop/src-tauri/tauri.conf.json) 的桌面应用版本强绑定；
- 已有同架构本地 sidecar 复用、`zstd --patch-from` 差分传输和“探测与下载并行”优化，单次升级耗时和流量成本已经可控。

**核心取舍：继续维持 `DEFAULT_BINARY_VERSION` 与桌面 App 版本强绑定**（避免解耦后忘记 bump 导致 `method not found` 的历史事故），在此基础上集中修复现有策略中的 6 处准确性、可观测性与容错短板：

1. **探测阶段精确版本匹配**：消除 `grep -Fq` 的前缀/预发布版本误命中。
2. **`remote_arch` 乐观缓存自动纠正**：宿主机/容器换架构时不再硬拒卡死，自动按新架构安装并回写缓存。
3. **显式强制重装（`force_reinstall`）**：无需手工选本地文件即可从正常渠道（sidecar / release / 差分）强制重新安装远端组件。
4. **区分“实际运行版本”与“配置目标版本”**：后端透出 `runningVersion` 与 `defaultBinaryVersion`，设置页在已连接且配置变更时给出“重连并切换”引导。
5. **握手阶段主动感知版本偏斜**：在 `initialize` 拿到远端 `serverInfo.version` 时即比对本机版本，偏旧时在主界面给出非阻塞升级横幅，不必等到具体 RPC 报 `-32601`。
6. **监督循环二进制缺失自愈**：远端二进制在运行期/重连期被外部清理时，识别退出码 `127` / 文件不存在并自动触发最多 1 次 `ensure_installed` 自愈，失败则快速停手并给出 `remote_binary_missing` 机器码。

---

## 2. 非目标（Out of Scope）

- 不引入后台定时轮询或常驻“远端版本检查”服务；探测仍只在 `remote_connect` 与监督循环二进制缺失自愈时执行。
- 不将 `DEFAULT_BINARY_VERSION` 与桌面应用版本解耦。
- 不改动 `remote.json` 的 `CONFIG_VERSION`（保持 v2，无破坏性迁移）。
- 不为远端二进制引入额外 `.meta` 落盘文件（精确 `--version` 匹配 + `force_reinstall` 入口已覆盖常规与开发期覆盖需求）。

---

## 3. 详细设计

### 3.1 探测阶段精确版本匹配（`probe.rs`）

**现状问题**：
`probe_command(version)` 使用 `grep -Fq '<version>'` 检查 `"$BIN" --version` 输出。`0.1.3` 会误命中 `0.1.31`，`0.1.31-dev` 也会误命中 `0.1.31`。

**方案**：
1. 修改 `probe_command(version)`（[probe.rs](desktop/src-tauri/src/remote/probe.rs)），仍保持**单行、一次 SSH 往返**：
   - 不再在远端 shell 里用 `grep -Fq` 决定 `YI_VERSION_OK`；
   - 改为当 `[ -x "$BIN" ]` 成立时读取第一行 `--version` 输出，打印 `YI_BIN_VERSION=<第一行>`（无可执行文件时输出 `YI_BIN_VERSION=`）：
     ```sh
     if [ -x "{bin}" ]; then V=$("{bin}" --version 2>/dev/null | head -n 1); else V=''; fi; echo "YI_BIN_VERSION=$V"
     ```
2. 在 Rust 侧新增纯函数 `extract_reported_version(line: &str) -> Option<&str>` 与 `version_matches(reported_line: &str, expected: &str) -> bool`：
   - `yi-agent --version` 输出格式为 `yi-agent <version>`（如 `yi-agent 0.1.31` 或 `yi-agent 0.1.31-dev`，来自 clap `CLAP_VERSION`）；
   - `extract_reported_version` 按空白切分，若首段为 `yi-agent` 取第二段，否则取第一段；去掉前导 `v`（若有，仅当剩余部分以数字开头）；
   - `version_matches` 要求 `extract_reported_version(line) == Some(expected)` **精确全等**。
3. 修改 `parse_probe(output: &str, expected_version: &str) -> Result<RemoteProbe, String>`：
   - `RemoteProbe` 新增字段 `reported_version: Option<String>`；
   - 优先解析 `YI_BIN_VERSION=`：调用 `extract_reported_version` 写入 `reported_version`，`version_installed = version_matches(raw, expected_version)`；
   - 兼容兜底：若输出中无 `YI_BIN_VERSION=` 但存在旧标记 `YI_VERSION_OK=`（方便单测或过渡兼容），按 `YI_VERSION_OK=1` 解析，此时 `reported_version = None`。

### 3.2 `remote_arch` 乐观缓存自动纠正（`bridge.rs`）

**现状问题**：
`ensure_installed` 在 `server.remote_arch` 与 `probe.target` 不一致时直接 `return Err("... refusing to upload a binary built for another architecture")`。但 `remote_upsert` 只在 `host`/`port` 变化时清空 `remote_arch`，导致同主机换架构（如容器重建）后陷入死胡同。

**方案**：
1. `server.remote_arch` 明确定位为**乐观并发加速缓存**（仅用于决定是否并行预下载），不再用于硬拒：
   - `ensure_installed` 探测完成后得到真实 `target = probe.target`；
   - 判断 `let arch_matched = server.remote_arch.as_deref() == Some(target);`；
   - 若 `arch_matched == false`（包含原先为 `None` 或原先架构已过期）：
     - 丢弃并行预下载线程基于旧架构产生的 `prep_result`（用 `Ok(None)` 替代），避免把错架构的 sidecar 或缓存路径传给 `install_for_server`；
     - 后续安装严格使用探测到的真实 `target`（重新查本地 sidecar / 缓存 / 下载）；
     - 安装或短路成功后返回 `Ok(Some(target.to_string()))`。
2. `connect_remote` 收到 `Ok(Some(target))` 后，只要 `task_server.remote_arch.as_deref() != Some(target.as_str())` 就调用 `persist_remote_arch(&task_config, &task_server.id, target)` 写回 `remote.json`（原先只在 `is_none()` 时写回）。
3. 保留 `from_path` 场景：用户显式传 `from_path` 时本身不跑并行预下载，也不应被旧 `remote_arch` 拦截，探测到的真实 `target` 照常回写。

### 3.3 显式强制重装（`force_reinstall`）

**后端**：
1. `remote_connect`（[bridge.rs](desktop/src-tauri/src/bridge.rs)）新增可选参数 `force_reinstall: Option<bool>`（Tauri 自动将缺失字段映射为 `None`，向后兼容所有已有调用方）：
   ```rust
   pub async fn remote_connect(
       app: AppHandle,
       server_id: String,
       from_path: Option<String>,
       force_reinstall: Option<bool>,
   ) -> Result<(), String>
   ```
2. `resolve_install_source` 签名扩展为：
   ```rust
   fn resolve_install_source(
       from: Option<&Path>,
       force_reinstall: bool,
       version_installed: bool,
       prep: Result<Option<PathBuf>, String>,
   ) -> Result<Option<Option<PathBuf>>, String>
   ```
   仅当 `from.is_none() && !force_reinstall && version_installed` 时短路返回 `Ok(None)`；当 `force_reinstall == true` 时不短路，走正常的 `local_sidecar` / 本地缓存 / Release 下载 + 差分或全量上传 + 远端原子 `mv -f` 替换。
3. 已有 `connect_remote` 在 `ensure_installed` 成功后会调用 `spawn(&app, key)`，而 `spawn` 会递增代数并杀掉旧进程再拉起新进程，因此对已连接的服务器直接调用 `remote_connect(..., force_reinstall: Some(true))` 即可完成“重装并重启”。

**前端**：
- 在 [RemoteSettings.tsx](desktop/src/RemoteSettings.tsx) 的 `ServerRow` 操作栏中增加“重新安装”按钮（次级幽灵样式 `SETTINGS_BTN_GHOST`，位于“编辑”旁，安装中/繁忙时禁用），点击调用 `invoke("remote_connect", { serverId: server.id, fromPath: null, forceReinstall: true })`。

### 3.4 区分“实际运行版本”与“配置目标版本”

**后端（[bridge.rs](desktop/src-tauri/src/bridge.rs)）**：
1. `remote_list` 返回体新增 `defaultBinaryVersion: DEFAULT_BINARY_VERSION`：
   ```json
   {
     "enabled": true,
     "defaultBinaryVersion": "0.1.31",
     "servers": [...]
   }
   ```
2. `Sidecar` 新增槽位级运行版本表 `running_versions: Mutex<HashMap<ProfileKey, String>>`：
   - 提供 `set_running_version(&self, key: &ProfileKey, version: String)`、`clear_running_version(&self, key: &ProfileKey)`、`running_version(&self, key: &ProfileKey) -> Option<String>`；
   - 在 `spawn_remote_once` 启动 ssh 前写入 `version`（即本次 ssh 实际拉起的目标版本）；
   - 在监督循环进入 `Disconnected`、`remote_disconnect`、`kill_remote_slots` 时清空 `running_version`。
3. `StatusPayload` 新增可选字段：
   ```rust
   #[serde(skip_serializing_if = "Option::is_none")]
   running_version: Option<String>,
   ```
   `Sidecar::set_state` 组装 `StatusPayload` 时自动附带当前槽位的 `running_version`（仅在 `Connecting` / `Connected` 时有值，`Disconnected` / `Installing` 时为 `None`）。
4. `remote_status_impl` 在每个槽位条目中同样输出 `runningVersion`（存在时写入）。

**前端（[RemoteSettings.tsx](desktop/src/RemoteSettings.tsx) & [useRemoteEnvironments.ts](desktop/src/hooks/useRemoteEnvironments.ts)）**：
1. `RemoteSlotState`、`StatusEventPayload`、`StatusRow` 均增加 `runningVersion?: string | null`。
2. `RemoteSettings` 从 `remote_list` 读取 `defaultBinaryVersion`（缺省回落为 `null`），计算每台服务器的期望版本：
   `targetVersion = server.binary_version?.trim() || defaultBinaryVersion`。
3. 展示与引导：
   - 服务器副标题行：若 `status === "connected"` 且有 `runningVersion`，显示实际运行版本；否则在配置了 `binary_version` 时显示配置版本。
   - **版本待切换提示**：当 `status === "connected"` 且 `runningVersion != null && targetVersion != null && runningVersion !== targetVersion` 时，渲染一条 `tone="warning"` 横幅：“当前运行 {running}，重连后将切换到 {target}”，附带一键“重连并切换”按钮（调用 `remote_connect`）。

### 3.5 握手阶段主动感知版本偏斜

**纯函数模块（新建 `desktop/src/lib/remoteVersionSkew.ts`）**：
1. `parseServerVersion(initialized: Record<string, unknown>): string | null`
   - 读取 `initialized.serverInfo?.version`（兼容字符串，trim 后非空返回）。
2. `parseSemverTriplet(version: string): [number, number, number] | null`
   - 提取前导 `(\d+)\.(\d+)\.(\d+)`（允许后缀 `-dev` / `+meta`，前缀允许可选 `v`）；格式不合法返回 `null`。
3. `isRemoteVersionOutdated(remoteVersion: string | null | undefined, localVersion: string | null | undefined): boolean`
   - 两边均能解析为三元组时，按 `(major, minor, patch)` 字典序比较，仅当 `remote < local` 时返回 `true`；任一侧无法解析时返回 `false`（不误报）。

**接线**：
1. [handshakeRecovery.ts](desktop/src/hooks/handshakeRecovery.ts)：
   - 在 `initialize` 成功后，解析 `const remoteVer = parseServerVersion(initialized)`；
   - 新增可选回调 `onSlotServerVersion?: (slot: string, version: string | null) => void`（通过 `slotOfClient(client)` 传入对应槽位 id）。
2. `App.tsx` / `MainLayout.tsx`：
   - 维护 `remoteServerVersions: Record<string, string | null>`（记录每个远端槽位握手回报的真实 `serverInfo.version`）；
   - 当当前活跃槽位是远端槽位，且 `isRemoteVersionOutdated(remoteServerVersions[activeSlot], serverVersion)` 为 `true`（`serverVersion` 为本地槽位 `build/info` 返回的本机版本）时，在主内容区顶部展示一条可关闭的非阻塞告警横幅：
     - 文案：“远端组件版本（{remote}）低于本机版本（{local}），部分新功能可能不可用。”
     - 操作按钮：“升级到本机版本”——先调用 `remote_upsert` 将该服务器的 `binary_version` 设为 `null`（保留其余字段不变），再调用 `remote_connect(serverId)` 触发升级与重连；同时提供一个“稍后”关闭按钮（按 `(slot, remoteVersion)` 记入内存，避免同版本反复打扰）。

### 3.6 监督循环二进制缺失自愈（`bridge.rs`）

**分类器扩展**：
1. `ExitVerdict` 扩展为：
   ```rust
   #[derive(Debug, PartialEq, Eq)]
   enum ExitVerdict {
       HostKeyUntrusted,
       BinaryMissing,
       Retry,
   }
   ```
2. 新增 `classify_exit_with_code(exit_code: Option<i32>, stderr_tail: &str) -> ExitVerdict`（保留 `classify_exit` 或直接统一调用它）：
   - 优先级 1：`is_host_key_error(stderr_tail)` → `ExitVerdict::HostKeyUntrusted`；
   - 优先级 2：`exit_code == Some(127)` 或 `is_binary_missing_error(stderr_tail)`（不区分大小写匹配 `no such file or directory` 或 `not found`，且 stderr 中包含 `yi-agent` 或 `.yi-agent/bin`）→ `ExitVerdict::BinaryMissing`；
   - 其余 → `ExitVerdict::Retry`。

**监督循环自愈逻辑（`bridge.rs::spawn`）**：
1. 在 `spawn` 监督循环内：
   - 记录本次子进程退出码 `last_exit_code: Option<i32>`（从 `CommandEvent::Terminated(payload)` 捕获 `payload.code`）；
   - 记录 `self_healed_binary: bool = false`（每次 `reached_connected == true` 时复位为 `false`）。
2. 当远端槽位 `!reached_connected` 且 `classify_exit_with_code(last_exit_code, &tail) == ExitVerdict::BinaryMissing` 时：
   - 若 `!self_healed_binary`：
     - 置 `self_healed_binary = true`；
     - 发射 `SlotState::Installing { stage: "probing", progress: None }`；
     - 在 `spawn_blocking` 中加载 `remote.json` 对应服务器并调用 `ensure_installed(&server, &home, &version, None, false, &progress)`（支持回写更新后的 `remote_arch`）；
     - 核对 `is_current_generation(&key, my_gen)` 与 `should_respawn(&state, &key)`；
     - 若自愈成功：`continue` 立刻进入下一轮 `spawn_once`，不增加 `consecutive_restarts`、不睡眠退避；
     - 若自愈失败：走下面的“停止重试并报错”分支（reason 为自愈失败原因）。
   - 若 `self_healed_binary` 已为 `true`（自愈后依然缺失）或自愈本身失败：
     - `state.set_state(&app, &key, SlotState::Disconnected, Some(reason), Some("remote_binary_missing".to_string()))`；
     - `state.unmark_desired(&key)`；
     - 立即 `return` 终止监督循环，不再进行无意义的 5 次退避。

**前端响应（[RemoteSettings.tsx](desktop/src/RemoteSettings.tsx)）**：
- 识别 `slot?.errorCode === "remote_binary_missing"`，在错误横幅下方展示醒目的“重新安装并连接”按钮（调用 `remote_connect` 带 `forceReinstall: true`）。

---

## 4. 契约与兼容性

| 契约项 | 变更 | 向后兼容性 |
|---|---|---|
| `remote_connect(server_id, from_path, force_reinstall)` | 新增 `force_reinstall: Option<bool>` | 完全兼容：旧调用方不传时视为 `false` |
| `remote_list` 返回值 | 新增 `defaultBinaryVersion: string` | 完全兼容：纯新增字段 |
| `remote_status` / `app-server://status/<slot>` | 新增 `runningVersion?: string`；新增 `errorCode = "remote_binary_missing"` | 完全兼容：可选字段，缺失时不序列化 |
| `remote.json` | 不改 schema 版本（仍为 v2） | 完全兼容 |
| `probe_command` 输出 | 新增 `YI_BIN_VERSION=` 替代 `YI_VERSION_OK=` | `parse_probe` 同时兼容旧 `YI_VERSION_OK=` |

---

## 5. 测试与验收标准

1. **Rust 单测（`desktop/src-tauri`）**：
   - `probe.rs`：`0.1.3` 不匹配 `0.1.31`、`0.1.31-dev` 不匹配 `0.1.31`、`yi-agent 0.1.31` 精确匹配 `0.1.31`、缺失二进制返回 `version_installed = false`、兼容 motd 噪声。
   - `bridge.rs`：
     - `resolve_install_source`：`force_reinstall = true` 绕过短路；`force_reinstall = false && from.is_none() && version_installed` 短路并丢弃 prep 错误；
     - `remote_arch` 自动纠正：配置 `x86_64-unknown-linux-gnu` 而探测返回 `aarch64-apple-darwin` 时丢弃旧架构 prep 结果、不硬拒，并更新回写；
     - `classify_exit_with_code`：`HostKeyUntrusted` > `BinaryMissing`（exit 127 或 stderr 含 `yi-agent` + `No such file or directory`）> `Retry`；
     - `running_version` 在 `StatusPayload` 与 `remote_status` 中的序列化与清空行为；
     - `remote_list` 包含 `defaultBinaryVersion` 且等于 `DEFAULT_BINARY_VERSION`。
2. **前端单测（`desktop/`，vitest）**：
   - `remoteVersionSkew.test.ts`：`parseServerVersion`、`parseSemverTriplet`、`isRemoteVersionOutdated` 覆盖正常版本、带 `-dev` 后缀、同版本、高版本、非法字符串。
   - `RemoteSettings.test.tsx`：
     - “重新安装”按钮调用 `remote_connect` 带 `forceReinstall: true`；
     - 已连接且 `runningVersion !== targetVersion` 时显示“重连并切换”横幅并触发 `remote_connect`；
     - `errorCode === "remote_binary_missing"` 时显示“重新安装并连接”按钮。
   - `useRemoteEnvironments.test.tsx`：透传 `runningVersion`（快照与事件两条路径）。
   - `App.test.tsx`（或独立组件测试）：活跃远端槽位握手返回旧版本时渲染版本偏斜横幅，点击“升级到本机版本”触发 `remote_upsert(binary_version: null)` + `remote_connect`。
3. **项目进度台账**：
   - 同步更新 [docs/project-management/remote-ssh.md](docs/project-management/remote-ssh.md) 对应条目与可验证判据。
