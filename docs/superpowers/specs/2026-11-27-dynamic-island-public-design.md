# 灵动岛进入公共版本与「特色功能」设置栏设计

- 日期：2026-11-27
- 目标：将灵动岛（Dynamic Island）从 dev-only 实验开关毕业为正式版本内建功能，归入设置页新增的「特色功能」Tab，默认关闭，开启后行为与现有实现一致。

## 1. 需求与产品决策

1. **编入正式版本**：灵动岛不再受 `yi-agent-flags` 的 `build_kind == "dev"` 硬闸门限制，release 正式版与 dev 版均可使用。
2. **新增「特色功能」Tab**：
   - 在设置弹窗左侧导航栏新增 `特色功能`（`id: "features"`）。
   - 位置：紧跟在 `通用` 之后、`运行参数` 之前。
   - 第一项功能为「灵动岛」开关。
3. **默认值**：默认关闭（`false`），用户未配置时与现在一样不显示浮窗。
4. **开启后的行为**：与现有实现完全一致——立即创建浮窗、按现有模型上报与展示进行中/待确认/已完成任务、点击跳回会话、关闭时立即销毁浮窗。
5. **移动端（iOS 客户端）行为**：
   - 手机端设置分类列表显示「特色功能」Tab。
   - 进入「特色功能」子页后，不显示灵动岛项（灵动岛为 macOS 桌面浮窗），当前无移动端特色功能时显示简短空状态提示。

## 2. 架构与数据流

### 2.1 从 `yi-agent-flags` 毕业

- 删除 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 中的 `DYNAMIC_ISLAND_FLAG` 常量与对应 `FlagDef`。
- 将 `the_dynamic_island_flag_is_registered` 替换为反向断言 `dynamic_island_is_not_a_flag`（对齐 `session_search` 毕业先例），防止后续误加回无效实验开关。
- 历史用户 `flags.json` 中可能遗留的 `"dynamic_island": true` 键无需迁移：`yi-agent-flags` 的 `all_at` 只遍历 `REGISTRY`，未注册键自动忽略，不会报错也不会在「实验功能」Tab 中显示。
- 之前在 dev 版「实验功能」中打开过灵动岛的用户，升级后需在「特色功能」中重新开启一次。

### 2.2 持久化到 `preferences.json`（与主题/字号/后台值守同源）

- **存储层**（`yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`）：
  - 键名常量：`pub const DYNAMIC_ISLAND_KEY: &str = "dynamic_island_enabled";`
  - 读取：`pub fn load_dynamic_island_enabled(workdir: &Path) -> bool`，文件缺失、解析失败、键缺失或非布尔值一律返回 `false`。
  - 写入：`pub fn save_dynamic_island_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()>`，复用原子读-改-写 `set_object_value`，与 `preferences.json` 中其它键互不覆盖。
- **RPC 协议**（`yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`）：
  - `ui/settings/read` 响应中新增布尔字段 `dynamic_island_enabled`。
  - `ui/settings/write` 接收可选布尔字段 `dynamic_island_enabled`，写入磁盘；写失败返回 internal error，写成功返回 `{ "ok": true }`。

### 2.3 桌面壳（Tauri）启动与运行期

- **启动读偏好**（`desktop/src-tauri/src/bridge.rs`）：
  - 复用 `instance_home()`（已支持 `YI_AGENT_HOME`）与 `preferences_path()`，新增 `pub fn load_dynamic_island_enabled() -> bool`（以及可测的纯函数 `load_dynamic_island_enabled_in(instance_home: &Path) -> bool`），缺省返回 `false`。
  - 键名常量与服务端保持一致：`DYNAMIC_ISLAND_KEY = "dynamic_island_enabled"`。
- **启动建窗**（`desktop/src-tauri/src/lib.rs`）：
  - `setup` 中将 `yi_agent_flags::is_enabled(yi_agent_flags::registry::DYNAMIC_ISLAND_FLAG)` 替换为 `bridge::load_dynamic_island_enabled()`。
  - 若开启则预先 `island::ensure_window(app.handle())`（创建后隐藏，等第一份非空模型到达显示）。
- **窗口模块与打包**（`desktop/src-tauri/src/island.rs`、`vite.config.ts`、`capabilities/`）：
  - `island.html` 已在 `vite.config.ts` 的 rollup 多入口中，`capabilities/default.json` 与 `capabilities/dynamic-island.json` 对 release 构建均生效，`island.rs` 本身不依赖 `yi-agent-flags`，无需修改窗口能力或打包配置。

### 2.4 前端状态与握手同步

- **前端模块**（新增 `desktop/src/lib/dynamicIsland.ts`）：
  - 参照 `desktop/src/lib/watchman.ts` 实现：`DYNAMIC_ISLAND_KEY = "dynamic_island_enabled"`、`parseDynamicIsland`（非布尔回退 `false`）、`dynamicIslandFromSettings`、`writeDynamicIsland`。
- **握手采纳**（`desktop/src/hooks/useHandshakeRecovery.ts`）：
  - 移除 `flags/list` 对 `dynamic_island` 的读取，以及基于 `flags/list` 的 `island_set_enabled` 调用。
  - 在 `ui/settings/read` 响应中解析 `dynamic_island_enabled`：
    - 若 `!islandTouchedRef.current`，更新 `setIslandEnabled(enabled)`；
    - 当 `enabled && !isRemoteClient()` 时调用 `invoke("island_set_enabled", { enabled: true })`，保证若启动阶段未能建窗（或重连恢复后）仍可自愈；当 `!enabled && !isRemoteClient()` 时无需额外销毁（或仅在切换关闭时销毁），保持与现有幂等逻辑一致。
- **主应用接线**（`desktop/src/App.tsx`）：
  - 保留 `islandEnabled: boolean | null`（初始 `null`，只有 `=== true` 才上报模型），新增 `islandTouchedRef = useRef(false)`。
  - 移除 `flagsCall` 中对 `flags/set` 刷新 `dynamic_island` 与调用 `island_set_enabled` 的特殊逻辑。
  - 新增 `onToggleDynamicIsland(next: boolean)`：
    1. 标记 `islandTouchedRef.current = true`（阻止在途 `ui/settings/read` 回盖）。
    2. 调用 `writeDynamicIsland(hostCall, next)` 持久化到 `preferences.json`。
    3. 落盘成功后 `setIslandEnabled(next)`，并在桌面环境调用 `invoke("island_set_enabled", { enabled: next })` 立即创建或销毁浮窗（浏览器/测试环境静默忽略无此命令）。
    4. 落盘失败时保留原状态并通过 `setCurrentError` 提示错误。
  - 传给 `SettingsDialog`：`dynamicIslandEnabled={isMobile ? undefined : islandEnabled === true}` 与 `onToggleDynamicIsland={isMobile ? undefined : onToggleDynamicIsland}`（或在 `SettingsFeaturesTab` 内按 `isMobile` 判定，两者同时防呆）。

### 2.5 「特色功能」Tab UI 设计

- **Tab 注册**（`desktop/src/components/SettingsDialog.tsx`）：
  - `TABS` 顺序调整为：
    `general`（通用） → `features`（特色功能） → `runtime`（运行参数） → `remote`（远程访问） → `models`（模型） → `skills`（技能） → `mcp`（MCP） → `websearch`（网页搜索） → `tags`（标签） → `flags`（实验功能，仅 dev 可见）。
  - `visibleTabs` 不过滤 `features`，桌面端与手机端均可见。
  - 面板渲染区域新增 `active === "features"` 分支，渲染 `<SettingsFeaturesTab />`。
- **面板组件**（新增 `desktop/src/components/SettingsFeaturesTab.tsx`）：
  - 桌面端（`!isMobile` 且传入开关状态与回调）：
    - 展示标题/复选框「灵动岛」（`aria-label="灵动岛开关"`），与「通用」页「后台值守」保持一致的排版与控件风格。
    - 说明文字：“开启后在屏幕顶部显示常驻浮窗，实时展示进行中、待确认与已完成的任务。默认关闭。”
  - 手机端（`isMobile === true`）：
    - 不渲染灵动岛开关。
    - 渲染简洁的空状态说明：“当前没有适用于手机端的特色功能。”

## 3. 错误处理与边界条件

1. **`preferences.json` 缺失或损坏**：服务端与桌面壳读取均回退 `false`（fail-closed），不阻断启动。
2. **在途握手读与用户快速拨开关竞态**：通过 `islandTouchedRef` 保护，用户点击后在途 `ui/settings/read` 不会把开关拨回旧值。
3. **写盘失败**：`onToggleDynamicIsland` 不做乐观更新，写盘失败时 UI 开关保持原状态、浮窗不变，并在主界面显示错误。
4. **多环境兼容**：纯 Web / Vitest 环境下 `@tauri-apps/api/core` 的 `island_set_enabled` 不可用时静默跳过，不影响设置保存与单测。
5. **非桌面端（iOS / 远端客户端）**：手机端不渲染灵动岛控件，握手时因 `isRemoteClient()` 为真不调用 `island_set_enabled`，且 `App.tsx` 的上报 effect 仅在桌面本地客户端启用或 `islandEnabled === true` 时触发（手机端若连的是已开灵动岛的桌面主机，为避免手机端无意义地尝试调用 `island_report`，上报 effect 额外以 `!isMobile` 守卫或保持 `islandEnabled` 仅桌面端上报）。

## 4. 验证与测试计划

1. **Rust 单元测试**：
   - `yi-agent-flags`：`dynamic_island_is_not_a_flag` 反向断言通过。
   - `yi-agent-app-server`：`settings_store` 默认关闭、读写往返、损坏文件回退、与 `theme`/`watchman` 共存不覆盖；`rpc/ui` 的 `ui/settings/read` 返回 `dynamic_island_enabled`、`ui/settings/write` 写入生效。
   - `desktop/src-tauri`：`load_dynamic_island_enabled_in` 默认 `false`、读取 `true`/`false`、非布尔与损坏文件回退 `false`。
2. **前端单元测试（Vitest）**：
   - `desktop/src/lib/dynamicIsland.test.ts`：解析默认值、读取与写入。
   - `desktop/src/components/SettingsFeaturesTab.test.tsx`：桌面端展示并可切换灵动岛；手机端不展示灵动岛并显示空状态。
   - `desktop/src/components/SettingsDialog.test.tsx`：更新桌面端与手机端 Tab 列表及顺序断言，验证「特色功能」在「通用」之后且 release 构建下可见。
   - `desktop/src/hooks/useHandshakeRecovery.test.ts`：验证握手从 `ui/settings/read` 同步 `dynamic_island_enabled` 并受 `islandTouchedRef` 保护。
   - `desktop/src/App.test.tsx`：更新「App 灵动岛接线」用例，改为通过 `ui/settings/read|write` 与「特色功能」Tab 验证开关与窗口联动。
3. **项目进度文档**：
   - 更新 `docs/project-management/desktop.md` 与 `docs/project-management/yi-agent-flags.md` 中关于灵动岛开关位置的描述。
4. **全量 CI 门禁**：
   - 在 worktree 中运行 `cargo fmt --all`、`just ci`（Rust 侧）与 `npm test` / `npm run build`（前端与打包侧），确认全绿后再合并。
