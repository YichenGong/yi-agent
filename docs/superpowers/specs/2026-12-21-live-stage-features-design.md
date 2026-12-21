# 实时演播台（`live_preview` → `live_stage_enabled`）毕业至「特色功能」设计

**日期：** 2026-12-21
**状态：** 已确认，待实现

## 1. 背景与目标

当前实时预览台挂在 `yi-agent-flags` 实验开关注册表下（`live_preview`），只在 `dev` 构建的「设置 → 实验功能」中可开关，正式版（`release` 构建）强制 fail-closed，用户无法使用。

本次改动参照灵动岛（`dynamic_island`）与推理速度可视化（`inference_telemetry`）从实验功能毕业的既定模式，将其正式更名为 **实时演播台**（英文 **Live Stage**）并毕业为内建可选功能：

1. 从 `yi-agent-flags`（「实验功能」）彻底移除 `live_preview`。
2. 改为宿主级偏好 `live_stage_enabled`（默认关闭，`false`），持久化于 `<workdir>/.yi-agent/preferences.json`，通过 `ui/settings/read` 与 `ui/settings/write` 读写；开发版与正式版（`release`）同等可用。
3. 在桌面端「设置 → 特色功能」（`SettingsFeaturesTab`）中提供开关（位于「推理速度可视化」下方，macOS 与 Windows 桌面端均显示，手机端保持空态不显示）。
4. 右侧详情栏 Tab 与 iframe 标题同步更名为「实时演播台」/「Live Stage」，并完整适配中英文系统语言（含 `auto` 跟随系统语言、`zh-CN`、`en`）。
5. 保持内部 RPC 名称（`preview/*`）与组件/模块名（`LivePreviewPanel`、`preview_gate` 等）不变，避免无谓的协议与文件重命名。

## 2. 后端与协议设计

### 2.1 `yi-agent-flags`：移除实验开关

- 删除 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 中的 `pub const LIVE_PREVIEW_FLAG: &str = "live_preview";` 及 `REGISTRY` 对应条目。
- 将单元测试 `the_live_preview_flag_is_registered` 替换为反向断言 `live_preview_is_not_a_flag`：断言 `find("live_preview").is_none()`，防止后续被误重新注册成死开关（与 `dynamic_island_is_not_a_flag`、`inference_telemetry_is_not_a_flag` 保持一致）。
- 不清理用户历史 `flags.json` 中可能遗留的 `live_preview` 键：`yi-agent-flags` 会自动忽略未知键；升级后用户需在「设置 → 特色功能」中重新开启（默认关闭，fail-closed）。

### 2.2 `yi-agent-app-server`：偏好持久化、RPC 与关停回正

- 在 `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` 新增：
  - `pub const LIVE_STAGE_KEY: &str = "live_stage_enabled";`
  - `pub fn load_live_stage_enabled(workdir: &Path) -> bool`：缺文件、读取失败、JSON 损坏、缺键或非布尔值一律返回 `false`（fail-closed）。
  - `pub fn save_live_stage_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()>`：复用 `set_object_value` 读-改-写并原子替换，保留 `preferences.json` 中其他无关顶层键。
- 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs` 扩展：
  - `ui/settings/read`：调用 `settings_store::load_live_stage_enabled(workdir)`，在响应 JSON 中返回 `crate::settings_store::LIVE_STAGE_KEY: live_stage_enabled`。
  - `ui/settings/write`：在先校验阶段读取 `req.params.get(crate::settings_store::LIVE_STAGE_KEY)`：
    - 若存在且为 `bool`：暂存 `requested_live_stage = Some(enabled)`。
    - 若存在但非 `bool`：返回 `RpcError::invalid_params("live_stage_enabled must be a boolean")`，不改动磁盘与内存状态。
  - 写盘阶段：当 `requested_live_stage` 为 `Some(enabled)` 时，调用 `save_live_stage_enabled(workdir, enabled)` 落盘，随后立即同步运行期闸门 `crate::preview_gate::set_live_preview_enabled(enabled)`。
  - **关停工作区回正迁移**：原 `rpc/flags.rs` 中「关掉 `live_preview` 时遍历内存会话 `state.threads` 的 `preview_stores` 执行 `ensure_live_head()` 还原到 LIVE」的逻辑，从 `rpc/flags.rs` 移除并迁至 `rpc/ui.rs`（或复用同一辅助函数），当 `requested_live_stage == Some(false)` 且落盘成功后立即执行；单个 store 还原失败仅 `tracing::warn!`，不阻塞其他会话也不令 `ui/settings/write` 失败。
- 清理 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs` 中与 `live_preview` 相关的 `disables_live_preview`、`restore_cached_previews_to_live`、`restore_preview_stores_to_live` 及对应单元测试（原关停还原行为的测试迁至 `rpc/ui.rs` 对应的测试模块）。

### 2.3 服务端运行期闸门（热切换）

- 在 `yi-agent-rs/crates/yi-agent-app-server/src/preview_gate.rs`：
  - 移除对 `yi_agent_flags` 的依赖与 `LIVE_PREVIEW_FLAG` 常量（及原 `the_flag_name_matches_the_registry` 测试）。
  - 新增进程级共享原子开关：
    - `static LIVE_PREVIEW_ENABLED: AtomicBool = AtomicBool::new(false);`
    - `pub fn set_live_preview_enabled(enabled: bool)`（`Ordering::Relaxed` 写入）
    - `pub fn is_process_live_preview_enabled() -> bool`（`Ordering::Relaxed` 读取）
  - `from_process_environment()` 改为返回 `Arc::new(is_process_live_preview_enabled)`，与 `translate::is_inference_telemetry_enabled()` 同口径。
  - `constant(bool)` 与 `is_live_preview_enabled(Option<&PreviewGate>)` 保持不变，既有单测零破坏。
- 在所有服务端启动初始化入口（与 `set_inference_telemetry_enabled` 同一批位置：`server/transport/scoped.rs` 两处、`server/driver/single_project.rs`、`ws.rs`），读取 `settings_store::load_live_stage_enabled(&cfg.workdir)` 并调用 `crate::preview_gate::set_live_preview_enabled(...)`。
- 效果：关闭时服务端继续零录制、零开放 `preview/*`；用户在设置页切换开关后，当前与后续轮次立即生效，无需重启 sidecar，且 `release` 构建与 `dev` 构建表现一致。

## 3. 前端状态流与「特色功能」UI 设计

### 3.1 偏好解析与写入工具（`desktop/src/lib/preview.ts`）

- 移除 `LIVE_PREVIEW_FLAG`（不再走 `flags/list` 与 `flags/set`）。
- 新增与 `dynamicIsland.ts` / `inferenceTelemetry.ts` 对齐的常量与纯函数：
  - `export const LIVE_STAGE_KEY = "live_stage_enabled";`
  - `export function parseLiveStage(raw: unknown): boolean`（仅 `raw === true` 返回 `true`，其余一律 `false`）
  - `export function liveStageFromSettings(settings: Record<string, unknown> | null | undefined): boolean`
  - `export async function writeLiveStage(call: HostSettingsCall, enabled: boolean): Promise<void>`（调用 `RPC.uiSettingsWrite` 写入 `{ [LIVE_STAGE_KEY]: enabled }`）

### 3.2 握手恢复（`desktop/src/hooks/useHandshakeRecovery.ts`）

- `flags/list` 分支不再读取或设置 `livePreviewEnabled`，也不因 `flags/list` 缺失/失败重置它（确保 `release` 构建及无 `flags/list` 的宿主下正常工作）。
- `ui/settings/read` 分支读取 `settings.live_stage_enabled`：
  - 引入与 `islandTouchedRef`、`inferenceTelemetryTouchedRef` 相同的防覆盖守卫 `liveStageTouchedRef`：仅当 `!liveStageTouchedRef.current` 时，用 `liveStageFromSettings(settings)` 更新 `livePreviewEnabled`。
  - 缺省、坏值或非布尔值一律 fail-closed 为 `false`。

### 3.3 运行期开关切换与清理（`desktop/src/App.tsx`）

- 从 `flagsCall` 中移除对 `LIVE_PREVIEW_FLAG` 的回灌。
- 新增 `liveStageTouchedRef = useRef(false)` 与 `onToggleLiveStage(next: boolean)`：
  - 标记 `liveStageTouchedRef.current = true`。
  - 调用 `writeLiveStage(hostCall, next)` 落盘（复用写本机槽位的 `hostCall`）。
  - 写盘成功后更新 `setLivePreviewEnabled(next)`；写盘失败则保持原状态不发生静默漂移（与 `onToggleDynamicIsland`、`onToggleInferenceTelemetry` 口径一致）。
  - 关闭时的资源收拾继续由既有 `useEffect` 统一兜底：工作区若停在历史快照上立即 `previewRef.current.checkout(null)` 还原 LIVE；若右侧详情栏正停在 `"preview"` Tab，则切回 `"subagents"`。
- 在 `MainLayout.tsx` → `SettingsDialog.tsx` → `SettingsFeaturesTab.tsx` 透传：
  - `liveStageEnabled={isMobile ? undefined : livePreviewEnabled}`
  - `onToggleLiveStage={isMobile ? undefined : onToggleLiveStage}`

### 3.4 「特色功能」Tab 展示（`desktop/src/components/SettingsFeaturesTab.tsx`）

- Props 扩展：
  - `liveStageEnabled?: boolean`
  - `onToggleLiveStage?: (next: boolean) => void`
- 平台与可见性规则：
  - `isMobile === true`：仍渲染空状态 `t("settings.features.mobileEmpty")`（右侧详情栏与本地预览在手机端均不可用）。
  - 桌面端（`isMobile === false`）：
    - `showLiveStage = liveStageEnabled !== undefined && onToggleLiveStage !== undefined`（macOS 与 Windows 桌面端均可用）。
    - 在「推理速度可视化」下方渲染「实时演播台」开关项（保持与灵动岛、推理速度可视化完全一致的 checkbox + label + hint 结构）。

## 4. 中英文系统语言适配（`desktop/src/lib/i18n`）

### 4.1 「特色功能」页新增文案（`zh/settings.ts` & `en/settings.ts`）

| Key | 中文（`zh/settings.ts`） | 英文（`en/settings.ts`） |
|---|---|---|
| `settings.features.liveStage` | `实时演播台` | `Live Stage` |
| `settings.features.liveStageToggle` | `实时演播台开关` | `Live Stage toggle` |
| `settings.features.liveStageHint` | `开启后在右侧详情栏提供本地 dev server 热重载预览、多文件变更节点记录与历史快照倒带回放。默认关闭。` | `Adds a Live Stage tab in the right detail panel with local dev server hot-reload preview, file change step recording, and snapshot time-travel replay. Off by default.` |

### 4.2 详情栏与面板更名（`zh/shell.ts` & `en/shell.ts`）

| Key | 中文（`zh/shell.ts`） | 英文（`en/shell.ts`） |
|---|---|---|
| `app.detail.tab.preview` | `实时演播台` | `Live Stage` |
| `app.preview.frameTitle` | `实时演播台画面` | `Live Stage frame` |

说明：
- `SettingsFeaturesTab`、`ThreadDetailPanel` 与 `LivePreviewPanel` 均通过 `useI18n()` 消费上述 key，自动随 `auto` / `zh-CN` / `en` 实时更新。
- 同步更新相关源码注释中“实验功能 / `live_preview`”的表述，避免误导后续维护者。

## 5. 测试与验收标准

1. **Rust 单测**：
   - `yi-agent-flags`：`live_preview_is_not_a_flag` 断言 `find("live_preview").is_none()`；全 crate 绿。
   - `yi-agent-app-server`：
     - `settings_store`：`live_stage_enabled` 默认关、往返读写、与其他键共存、坏 JSON / 非布尔值回退 `false`。
     - `preview_gate`：默认关、通过 `set_live_preview_enabled` 热切换即时生效、`constant` / `None` 保持原有行为。
     - `rpc/ui`：`ui/settings/read` 默认返回 `live_stage_enabled: false`；`ui/settings/write` 写入 `true`/`false` 后可被读回且实时更新运行期闸门；写入非布尔值返回 `-32602` 且不改动磁盘；写入 `false` 时将已缓存会话的回放快照还原到 LIVE。
2. **前端单测**：
   - `preview.test.ts`：`LIVE_STAGE_KEY`、`parseLiveStage`、`liveStageFromSettings`、`writeLiveStage` 全覆盖。
   - `SettingsFeaturesTab.test.tsx`：桌面端（中/英文）、Windows 桌面端、手机端、缺省 props 场景覆盖「实时演播台」开关。
   - `SettingsDialog.test.tsx`：切换到「特色功能」Tab 时能透传并触发「实时演播台」开关。
   - `ThreadDetailPanel.test.tsx`：Tab 名称断言更新为「实时演播台」（英文为 `Live Stage`）。
   - `useHandshakeRecovery.test.ts`：从 `ui/settings/read` 采纳 `live_stage_enabled`（缺省/坏值 fail-closed），不再从 `flags/list` 消费 `live_preview`；`liveStageTouchedRef` 生效。
   - `App.test.tsx`：端到端验证在「设置 → 特色功能」中开关「实时演播台」（含 `release` 构建无 `flags/list` 场景、关闭时还原 LIVE 并切回默认 Tab）。
   - `i18nCoverage.test.ts` 与 `i18n.test.tsx` 全绿。
3. **CI 与文档**：
   - 合并前在 `yi-agent-rs/` 跑 `cargo fmt --all` 与 `just ci` 全绿；在 `desktop/` 跑 `npx tsc --noEmit`、`npx vitest run`、`npm run build` 全绿。
   - 同 PR 更新 `docs/project-management/yi-agent-flags.md`、`docs/project-management/yi-agent-app-server.md`、`docs/project-management/desktop.md`。
