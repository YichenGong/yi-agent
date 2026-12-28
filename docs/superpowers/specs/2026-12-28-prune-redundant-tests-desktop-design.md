# Desktop 前端低价值与冗余测试清理设计

- 日期：2026-12-28
- 范围：`desktop/src/`（顶层样式测试、`ui/`、`contexts/`、`components/`、`hooks/`、`lib/`）与 `desktop/scripts/`
- 目标：在零行为回归、不削弱核心防线的前提下，清理约 310–440 个不必要、脆弱或高度冗余的前端测试用例，统一视觉/静态门禁的归属层次，并将批量复制的模板用例收口为表驱动（`it.each`）。

---

## 1. 背景与问题

Desktop 前端现有 263 个测试文件、约 4,470 个测试用例。整体交互与状态机测试质量较高，但存在 4 类持续产生误报或维护噪声的低价值用例：

1. **源码正则 / CSS 字符串匹配型（约 55 个）**：
   - `desktop/src/mobileLayout.test.ts`（23 个）、`checkboxCss.test.ts`（2）、`fontScaleCss.test.ts`（4）、`rollingDigitsCss.test.ts`（4）、`sidebarSearchCss.test.ts`（2）、`windowsCss.test.ts`（4）以及 `lib/platform.test.ts:121-149`（2）直接 `readFileSync` 读取 CSS/TSX 源码做正则匹配，任何样式重构都会误报，且与组件行为测试或 `ui-screenshot` 职责重叠。
   - `desktop/src/iosDisplayName.test.ts`（6 个）与 `desktop/scripts/test_ios_version_sync.sh` 职责重复；`desktop/src/webFavicon.test.ts`（2 个）校验打包产物而非组件逻辑；`desktop/scripts/test_scripts_target_dir.sh` 中 4 条静态 `grep` 检查脚本实现写法。
   - `desktop/src/lib/themeTokens.test.ts`、`desktop/src/lib/i18n/i18nCoverage.test.ts`、`desktop/src/lib/antiFlash.test.ts:43-45`（`is present as an inline <head> script`）及 `i18n.test.tsx:136-148`（禁止英文文案含 `board`）属于静态 lint / 文案审查，放在 Vitest 单测层误报高且定位不清。
2. **常量自证、测框架/类型与 Mock 回声（约 40 个）**：
   - `desktop/src/lib/` 下 14 个文件共 16 条纯常量字面量断言（`appUpdater`、`reconnect`、`shortcuts`、`preview`、`spinPhase`、`syncWatchdog`、`modelPicker`、`threadTags`、`kanbanColumns`、`transcriptEviction`、`island/model`、`island/marquee`、`connectionLifecycle`、`contentMetaIndex`）。
   - `desktop/src/lib/protocol.test.ts:6-26`（2 条对象字面量类型自检，已由 `tsc --noEmit` 覆盖）。
   - `desktop/src/lib/models.test.ts:29-36`（Mock 返回 payload 后断言等于自身）。
   - `desktop/src/contexts/WorkspaceActionsContext.test.tsx`、`AppServicesContext.test.tsx` 及 `SettingsDialog.test.tsx:1047`、`ThreadSidebar.test.tsx:3533` 跨 3 文件重复测 React Context 引用稳定。
3. **模板化重复与未表驱动化（约 190–250 个可压缩）**：
   - `desktop/src/hooks/useHandshakeRecovery.test.ts:516-684`：5 个布尔开关各自复制同一套 4 连测试模板（约 20 条可压缩为 4 条 `it.each`），以及 4 条历史 `flags/list` 负向迁移断言可合并为 1 条。
   - `desktop/src/lib/formatDuration.test.ts`（zh/en 逐条镜像）、`kanbanColumns.test.ts`（映射表与本地化字面量）、`island/appearance.test.ts`（多入口重复断言强制 dark）、`island/report.test.ts`（逐字段对称比较）、`runningSessions.test.ts`、`preview.test.ts` 与 `inferenceTelemetry.test.ts` 重复偏好 helper。
   - `desktop/src/components/SettingsGeneralTab.test.tsx`、`SettingsFeaturesTab.test.tsx`、`DynamicIsland.test.tsx`、`ToolCallCard.test.tsx`、`ConfigCard.test.tsx`、`ApprovalDialog.test.tsx`、`ProcessStatusIcon.test.tsx` 中的单断言微变体与纯 `className` 断言。
   - `desktop/scripts/generate-updater-manifest.test.ts` 与 `desktop/scripts/test-generate-updater-manifest.mjs` 双份重复测试同一模块，且 `test-package-npm-app-windows.mjs` 再次重复测 `assertUpdaterPubkeyConfigured`；`desktop/scripts/plugins/probe-report.test.mjs:126-138` 重复断言同一列表。
4. **过度耦合 Tailwind `className` 细节（约 60 条断言）**：
   - `ThreadSidebar.test.tsx:286-331` 用 `FONT_PX` 把 Tailwind 类名换算为像素比较；`MessageInput.test.tsx`、`ModelPicker.test.tsx`、`ChatView.test.tsx`、`ApprovalDialog.test.tsx`、`ProcessStatusIcon.test.tsx` 中大量纯视觉 Tailwind 类名断言。

---

## 2. 清理策略与边界

### 2.1 删除清单（零行为覆盖损失）
- **整文件删除**：
  - `desktop/src/mobileLayout.test.ts`
  - `desktop/src/checkboxCss.test.ts`（行为已由 `Checkbox.test.tsx` 覆盖）
  - `desktop/src/fontScaleCss.test.ts`
  - `desktop/src/rollingDigitsCss.test.ts`（行为已由 `RollingNumber.test.tsx` 覆盖）
  - `desktop/src/sidebarSearchCss.test.ts`
  - `desktop/src/windowsCss.test.ts`
  - `desktop/src/iosDisplayName.test.ts`（已有 `desktop/scripts/test_ios_version_sync.sh` 守护）
  - `desktop/src/webFavicon.test.ts`
  - `desktop/scripts/test-generate-updater-manifest.mjs`（保留 `generate-updater-manifest.test.ts` 作为唯一 Vitest 入口，合并其中独有的边界用例）
- **单条用例删除**：
  - `lib/platform.test.ts:121-149`（2 条读 `index.css` 正则）
  - `lib/antiFlash.test.ts:43-45`（`is present as an inline <head> script`）
  - `lib/i18n/i18n.test.tsx:136-148`（英文文案禁止含 `board`）
  - `lib/` 14 个文件中的 16 条纯常量字面量断言与 `protocol.test.ts` 的 2 条纯类型构造测试、`models.test.ts:29-36` Mock 回声、`island/marquee.test.ts:75-79` 字面量数组长度断言
  - `SettingsDialog.test.tsx:1047`、`ThreadSidebar.test.tsx:3533` 重复的 Context 引用稳定用例
  - `useSubagentTrace.test.tsx:329` 与 `subagentTraceActions.test.ts:626` 同名重复的状态机转换用例
  - `scripts/plugins/probe-report.test.mjs:126-138` 重复列表检查、`scripts/test_scripts_target_dir.sh` 中 4 条静态 grep 实现检查、`scripts/test_ios_version_sync.sh` 中与版本号无关的注释保留断言

### 2.2 合并与表驱动化（保留 100% 分支覆盖）
- `useHandshakeRecovery.test.ts`：5 个布尔开关的 4 类断言改写为 `it.each`，4 条历史 `flags/list` 负向断言合并为 1 条。
- `formatDuration.test.ts`、`kanbanColumns.test.ts`、`island/appearance.test.ts`、`island/report.test.ts`、`runningSessions.test.ts`：逐项对称/镜像用例改为 `it.each` 表驱动；`preview.test.ts` 与 `inferenceTelemetry.test.ts` 偏好解析去重。
- `SettingsGeneralTab.test.tsx`、`SettingsFeaturesTab.test.tsx`、`DynamicIsland.test.tsx`、`ToolCallCard.test.tsx`、`ConfigCard.test.tsx`：同组按钮/渲染微变体合并为参数化用例。
- `ApprovalDialog.test.tsx`、`ProcessStatusIcon.test.tsx`、`ThreadSidebar.test.tsx`、`MessageInput.test.tsx`、`ModelPicker.test.tsx`、`ChatView.test.tsx`：删去纯颜色/字号换算/断点样式类断言，保留或改写为 `role`/`aria-*`/`data-*` 语义与交互行为断言。
- `themeTokens.test.ts`：删除全目录扫描源码的 `uses no literal Tailwind neutral scale` 正则 lint，仅保留 `index.css` 语义 token 定义一致性校验；`i18nCoverage.test.ts` 删除全量 raw 源码扫描（字典对齐由 `i18n.test.tsx` 守护）。

### 2.3 红线（严禁触碰）
- `desktop/src/themeContrast.test.ts`（真实计算 WCAG 对比度）
- `desktop/src/components/MarkdownText.test.tsx:103-206`（注入真实 CSS 级联算对比度）
- `desktop/src/lib/antiFlash.test.ts` 的脚本等价性矩阵与 realm 执行测试
- `desktop/src/lib/i18n/i18n.test.tsx:17-135`（中英 key/占位符对齐、跨模块冲突、locale 同步）
- `desktop/src/lib/routes.test.ts`、`desktop/src/lib/slots.test.ts`（跨端 wire 与事件契约，仅删 `LOCAL_SLOT` 自比 1 行）
- `App.test.tsx`、`ChatView.test.tsx`、`MessageInput.test.tsx`、`ThreadSidebar.test.tsx`、`useHandshakeRecovery.test.ts`、`useTranscriptScroll.test.tsx`、`session.test.ts`、`subagentTraceActions.test.ts` 的真实交互、滚动、握手与状态机测试。

---

## 3. 验收标准

1. `cd desktop && npx tsc --noEmit` 零错误。
2. `cd desktop && npm test`（Vitest 全量）全绿，用例总数较基线净减少 300+ 条，0 失败、0 新增 skipped。
3. 保留的脚本测试（`desktop/scripts/test_ios_version_sync.sh`、`test_scripts_target_dir.sh`、`test_clear_stale_sidecar_dest.sh`、`test_tauri_rust_clears_sidecar_dest.sh`、`plugins/probe-report.test.mjs`、`test-package-npm-app-windows.mjs`）全部通过。
4. 不修改任何生产业务逻辑代码（仅允许删除/精简/重构测试文件）。
