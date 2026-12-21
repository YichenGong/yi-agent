# 推理速度可视化（`inference_telemetry`）毕业至「特色功能」设计

**日期：** 2026-12-21
**状态：** 已确认，待实现

## 1. 背景与目标

当前「推理速度可视化」挂在 `yi-agent-flags` 实验开关注册表下（`inference_telemetry`），只在 `dev` 构建的「设置 → 实验功能」中可开关，正式版（`release` 构建）强制 fail-closed，用户无法使用。

本次改动参照灵动岛（`dynamic_island`）从实验功能毕业的既定模式，将推理速度可视化正式毕业为内建可选功能：

1. 从 `yi-agent-flags`（「实验功能」）彻底移除 `inference_telemetry`。
2. 改为宿主级偏好 `inference_telemetry_enabled`（默认关闭，`false`），持久化于 `<workdir>/.yi-agent/preferences.json`，通过 `ui/settings/read` 与 `ui/settings/write` 读写；开发版与正式版（`release`）同等可用。
3. 在桌面端「设置 → 特色功能」（`SettingsFeaturesTab`）中提供开关（macOS 排在「灵动岛」下方，Windows 独立显示，手机端保持空态不显示）。
4. 完整适配中英文系统语言（含 `auto` 跟随系统语言、`zh-CN`、`en`）。

## 2. 后端与协议设计

### 2.1 `yi-agent-flags`：移除实验开关

- 删除 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 中的 `pub const INFERENCE_TELEMETRY_FLAG: &str = "inference_telemetry";` 及 `REGISTRY` 对应条目。
- 将单元测试 `the_inference_telemetry_flag_is_registered` 替换为反向断言 `inference_telemetry_is_not_a_flag`：断言 `find("inference_telemetry").is_none()`，防止后续被误重新注册成死开关（与 `dynamic_island_is_not_a_flag` 保持一致）。
- 不删 `flags.json` 中可能遗留的旧键：历史用户文件里的未知键本就会被 `yi-agent-flags` 自动忽略；升级后用户需在「特色功能」中重新开启（默认关闭，fail-closed）。

### 2.2 `yi-agent-app-server`：偏好持久化与 RPC

- 在 `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` 新增：
  - `pub const INFERENCE_TELEMETRY_KEY: &str = "inference_telemetry_enabled";`
  - `pub fn load_inference_telemetry_enabled(workdir: &Path) -> bool`：缺文件、读取失败、JSON 损坏、缺键或非布尔值一律返回 `false`（fail-closed）。
  - `pub fn save_inference_telemetry_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()>`：复用 `set_object_value` 读-改-写并原子替换，保留 `preferences.json` 中其他无关顶层键。
- 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs` 扩展：
  - `ui/settings/read`：调用 `settings_store::load_inference_telemetry_enabled(workdir)`，在响应 JSON 中返回 `crate::settings_store::INFERENCE_TELEMETRY_KEY: inference_telemetry_enabled`。
  - `ui/settings/write`：读取 `req.params.get(crate::settings_store::INFERENCE_TELEMETRY_KEY)`：
    - 若存在且为 `bool`：落盘 `save_inference_telemetry_enabled(workdir, enabled)`，并立即同步更新服务端运行期闸门。
    - 若存在但非 `bool`：返回 `RpcError::invalid_params("inference_telemetry_enabled must be a boolean")`，不改动磁盘与内存状态（先校验再落盘，避免破坏性改写）。

### 2.3 服务端运行期闸门（热切换）

- 在 `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` 新增（或由 `settings_store` / `translate` 提供）进程级共享闸门 helper，用于支撑 `Translator` 的默认闸门：
  - 维护 `static INFERENCE_TELEMETRY_GATE: AtomicBool = AtomicBool::new(false);`（或封装成 `set_inference_telemetry_enabled(bool)` / `is_inference_telemetry_enabled() -> bool`）。
  - `Translator::new` 的默认 `inference_telemetry_gate` 从 `yi_agent_flags::is_enabled(INFERENCE_TELEMETRY_FLAG)` 改为读取 `is_inference_telemetry_enabled()`。
  - `Translator::with_inference_telemetry_gate(...)` 测试注入口保持不变，既有单元测试零破坏。
  - 服务端初始化入口在构建 `ThemeHandle` / 读取 `workdir` 偏好时同步调用 `set_inference_telemetry_enabled(settings_store::load_inference_telemetry_enabled(&workdir))`；`ui/settings/write` 成功落盘 `inference_telemetry_enabled` 后同步调用 `set_inference_telemetry_enabled(enabled)`。
  - 效果：关闭时服务端继续零推送 `thread/inference/*` 通知；用户在设置页切换开关后，当前与后续轮次立即生效，无需重启 sidecar。

## 3. 前端状态流与「特色功能」UI 设计

### 3.1 偏好解析与写入工具（`desktop/src/lib/inferenceTelemetry.ts`）

- 移除 `INFERENCE_TELEMETRY_FLAG`（不再走 `flags/list` 与 `flags/set`）。
- 新增与 `dynamicIsland.ts` 对齐的常量与纯函数：
  - `export const INFERENCE_TELEMETRY_KEY = "inference_telemetry_enabled";`
  - `export function parseInferenceTelemetry(raw: unknown): boolean`（仅 `raw === true` 为 `true`，其余一律 `false`）
  - `export function inferenceTelemetryFromSettings(settings: Record<string, unknown> | null | undefined): boolean`
  - `export async function writeInferenceTelemetry(call: HostSettingsCall, enabled: boolean): Promise<void>`（调用 `RPC.uiSettingsWrite` 写入 `{ [INFERENCE_TELEMETRY_KEY]: enabled }`）

### 3.2 握手恢复（`desktop/src/hooks/useHandshakeRecovery.ts`）

- `flags/list` 分支不再读取或设置 `inferenceTelemetryEnabled`（也不再因 `flags/list` 失败或缺失而重置它，确保 release 构建及无 `flags/list` 的宿主下正常工作）。
- `ui/settings/read` 分支读取 `settings.inference_telemetry_enabled`：
  - 引入与 `islandTouchedRef` 相同的防覆盖守卫 `inferenceTelemetryTouchedRef`：仅当 `!inferenceTelemetryTouchedRef.current` 时，用 `inferenceTelemetryFromSettings(settings)` 更新 `inferenceTelemetryEnabled`。
  - 当握手读回的值为 `false` 时，确保不渲染入口（既有迁移逻辑一致）。

### 3.3 运行期开关切换与清理（`desktop/src/App.tsx`）

- 从 `flagsCall` 中移除对 `inference_telemetry` 的回灌与清理逻辑。
- 新增 `inferenceTelemetryTouchedRef = useRef(false)` 与 `onToggleInferenceTelemetry(next: boolean)`：
  - 标记 `inferenceTelemetryTouchedRef.current = true`。
  - 调用 `writeInferenceTelemetry(hostCall, next)` 落盘（复用写本机槽位的 `hostCall`）。
  - 写盘成功后更新 `setInferenceTelemetryEnabled(next)`；若写盘失败则保留原状态不发生静默漂移（与 `onToggleDynamicIsland` 策略一致，或若乐观更新则在 catch 回滚）。采用与 `onToggleDynamicIsland` 一致的「写成功再更新状态 / 失败保持原状」语义，避免出现「看着开着、其实没存下来」。
  - 当 `next === false` 时，立即执行既有清理：
    - `telemetryStoreRef.current?.clearAll()`
    - `setInferenceDemoMode(false)`
    - 若 `detailTabRef.current === "inference"`，调用 `changeDetailTabRef.current("subagents")`。
- 在 `MainLayout.tsx` → `SettingsDialog.tsx` → `SettingsFeaturesTab.tsx` 传递：
  - `inferenceTelemetryEnabled={isMobile ? undefined : inferenceTelemetryEnabled}`
  - `onToggleInferenceTelemetry={isMobile ? undefined : onToggleInferenceTelemetry}`

### 3.4 「特色功能」Tab 展示（`desktop/src/components/SettingsFeaturesTab.tsx`）

- Props 扩展：
  - `inferenceTelemetryEnabled?: boolean`
  - `onToggleInferenceTelemetry?: (next: boolean) => void`
- 平台与可见性规则：
  - `isMobile === true`：仍渲染空状态 `t("settings.features.mobileEmpty")`（右侧详情栏在手机端不渲染，桌面专属开关不显示）。
  - 桌面端（`isMobile === false`）：
    - `showIsland = !isWindows() && dynamicIslandEnabled !== undefined && onToggleDynamicIsland !== undefined`
    - `showInference = inferenceTelemetryEnabled !== undefined && onToggleInferenceTelemetry !== undefined`（macOS 与 Windows 均可用）。
    - 容器使用 `<section className="flex flex-col gap-5 p-5">`，依次渲染 `showIsland` 与 `showInference` 对应的开关项（保持与灵动岛完全一致的 checkbox + label + hint 结构）。

## 4. 中英文系统语言适配（`desktop/src/lib/i18n`）

在 `desktop/src/lib/i18n/messages/zh/settings.ts` 与 `desktop/src/lib/i18n/messages/en/settings.ts` 成对新增以下 3 个 key（`enSettings` 通过 `Record<keyof typeof zhSettings, string>` 编译期校验一一对应）：

| Key | 中文（`zh/settings.ts`） | 英文（`en/settings.ts`） |
|---|---|---|
| `settings.features.inferenceTelemetry` | `推理速度可视化` | `Inference speed telemetry` |
| `settings.features.inferenceTelemetryToggle` | `推理速度可视化开关` | `Inference speed telemetry toggle` |
| `settings.features.inferenceTelemetryHint` | `开启后实时采集 TTFT 与解码速率，在状态栏与右侧详情栏显示 tok/s 遥测仪与演示模式。默认关闭。` | `Collects real-time TTFT and decode speed, showing a tok/s gauge and demo mode in the status bar and right detail panel. Off by default.` |

说明：
- `SettingsFeaturesTab` 通过 `useI18n()` 消费上述 key，自动随系统语言（`language: "auto"`）或用户手动切换的 `zh-CN` / `en` 实时更新。
- 经核查，`InferencePanel.tsx`、`ThreadDetailPanel.tsx` 与 `StatusBar.tsx` 内的推理速度文案已全部走 `useI18n()`，无需重复翻译，仅需更新相关注释中“实验功能”的表述。

## 5. 测试与验收标准

1. **Rust 单测**：
   - `yi-agent-flags`：`inference_telemetry_is_not_a_flag` 断言 `find("inference_telemetry").is_none()`；全 crate 绿。
   - `yi-agent-app-server`：
     - `settings_store`：`inference_telemetry_enabled` 默认关、往返读写、与其他键共存、坏 JSON / 非布尔值回退 `false`。
     - `rpc/ui`：`ui/settings/read` 默认返回 `inference_telemetry_enabled: false`；`ui/settings/write` 写入 `true`/`false` 后可被读回且实时更新运行期闸门；写入非布尔值返回 `-32602` 且不改动磁盘。
     - `translate`：默认闸门跟随运行期共享开关热切换。
2. **前端单测**：
   - `inferenceTelemetry.test.ts`：`parseInferenceTelemetry`、`inferenceTelemetryFromSettings`、`writeInferenceTelemetry` 全覆盖。
   - `SettingsFeaturesTab.test.tsx`：
     - 桌面端（中文默认）：同时渲染灵动岛与推理速度可视化开关，勾选/取消回调正确。
     - 桌面端（英文 locale，含 `I18nProvider` 切英文）：渲染英文标题、aria-label 与说明文案。
     - Windows 桌面端：隐藏灵动岛，但仍正常渲染推理速度可视化开关。
     - 手机端：两者皆隐藏，显示空状态。
     - 未传 props 时不渲染对应开关。
   - `SettingsDialog.test.tsx`：切换到「特色功能」Tab 时能透传并触发推理速度可视化开关（中/英均可）。
   - `useHandshakeRecovery.test.ts`：从 `ui/settings/read` 采纳 `inference_telemetry_enabled`（缺省/坏值 fail-closed），不再从 `flags/list` 消费 `inference_telemetry`；`inferenceTelemetryTouchedRef` 生效。
   - `App.test.tsx`：原推理遥测端到端链路改为从「设置 → 特色功能」开关，验证打开/关闭、清空遥测并切回 `"subagents"` Tab，以及 `release` 构建（无 `flags/list`）下依然可用。
   - `i18nCoverage.test.ts` 与 `i18n.test.tsx` 全绿。
3. **CI 与文档**：
   - 合并前跑 `cargo fmt --all` 与 `just ci` 全绿，前端 `npx tsc --noEmit`、`npx vitest run`、`npm run build` 全绿。
   - 同 PR 更新 `docs/project-management/yi-agent-flags.md`、`docs/project-management/yi-agent-app-server.md`、`docs/project-management/desktop.md`。
