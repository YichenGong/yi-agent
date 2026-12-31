# Remote SSH 统一工作区模型与可折叠远程目录选择器设计

> 状态：已确认（2026-12-31）
> 范围：重构桌面端 `remote_ssh` 的目录选择交互与本机/远程工作区体验——将平铺双击式 `RemoteDirPicker` 升级为可折叠树形目录选择器并支持新建文件夹；移除侧边栏全局「本机 / 服务器」切页切换器，将远程服务器目录作为 `remote` 种类工作区与本机工作区在统一侧边栏并列展示，按需建立 SSH 连接并隐式路由槽位。
> 承接：`docs/superpowers/specs/2026-12-02-remote-ssh-server-model-design.md`（保留「1 台服务器 = 1 条 SSH 通道 = 1 个远端 `app-server`」的底层拓扑与 `remote_ssh` dev-only 实验闸门）。

---

## 1. 背景与问题

当前 `remote_ssh` 在桌面端存在两处明显的交互痛点：

1. **远程文件夹选择不直观且缺少新建目录能力**：
   - `RemoteDirPicker.tsx` 采用平铺列表：单击行仅设置未被提交逻辑消费的 `selected` 高亮态，点击「选择」实际提交的是当前浏览路径 `currentPath`，用户必须双击进入子目录才能选中目标文件夹。
   - 无法在远程目录选择器内直接新建空项目目录，必须先切去终端 `mkdir`。
2. **本机与远程整页切换割裂**：
   - 侧边栏顶部的 `EnvironmentSwitcher` 通过 `useSlotSwitching` 做整页槽位切换：切到远程服务器后本机所有工作区与会话瞬间消失，切回本机后远程项目又全部消失；而底层 Tauri `Sidecar` 与前端 `ClientRegistry` 实际已支持本机 + 多台远程服务器并发保活。
   - 用户在新建会话时，期望直接选择本地或远程工作区（或跳转设置界面配置远程服务器），把远程目录作为一类工作区常驻在侧边栏中，而非整体在「本机模式 / 服务器模式」间切页。

---

## 2. 核心设计目标

1. **可折叠树形远程目录选择器 + 新建文件夹**：参考文件树交互，支持点击箭头 `▸`/`▾` 懒加载展开/收起子目录、仅展示文件夹、单击即选中并可立即确认，并支持在当前选中目录下行内新建文件夹。
2. **统一侧边栏工作区模型**：移除侧边栏顶部 `EnvironmentSwitcher`，本机工作区（`kind: "local"`）与远程工作区（`kind: "remote"`）在侧边栏与新建会话下拉中并列展示；远程工作区持久化保存在本机 `remote.json` 中，启动即展示、不自动建连，首次展开/点进会话/新建会话时按需建立 SSH 连接。
3. **隐式槽位路由**：底层 `Sidecar` 与 `ClientRegistry` 继续按 `slot` 隔离连接与事件，但 `activeSlot` 收敛为「当前激活会话或草稿所属的目标槽位」，在本机与远程会话之间切换时仅切换正文/文件树/审批/发送目标，**不清空、不替换侧边栏**。
4. **新建会话与设置页闭环联动**：在草稿页 `WorkspaceBubble` 与侧边栏 `+` 入口提供远程工作区入口（未配置服务器时直达「设置 → 远程」并展开新增表单；已有服务器时直接选服务器并打开树形目录选择器，底部附「管理远程服务器…」）；「设置 → 模型」提供轻量目标服务器切换，避免整页切换移除后无法配置远端 `models.json`。

---

## 3. 架构与数据模型

### 3.1 持久化层：扩展 Tauri `remote.json`（向后兼容 v2）

保持 `yi-agent-app-server` 零 SSH 感知：本机 `workspaces.json` 仍只存本机目录，远端 `workspaces.json` 仍由远端 `app-server` 维护用于远端 `thread/listAll` 会话发现。

在 `desktop/src-tauri/src/remote/profile.rs` 的 `RemoteServer` 结构上新增可选字段（`remote.json` 保持 `version: 2`，无此字段的旧文件反序列化为空数组）：

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteServer {
    pub id: String,
    pub label: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspaces: Vec<String>,
}
```

在 `desktop/src-tauri/src/bridge.rs` 与 `lib.rs` 中新增两条受 `remote_gate()` 保护的 Tauri 命令（写入沿用 `remote/config.rs` 的 `flock` + 原子写）：

- `remote_workspace_add(server_id: String, path: String) -> Result<RemoteListResult, String>`
  - 校验 `server_id` 存在、`path` trim 后非空且为绝对路径（以 `/` 开头，不含 NUL）。
  - 去重后插入该服务器 `workspaces` 队首（最近添加在前），写盘并返回最新 `remote_list` 结构。
- `remote_workspace_remove(server_id: String, path: String) -> Result<RemoteListResult, String>`
  - 幂等移除指定路径，写盘并返回最新 `remote_list` 结构（不删除远端磁盘目录）。
- `remote_upsert` 编辑已有服务器时保留其既有 `workspaces` 列表（不可被编辑表单覆盖清空）。
- `remote_remove(server_id)` 删除服务器时自动连带清除其名下 `workspaces`。

### 3.2 后端 RPC：新增 `fs/createDir`

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/fs.rs` 中与 `fs/listDir` 同级新增 `fs/createDir`：

- **权限门禁**：要求 `Scope::Admin`（与 `fs/listDir` 一致，桌面 stdio 放行，手机配对 `Control`/`Observe` 拒绝）。
- **请求参数**：`{ parent: string, name: string }`
- **校验规则**：
  - `parent` 经 `resolve_target_path` + `std::fs::canonicalize` 解析，且必须是已存在的目录。
  - `name` trim 后必须非空，不得为 `.` 或 `..`，不得包含 `/`、`\`、`\0`。
- **执行**：在 `tokio::task::spawn_blocking` 中调用 `std::fs::create_dir(canonical_parent.join(name))`（不用 `create_dir_all`，避免意外越级创建）。目录已存在或无权限时返回清晰错误文案（`-32602`）。
- **响应**：`{ name: string, path: string, isDir: true }`（与 `fs/listDir` 条目结构一致）。

### 3.3 前端统一工作区与多槽位会话模型

前端新增纯模型模块 `desktop/src/lib/unifiedWorkspace.ts`：

```ts
export type UnifiedWorkspace =
  | {
      kind: "local";
      /** 侧边栏唯一键：本机直接用 path（兼容已有 expandedWorkspaces 持久化） */
      key: string;
      slot: typeof LOCAL_SLOT;
      path: string;
      exists: boolean;
      linked_to?: string | null;
    }
  | {
      kind: "remote";
      /** 侧边栏唯一键：`remote:${serverId}:${path}`，避免不同服务器同名路径冲突 */
      key: string;
      slot: string;
      serverId: string;
      serverLabel: string;
      serverHost: string;
      path: string;
      exists: boolean;
      connectionState: string; // "disconnected" | "installing" | "connecting" | "connected" | "error"
      stage?: string | null;
      lastError?: string | null;
      errorCode?: string | null;
    };
```

多槽位会话状态：

- `useSessionState` 将原先单份 `groups` / `pinned` 升级为按槽位索引：
  - `groupsBySlot: Record<Slot, WorkspaceGroup[]>`
  - `pinnedBySlot: Record<Slot, ThreadSummary[]>`
  - 保留本机首屏缓存（仅 `"local"` 槽位读写 `sessionCache`）。
- 合并视图（`mergeUnifiedWorkspaces`）：
  - 本机工作区按原顺序排在前面（仍支持 `linked_to` 嵌套与看板入口）。
  - 远程工作区紧随其后（或按服务器分组/扁平展示并附带服务器徽标），来源为 `remote.json` 中各服务器的 `workspaces` 并集该服务器已连接后 `workspace/list` 返回的目录（避免远端已有工作区遗漏）。
- 每条会话行在前端操作时携带所属 `slot`（`selectThread(threadId, slot)`、`onNew(cwd, slot)` 等），避免同名或跨机 `thread_id` 混淆。

---

## 4. 可折叠树形远程目录选择器（`RemoteDirPicker`）

重构 `desktop/src/components/RemoteDirPicker.tsx`：

### 4.1 布局与交互
- **顶部栏**：
  - 标题与目标服务器名（`serverLabel`）。
  - 「上级」按钮（将树根上移至 `rootParent`）、路径输入框（默认显示解析后的 `$HOME`，支持输入任意绝对路径或 `~` 回车重置树根）。
  - 工具栏：「显示隐藏文件夹」复选框 + 「新建文件夹」按钮 + 加载状态提示。
- **树形目录区（仅文件夹）**：
  - 仅保留 `entry.isDir === true` 的条目，过滤掉普通文件。
  - 状态结构：
    - `rootPath: string | null`、`rootParent: string | null`
    - `expandedDirs: Set<string>`
    - `childrenByDir: Record<string, RemoteDirEntry[]>`（按目录路径缓存直接子目录）
    - `loadingDirs: Set<string>`、`errorByDir: Record<string, string>`
    - `selectedPath: string | null`（打开并加载完树根后默认选中 `rootPath`）
  - 行交互（参考 `FileExplorerPane`）：
    - 左侧折叠箭头按钮 `▸` / `▾`：点击仅切换展开/收起；首次展开时调用 `fs/listDir { path, includeHidden }` 懒加载直接子目录（空子目录展开后显示淡化「空目录」提示行）。
    - 目录行单击：**直接选中该目录**（`setSelectedPath(entry.path)`，高亮当前行并更新底部预览路径），无需双击进入。
    - 目录行双击：快捷切换展开/收起该目录。
    - 键盘与无障碍：`role="tree"` / `role="treeitem"` / `aria-expanded` / `aria-selected`。
- **行内新建文件夹**：
  - 点击工具栏「新建文件夹」（或选中行上的新建图标）时，以 `targetParent = selectedPath ?? rootPath` 为父目录，在该父节点下方就地渲染一行输入框（带确认/取消按钮，支持 `Enter` 提交、`Escape` 取消）。
  - 提交时调用 `client.request("fs/createDir", { parent: targetParent, name })`。
  - 成功后：自动将 `targetParent` 加入 `expandedDirs`、重新拉取 `targetParent` 的子目录列表、**自动将 `selectedPath` 设为新建目录的 `path`** 并滚动至可见，用户可直接点底部「选择」确认。
  - 若远端返回 `-32601`（Method not found，旧版远端二进制尚未包含 `fs/createDir`），内联提示「当前远端版本不支持新建文件夹，请在设置中更新远端组件」。
- **底部栏**：
  - 显示当前选中的完整路径（`selectedPath ?? rootPath`）+ 「取消」与「选择」按钮。
  - 点击「选择」直接提交 `selectedPath ?? rootPath`（防连点 `confirming` 锁；失败内联显示错误，不关闭弹窗）。
- **既有三条硬规则保持不变**：
  1. 切换树根 / 切隐藏开关 / 关闭重开时递增 `generationRef`，丢弃所有过期响应。
  2. 所有列目录、建目录、确认失败均内联展示，不抛未捕获 rejection。
  3. `client === null`（刚断开或未连接）时内联展示未连接状态，不崩溃。

---

## 5. 统一侧边栏、按需建连与隐式槽位路由

### 5.1 移除全局环境切换器
- 从 `MainLayout.tsx` 与 `ThreadSidebar.tsx` 移除 `EnvironmentSwitcher` 的挂载（并删除不再使用的 `EnvironmentSwitcher.tsx` 及对应测试）。
- 从 `RemoteSettings.tsx` 移除每台服务器卡片上的「切换到此服务器」按钮。

### 5.2 侧边栏远程工作区呈现与按需建连
- 启动时读取 `remote_list`（不发起任何 SSH 连接），立即将各台服务器的 `workspaces` 作为 `kind: "remote"` 工作区渲染在侧边栏。
- 远程工作区行展示：
  - 折叠箭头 + 远程服务器小图标 + 目录名（`basename(path)`）+ 服务器标签徽标（如 `GPU 服务器`）+ 状态点（灰=未连接，蓝/脉冲=连接中或安装中，绿=已连接，红=异常）。
  - 后台该槽位存在待审批请求时，在对应工作区/会话行显示待审批红点。
- **按需建连（`ensureSlotConnected(serverId)`）**：
  - 触发点：① 展开未连接的远程工作区；② 点击某台服务器的远程会话或草稿工作区；③ 在新建会话/设置页点击某台服务器的「选择文件夹」或「配置模型」。
  - 执行流：若该 `serverId` 尚未连接 → 调用 `invoke("remote_connect", { serverId })` → `connectSlot(serverId)` 建立 `RpcClient` 并完成握手 → `refreshThreadsForSlot(serverId)` 拉取该服务器的 `thread/listAll` 写入 `groupsBySlot[serverId]`。
  - 连接过程中在该工作区展开区展示轻量状态行（如「正在连接 GPU 服务器…」/「正在安装远端组件（下载中）…」）；失败时展示原因与内联快捷按钮：「重试」、「信任主机指纹」（当 `errorCode === "host_key_untrusted"`）、「打开远程设置」。
- 远程工作区右键菜单：
  - 「在此新建会话」→ 进入草稿态 `{ slot: serverId, cwd: path }`（按需建连）。
  - 「断开此服务器连接」（仅已连接/连接中时显示）→ `remote_disconnect`。
  - 「从列表移除」→ 调 `remote_workspace_remove(serverId, path)`（若已连接则同步调远端 `workspace/remove`）。

### 5.3 隐式槽位路由
- `activeSlotRef` 与 `activeSlot` 含义变更为「当前焦点会话或草稿所属的槽位」：
  - 选中任意会话 `selectThread(threadId, slot)`：若 `slot !== activeSlotRef.current`，先静默对齐 `activeSlotRef`、`registry.setActive(slot)`、`clientRef`，清正文 LRU 与 Diff（仅正文区，**不清侧边栏 `groupsBySlot`**），再加载目标会话；若 `slot` 尚未连接则先 `ensureSlotConnected(slot)`。
  - 切换草稿工作区 `changeDraftWorkspace(cwd, slot)`：同步对齐 `activeSlotRef` 与 `draftThread.slot`。
  - `notificationRouter` 收到任一槽位的 `thread/listChanged` 时，仅刷新该来源槽位的 `groupsBySlot[slot]`，不影响其他槽位。
  - 全局本机读/写（`flags/set`、`ui/settings/read`、看板）继续固定走 `registry.forGlobalReads()`（`"local"`）。

---

## 6. 新建会话流程与设置页联动

### 6.1 草稿页 `WorkspaceBubble` 与侧边栏 `+` 入口
- `DraftThread` 新增 `slot: Slot`（缺省 `"local"`），`newThreadDefaults` 按最后选中工作区记录 `{ slot, cwd }`。
- `WorkspaceBubble` 按钮文案：选中本机工作区时保持原目录名；选中远程工作区时展示远程图标 + `目录名` + 紧凑服务器徽标（如 `GPU 服务器`）。
- `WorkspaceBubble` 下拉菜单：
  1. **已有工作区**：合并列出本机与远程工作区（远程项副标题展示 `服务器名 · 缩短路径`）。
  2. **分隔线 + 操作项**：
     - 「浏览本地文件夹…」→ 本机系统目录对话框 → `workspace/add` → 选中 `{ slot: "local", cwd }`。
     - 当 `remoteEnabled === true` 时追加远程操作区：
       - **无已配置服务器**：显示「添加远程工作区…」→ 直接打开设置并跳转「远程」Tab（`setSettingsInitialTab("remote")`），自动展开新建服务器表单。
       - **已有已配置服务器**：为每台服务器显示「从 `<label>` 选择文件夹…」→ 点击后 `ensureSlotConnected(serverId)` → 打开 `RemoteDirPicker`（绑定该 `serverId` 的 `RpcClient`）→ 选定目录后并行执行远端 `workspace/add` 与本机 `remote_workspace_add` → 设为当前草稿 `{ slot: serverId, cwd }` 并自动展开侧边栏该工作区；底部附带「管理远程服务器…」跳转「设置 → 远程」。
- 侧边栏 Workspaces 标题行 `+` 按钮：
  - `remoteEnabled === false`：保持原单点弹本地目录对话框。
  - `remoteEnabled === true`：弹出与上述一致的轻量菜单（「添加本地文件夹…」、各服务器「从 `<label>` 选择文件夹…」、「管理远程服务器…」）。

### 6.2 设置页联动
- **「设置 → 远程」（`RemoteSettings.tsx`）**：
  - 支持 `autoOpenAddForm?: boolean`（从新建会话「添加远程工作区…」且无服务器时跳入时自动展开新增表单）。
  - 每台服务器卡片移除「切换到此服务器」，保留连接/断开、主机指纹信任、手动上传二进制、编辑/删除，并新增：
    - 「添加文件夹」：确保连接后打开该服务器的 `RemoteDirPicker`，选定后完成 `workspace/add` + `remote_workspace_add`。
    - 「配置模型」：切换设置页到「模型」Tab，并将模型页目标预选为该 `serverId`。
    - 展示该服务器已添加的远程工作区列表（支持一键移除）。
- **「设置 → 模型」（`SettingsModelsTab.tsx`）**：
  - 接收 `remoteServers`、`initialTargetSlot`、`getClientForSlot`、`onConnectServer`。
  - 当 `remoteEnabled && remoteServers.length > 0` 时，顶部渲染轻量目标选择器（「本机」+ 各远程服务器）。
  - 选中某台远程服务器时：
    - 若已连接：展示既有 `TargetServerBanner` 并使用该服务器的 `RpcClient` 读写远端 `models.json`。
    - 若未连接：展示引导卡片与一键「连接并加载模型配置」按钮，连接成功后自动加载远端模型列表。
  - 远程会话触发 `remoteNeedsModels`（`-32027` 或远端无模型）时，提示条里的「配置模型」按钮直接打开设置 → `models` Tab 并预选该远程服务器。

---

## 7. 边界条件与错误处理

- **服务器离线 / 鉴权失败 / 主机指纹未信任**：仅影响对应远程工作区，侧边栏内联展示状态与补救按钮，绝不阻塞本机工作区与会话。
- **删除远程服务器**：`remote_remove` 先断开 SSH、移除 `ClientRegistry` 实例、从 `groupsBySlot` 移除该槽位数据；若当前焦点正在该服务器的会话或草稿，平滑切回本机默认视图。
- **关闭 `remote_ssh` 实验开关**：执行既有 `kill_remote_slots` + `registry.removeRemotes()`，清空远程 `groupsBySlot`，隐藏侧边栏远程工作区与远程菜单项（保留 `remote.json` 不删用户配置）。
- **远程工作区同步一致性**：远程服务器连接成功后拉取远端 `workspace/list`，与本地 `remote.json` 中的 `workspaces` 取并集展示；若用户在远端机器上删掉了目录，仍按 `exists: false` 灰显并允许从列表移除。
- **iOS / 非桌面客户端**：`remoteEnabled` 为 `false`，保持纯本机视图，零视觉变化。

---

## 8. 测试与验收计划

1. **Rust 单测（`yi-agent-app-server`）**：
   - `fs/createDir`：正常创建子目录返回 `{ name, path, isDir: true }`；拒绝空名、`.`、`..`、含 `/` 或 `\` 的名称；目录已存在返回错误；非 `Scope::Admin` 拒绝。
2. **Rust 单测（`desktop/src-tauri`）**：
   - `remote.json` 旧 v2 文件（无 `workspaces` 字段）兼容反序列化为空数组。
   - `remote_workspace_add` 去重置顶、拒绝相对路径/不存在服务器；`remote_workspace_remove` 幂等移除；`remote_remove` 连带清除；`remote_upsert` 编辑不丢失已有 `workspaces`。
   - `every_remote_command_is_gated_or_is_cleanup` 门禁静态审计覆盖新增两条命令。
3. **前端单测（Vitest）**：
   - `RemoteDirPicker.test.tsx`：树根默认加载 `$HOME` 且过滤普通文件；点击箭头 `▸`/`▾` 懒加载展开与收起；单击任意目录行直接选中并由「选择」提交（无需双击进入）；路径回车重置树根与「显示隐藏项」重拉；行内新建文件夹成功自动展开选中；远端返回 `-32601` 给出友好提示；断开/迟到响应处理。
   - `unifiedWorkspace.test.ts`：本机与远程工作区合并键生成、去重、顺序与展开键隔离。
   - `WorkspaceBubble.test.tsx`：本机+远程工作区混合展示、无服务器跳设置、有服务器直选并弹目录选择器。
   - `SettingsModelsTab.test.tsx`：目标服务器切换、未连接一键连接引导、读写路由到对应 `RpcClient`。
4. **视觉与端到端验收**：
   - 全量 `just ci`（Rust + 前端 lint/typecheck/tests）与 `npm --prefix desktop test` 全绿。
   - 使用 `ui-screenshot` 验证侧边栏远程工作区徽标、草稿页 `WorkspaceBubble` 与 `RemoteDirPicker` 树形弹窗布局。
