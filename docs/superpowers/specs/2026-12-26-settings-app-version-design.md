# 设置「通用」页显示应用版本号设计

- 日期：2026-12-26
- 范围：桌面端 / iOS / 浏览器 Web UI（`desktop/src/`）
- 目标：在「设置 → 通用」页底部新增「关于 / 版本」一节，清晰展示当前应用版本号（并在 `dev` 构建时附带构建标记），让用户在桌面、iOS 与浏览器端都能随时查看当前版本。

---

## 1. 背景与现状

目前前端界面没有任何常驻位置展示当前应用版本号：

- 自动更新按钮（`UpdateButton`）仅在检测到新版本、下载中或安装失败时才显示目标版本号，平时处于隐藏态。
- 应用壳版本号已存在于 `desktop/src-tauri/tauri.conf.json`（如 `"0.1.26"`），且 Tauri 主窗口能力已包含 `core:default`（涵盖 `core:app:default` 的 `allow-version`），可直接通过 `@tauri-apps/api/app` 的 `getVersion()` 读取。
- 后端 `build/info` RPC 在握手阶段已被 `useHandshakeRecovery` 调用，且服务端（`yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs`）已同时返回 `{ version, build_kind }`，但前端目前只消费了 `build_kind`，未保存 `version`。

---

## 2. 设计方案

### 2.1 放置位置与视觉结构

在 `SettingsGeneralTab` 底部（「语言」小节之后）新增 `data-settings-section="about"` 小节：

- **显隐规则**：沿用 `SettingsGeneralTab` 对字号/语言的一致约定——仅当宿主提供了非空 `appVersion`（trim 后非空）时渲染该小节；缺省 `undefined` 或空白串时不渲染，避免老宿主或单测里出现空壳小节。
- **分隔与排版**：与「字体大小」「语言」完全同构的 `mt-8 border-t border-line pt-6` 分隔，标题为 `h2`（`text-sm font-medium text-fg`）。
- **版本展示**：
  - 展示格式化后的版本号：`v<version>`（若 `appVersion` 已以 `v` 或 `V` 开头则不重复加 `v`，统一规范为小写 `v` 前缀，例如 `"0.1.26"` → `"v0.1.26"`，`"v0.1.26"` → `"v0.1.26"`）。
  - 使用等宽数字样式（`font-mono tabular-nums text-sm text-fg`），方便核对与选中复制。
  - 当 `buildKind === "dev"` 时，在版本号旁渲染一个简洁的 `dev` 徽章（`rounded border border-line bg-raised px-1.5 py-0.5 text-[11px] text-fg-muted`），`release` / `nogit` / `undefined` 时不显示徽章。
  - 桌面端与手机端共用同一组件，无需针对手机端增加额外布局。

### 2.2 版本号来源与优先级

引入轻量纯函数 + Hook（`desktop/src/lib/appVersion.ts`）：

1. **格式规范化 `formatAppVersion(raw: string | null | undefined): string | null`**：
   - `raw` 为 `null` / `undefined` 或 trim 后为空串时返回 `null`。
   - 否则去掉首尾空白；若以 `v`/`V` 开头则保留后续部分并统一加小写 `v` 前缀；否则直接拼 `v${trimmed}`。
2. **宿主读取优先级**：
   - **Tauri 运行时（桌面 macOS / Windows / iOS）**：优先调用 `@tauri-apps/api/app` 的 `getVersion()` 获取应用壳版本（反映 `tauri.conf.json` 与 iOS bundle 的真实版本）。若读取失败（或处于测试/非 Tauri 环境），回退到 `build/info` 返回的 `version`。
   - **纯浏览器 Web UI**：不调用 Tauri API，直接使用握手时 `build/info` 返回的 `version`（即 `yi-agent` 宿主二进制版本）。
   - **合并函数 `resolveAppVersion(shellVersion: string | null, serverVersion: string | null): string | null`**：优先取 `formatAppVersion(shellVersion)`，为空时回退到 `formatAppVersion(serverVersion)`。

### 2.3 数据流接线

1. **`useHandshakeRecovery.ts`**：
   - `HandshakeRecoveryDeps` 新增可选回调 `setServerVersion?: (v: string | null) => void`（保持可选，不破坏既有单测构造器）。
   - 在 `build/info` 请求结果里读取 `info.version`：若为非空字符串（trim 后非空）则调用 `setServerVersion?.(trimmed)`，否则不覆盖已有值或置 `null`（请求异常时传 `null`）。
2. **`App.tsx`**：
   - 新增 `serverVersion` state（由 `useHandshakeRecovery` 的 `setServerVersion` 写入）与 `shellVersion` state（挂载时仅当 `isTauriRuntime()` 为真时异步调 `getVersion()` 读取，卸载时忽略迟到回包）。
   - 计算 `appVersion = resolveAppVersion(shellVersion, serverVersion)`，通过 `MainLayoutModel.runtime.appVersion` 透传给 `MainLayout`。
3. **`MainLayout.tsx` → `SettingsDialog.tsx` → `SettingsGeneralTab.tsx`**：
   - `SettingsDialog` 新增可选 props `appVersion?: string`，并将 `appVersion` 与已有的 `buildKind` 一并传给 `SettingsGeneralTab`。
   - `SettingsGeneralTab` 新增可选 props `appVersion?: string` 与 `buildKind?: "dev" | "release" | "nogit"`。

### 2.4 国际化文案（i18n）

在 `desktop/src/lib/i18n/messages/zh/settings-general.ts` 和 `en/settings-general.ts` 新增：

| Key | 中文（`zh-CN`） | 英文（`en`） |
|---|---|---|
| `settings.general.about` | `关于` | `About` |
| `settings.general.version` | `应用版本` | `Version` |

- `enSettingsGeneral` 类型约束为 `Record<keyof typeof zhSettingsGeneral, string>`，缺失键会在 `tsc` 和 `i18nCoverage.test.ts` 中直接报错。

---

## 3. 非目标（YAGNI）

- 本次不在「关于」节中新增「手动检查更新」按钮或「发行说明」弹窗（自动更新已有独立机制与按钮，需要时另立需求）。
- 本次不修改 Rust 后端、Tauri capability 配置文件或发版脚本（`core:default` 已内置 `allow-version`，`build/info` 已返回 `version`）。
- 本次不在左侧 Tab 栏底部重复显示版本号，避免与「通用」页重复且在低高度窗口挤压 Tab 列表。

---

## 4. 验收标准

1. **Tauri 桌面 / iOS 端**：打开「设置 → 通用」，底部出现「关于」小节，显示「应用版本」与 `v0.1.26`（来自 `getVersion()`）；`dev` 构建额外显示 `dev` 标记，`release` 构建不显示。
2. **纯浏览器端**：不触发 Tauri IPC 调用，使用 `build/info` 返回的 `version` 显示 `v<version>`。
3. **缺省降级**：当 `appVersion` 未提供或为空白串时，「关于」小节不渲染。
4. **双语切换**：中文界面显示「关于 / 应用版本」，英文界面显示「About / Version」。
5. **测试全绿**：`desktop` 下 `npm test` 与 `npm run build` 全部通过；`yi-agent-rs/` 下 `just ci` 通过。
