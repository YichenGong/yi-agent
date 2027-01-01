# 远端 SSH 执行（实验功能）

设计依据：[spec](../superpowers/specs/2026-12-02-remote-ssh-server-model-design.md)，
实施计划：[plans](../superpowers/plans/2026-12-02-remote-ssh-server-model.md)。
历史基线（每项目进程 + 每项目 relay session）已废弃，保留为
[2026-10-31 spec](../superpowers/specs/2026-10-31-remote-ssh-execution-design.md)。

**状态：实验阶段。** 实验开关 `remote_ssh` 默认关；关着时整块环境 UI 不渲染，
所有非清理类 `remote_*` 命令被闸门拒绝。

## 核心模型：槽位 = 服务器

v2 把「远端」从「每个项目一个进程 + 一条 relay session」收敛成「一台服务器一个
槽位」：

- **一个槽位一台服务器**：槽位 id 就是服务器 id（`^[a-z0-9][a-z0-9-]{0,31}$`，
  且不得为 `local`）。`remote.json` v2 存
  `{version:2, servers:[{id,label,host,port?,remote_arch?,binary_version?,workspaces?}]}`
  （`workspaces` 为可选字段：旧 v2 无此字段反序列化为空数组，空数组不写盘）。
- **一条 SSH 通道**：`ssh -o BatchMode=yes -o ConnectTimeout=20
  -o StrictHostKeyChecking=yes [-p <port>] <host>
  'exec "$HOME/.yi-agent/bin/<version>/yi-agent" app-server attach [--replace]'`
  — 没有 `--relay`、没有 `cd`、不设 `YI_AGENT_HOME`。帧仍走
  `app-server://message/<slot>`。自 2027-01-01 起远端是**常驻 UDS `app-server`**，
  `attach` 只是转发进程（见后文「远端常驻 UDS App-Server」一节）。
- **槽位只按需连接、隐式路由**：挂载时只读清单与状态；展开远程工作区、
  选中远程会话/草稿工作区、或点「选择文件夹」「配置模型」才
  `ensureSlotConnected` 拉 ssh 通道。全局环境切换器已移除；选中会话或切换
  草稿工作区时自动对齐焦点槽位，侧边栏本机数据固定走 `local` 槽位。
- **前端按槽位一套读法**：`build/info`、`flags/*`、`ui/settings/*` 恒为本机；
  `workspace/*`、`thread/*`、`turn/*`、`model/*`、`onboarding/*`、`fs/listDir`、
  `fs/createDir`、`agent/*`、`side/*` 走目标/活动槽位（「设置 → 模型」可切换目标
  服务器）；审批带 `sourceSlot`，回包发回来源槽位。

## 完成情况（12 项验收 + Windows 客户端适配）

- [x] **1 开关与门禁**：`remote_ssh` 关时侧栏无切换器、设置页无远程分区，非
      清理类命令一律被闸门拒绝 — `desktop/src-tauri/src/bridge.rs:1572`
      （`every_remote_command_is_gated_or_is_cleanup`）；
      `desktop/src/components/ThreadSidebar.tsx`（`remoteEnabled` 条件下才挂
      `EnvironmentSwitcher`）
- [x] **2 新增服务器零阻塞**：`remote_upsert` 只落盘，不做 SSH 探测 —
      `desktop/src-tauri/src/bridge.rs`（`remote_upsert`）；
      `desktop/src-tauri/src/remote/config.rs:40`（v2 载入，v1/损坏视为空）
- [x] **3 首次主机信任**：识别 `Host key verification failed` → 提示指纹 →
      「信任并重试」写入 `known_hosts`。走一次真实 ssh 连接学指纹（继承 SSH
      配置别名 / `ProxyJump` / 端口），`ssh-keyscan` 仅作直连兜底 —
      `desktop/src-tauri/src/remote/install.rs:340`（`learn_host_key`）；
      `:413`（`trust_host_key`）；`:494`（`append_known_hosts_for_port`，0700/0600、
      去重、只收公钥行、非默认端口补 `[host]:port`）；
      `desktop/src-tauri/src/bridge.rs:1373`（`remote_trust_host`）
- [x] **4 自动安装与原子落位**：下载校验 → 唯一临时路径 `scp` → 原子 `mv`，
      并发连接同机不互踩 — `desktop/src-tauri/src/remote/install.rs:138`
      （`install_for_server`）；`:88`（`install_lock`，键 `(host,port,version)`）
- [x] **5 真实连接状态**：`disconnected → installing → connecting → connected`，
      只有收到**真正的 JSON-RPC 帧**才置 `connected`；SSH 失败带 stderr 尾部与原
      因，不假绿灯 — `desktop/src-tauri/src/bridge.rs:57`（`SlotState`）、
      `:1445`（`forward_stdout`）、`:105`（`status_payload`）；
      `desktop/src/App.tsx:5229`（`toneOfStatusRow`：有 `errorCode` 即红点）
- [x] **6 端到端远端对话**：切槽位可看到该服务器的工作区与历史会话 —
      `desktop/src/App.tsx:5062`（`switchSlot`）
- [x] **7 远端添加项目**：`RemoteDirPicker` 经 `fs/listDir` 浏览后
      `workspace/add` — `desktop/src/components/RemoteDirPicker.tsx:87`；
      `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs:111`（`fs/listDir`，
      只读、需 `Admin` scope，见 `:116`）
- [x] **8 远端模型引导**：指向那台服务器的 `~/.yi-agent/models.json`，**不**重启
      本机侧车 — `desktop/src/App.tsx`（`remoteNeedsModels` 分支：
      `targetServer` + 只 `model/list`，无 `restartSidecar()`）；
      `desktop/src/components/OnboardingWizard.tsx:139`
- [x] **9 多环境并行**：每槽位独立客户端与帧路由，非活动槽位的通知不写当前视图
      — `desktop/src/lib/clientRegistry.ts`；`desktop/src/hooks/notificationRouter.ts`
- [x] **10 跨槽位审批与 Diff 隔离**：后台审批在切换器亮红点、不抢窗口，切过去
      批准后回发来源槽位；切槽位重置 Diff — `desktop/src/App.tsx`
      （`pendingApprovalsBySlot` 与 `switchSlot` 内的 `resetThreadDiff()`）
- [x] **11 灵动岛跨槽位跳转**：岛记录 `(slot, threadId)`，点击先切槽位再开会话 —
      `desktop/src-tauri/src/island.rs:360`（`island_open_thread`，
      `slot: Option<String>`）；`desktop/src/lib/island/model.ts:17`；
      `desktop/src/App.tsx`（`island://open-thread` 监听器同时接受
      `{slot,threadId}` 与裸字符串，先 `switchSlot` 再 `selectThread`）
- [x] **12 关开关与清理**：杀掉全部远端 SSH、dispose 前端远端客户端并切回本机；
      冗余的 `remote/relayTargets`、`remote_session.rs`、`remote-status.json`
      已彻底移除 — `desktop/src-tauri/src/bridge.rs`（`remote_ssh` 写 false 后
      `kill_remote_slots` → `switchSlot(local)` → `registry.removeRemotes()`）；
      已删除：`yi-agent-rs/crates/yi-agent-app-server/src/rpc/remote.rs`、
      `.../src/remote_session.rs`、`desktop/src-tauri/src/remote/status.rs`、
      `desktop/src/lib/relayTargets.ts`、`desktop/src/lib/remoteProfiles.ts`

### 待真机验证

- [x] **验收 6 / 9 的真机部分**：2026-12-05 在 `AgenticDev`（Linux x86_64，
      经 `ProxyJump gpu-jump`）上跑通。install 链路 13s scp + 2s 原子落位；
      以代码同款 argv `ssh … 'exec "$HOME/.yi-agent/bin/0.1.20/yi-agent" app-server
      --listen stdio://'` 起服务后完成一轮真实对话（`thread/reasoningDelta` →
      `item/delta` → `turn/completed`，1.2s 内流式到齐，无断流）。
- [x] **验收 3 / 4 的真机部分**：2026-12-05 真机确认了两处原实现不通的场景，并已修：
      `ssh-keyscan 10.11.0.76` 直连被对端关闭（0 行）、`ssh-keyscan AgenticDev`
      不解析 SSH 配置别名；现改为先用一次真实 ssh 连接（`accept-new` + 临时
      `UserKnownHostsFile`）学指纹，`ssh-keyscan` 仅作直连兜底。真机验证：学到
      指纹后仅凭该文件 `StrictHostKeyChecking=yes` 可连上。
- [ ] **桌面 GUI 点击级验证**：上面用与代码一致的 argv 驱动同一台机器，尚未在
      图形界面里点「连接 → 切换槽位 → 新建会话」。前端单测与静态检查全绿。

## 已知限制

- 远端需自行配置模型；未配置时 `model/list` 返回 `-32027 model_not_configured`
  （属预期，前端据此请出引导）。GUI 引导写入的是**远端** `~/.yi-agent/models.json`，
  不会复制本机密钥。
- ~~不做会话恢复：远端通道断开会重连，进程内状态不保留。~~（2027-01-01 已改变：远端
  改为常驻 UDS `app-server`，本地断连后重新 `attach` 回同一进程，在途 turn 与挂起审批
  继续存活 — `desktop/src-tauri/src/remote/argv.rs:72`。）本机 `local` 槽位仍是
  `stdio` 侧车，进程退出即丢内存状态。
- `remote.json` v2 **不迁移** v1：升级后旧配置视为空（需重新添加服务器）。
  v1 是实验功能且默认关，故按数据丢失风险可接受处理。
- 默认远端版本 `DEFAULT_BINARY_VERSION` 必须与 `tauri.conf.json` 的 `version`
  一致；由 `default_binary_version_matches_tauri_conf` 在编译产物里断言守住
  （2026-12-05 曾停在 `0.1.19`，导致 0.1.20 才发布的 `fs/listDir` 在远端
  `method not found`）。
- 默认版本指向的发布版本必须真的带 `fs/listDir` 与 `fs/createDir`：远端目录选择器
  依赖它们（`fs/createDir` 缺失时选择器内联提示升级远端组件）。

## 统一工作区模型与可折叠远程目录选择器（spec 2026-12-31-remote-ssh-workspace-and-dir-picker-design）

设计见 [统一工作区模型与可折叠远程目录选择器设计](../superpowers/specs/2026-12-31-remote-ssh-workspace-and-dir-picker-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-31-remote-ssh-workspace-and-dir-picker.md)。

- [x] **`remote.json` v2 扩展 `workspaces` + 两条门禁命令** — `RemoteServer.workspaces`（`desktop/src-tauri/src/remote/profile.rs:84`，`serde(default, skip_serializing_if = "Vec::is_empty")`）；`remote_workspace_add`/`remote_workspace_remove` 首句 `remote_gate()?`（`desktop/src-tauri/src/bridge.rs:1684`/`:1702`），走 `flock` + 原子写；`remote_upsert` 编辑保留既有 `workspaces`。判据：`cd desktop/src-tauri && cargo test --lib remote::config`（含 `v2_without_workspaces_field_loads_as_empty_vec`、`add_and_remove_server_workspace_dedupes_and_is_idempotent`）与 `cargo test --lib remote_commands_deny_when_gate_closed`
- [x] **后端 RPC `fs/createDir`** — `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs:108`（`create_dir_entry`）、`:192`（路由），要求 `Scope::Admin`、`spawn_blocking` 执行 `std::fs::create_dir`，拒绝空名 / `.` / `..` / 含 `/` `\` `\0` / 已存在。判据：`cd yi-agent-rs && cargo test -p yi-agent-app-server --lib rpc::fs`（11 passed）
- [x] **前端纯模型 `unifiedWorkspace`** — `desktop/src/lib/unifiedWorkspace.ts:50`（`remoteWorkspaceKey`）、`:54`（`parseWorkspaceKey`）、`:135`（`mergeUnifiedWorkspaces`）：本机在前、远程在后、持久化名单与 `workspace/list` 并集去重、`remoteEnabled === false` 零远程项。判据：`cd desktop && npx vitest run src/lib/unifiedWorkspace.test.ts`
- [x] **可折叠树形 `RemoteDirPicker` + 行内新建文件夹** — `desktop/src/components/RemoteDirPicker.tsx:747`（`role="tree"`）、`:431`（`fs/createDir`）；仅展示目录、单击选中、双击/箭头展开、空目录提示、路径重定根与「显示隐藏项」重拉（失效折叠目录缓存 `cdf7e4d3f`）、`-32601` 内联升级提示（`:105`）、`generationRef` 丢弃过期响应、`client === null` 内联未连接状态。判据：`npx vitest run src/components/RemoteDirPicker.test.tsx`（24 tests）
- [x] **移除全局 `EnvironmentSwitcher` 与「切换到此服务器」** — 删除 `desktop/src/components/EnvironmentSwitcher.tsx` 及其测试；`RemoteSettings.tsx` 移除 switch-to/`onSwitchSlot`；`ThreadSidebar`/`MainLayout` 不再挂载，`settings.remoteServer.switchTo` 文案同步删除。
- [x] **统一侧边栏 + 隐式槽位路由 + 按需建连** — `desktop/src/hooks/useSessionState.ts:684`（`localWorkspaces` 独立于活动槽位）、按槽位 `groupsBySlot`；`desktop/src/App.tsx:3287`（`selectSeqRef` 保证最新跨槽选择胜出）、`:917`（`mergeUnifiedWorkspaces` 使用 `sess.localWorkspaces`）；远程行含服务器徽标/状态点/后台审批红点（`desktop/src/components/ThreadSidebar.tsx:2511`/`:2519`/`:2527`）；本地数据固定走 `LOCAL_SLOT`。判据：`npx vitest run src/hooks/useSessionState.test.tsx src/hooks/useSlotSwitching.test.tsx src/components/ThreadSidebar.remote.test.tsx src/App.test.tsx`
- [x] **`WorkspaceBubble` 与侧边栏 `+` 合并本机/远程入口** — `WorkspaceBubble.tsx` 合并列出本机与远程工作区；「浏览本地文件夹…」固定走 `LOCAL_SLOT`（`desktop/src/hooks/useDraftThreadLifecycle.ts:348`）；无服务器跳「设置 → 远程」并自动展开新增表单；有服务器逐台 `RemoteDirPicker`；远程草稿提交先 `ensureSlotConnected`、失败内联 `app.remoteDraftOffline`。判据：`npx vitest run src/components/WorkspaceBubble.test.tsx src/hooks/useDraftThreadLifecycle.test.tsx src/hooks/useComposerActions.test.tsx`
- [x] **设置页联动：`RemoteSettings` 工作区/添加文件夹/配置模型 + `SettingsModelsTab` 目标选择器** — `SettingsDialog.tsx:506`（添加文件夹先关设置再开 `RemoteDirPicker`）、`:518`（配置模型切到 models Tab 并预选该服务器）；`RemoteSettings.tsx` 展示已保存远程工作区并可一键移除；`SettingsModelsTab.tsx:153`（`selectorActive` 时渲染本机+各远程目标）、未连接显示一键「连接并加载模型配置」（`:245` `connectSeqRef` 防切目标竞态）；`OnboardingWizard` 远端缺模型提供「配置模型」跳转。判据：`npx vitest run src/RemoteSettings.test.tsx src/components/SettingsDialog.test.tsx src/components/SettingsModelsTab.test.tsx src/components/OnboardingWizard.test.tsx`

## 验证命令

```bash
# app-server（含 fs/listDir / fs/createDir 与 relay 客户端）
cd yi-agent-rs && cargo test -p yi-agent-app-server --lib

# Tauri 壳（远端模型、安装器、桥接状态机、灵动岛）
cd desktop && ./scripts/test-tauri-rust.sh

# 前端（统一工作区、隐式槽位路由、树形目录选择器、设置联动、灵动岛）
cd desktop && npx tsc --noEmit && npx vitest run

# 全量门禁
cd yi-agent-rs && cargo fmt --all && just ci
```


## Windows 客户端适配（spec 2026-12-19-windows-support-design Task 9）

设计见 [Windows 支持与双端共存版本设计](../superpowers/specs/2026-12-19-windows-support-design.md) §3.7，计划见[同名 plan](../superpowers/plans/2026-12-19-windows-support.md)。Windows 上 `ssh` / `scp` / `ssh-keyscan` 来自「可选功能 → OpenSSH 客户端」，默认可能没装；以下把客户端路径与提示跨平台化，纯逻辑由参数化函数在任意平台单测。

- [x] **空设备路径按平台取值** — `desktop/src-tauri/src/remote/install.rs:143` 的 `global_known_hosts_null_path()` 走 `global_known_hosts_null_path_for(cfg!(windows))`（`:148`）：Unix 返回 `/dev/null`，Windows 返回 `NUL`（OpenSSH for Windows 会把 `/dev/null` 当相对路径去读而报错）。用于生成 `-o GlobalKnownHostsFile=...` 与临时 known_hosts 的配置。判据：`cd desktop/src-tauri && cargo test --lib remote::install`（32 passed，含 `global_known_hosts_null_path_differs_by_platform`）
- [x] **本地路径规范化** — `install.rs:160` 的 `normalize_scp_local_path(path)` / `:165` 的 `normalize_local_path_for(path, windows)`：Windows 上 OpenSSH 把 `\` 当转义符，统一换成 `/`；Unix 路径原样保留（`\` 在 Unix 文件名里合法）。`UserKnownHostsFile` 与 `scp` 本地参数共用同一套规范化。判据：`missing` 同名测试 `normalize_local_path_handles_windows_and_unix`
- [x] **客户端缺失时给出 Windows 安装指引** — `install.rs:177` 的 `missing_client_hint(windows)`：Windows 提示在「设置 → 系统 → 可选功能 → OpenSSH 客户端」启用，或执行 `Add-WindowsCapability -Online -Name OpenSSH.Client~~~~0.0.1.0`；Unix 提示安装 `openssh-client`/`openssh`。`launch_error`（`:187`）与 `ensure_ssh_client_available`（`:203` / `:208` 的 `_for`）在 `ErrorKind::NotFound` 时带上这段指引，而不是只报 `program not found`。判据：测试 `missing_ssh_client_reports_windows_openssh_hint`、`ensure_ssh_client_available_accepts_an_installed_client`
- [x] **`ensure_ssh_client_available` 先探活再用** — `install.rs:203` 在启动 `ssh` / `scp` / `ssh-keyscan` 前执行 `program -V`（stdin/stdout/stderr 全部 `null`，只需能启动，退出码非零也算可用——`scp -V` / `ssh-keyscan -V` 会打印 usage 并返回非零），仅 `NotFound` 映射为缺失指引。判据：`cd desktop/src-tauri && cargo test --lib remote::`（远程模块全部单测通过）

## Windows 全仓审计缺陷修复：scp 本地路径与系统 OpenSSH 优先（spec 2026-12-27-windows-audit-bugfixes-design M9 Task 12）

设计见 [Windows 全仓审计缺陷修复设计](../superpowers/specs/2026-12-27-windows-audit-bugfixes-design.md) M9，计划见[同名 plan](../superpowers/plans/2026-12-27-windows-audit-bugfixes.md) Task 12。

- [x] **`normalize_local_path_for` 剥 verbatim 与优先系统 `scp.exe`** — `desktop/src-tauri/src/remote/install.rs:170` 的 `normalize_local_path_for` 在 Windows 先剥 `\\?\UNC\` → `\\` 与 `\\?\C:` → `C:` 再换 `/`；`:189` 的 `resolve_scp_program` 经 `:198` 的 `resolve_scp_program_for` 优先返回 `%SystemRoot%\System32\OpenSSH\scp.exe`（`:181` 的 `WINDOWS_INBOX_SCP_RELATIVE`，存在时），避免被 PATH 中 Git for Windows / MSYS2 的 `scp.exe` 抢占把 `C:` 当主机名。判据：`cd desktop/src-tauri && cargo test --lib remote::`（`normalize_local_path_for_strips_windows_verbatim_prefix` `:1238`、`resolve_scp_program_prefers_windows_system_openssh_when_present` `:1266`）

## 远程 SSH 安装加速、断点续传与进度条（spec 2026-12-31-remote-ssh-install-speedup-and-progress-design）

设计见 [远程 SSH 安装加速、弱网断点续传与进度条设计](../superpowers/specs/2026-12-31-remote-ssh-install-speedup-and-progress-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-31-remote-ssh-install-speedup-and-progress.md)。

- [x] **Release 体积优化** — `yi-agent-rs/Cargo.toml:170` 新增 `[profile.release]`：`lto = "thin"`（`:171`）、`codegen-units = 1`（`:172`）、`strip = "symbols"`（`:173`），在不显著拖慢发布编译的前提下缩小 CLI 分发体积（桌面端 crate 自带独立的 release profile，不受影响）。判据：`cd yi-agent-rs && cargo check --release -p yi-agent-paths`
- [x] **单次合并探测 `probe_command(version)` + `RemoteProbe`** — `desktop/src-tauri/src/remote/probe.rs:37` 一条单行 SSH 命令同时回报 `uname -sm`、已装版本校验、可用工具与上一个已装版本；`:64` 的 `parse_probe` 解析出 `RemoteProbe`（`:29`，含 `RemoteTools` `:21` / `Sha256Tool` `:15`，`sha256sum` 优先于 `shasum`），`parse_arch`（`:105`）保持原语义。桥接在 `desktop/src-tauri/src/bridge.rs:1724`/`:1802` 接入。判据：`bash desktop/scripts/test-tauri-rust.sh --lib remote::probe`
- [x] **Unix `ControlMaster` 连接复用与 SSH 客户端探测缓存** — `desktop/src-tauri/src/remote/argv.rs:27`（`control_master_options`：`ControlMaster=auto`/`ControlPath`/`ControlPersist=60`）、`:49`（`remote_argv_with_mux`，保留 host/version 校验）；`desktop/src-tauri/src/remote/install.rs:163`/`:168`（`mux_socket_path`/`mux_socket_path_for`：`sha256(host:port)` 前 16 hex 短 socket，0700 目录，Windows 返回 `None`、路径过长回退 `tmp_dir`）、`:135`（`ssh_args_with_mux`）、`:525`（`run_remote_with_mux`，mux 类失败由 `:541` `is_mux_failure` 判定后去掉 mux 重试一次）；`:357` 的 `AVAILABLE_CLIENTS` 只缓存 `-V` 成功结果（`:367` `ensure_ssh_client_available_for`），失败不缓存。桥接接线 `bridge.rs:1728`、`:2637`/`:2639`。判据：`bash desktop/scripts/test-tauri-rust.sh --lib remote::install && bash desktop/scripts/test-tauri-rust.sh --lib remote::argv`
- [x] **本机下载增强：Client 复用、镜像源覆盖、Range 断点续传、流式进度与保留 2 版本缓存** — `desktop/src-tauri/src/remote/fetch.rs:31`（`RELEASE_BASE_ENV`）、`:46`（`resolve_release_base`）、`:97`/`:105`（`HttpFetcher` 复用 `reqwest` Client，默认实现不 panic）、`:55`（`DownloadProgress`）、`:153`（`download_to_file`：64 KiB `:182` 分块、`Range: bytes=<已有>-` 续传、206 追加 / 200 截断重写 / 416 清掉陈旧 `.part` 重试、`:184` 退避 1s/3s/6s）、`:285`（`parse_total_bytes` 优先 `Content-Range`）、`:313`（流式 sha256）、`:360`（`download_verified_with_progress`：`.part` → 校验 → 原子 `rename`）；`desktop/src-tauri/src/remote/cache.rs:50`（`prune_keeping_recent` 保留当前 + 最近 1 个旧版本）；安装器接线 `install.rs:467`/`:511`。判据：`bash desktop/scripts/test-tauri-rust.sh --lib remote::fetch && bash desktop/scripts/test-tauri-rust.sh --lib remote::cache`
- [x] **智能传输选路、纯 SSH 断点续传与同分区原子落位** — `desktop/src-tauri/src/remote/transfer.rs:51`（`TransferMode`：`delta-zstd`/`rsync`/`zstd`/`xz`/`gzip`/`raw`）、`:120`（`choose_transfer_mode`：无本地基线走 zstd→xz→raw，有缓存 tar 走 delta-zstd→rsync→zstd→xz→gzip）、`:339`（`prepare_for_mode`：zstd -19、xz -6 -kc、`zstd --patch-from` 增量且 ≥80% 体积回退 zstd，产物按 `<version>/<target>` 与源二进制 sha16 缓存键隔离）、`:85`/`:94`（`LocalCapabilities::detect_local_capabilities`）；`:954`（`upload_resumable_and_install` 编排与透明回退）、`:499`（`SshShell`：经 mux 纯 SSH 分块上传，`.upload.<sha16>.part` 偏移续传，3 次重试退避 2s/5s/10s、45s 空闲超时）、`:1137`（`run_rsync_transfer`：`--partial --inplace --info=progress2`，失败回退纯 SSH）、`:818`/`:900`（`finalize_command_with_stage`/`finalize_command`：同目录 `.stage-<uuid>` 解码 + 可选 sha256 校验 + `chmod +x` + `mv -f` 原子落位 + 清理）、`:926`（`remote_prune_old_versions_cmd` 只留当前版本与最新旧版本）。判据：`bash desktop/scripts/test-tauri-rust.sh --lib remote::transfer`
- [x] **后端状态契约 `InstallProgress`、节流进度、探测/下载并行与同架构本地复用** — `desktop/src-tauri/src/bridge.rs:58`（`InstallProgress`：`transferredBytes`/`totalBytes`/`bytesPerSec`/`resumed`/`mode`，None 字段跳过）、`:176`（`SlotState::Installing { stage, progress }`）、`:223`/`:231`（`StatusPayload.progress` 与 `status_payload`）；`:78` 的 `ProgressThrottle`（`:95` `starting_at` 抑制重复首 stage、`:105`/`:147` 阶段切换必发、首帧、≥150ms、≥1 个百分点或完成时发）；`:1494`（`connect_remote` 将 `InstallEvent::Stage`/`Progress` 映射进槽位状态）；`:1716`（`ensure_installed`：`:1738` `std::thread::scope` 并行跑合并探测与本地准备/下载，`:1694` `prep_download_lock` 防冷缓存并发下载，`:1802` 解析探测、`:1680` `resolve_install_source` 让已装版本短路优先于本地准备报错，`:2127`/`:2151`/`:2167` 同架构本地 sidecar 复用）。判据：`bash desktop/scripts/test-tauri-rust.sh --lib bridge::`
- [x] **前端进度条组件 `InstallProgressBar`、格式化工具与状态透传** — `desktop/src/components/InstallProgressBar.tsx:25`（确定进度 `role="progressbar"` + `aria-valuenow` `:44`、无 `totalBytes` 时不带 `aria-valuenow` 的脉冲不确定条、`compact` 2px 单行布局且百分比 `shrink-0` 不被截断）；`desktop/src/lib/formatTransfer.ts:9`/`:25`/`:32`/`:64`（`RemoteInstallProgress`、`formatBytes`、`formatSpeed`、`progressPercent`）；`desktop/src/hooks/useRemoteEnvironments.ts:83`（`normalizeInstallProgress` 归一化畸形进度为 `null`）、`:117`（`sameProgress` 保持引用稳定）；`desktop/src/lib/unifiedWorkspace.ts:43`/`:135`（远程工作区变体透传 `progress`）；中英文徽章文案 `resumed`/`delta` 新增。判据：`cd desktop && npx vitest run src/lib/formatTransfer.test.ts src/components/InstallProgressBar.test.tsx src/hooks/useRemoteEnvironments.test.tsx src/lib/unifiedWorkspace.test.ts`
- [x] **设置页与侧边栏进度条接入、阶段本地化与视觉验收** — `desktop/src/RemoteSettings.tsx:68`（`parseProgress` 复用 `normalizeInstallProgress`）、`:275`/`:316`（快照与事件进度透传）、`:576`（安装中渲染 `<InstallProgressBar>`，非安装状态保留静态阶段文案）；`desktop/src/components/ThreadSidebar.tsx:84`（`remoteStageLabel` 复用 `settings.remoteServer.stage.*` 文案）、`:2797`/`:2801`（安装行渲染紧凑进度条 + 本地化阶段）；截图夹具 `desktop/scripts/browser/remote-install-progress.tsx`/`.html`，在 `desktop/scripts/browser/shot.mjs:43` 注册 `remote-install-progress` 页。判据：`cd desktop && npx vitest run src/RemoteSettings.test.tsx src/components/ThreadSidebar.remote.test.tsx`；视觉验收 `cd desktop && npm run shot -- --page remote-install-progress --theme dark --viewport 1000x1060 --out ../.artifacts/shots/remote-install-progress-dark.png`

### 验证命令（本次安装加速与进度条）

```bash
# 远端安装器 Rust 单测（探测、mux、下载、传输、桥接进度）
bash desktop/scripts/test-tauri-rust.sh --lib remote::
bash desktop/scripts/test-tauri-rust.sh --lib bridge::

# 前端（进度条组件、格式化、状态透传、设置页/侧边栏）
cd desktop && npx tsc --noEmit && npx vitest run

# 进度条视觉验收（dark / light）
cd desktop && npm run shot -- --page remote-install-progress --theme dark --viewport 1000x1060 --out ../.artifacts/shots/remote-install-progress-dark.png

# 全量门禁
cd yi-agent-rs && just ci
```

## 远端版本管理加固（spec 2027-01-01-remote-ssh-version-management-hardening-design）

设计见 [Remote SSH 远端版本管理加固设计](../superpowers/specs/2027-01-01-remote-ssh-version-management-hardening-design.md)，计划见[同名 plan](../superpowers/plans/2027-01-01-remote-ssh-version-management-hardening.md)。仍维持 `DEFAULT_BINARY_VERSION` 与桌面 App 版本强绑定（`desktop/src-tauri/src/remote/profile.rs`），在此基础上补齐 6 处准确性、可观测性与容错短板。

- [x] **探测阶段精确版本匹配** — `desktop/src-tauri/src/remote/probe.rs:43` 的 `probe_command(version)` 不再在远端 shell 里 `grep -Fq`（`0.1.3` 会误命中 `0.1.31`），改为把 `--version` 首行打成 `YI_BIN_VERSION=`；`:76` 的 `extract_reported_version(line)`（吃 `yi-agent <ver>` / 裸 `<ver>` / `v<ver>`，且只在前导 `v` 后紧跟数字时剥 `v`）与 `:92` 的 `version_matches(reported_line, expected)` 做精确全等；`:96` 的 `parse_probe(output, expected_version)` 产出 `RemoteProbe.reported_version`（`:33`），并保留旧 `YI_VERSION_OK=1` 标记作兜底。判据：`cd desktop/src-tauri && cargo test --lib remote::probe`（含 `extract_reported_version_handles_clap_and_bare_formats` `:244`、`version_matches_rejects_prefix_and_prerelease_skew` `:256`、`parse_probe_checks_exact_reported_version` `:264`）
- [x] **`remote_arch` 乐观缓存自动纠正** — `desktop/src-tauri/src/bridge.rs:1929` 的 `reconcile_prep_for_target(configured_arch, probed_target, prep)`：缓存架构与探测结果不符时把并行预下载产物连同其错误一并丢弃（返回 `Ok(None)`），不再硬拒；`bridge.rs:1967` 的 `ensure_installed` 去掉 `"refusing to upload a binary built for another architecture"` 分支并在 `:2058` 走该调和函数，后续安装严格用探测到的真实 `target`；`bridge.rs:1830` 的 `connect_remote` 只要 `task_server.remote_arch != Some(target)` 就 `persist_remote_arch` 回写（原先只在 `None` 时写）。判据：`cd desktop/src-tauri && cargo test --lib bridge::`（含 `reconcile_prep_discards_result_when_probed_arch_differs_from_cached` `:4512`）
- [x] **显式强制重装 `force_reinstall`** — `desktop/src-tauri/src/bridge.rs:1690` 的 `remote_connect` 新增可选参数 `force_reinstall: Option<bool>`（Tauri 缺失字段映射为 `None`，旧调用方不受影响）；`:1910` 的 `resolve_install_source(from, force_reinstall, version_installed, prep)` 只在 `from.is_none() && !force_reinstall && version_installed` 时短路，强制重装走正常渠道（本地 sidecar / 缓存 / Release 下载 + 差分或全量上传 + 远端原子 `mv -f`）；`connect_remote` 成功后 `spawn` 递增代数杀旧进程再拉起。前端入口 `desktop/src/RemoteSettings.tsx:782` 的「重新安装」幽灵按钮（安装中/繁忙禁用）调用 `remote_connect({ serverId, fromPath: null, forceReinstall: true })`（`:486`）。判据：`cd desktop/src-tauri && cargo test --lib bridge::`（`force_reinstall_bypasses_version_installed_short_circuit` `:4500`）；`cd desktop && npx vitest run src/RemoteSettings.test.tsx`（`reinstalls through remote_connect with forceReinstall` `:571`）
- [x] **区分实际运行版本与配置目标版本** — 后端：`desktop/src-tauri/src/bridge.rs:2181` 的 `remote_list` 两个分支都返回 `defaultBinaryVersion`（`:2185`/`:2193`）；`Sidecar` 新增槽位级运行版本表与 `set_running_version` / `clear_running_version` / `running_version`（`:394`/`:401`/`:407`），`StatusPayload.running_version`（`:233`，`skip_serializing_if = Option::is_none`）在 `Connecting`/`Connected` 带值、`Disconnected`/`Installing` 清空，`remote_status_impl` 同样输出 `runningVersion`（`:2137`）。前端：`desktop/src/hooks/useRemoteEnvironments.ts` 的 `StatusRow`/`StatusEventPayload` 透传并归一化 `runningVersion`；`desktop/src/RemoteSettings.tsx:573` 算 `targetVersion = server.binary_version?.trim() || defaultBinaryVersion`，`:574` 的 `versionSwitchPending` 在已连接且 `runningVersion !== targetVersion` 时渲染 `tone="warning"` 横幅「当前运行 {running}，重连后将切换到目标版本 {target}」+「重连并切换」（调 `remote_connect`），副标题在已连接且有运行版本时显示「运行中 {version}」（`:588`）；中英双语文案 `settings.remoteServer.{runningVersion,versionPendingHint,reconnectToSwitch}`。判据：`cd desktop/src-tauri && cargo test --lib bridge::`（`running_version_is_tracked_and_cleared_per_slot` `:3875`、`status_payload_includes_running_version_only_when_present` `:4253`、`cleanup_commands_remain_callable_when_gate_closed` `:3323`）；`cd desktop && npx vitest run src/hooks/useRemoteEnvironments.test.tsx src/RemoteSettings.test.tsx`（`passes runningVersion through from remote_status snapshots and status events` `:260`、`warns that a reconnect is pending when the running version is not the target` `:597`）
- [x] **握手期主动感知版本偏斜横幅** — 纯函数 `desktop/src/lib/remoteVersionSkew.ts:10`/`:25`/`:39`（`parseServerVersion`、`parseSemverTriplet`、`isRemoteVersionOutdated`，任一侧解析不出即 `false` 不误报）；`desktop/src/hooks/handshakeRecovery.ts:156` 新增可选回调 `onSlotServerVersion(slot, version)`，在 `initialize` 成功且 `if (isStale()) return;` 之后用 `slotOfClient(client)` + `parseServerVersion(initialized)` 回调（`:436`，查不到槽位不回调）；`desktop/src/App.tsx:564` 维护 `remoteServerVersions`、`:574` 维护 `dismissedSkewKeys`（键 `(slot, remoteVersion)`，按集合记在内存里），`:3989` 仅在活跃槽位是远端、`serverVersion`（本机 `build/info` 版本）可解析且 `isRemoteVersionOutdated(remote, local)` 为真、未被同键忽略时才给 `MainLayout` 传 `remoteVersionSkewBanner`；`:3956` 的 `upgradeRemoteToLocalVersion` 先 `remote_upsert({ server: { id, label, host, port, binary_version: null } })` 清手动版本锁（其余字段原样带全，宿主按 id 合并 `workspaces`）再 `remote_connect({ serverId })`；`desktop/src/components/MainLayout.tsx:1422` 在主内容区顶部（topbar 之下、看板/会话之上）渲染非阻塞 `role="status"` 横幅（`data-remote-version-skew`，`trace-warning` 语义 token），按钮「升级到本机版本」(`data-remote-version-skew-upgrade`) 与「稍后」(`data-remote-version-skew-dismiss`)；中英双语文案 `settings.remoteServer.versionSkew.{message,upgrade,dismiss}`。判据：`cd desktop && npx vitest run src/lib/remoteVersionSkew.test.ts src/hooks/handshakeRecovery.test.ts src/App.test.tsx`（`槽位端组件版本上报（onSlotServerVersion）` `handshakeRecovery.test.ts:1444`、`App remote version skew（Task 6）` `App.test.tsx:15916`）
- [x] **监督循环二进制缺失自愈** — `desktop/src-tauri/src/bridge.rs:720` 的 `ExitVerdict` 新增 `BinaryMissing`，`:733` 的 `is_binary_missing_error(stderr_tail)`（不区分大小写匹配 `no such file or directory` / `not found` 且 stderr 含 `yi-agent` 或 `.yi-agent/bin`），`:746` 的 `classify_exit_with_code(exit_code, stderr_tail)` 优先级 `HostKeyUntrusted` > `BinaryMissing`（退出码 `127` 或上述 stderr）> `Retry`；`:775` 的 `spawn` 监督循环记 `last_exit_code`（`CommandEvent::Terminated`）与 `self_healed_binary`（每次连上复位，`:1058`），远端 `!reached_connected` 且判为 `BinaryMissing` 且尚未自愈时（`:926`）发 `Installing{stage:"probing"}` 并在 `spawn_blocking` 里再跑一次 `ensure_installed(server, &home, &version, None, false, &progress)`（成功则 `continue` 立即重连，不加退避计数；失败或自愈后仍缺失则置 `Disconnected` + `errorCode = "remote_binary_missing"` + `unmark_desired` 并立刻 `return` 终止监督循环）。前端 `desktop/src/RemoteSettings.tsx:568` 识别 `errorCode === "remote_binary_missing"`，`:625` 渲染 `tone="warning"` 横幅「远端 yi-agent 组件缺失，自动重装未能恢复。你可以手动重新安装并连接。」+「重新安装并连接」（调 `remote_connect({ serverId, fromPath: null, forceReinstall: true })`）。判据：`cd desktop/src-tauri && cargo test --lib bridge::`（`classify_exit_with_code_prioritizes_host_key_then_binary_missing` `:4674`）；`cd desktop && npx vitest run src/RemoteSettings.test.tsx`（`offers reinstall-and-connect when the remote binary is missing` `:630`）

### 验证命令（本次远端版本管理加固）

```bash
# Tauri 壳（探测精确匹配、强制重装、乐观架构缓存纠正、运行版本、退出分类）
cd desktop/src-tauri && cargo test --lib

# 前端（版本偏斜纯函数、槽位版本回调、运行版本透传、设置页入口、App 版偏斜横幅、中英 i18n 对齐）
cd desktop && npx tsc --noEmit && npx vitest run

# 全量门禁
cd yi-agent-rs && just ci
```

## 远端常驻 UDS App-Server（spec 2027-01-01-remote-ssh-persistent-server-design）

设计见 [Remote SSH 远端常驻 App-Server 设计](../superpowers/specs/2027-01-01-remote-ssh-persistent-server-design.md)，计划见[同名 plan](../superpowers/plans/2027-01-01-remote-ssh-persistent-server.md)。远端从「一条 SSH = 一个 `stdio` 进程（本地关闭即退）」演进为「`setsid()` 常驻 `app-server --listen unix://<sock>` + SSH 按需 `app-server attach`」，仍复用纯 SSH `stdio` 管道，不开放 TCP 端口、不引入配对 token（UDS 权限 `0600` 即准入凭据，连接直接授予 `Scope::Admin`）。

- [x] **0 客户端挂起审批与重连重放（app-server 侧）** — `ApprovalDisconnectPolicy`（`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:35`）两档：`AbortOnDisconnectWithTimeout`（既有 `stdio`/`ws` 语义不变）与 `PersistUntilResolved`（`:40`，常驻 UDS 用）；后者在 `:1225` 跳过「无客户端即中止」分支、在 `:1308` 关掉 `PERMISSION_TIMEOUT` 超时分支，审批停在 `AwaitingApproval` 直到有客户端作答或本轮被显式中断。`PendingApproval { tx, thread_id, frame }`（`:49`，`PendingApprovals` `:58`）保留原始 `item/toolCall/requestApproval` 反向请求帧；`Broadcaster::feed_is_all`（`src/broadcast.rs:256`）作重放准入，`replay_pending_approvals`（`:505`）在 `initialize`（`Feed::All` 客户端）与 `thread/subscribe`（只重放订阅集合内的线程）后按 `perm-<n>` **数值**序（`approval_order` `:537`，`perm-2` 先于 `perm-10`）定向补帧，取快照后释放 `pending` 锁再逐帧投递；`ClientId::unix(uuid)`（`:73`）注册 UDS 客户端。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(persist_policy_)'`（2 passed：`persist_policy_keeps_awaiting_approval_with_zero_clients_and_replays_on_initialize` `src/server/tests/turn.rs:7893`、`persist_policy_replays_matching_approval_on_thread_subscribe` `:8024`）
- [x] **`serve_unix` Unix Domain Socket 传输（0 客户端常驻存活）** — `yi-agent-rs/crates/yi-agent-app-server/src/unix.rs:81`（`serve_unix`，仅 `#[cfg(unix)]`，`lib.rs` 同名 re-export）；路径契约 `default_remote_socket_path` `:69` / `remote_server_lock_path` `:59` / `remote_server_meta_path` `:64` / `RemoteServerMeta` `:51`（锁与 meta 与 socket 同目录，`instance_home = socket.parent()`）。启动序：先建私有实例目录 `0700`（`ensure_private_instance_dir` `:366`，在拿锁之前，否则 `flock` 内 `create_dir_all` 会按 umask 建目录使 0700 失效）→ 独占实例 `flock`（冲突即 `already running`，此时**尚未**碰 socket/meta，不破坏活实例）→ 清残留 socket → `UnixListener::bind` + `set_permissions(0o600)` → 原子写 meta → drop guard 在任意退出路径清 `.sock`/`.meta.json`；`serve()` 传 `stdio_eof = None` + `PersistUntilResolved`（`local_required == false`），accept 任务独占 `inbound` 发送端，故 0 客户端时主循环、tick、在途 turn 均不退出，单客户端 EOF 只注销该 `ClientId`。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(unix_)'`（3 passed：`unix_socket_has_0600_permissions_and_writes_meta_and_lock` `unix.rs:588`、`unix_server_survives_all_clients_disconnecting_and_reattaches` `:664`、`unix_server_keeps_in_flight_approval_across_client_reconnect` `:730`）
- [x] **CLI `--listen unix://` 与 `app-server attach` / `stop` 生命周期** — `yi-agent-rs/crates/yi-agent/src/config.rs:329`（`AppServerAction::{Attach { socket, replace }, Stop { socket }}`，挂在 `Command::AppServer` `:216`）；`yi-agent-rs/crates/yi-agent/src/main.rs:189`（`Listen::Unix`）、`:192` 的 `parse_listen` unix 分支（`:5843` 单测）、`:240`（`AppServerMode::Unix`）、`:515`/`:536`（`serve_unix_mode` 的 unix / 非 unix 两个 arm，非 Unix 明确报错而不是模糊解析失败）；`yi-agent-rs/crates/yi-agent/src/remote_attach.rs:183`（`run_attach`）：持 `remote-app-server.start.lock` → 复用同版本活实例 / `--replace` 或版本不符时 SIGTERM（5s）再 SIGKILL（2s）→ `spawn_daemon`（`:457`，`pre_exec(setsid)` + `stdin/stdout = null` + stderr 重定向 `logs/remote-app-server.log`，`:507` `rotate_log` 超 10 MiB 轮转）→ 轮询就绪（10s）→ `pump_both_ways`（`:567`，纯字节双向转发，stdin EOF 退出码 0）；`run_stop`（`:214`）+ `stop_remote_server`（`:316`）幂等停服并清理 socket/meta；`:291` 的 `await_reusable_instance`（3s）兜住「已持锁但 meta 尚未落盘」的 bind→meta 窗口。判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(attach_) | test(concurrent_attach) | test(stop_terminates) | test(app_server_)'`（25 passed，含 `attach_spawns_detached_server_and_reuses_same_pid_on_second_attach` `remote_attach.rs:816`、`concurrent_attach_spawns_only_one_server` `:918`、`stop_terminates_running_server_and_is_idempotent` `:953`）
- [x] **桌面桥接改走 `attach`、一次性 `--replace` 与 `remote_stop_server`** — `desktop/src-tauri/src/remote/argv.rs:72`（`remote_argv_with_options(server, version, mux, replace)` 生成 `exec "$HOME/.yi-agent/bin/<ver>/yi-agent" app-server attach[ --replace]`，`:102` 的 `ssh_argv_for_subcommand` 统一做 host/version 校验与 ssh 选项拼接）、`:90`（`remote_stop_argv_with_mux` → `app-server stop`）；桌面侧已无 `--listen stdio://`（`desktop_only_ever_attaches_or_stops_never_listens` `:233`）；`desktop/src-tauri/src/bridge.rs:536`/`:544`（`Sidecar::mark_pending_replace`/`take_pending_replace`：`force_reinstall` 首轮才 `--replace`，监督循环重连取不到标志自动回到普通 `attach`）；`:2184`（`remote_stop_server`：`remote_gate()` + `validate_profile_id` → 先按 `remote_disconnect` 做本地断开 → `stop_remote_daemon`（`:2229`）在 15s 预算内跑一次 `app-server stop`，`stop_verdict`（`:2247`）把退出码 `0`/`127`（远端无该版本 = 没在跑）都视为已停止）；注册于 `desktop/src-tauri/src/lib.rs`、`build.rs`（`APP_COMMANDS`）与 `capabilities/default.json`（`allow-remote-stop-server`），由 `tests/app_command_capability.rs` 三方交叉校验；`desktop/src-tauri/src/remote/transfer.rs:932`（`remote_prune_old_versions_cmd` 先读 `$HOME/.yi-agent/remote-app-server.meta.json` 的 `version` 为 `RUNNING`，清理循环 `[ "$d" = "$RUNNING" ] && continue` 保护在跑版本目录）。判据：`cd yi-agent-rs && just desktop-rust-check`（含 `remote_argv_with_options_appends_replace_only_when_asked` `argv.rs:304`、`remote_stop_argv_with_mux_runs_app_server_stop` `:342`、`remote_prune_old_versions_protects_the_running_version` `transfer.rs:1894`、`pending_replace_is_consumed_by_one_spawn_only` `bridge.rs:4226`、`remote_stop_server_gates_before_any_side_effect` `:4276`）
- [x] **桌面「停止服务」按钮与断连状态保留** — `desktop/src/RemoteSettings.tsx:488`（经既有 `act` 助手 `invoke("remote_stop_server", { serverId })`，每行独立 `stoppingId` `:273`）、`:802`/`:809`（停止服务幽灵按钮：对**每台已配置**服务器可见——常驻进程本就可能活过已断的链路——`busy`/停止中/安装中禁用，tooltip「停止远端常驻 app-server 进程」）、`:775`（「断开」按钮 tooltip「仅断开本地连接，远端任务继续运行」，与停止服务显式区分）；`desktop/src/hooks/notificationRouter.ts:911`（远端槽位 `disconnected` 只调 `clearSlotApprovals`（`:412`，按 `sourceSlot` 只清该槽位未决审批句柄，杜绝离线点空弹窗），**不**写中断标记、不重置列表同步/推送状态/重连调度）、`:954`（`exited` 的中断标记（`markThreadsInterrupted` + `sidecar_exited`）仅限 `LOCAL_SLOT`，避免把远端仍在跑的 turn 永久标成「中断未恢复」）；中英双语文案 `settings.remoteServer.{disconnectHint,stopServer,stoppingServer,stopServerConfirmTitle,stopServerTooltip,action.stopServer}`。判据：`cd desktop && npx vitest run src/hooks/notificationRouter.test.ts src/RemoteSettings.test.tsx`（`keeps remote running/awaiting threads alive on disconnected and restores replayed approvals` `notificationRouter.test.ts:710`、`only the local sidecar's exited marks threads interrupted` `:741`、`stops the remote daemon through remote_stop_server` `RemoteSettings.test.tsx:260`、`offers stop-server for a configured server even when the link is down` `:283`、`disables the stop button while installing and while a stop is in flight` `:294`、`surfaces a stop-server failure instead of failing silently` `:334`）

### 验证命令（本次远端常驻 UDS App-Server）

```bash
# app-server（UDS 传输、0 客户端存活、挂起审批重放）
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(unix_) | test(persist_policy_)'

# CLI（--listen unix://、attach/stop 生命周期、并发 attach）
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(attach_) | test(concurrent_attach) | test(stop_terminates) | test(app_server_)'

# Tauri 壳（attach/stop argv、一次性 --replace、清理保护、remote_stop_server 闸门）
cd yi-agent-rs && just desktop-rust-check

# 前端（远端断连不改写状态、重连恢复审批、设置页停止服务按钮）
cd desktop && npx vitest run src/hooks/notificationRouter.test.ts src/RemoteSettings.test.tsx

# 全量门禁
cd yi-agent-rs && just ci
```

## 远端 `app-server attach` 兼容性探测与连接态防护（spec 2027-01-01-remote-attach-compatibility-and-connecting-guard-design）

- [x] **单次往返探测 `app-server attach` 能力** — `desktop/src-tauri/src/remote/probe.rs:49` 的 `probe_command(version)` 在同一条 ssh 命令里顺带 `"{bin}" app-server attach --help`，把结果打成 `YI_ATTACH_OK=1|0`（二进制不可执行时为空标记）；`RemoteProbe.supports_attach: Option<bool>`（`:39`）由 `parse_probe`（`:118`）按 `1`/`0`/缺失-or-空 解析为 `Some(true)`/`Some(false)`/`None`，不带该标记的旧探针输出仍解析成 `None`（向后兼容）。判据：`bash desktop/scripts/test-tauri-rust.sh --lib remote::probe`（`probe_command_checks_app_server_attach_support`、`parse_probe_reads_attach_capability_and_keeps_legacy_default`）
- [x] **探测期拒绝不兼容的已装二进制** — `desktop/src-tauri/src/bridge.rs:2138` 的 `rejects_incompatible_installed_binary(probe, from, force_reinstall)`：`version_installed && supports_attach == Some(false)` 且既没带本地文件（`from: None`）也不是显式重装（`!force_reinstall`）时 `ensure_installed`（`:2160`）直接返回 `remote yi-agent (<ver>) does not support \`app-server attach\`; ...`，不再把同号旧包当成就绪、也不白重下一份同样的发布包；用户自带文件或点「重新安装并连接」时照常安装。判据：`bash desktop/scripts/test-tauri-rust.sh --lib bridge::`（`rejects_incompatible_installed_binary_only_for_plain_connect`）
- [x] **运行期协议不兼容快速失败与机器可读 `errorCode`** — `desktop/src-tauri/src/bridge.rs:764` 新增 `is_protocol_incompatible_error`（认 `does not support \`app-server attach\`` 与 clap 的 `unexpected argument`/`unrecognized subcommand` + `attach`）、`classify_connect_error`（→ `host_key_untrusted` / `remote_protocol_incompatible` / `connect_failed`）、`ExitVerdict::ProtocolIncompatible`（优先级 主机指纹 > 协议不兼容 > 二进制缺失 > 重试）；监督循环（`:1021`）命中即置 `Disconnected` + `errorCode = "remote_protocol_incompatible"` + `unmark_desired` 并 `return`（零退避重试）；`connect_remote` 的 `Err` 分支（`:2025`）一律落码（不再只有 `host_key_untrusted` 才有码）。判据：`bash desktop/scripts/test-tauri-rust.sh --lib bridge::`（`classify_exit_with_code_detects_attach_protocol_incompatibility`、`classify_connect_error_maps_machine_readable_codes`）
- [x] **远端握手 30s 超时与重试用尽的 `connect_retries_exhausted`** — `desktop/src-tauri/src/bridge.rs:1234` 的 `REMOTE_HANDSHAKE_TIMEOUT = 30s` 与纯函数 `remote_handshake_deadline`（`:1240`，只给「还没连上过的远端槽位」）；监督循环每轮重算该期限（`:899`）并加 `await_batch_deadline(handshake_deadline) => Next::HandshakeTimeout` 选择分支（`:908`），命中时排空缓冲、追加 `remote handshake timed out waiting for app-server response` 到 stderr 尾部、`kill_sidecar` 并 `break` 交给重试/放弃机制；`should_retry` 用尽（`:1211`）时改为带 `errorCode = "connect_retries_exhausted"`。判据：`bash desktop/scripts/test-tauri-rust.sh --lib bridge::`（`remote_handshake_deadline_only_applies_to_unconnected_remote_slots`）
- [x] **设置页不兼容横幅与侧栏乐观「正在连接」态清理** — `desktop/src/RemoteSettings.tsx:595` 识别 `errorCode === "remote_protocol_incompatible"`，`:666` 渲染 `RowWarningBanner`（「重新安装并连接」复用 `onReinstall`）；中英双语文案 `settings.remoteServer.protocolIncompatibleHint`（`desktop/src/lib/i18n/messages/{zh,en}/settings.ts:225`）；`desktop/src/components/ThreadSidebar.tsx:606` 把 `onConnectRemoteWorkspace` 放宽为 `void | Promise<unknown>`，`requestRemoteConnect`（`:2606`）盯住返回的 Promise：`null` 或 reject 都清掉 `connectRequested`（`clearConnectRequestedKey` `:2586`）；`desktop/src/components/MainLayout.tsx:1357` 因此不再 `void` 丢弃 `ensureSlotConnected` 的返回值。判据：`cd desktop && npx vitest run src/RemoteSettings.test.tsx src/components/ThreadSidebar.remote.test.tsx`（`offers reinstall-and-connect when the remote binary is protocol-incompatible`、`clears optimistic connecting state when onConnectRemoteWorkspace resolves to null`、`... rejects`）

### 验证命令（本次兼容性探测与连接态防护）

```bash
# Tauri 壳（探针能力、退出分类、连接错误码、握手期限）
cd yi-agent-rs && just desktop-rust-check

# 前端（设置页横幅、侧栏乐观态清理）
cd desktop && npx vitest run src/RemoteSettings.test.tsx src/components/ThreadSidebar.remote.test.tsx

# 全量门禁
cd yi-agent-rs && just desktop-check && just desktop-rust-check
```

## Remote SSH 开发通道与发布通道隔离（spec 2027-01-02-remote-ssh-dev-release-channel-alignment-design）

设计见 [Remote SSH Dev/Release 通道对齐与本地开发交叉编译设计](../superpowers/specs/2027-01-02-remote-ssh-dev-release-channel-alignment-design.md)，计划见[同名 plan](../superpowers/plans/2027-01-02-remote-ssh-dev-release-channel-alignment.md)。`dev` 桌面端只接受与本机 clean commit 精确匹配的本地开发版远端二进制（绝不回退 GitHub Release 下载、绝不碰 `~/.yi-agent/remote-cache`），缺二进制时自动在本机交叉编译并把 cargo 编译进度实时推给前端，编不出来则以 `remote_dev_binary_unavailable` 快失败并给出「选择本地二进制」整改入口；`release` 桌面端行为不变。

- [x] **构建期注入 dev git 元数据** — `desktop/src-tauri/build.rs:149` 的 `git_output` 统一跑 git；仅在 `kind == "dev"` 分支写 `YI_AGENT_DEV_GIT_SHA`（`:106`）、`YI_AGENT_DEV_GIT_DIRTY`（`:108`）、`YI_AGENT_DEV_REPO_ROOT`（`:111`），release 分支一律写空 / `0`（`:113`/`:114`/`:115`），二进制里不留开发者机器路径；`:119` 对 `<abs-git-dir>/{HEAD,index}` 发 `cargo:rerun-if-changed`，切 commit 即重编。判据：`cd yi-agent-rs && just desktop-rust-check profile::`（`resolve_remote_channel_dev_with_sha_builds_safe_dir_key_and_expected_version` `desktop/src-tauri/src/remote/profile.rs:341` 消费这几个 compile-time env）
- [x] **`RemoteChannel` 通道模型与精确版本匹配** — `desktop/src-tauri/src/remote/profile.rs:90` 的 `RemoteChannel` 分为 `Release { version }` 与 `Dev { dir_key, expected_version, git_sha, desktop_dirty }`；`:107` 的 `dir_key()` 返回安全远端目录段 `<wrapper_version>-dev-<sha>`（无 `+`、数字前缀，可过 `version_is_safe`），`:114` 的 `expected_version()` 返回精确 `--version` 串 `<wrapper_version>-dev+<sha>`，`:125` 的 `is_dev()` 判通道；`:130` 的 `resolve_remote_channel(configured, build_kind, wrapper_version, git_sha, desktop_dirty)` 让 `remote.json` 显式配置的 `binary_version` 优先解析成 `Release`（逃生口），`:163` 的 `resolve_server_channel(configured)` 读编译期 env 供调用方使用。远端校验仍走 `desktop/src-tauri/src/remote/probe.rs:92` 的 `version_matches` 全等比较，dev 的 `-dirty`/不同 SHA/Release 版本都会被拒。判据：`cd yi-agent-rs && just desktop-rust-check profile:: && just desktop-rust-check probe::`（`resolve_remote_channel_release_uses_default_version` `profile.rs:326`、`resolve_remote_channel_dev_without_sha_uses_nogit` `:358`、`resolve_remote_channel_explicit_override_beats_dev_mode` `:373`、`dev_expected_version_matches_only_exact_clean_commit` `probe.rs:283`）
- [x] **本地 dev 缓存与自动交叉编译引擎** — 新增 `desktop/src-tauri/src/remote/dev_build.rs`：`:132` 的 `dev_cache_path` 定位 `<home>/remote-dev/<dir_key>/<target>/yi-agent`，`:640` 的 `install_into_cache` 先写 `.yi-agent.tmp-<uuid>`、置 `0755` 再原子 `rename`；`:143` 的 `prune_dev_cache` 只认数字前缀目录、按 mtime 保留 `keep_dir_key` + 最新若干（`:26` 的 `KEEP_DEV_CACHE_DIRS = 3`，由 `:379` 在构建后调用）；`:290` 的 `resolve_dev_binary`（`:318` 的 `resolve_dev_binary_with` 可注入构建器）按 `from` > `YI_AGENT_REMOTE_DEV_BIN` > 干净 sidecar > 干净 dev 缓存 > 本机交叉编译 的优先级解析，`desktop_dirty` 时跳过 sidecar 与缓存；`:441` 的 `preflight_check` 在编译前拒绝脏桌面端 / 缺 SHA / 仓库 HEAD 不一致 / 未提交已跟踪改动，`:405` 的 `needs_zigbuild` 决定 `cargo zigbuild` 还是 `cargo build`（`:545` 的 `run_cargo_build`），`:611` 的 `recv_timeout(1s)` 兜底心跳，`:229` 的 `CargoProgressParser` 把 `Compiling <crate> v<ver>` 解析成 `DevBuildProgress`（`:124`）一行进度；`:182` 的 `augmented_path` 补齐 `$HOME/.cargo/bin` 等目录以免 GUI 启动时找不到工具链；`:39` 的 `DevBuildError` + `Display` 把每种失败转成可展示原因。判据：`cd yi-agent-rs && just desktop-rust-check remote::dev_build::`（`priority_prefers_explicit_from_over_env_sidecar_cache_and_build` `:669`、`preflight_rejects_dirty_desktop_and_missing_sha` `:811`、`augmented_path_prepends_standard_dirs_without_duplicates` `:919`、`cargo_progress_parser_counts_crates_tracks_finishing_and_caps_tail_at_12_lines` `:945`、`prune_dev_cache_keeps_three_most_recent_dirs` `:972`、`install_into_cache_writes_atomically_with_exec_bit` `:1024`、`build_failures_surface_a_displayable_reason` `:1054`）
- [x] **桥接接线：通道分发、实时进度 `detail` 与 `remote_dev_binary_unavailable`** — `desktop/src-tauri/src/remote/install.rs:404` 的 `InstallEvent` 新增 `BuildProgress { mode, detail }`（`:409`）；`desktop/src-tauri/src/bridge.rs:2123` 的 `ensure_installed` 改为按 `RemoteChannel` 分发到 `ensure_installed_dev`（`:2164`，dev 通道不启 GitHub 并行下载线程、只走本地解析 + 交叉编译）与 `ensure_installed_release`（`:2247`，原逻辑不变），dev 分支经 `:2111` 的 `NoopDevFetcher`（`get` 恒返回错误，永不 HTTP 下载）调用安装器；`:1770` 的 `install_progress_reporter` 在 `:1821` 把 `InstallEvent::BuildProgress` 映射成 `InstallProgress.detail`（字段定义 `:71`，`None` 时跳过序列化）并经既有 150ms `ProgressThrottle`（`:1837` 的 `emit_progress` 抽取共用逻辑）推给前端；`:2052` 的 `EnsureInstallError` + `:2067` 的 `install_error_code` 把 dev 侧失败映射成 `errorCode = "remote_dev_binary_unavailable"`，同时保持 `host_key_untrusted` 优先（`:2080` 的 `self_heal_error_code` 同规则），`remote_list` 的 `defaultBinaryVersion` 改报 `resolve_server_channel(None).expected_version()`（`:2611`）；安装器侧 `install.rs:526` 的 `prune_download_cache` 在 `is_raw_source` 时直接返回，保证 dev 安装（本地二进制来源）完全不碰 `~/.yi-agent/remote-cache`。判据：`cd yi-agent-rs && just desktop-rust-check bridge::`（`install_progress_serializes_detail_only_when_present` `:4843`、`progress_throttle_emits_building_detail_after_interval` `:4869`、`ensure_installed_error_code_prioritizes_host_key_then_dev_unavailable` `:4896`）
- [x] **前端实时构建进度与整改横幅** — `desktop/src/lib/formatTransfer.ts:19` 的 `RemoteInstallProgress` 新增 `detail?: string`；`desktop/src/hooks/useRemoteEnvironments.ts:121` 归一化时保留 trim 后的非空 `detail`、空白/非字符串丢弃，`:140` 的 `sameProgress` 把 `detail` 纳入比较避免纯 detail 变化被吞；`desktop/src/components/InstallProgressBar.tsx:43` 的 `customDetail` 只在不确定态（无 `totalBytes`）接管单行说明，绝不拼出 `"0 B"`；`desktop/src/RemoteSettings.tsx:597` 识别 `errorCode === "remote_dev_binary_unavailable"` 并在 `:669` 渲染带「选择本地二进制」动作（复用既有本地二进制选择流程）的警告横幅，`desktop/src/RemoteSettings.tsx:225` 的 `stageLabel` 新增 `building` 分支；`desktop/src/components/ThreadSidebar.tsx:96` 的 `remoteStageLabel` 新增 `building` 文案，安装行经 `:2882` 展示「阶段 · 实时 detail」；中英双语文案 `settings.remoteServer.stage.building`（zh/en `settings.ts:215`）、`devBinaryUnavailableHint`（`:227`）、`chooseLocalBinary`（`:229`）逐键对齐。判据：`cd desktop && npx vitest run src/components/InstallProgressBar.test.tsx src/hooks/useRemoteEnvironments.test.tsx src/RemoteSettings.test.tsx src/components/ThreadSidebar.remote.test.tsx`（`keeps trimmed detail on install progress and ignores empty or non-string detail` `useRemoteEnvironments.test.tsx:98`、`renders the local dev build stage with its live detail` `RemoteSettings.test.tsx:197`、`shows the dev-binary-unavailable remediation banner with a local binary action` `:223`、`shows the local dev build stage label and live detail in the compact row` `ThreadSidebar.remote.test.tsx:269`）
- [x] **开发者 CLI 辅助 `just build-remote-dev`** — `yi-agent-rs/justfile:574` 的 `build-remote-dev target="x86_64-unknown-linux-gnu"`：先拒绝脏工作区（未提交的已跟踪改动），从工作区根 `Cargo.toml` 读版本（`crates/yi-agent/Cargo.toml` 是 `version.workspace = true`，`justfile:585`）并校验与 `desktop/src-tauri/Cargo.toml` 版本一致（`justfile:592`，不一致即失败，否则 `dir_key` 与桌面端期望的目录名对不上）后拼出与桌面端同源的 `dir_key`（`justfile:597`，如 `0.1.31-dev-010c68779`）；Linux 目标在非 Linux 宿主走 `cargo zigbuild`（`justfile:600`），其余 `cargo build`；实例主目录按桌面端 `instance_home_from_env` 规则归一化（`yi-agent-paths/src/lib.rs:91-103`：`YI_AGENT_HOME` 空/空白退回 `$HOME/.yi-agent`，否则 basename 非 `.yi-agent` 时再拼一层，`justfile:609`）；产物经 `.yi-agent.tmp.$$`（失败/中断由 `trap` 清理，`justfile:621`）+ `chmod 0755`（`justfile:623`）+ `mv -f`（`justfile:624`）原子落到 `<instance home>/remote-dev/<dir_key>/<target>/yi-agent`（`justfile:617`），最后按 mtime 清理旧 `dir_key` 目录只保留当前 + 最新 2 个（`justfile:629`，已在 `set -euo pipefail` 下收编「无可删旧目录」的 `grep` 非零退出）。判据：`cd yi-agent-rs && just --list | grep build-remote-dev`

- [ ] **端到端手动验证（自动交叉编译 + 手动 `build-remote-dev` 冒烟）** — 本节其余条目的自动判据只到单元/组件测试一级，真实的交叉编译与点击级 GUI 流程尚未跑过，须在装有 `cargo-zigbuild` + `zig` 的机器上补做：①冒烟 `env -u YI_AGENT_BUILD_KIND cargo zigbuild --release --target x86_64-unknown-linux-gnu -p yi-agent --bin yi-agent`（确认两条链路都清掉了 `YI_AGENT_BUILD_KIND`，dev 版本号仍是 `<version>-dev+<sha>` 而不是 release 的裸版本）；②远端实机 `~/.yi-agent/remote-dev/<dir_key>/<target>/yi-agent --version` 与桌面端 `expected_version`（`desktop/src-tauri/src/remote/profile.rs:130` 的 `resolve_remote_channel` 拼出的 `<wrapper_version>-dev+<sha>`）逐字相等；③dev 桌面端连远端时的 GUI 点击级验证：自动编译 → 实时进度 `detail` → 版本不符/编不出时 `remote_dev_binary_unavailable` 整改横幅（`desktop/src-tauri/src/bridge.rs:2091` 的 `verify_dev_install_probe_output` 在装完后复验远端 `--version`）→ 「选择本地二进制」重装成功。判据：`cd yi-agent-rs && just build-remote-dev` 成功且 `~/.yi-agent/remote-dev/0.1.31-dev-<sha>/x86_64-unknown-linux-gnu/yi-agent --version` 输出等于 `resolve_server_channel(None).expected_version()`；上述 ①②③ 三条在真机上人工确认后本条才可改 `[x]`。

### 验证命令（本次开发/发布通道隔离）

```bash
# Tauri 壳（构建期元数据、通道模型与探测、dev 缓存与交叉编译引擎、桥接接线）
cd yi-agent-rs && just desktop-rust-check

# 前端（进度条 detail、设置页实时进度与整改横幅、侧边栏紧凑行）
cd desktop && npx vitest run src/components/InstallProgressBar.test.tsx src/hooks/useRemoteEnvironments.test.tsx src/RemoteSettings.test.tsx src/components/ThreadSidebar.remote.test.tsx

# 开发者 CLI 辅助
cd yi-agent-rs && just --list | grep build-remote-dev

# 全量门禁
cd yi-agent-rs && just ci
```
