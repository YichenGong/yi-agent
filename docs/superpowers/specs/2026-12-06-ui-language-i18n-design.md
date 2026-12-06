# UI 语言设置与全前端国际化设计（简体中文 / English）

**日期**：2026-12-06
**状态**：待审阅

## 1. 目标与范围

在设置界面的「通用」Tab 中新增「语言」栏目，支持 **跟随系统 / 简体中文 / English** 三态切换，并对客户端全部前端 UI 做国际化改造。

### 覆盖范围
- **包含**：整个 `desktop/src/` 客户端前端 UI，涵盖桌面主窗口、手机端（iOS）视图、设置对话框及全部 10 个 Tab、项目看板（桌面与手机）、首启引导向导、配对界面、扫码与远端目录选择、崩溃兜底页、灵动岛浮窗（`island.tsx`），以及 `desktop/src/lib/` 下所有产出用户可见文本的纯函数模块。
- **不包含**：CLI / TUI 终端界面；后端 Rust 原始系统报错信息与工具原始输出；用户消息正文、项目路径、模型 ID、斜杠命令名本身（如 `/clear`、`/compact`、`/help`）；产品品牌名 `Yi-Agent`。

---

## 2. 语言偏好模型与持久化

### 2.1 三态偏好与二态解析

与 `Theme`（`auto | dark | light`）和 `ResolvedTheme`（`dark | light`）完全同构：

- **偏好类型** `Language = "auto" | "zh-CN" | "en"`
  - 持久化在 `preferences.json` 的顶层 `language` 键与 `localStorage["app.language"]`。
  - 默认值为 `"auto"`（跟随系统）。
- **显示语言** `Locale = "zh-CN" | "en"`
  - 写入 `<html lang="zh-CN">` 或 `<html lang="en">`。
  - `resolveLanguage(language, nav?)` 规则：
    - `"zh-CN"` → `"zh-CN"`
    - `"en"` → `"en"`
    - `"auto"` → 按顺序检查 `navigator.languages` 与 `navigator.language`；若首选语言以 `"zh"` 开头（不区分大小写，如 `zh`、`zh-CN`、`zh-Hans`、`zh-TW`），解析为 `"zh-CN"`，否则解析为 `"en"`。
    - 无 `navigator` 或测试环境下默认回退 `"zh-CN"`（避免 jsdom 默认 `en-US` 破坏既有中文测试基线，单测通过显式传入 `languages` 验证 `auto` 解析规则）。

### 2.2 后端存储与 RPC（`yi-agent-app-server`）

- **`settings_store.rs`**：
  - 新增常量 `pub const LANGUAGE_KEY: &str = "language";`。
  - 新增 `pub enum Language { Auto, ZhCn, En }`，默认 `Auto`：
    - `as_str()` 返回 `"auto"` / `"zh-CN"` / `"en"`。
    - `parse_strict(s: &str) -> Option<Language>`：不区分大小写识别 `"auto"`、`"zh-cn"`、`"en"`，非法值返回 `None`（用于 `ui/settings/write` 校验）。
    - `parse_lenient(s: &str) -> Language`：未知值回退 `Language::Auto`（用于磁盘读取容错）。
  - 新增 `load_language(workdir: &Path) -> Language`（缺文件静默返回 `Auto`，文件不可读或损坏时 `tracing::warn!` 并回退 `Auto`）与 `save_language(workdir: &Path, lang: Language) -> std::io::Result<()>`（复用 `set_object_value` 读-改-写原子落盘，保留无关键）。
- **`rpc/ui.rs`**：
  - `ui/settings/read` 响应新增 `"language": language.as_str()`。
  - `ui/settings/write` 支持可选 `"language"` 参数：
    - 校验先于落盘，仅接受 `"auto" | "zh-CN" | "en"`（大小写与首尾空白不敏感），非法值返回 `RpcError::invalid_params(...)`。
    - 落盘成功后通过 `Notification::UiSettingsUpdated`（扩展可选 `language` 字段，或新增独立通知字段保持向后兼容）广播给已连接的其它客户端，使桌面与已配对手机实时同步。
  - 确认 `protocol.rs` 中 `Notification::UiSettingsUpdated` 的序列化结构，对旧客户端保持向后兼容（`skip_serializing_if = "Option::is_none"`）。

### 2.3 前端状态与浮窗同步

- **`desktop/src/lib/language.ts`**：
  - `LANGUAGE_STORAGE_KEY = "app.language"`
  - `parseLanguage(value: unknown): Language`
  - `resolveLanguage(language: Language, navigatorLanguages?: readonly string[]): Locale`
  - `readCachedLanguage(): Language | null`
  - `applyLanguage(language: Language): Locale`：写入 `document.documentElement.lang` 并回写 `localStorage["app.language"]`。
- **`desktop/src/hooks/useSettingsState.ts`**：
  - 新增 `language` state（初始 `readCachedLanguage() ?? "auto"`）、`languageTouchedRef`、`confirmedLanguageRef`、`changeLanguage(next: Language)`。
  - 与 `changeTheme` 同构：乐观更新立即生效并调 `ui/settings/write`；写失败回退到 `confirmedLanguageRef.current` 并通过 `setCurrentError` 提示。
  - 在首屏 `ui/settings/read` 与 `ui/settings/updated` 通知中同步更新 `language`（遵循「用户已触碰过则迟到 read 不覆盖」规则）。
- **灵动岛浮窗（`desktop/src/island.tsx` + `desktop/src/lib/island/appearance.ts`）**：
  - 复用现有跨 WebView 外观同步机制：首帧读取 `localStorage["app.language"]`，监听 `storage` 事件，并在 1 秒 `reconcileAppearance()` 定时对账中检测语言变化并触发浮窗 React 树重渲染。

---

## 3. 前端 i18n 架构

零新增第三方依赖，在 `desktop/src/lib/i18n/` 下实现轻量强类型模块：

- **`desktop/src/lib/i18n/zh-CN.ts`**：
  - 导出 `zhCN = { ... } as const`，按领域前缀组织扁平 key（如 `common.*`、`settings.tabs.*`、`settings.general.*`、`sidebar.*`、`chat.*`、`kanban.*`、`island.*` 等）。
  - 导出 `export type MessageKey = keyof typeof zhCN;`。
- **`desktop/src/lib/i18n/en.ts`**：
  - 导出 `export const en: Record<MessageKey, string> = { ... };`。
  - 编译期强约束：任意 key 漏翻、拼错或多余都会被 `tsc` 直接拦截。
- **`desktop/src/lib/i18n/index.ts`**：
  - 维护模块级 `activeLocale: Locale`（默认 `"zh-CN"`）与订阅集合，供非 React 纯函数和测试使用。
  - `t(key: MessageKey, params?: Record<string, string | number>, locale?: Locale): string`：查找字典并替换 `{name}` 占位符。
  - `I18nProvider({ language, children })`：解析 `locale = resolveLanguage(language)`，同步 `activeLocale` 与 `<html lang>`，通过 React Context 向下分发 `{ language, locale, t }`。
  - `useI18n()`：返回 `{ language, locale, t }`；当组件在单测中未包裹 `I18nProvider` 时，安全回退到模块级 `activeLocale`，不抛错。
  - `setActiveLocale(locale: Locale)`：测试辅助，用于组件单测中切换语言并断言双语渲染。

### 特殊数据源处理

1. **纯函数模块**：`relativeTime.ts`、`errorMessage.ts`、`connectionError.ts`、`connectionStatus.ts`、`slash.ts`、`threadTags.ts`、`kanbanColumns.ts`、`kanbanGuide.ts`、`toolSummary.ts`、`delegationStatus.ts`、`repairCopy.ts`、`onboarding.ts`、`fontScale.ts`、`island/time.ts`、`island/report.ts` 等均改为走 `t(...)`（对导出常量如 `SLASH_COMMANDS` / `HELP_GROUPS` / `DEFAULT_TAG_NAMES` / `FONT_SCALES` 提供按当前 locale 读取的函数，同时保留兼容导出以免破坏既有测试）。
2. **颜色标签默认名（`threadTags.ts`）**：未自定义覆盖时按当前语言显示默认色名（中文：`红/橙/黄/绿/蓝/紫`；英文：`Red/Orange/Yellow/Green/Blue/Purple`）；用户自定义的 `tag_names` 覆盖项原样显示。
3. **运行参数 Tab（`SettingsRuntimeTab`）**：
   - `GROUP_LABELS`、`GROUP_HINTS`、`VALUE_LABELS` 全部迁移至双语字典。
   - 后端 `settings/read` 返回的字段 `label` 与 `description`，前端按 `field.key` 查字典覆盖；字典未命中（如未来后端新增字段）则兜底展示后端返回的原始 `label` / `description`。
4. **可访问性与原生属性**：按钮 `aria-label`、`title`、输入框 `placeholder`、对话框 `ariaLabel` 等全部纳入翻译。

---

## 4. 「通用」Tab UI 设计

在 `SettingsGeneralTab.tsx` 中，沿用与「主题」「字体大小」一致的区块分割线和分段按钮（segmented control）样式，顺序为：**主题 → 字体大小 → 语言**。

- 标题：`语言` / `Language`
- 分段按钮三项：
  - `auto`：`跟随系统` / `System`
  - `zh-CN`：`简体中文`（双语下均保持原生写法）
  - `en`：`English`（双语下均保持原生写法）
- 说明文案：
  - 中文：`跟随系统时根据操作系统语言自动在简体中文与英文之间切换。`
  - 英文：`When set to System, switches automatically between Simplified Chinese and English based on your OS language.`
- 当宿主未传 `language` / `onLanguageChange` 时（仅可能出现在老测试桩里），按 `fontScale` 同样的约定省略该节，保证既有只测主题的单测不崩。

---

## 5. 全 UI 改造分组清单

按依赖顺序分批迁移，每批独立验证：

1. **后端 + i18n 基础设施 + 通用 Tab**
   - `yi-agent-app-server`：`settings_store.rs`、`protocol.rs`、`rpc/ui.rs` 及对应单测。
   - `desktop/src/lib/language.ts`、`desktop/src/lib/i18n/{zh-CN,en,index}.ts`、`useSettingsState.ts`、`App.tsx` 接线、`SettingsGeneralTab.tsx`、`SettingsDialog.tsx`。
2. **纯函数与工具模块（`desktop/src/lib/`）**
   - `fontScale.ts`、`relativeTime.ts`、`errorMessage.ts`、`connectionError.ts`、`connectionStatus.ts`、`slash.ts`、`threadTags.ts`、`kanbanColumns.ts`、`kanbanGuide.ts`、`toolSummary.ts`、`delegationStatus.ts`、`repairCopy.ts`、`onboarding.ts`、`island/time.ts`、`island/report.ts`、`island/appearance.ts`。
3. **设置页其余全部 Tab（9 个 Tab + 远端设置）**
   - `SettingsFeaturesTab`、`SettingsRuntimeTab`、`RuntimeFieldRow`、`RuntimeFieldControl`、`SettingsRemoteTab`、`RemoteSettings`、`SettingsModelsTab`、`SettingsModelList`、`SettingsModelForm`、`SettingsSkillsTab`、`SettingsMcpTab`、`SettingsWebSearchTab`、`SettingsTagsTab`、`SettingsFlagsTab`、`SettingsProjectPicker`。
4. **主界面外壳、侧边栏、对话与输入区**
   - `App.tsx`（剩余内联文案）、`TitleBar`、`ThreadSidebar`、`ThreadDetailPanel`、`EnvironmentSwitcher`、`ChatView`、`MessageInput`、`SlashPopup`、`ModelPicker`、`ModeChip`、`StatusBar`、`SearchBar`、`SideBackBar`、`SessionErrorBanner`、`CacheNotice`、`DelegationWarningNotice`、`AttachmentChips`、`TranscriptPlaceholder`、`ui/{AppCrashedScreen,ErrorBoundary,Modal,Popover}`。
5. **卡片、工具调用、审批、子代理、进程与 Diff**
   - `ToolCallCard`、`ReasoningBlock`、`ApprovalBanner`、`ApprovalDialog`、`ConfigCard`、`ContextCard`、`UsageCard`、`UsagePanel`、`CompactCard`、`HelpCard`、`SubagentRail`、`SubagentTrace`、`TraceTimeline`、`TraceEvent`、`TraceComposer`、`ProcessRail`、`ProcessDetail`、`ProcessStatusIcon`、`GitDiffView`、`LeadAvatarPicker`。
6. **看板、配对、首启向导与灵动岛浮窗**
   - `ProjectKanban`、`MobileKanbanView`、`KanbanHeader`、`KanbanCardItem`、`KanbanCardDrawer`、`KanbanSystemBanners`、`KanbanGuideModal`、`OnboardingWizard`、`PairingScreen`、`QrScanner`、`RemoteDirPicker`、`island.tsx`、`DynamicIsland`、`CompactIsland`、`AwaitingRow`、`FinishedList`、`FinishedRow`、`IslandRow`、`RunningMarquee`。

---

## 6. 测试与验收

1. **后端单测**：`settings_store` 的 `language` 读写/容错/保留无关键测试；`ui/settings/read` 与 `ui/settings/write` 校验与通知广播测试。
2. **前端核心单测**：
   - `language.test.ts`：`parseLanguage`、`resolveLanguage`（含 `zh-CN`/`zh-TW`/`en-US`/`ja-JP`/空列表）、`readCachedLanguage`、`applyLanguage`。
   - `i18n.test.ts`：双语字典 key 完全一致、无空值、占位符变量名在中英文两边完全匹配、`t()` 插值与 `I18nProvider` 切换生效。
3. **硬编码中文静态守卫测试（`i18nCoverage.test.ts`）**：
   - 扫描 `desktop/src/components/`、`desktop/src/ui/`、`desktop/src/App.tsx`、`desktop/src/RemoteSettings.tsx`、`desktop/src/island.tsx` 去掉注释后的源码，断言不包含未国际化的中文字符串（白名单仅允许原生语言名 `简体中文`）。
4. **UI 集成测试**：
   - `SettingsGeneralTab.test.tsx`、`SettingsDialog.test.tsx`、`App.test.tsx` 覆盖语言分段按钮渲染、`ui/settings/write` 写入、切换英文后界面文案实时切换、以及 `island/appearance.test.ts` 覆盖浮窗语言同步。
5. **端到端门禁**：
   - `cd desktop && npm run build && npm test` 全绿。
   - `cd yi-agent-rs && cargo fmt --all && just ci` 全绿。
