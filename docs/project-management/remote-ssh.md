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
  'exec "$HOME/.yi-agent/bin/<version>/yi-agent" app-server --listen stdio://'`
  — 没有 `--relay`、没有 `cd`、不设 `YI_AGENT_HOME`。帧仍走
  `app-server://message/<slot>`。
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
- 不做会话恢复：远端通道断开会重连，进程内状态不保留。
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
