# Desktop 前端低价值与冗余测试清理 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 按设计清理 Desktop 前端约 310–440 个不必要、脆弱或高度冗余的测试用例，在不削弱行为覆盖与契约防线的前提下显著降低测试误报率与维护成本。

**Architecture:** 分 4 个独立任务推进：先删除纯源码/CSS 正则静态文件，再清理 `lib/` 与 `scripts/` 的常量自证/重复脚本，再将 `hooks/` 与 `lib/` 的模板复制用例收口为 `it.each` 表驱动，最后清理组件层的冗余微变体与纯 `className` 耦合断言。每个任务独立跑对应测试并提交。

**Tech Stack:** TypeScript, React, Vitest, Node `node:test`, Bash scripts (`desktop/`).

## Global Constraints

- 严禁修改任何生产代码（仅改动 `*.test.*`、`*.spec.*` 及 `desktop/scripts/test*`）。
- 严禁触碰红线测试：`themeContrast.test.ts`、`MarkdownText.test.tsx:103-206`、`antiFlash.test.ts` 等价性矩阵、`i18n.test.tsx:17-135`、`routes.test.ts`、`slots.test.ts` 契约校验、所有真实交互/握手/滚动/状态机测试。
- 每个 Task 完成后必须在 `desktop/` 下运行受影响测试集验证全绿后再提交；最终任务跑 `npx tsc --noEmit` 与全量 `npm test`。

**Spec:** `docs/superpowers/specs/2026-12-28-prune-redundant-tests-desktop-design.md`

---

### Task 1: 删除顶层 CSS/TSX 源码正则测试与非单测层次文件

**Files:**
- Delete: `desktop/src/mobileLayout.test.ts`
- Delete: `desktop/src/checkboxCss.test.ts`
- Delete: `desktop/src/fontScaleCss.test.ts`
- Delete: `desktop/src/rollingDigitsCss.test.ts`
- Delete: `desktop/src/sidebarSearchCss.test.ts`
- Delete: `desktop/src/windowsCss.test.ts`
- Delete: `desktop/src/iosDisplayName.test.ts`
- Delete: `desktop/src/webFavicon.test.ts`
- Delete: `desktop/src/lib/i18n/i18nCoverage.test.ts`
- Modify: `desktop/src/lib/themeTokens.test.ts`
- Modify: `desktop/src/lib/platform.test.ts`
- Modify: `desktop/src/lib/antiFlash.test.ts`
- Modify: `desktop/src/lib/i18n/i18n.test.tsx`

- [ ] **Step 1: 删除 9 个源码正则/产物校验测试文件**

```bash
git rm desktop/src/mobileLayout.test.ts \
  desktop/src/checkboxCss.test.ts \
  desktop/src/fontScaleCss.test.ts \
  desktop/src/rollingDigitsCss.test.ts \
  desktop/src/sidebarSearchCss.test.ts \
  desktop/src/windowsCss.test.ts \
  desktop/src/iosDisplayName.test.ts \
  desktop/src/webFavicon.test.ts \
  desktop/src/lib/i18n/i18nCoverage.test.ts
```

- [ ] **Step 2: 精简 4 个保留文件中的静态源码正则单条用例**

1. `desktop/src/lib/themeTokens.test.ts`：删除扫描全目录源码的 `uses no literal Tailwind neutral scale...` 用例及不再需要的 `readdirSync`/遍历辅助，保留 `index.css` 语义 token 定义检查。
2. `desktop/src/lib/platform.test.ts`：删除读取 `index.css` 的 `hides the self-drawn titlebar via CSS on Windows` 与 `drops the macOS traffic-light padding...` 两条用例及未用 `readFileSync` 导入。
3. `desktop/src/lib/antiFlash.test.ts`：删除 `is present as an inline <head> script` 单条源码存在性断言，保留所有脚本等价性与 jsdom realm 执行用例。
4. `desktop/src/lib/i18n/i18n.test.tsx`：删除 `translates kanban UI copy in English as Kanban rather than Board`（约 L136-148），保留全部词典 key/占位符对齐与 locale 同步用例。

- [ ] **Step 3: 检查是否有脚本或配置硬引用已删文件名并运行验证**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run src/lib/themeTokens.test.ts src/lib/platform.test.ts src/lib/antiFlash.test.ts src/lib/i18n/i18n.test.tsx src/themeContrast.test.ts
```
Expected: 0 TypeScript errors，全部 PASS。

- [ ] **Step 4: Commit**

```bash
git add -A desktop/src/
git commit -m "test(desktop): remove fragile CSS and source-regex static tests"
```

---

### Task 2: 清理 `lib/` 常量自证、Mock 回声与 `scripts/` 重复测试

**Files:**
- Delete: `desktop/scripts/test-generate-updater-manifest.mjs`
- Modify: `desktop/scripts/generate-updater-manifest.test.ts`
- Modify: `desktop/scripts/test-package-npm-app-windows.mjs`
- Modify: `desktop/scripts/plugins/probe-report.test.mjs`
- Modify: `desktop/scripts/test_scripts_target_dir.sh`
- Modify: `desktop/scripts/test_ios_version_sync.sh`
- Modify: `desktop/src/lib/appUpdater.test.ts`
- Modify: `desktop/src/lib/reconnect.test.ts`
- Modify: `desktop/src/lib/shortcuts.test.ts`
- Modify: `desktop/src/lib/preview.test.ts`
- Modify: `desktop/src/lib/spinPhase.test.ts`
- Modify: `desktop/src/lib/syncWatchdog.test.ts`
- Modify: `desktop/src/lib/modelPicker.test.ts`
- Modify: `desktop/src/lib/threadTags.test.ts`
- Modify: `desktop/src/lib/transcriptEviction.test.ts`
- Modify: `desktop/src/lib/island/model.test.ts`
- Modify: `desktop/src/lib/island/marquee.test.ts`
- Modify: `desktop/src/lib/contentMetaIndex.test.ts`
- Modify: `desktop/src/lib/protocol.test.ts`
- Modify: `desktop/src/lib/models.test.ts`
- Modify: `desktop/src/lib/slots.test.ts`
- Modify: `desktop/src/hooks/connectionLifecycle.test.ts`

- [ ] **Step 1: 删除 `lib/` 中 16 条纯常量字面量断言、2 条类型编译自检与 1 条 Mock 回声**

逐文件移除下列单条用例（保留其余全部行为用例）：
- `appUpdater.test.ts`: `exports expected timing constants`
- `reconnect.test.ts`: `exposes the base/max constants the App schedules with`
- `shortcuts.test.ts`: `exports the shared menu event channel`
- `preview.test.ts`: `exports the preferences.json key name`
- `spinPhase.test.ts`: `describes exactly one full clockwise turn...`
- `syncWatchdog.test.ts`: `defaults to a 15s idle threshold`
- `modelPicker.test.ts`: `lists the seven tiers in order`
- `threadTags.test.ts`: `has exactly six ids in the fixed menu order`
- `transcriptEviction.test.ts`: `declares a budget of six resident transcripts`
- `island/model.test.ts`: `is the fixed island width agreed in the spec`
- `island/marquee.test.ts`: `MarqueePhase only allows idle and moving`
- `contentMetaIndex.test.ts`: `selects distinct keys...`
- `connectionLifecycle.test.ts`: `uses a 3500ms foreground probe timeout`
- `protocol.test.ts`: `shapes compile` 与 `thread summary carries optional permission_mode`（若文件清空则整文件删除）
- `models.test.ts`: `returns the catalog payload as-is`
- `slots.test.ts`: 仅删除 `LOCAL_SLOT` 字面量自比行，保留全部 JSON 契约校验

- [ ] **Step 2: 合并 `desktop/scripts/` 重复脚本测试并清理脆弱 grep**

1. 对比 `desktop/scripts/test-generate-updater-manifest.mjs` 与 `desktop/scripts/generate-updater-manifest.test.ts`，将 `.mjs` 中未被 `.test.ts` 覆盖的独立断言迁入 `.test.ts`，然后 `git rm desktop/scripts/test-generate-updater-manifest.mjs`；同步检查 `package.json` 或 CI 脚本是否引用该 `.mjs` 文件并更新。
2. `desktop/scripts/test-package-npm-app-windows.mjs`：删除与 `generate-updater-manifest.test.ts` 重复的 `assertUpdaterPubkeyConfigured` 用例。
3. `desktop/scripts/plugins/probe-report.test.mjs`：删除与 `the expected case list covers every spec §4 requirement` 完全重复的 `every load-bearing case is present...`（约 L126-138）。
4. `desktop/scripts/test_scripts_target_dir.sh`：保留核心路径行为断言，删除 4 条 grep 脚本内部实现写法的静态检查。
5. `desktop/scripts/test_ios_version_sync.sh`：删除与版本同步无关的注释/枚举保留断言（如 `3g`/`3h`/`3j`）。

- [ ] **Step 3: 运行受影响的 Vitest 与脚本测试**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run scripts/generate-updater-manifest.test.ts src/lib/appUpdater.test.ts src/lib/reconnect.test.ts src/lib/shortcuts.test.ts src/lib/preview.test.ts src/lib/spinPhase.test.ts src/lib/syncWatchdog.test.ts src/lib/modelPicker.test.ts src/lib/threadTags.test.ts src/lib/transcriptEviction.test.ts src/lib/island/model.test.ts src/lib/island/marquee.test.ts src/lib/contentMetaIndex.test.ts src/lib/models.test.ts src/lib/slots.test.ts src/hooks/connectionLifecycle.test.ts && node --test scripts/plugins/probe-report.test.mjs scripts/test-package-npm-app-windows.mjs && bash scripts/test_scripts_target_dir.sh && bash scripts/test_ios_version_sync.sh
```
Expected: 全部 PASS。

- [ ] **Step 4: Commit**

```bash
git add -A desktop/src/ desktop/scripts/
git commit -m "test(desktop): drop constant self-checks, mock echoes, and duplicate script tests"
```

---

### Task 3: 将 `hooks/` 与 `lib/` 模板化重复用例收口为 `it.each` 表驱动

**Files:**
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`
- Modify: `desktop/src/hooks/useSubagentTrace.test.tsx`
- Modify: `desktop/src/lib/formatDuration.test.ts`
- Modify: `desktop/src/lib/kanbanColumns.test.ts`
- Modify: `desktop/src/lib/island/appearance.test.ts`
- Modify: `desktop/src/lib/island/report.test.ts`
- Modify: `desktop/src/lib/island/time.test.ts`
- Modify: `desktop/src/lib/runningSessions.test.ts`
- Modify: `desktop/src/lib/inferenceTelemetry.test.ts`
- Modify: `desktop/src/lib/preview.test.ts`

- [ ] **Step 1: 收口 `useHandshakeRecovery.test.ts` 开关模板与历史迁移负向断言**

1. 将 5 个布尔开关（`dynamic_island`、`inference_telemetry`、`live_stage`、`ces_demo` 等）各自重复的「只认 true / 用户已拨过 / 从 `ui/settings/read` 采纳」测试改为 `it.each` 参数化用例，保留全部 5 个开关的断言覆盖。
2. 将 4 条「不再从 `flags/list` 读 X」历史负向断言合并为 1 条表驱动用例。
3. `useSubagentTrace.test.tsx`：删除与 `subagentTraceActions.test.ts:626` 同名同义的 `invalidates the confirmation when the task turns terminal`，保留 hook 接线测试。

- [ ] **Step 2: 将 `lib/` 6 个文件的对称/镜像用例改为表驱动**

1. `formatDuration.test.ts`：zh/en 逐条镜像合并为 `it.each` 表格，去重重复的负值/非有限值钳制用例。
2. `kanbanColumns.test.ts`：删除 `默认上限为 10` 常量断言；将 `toCards` 字段映射、9 状态标签与依赖状态组合矩阵改为表驱动；本地化测试改为断言 locale 切换产生变化且非空，不硬编码长文案字面量。保留 `done` 列排序、`parseMergeBlock` 与依赖判定核心业务规则用例。
3. `island/appearance.test.ts`：将重复断言“任何主题输入均强制 dark”的多条用例收口为 1 条 `it.each` + 最小 `reconcile` 行为用例。
4. `island/report.test.ts`：将 `islandModelsEqual` 逐字段 `detects a changed X`（16 条）合并为按字段分组的 `it.each`。
5. `island/time.test.ts` 与 `runningSessions.test.ts`：合并等价分支与组合矩阵表。
6. `preview.test.ts` 与 `inferenceTelemetry.test.ts`：保留各自独特业务测试，精简完全同构的严格布尔解析 3 连模板。

- [ ] **Step 3: 运行受影响测试**

Run:
```bash
cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts src/hooks/useSubagentTrace.test.tsx src/lib/formatDuration.test.ts src/lib/kanbanColumns.test.ts src/lib/island/appearance.test.ts src/lib/island/report.test.ts src/lib/island/time.test.ts src/lib/runningSessions.test.ts src/lib/inferenceTelemetry.test.ts src/lib/preview.test.ts
```
Expected: 全部 PASS。

- [ ] **Step 4: Commit**

```bash
git add -A desktop/src/hooks/ desktop/src/lib/
git commit -m "test(desktop): consolidate repetitive hook and lib tests into table-driven suites"
```

---

### Task 4: 清理组件层冗余微变体、重复 Context 稳定测试与纯 `className` 耦合断言

**Files:**
- Modify: `desktop/src/contexts/WorkspaceActionsContext.test.tsx`
- Modify: `desktop/src/contexts/AppServicesContext.test.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`
- Modify: `desktop/src/components/ThreadSidebar.test.tsx`
- Modify: `desktop/src/components/SettingsGeneralTab.test.tsx`
- Modify: `desktop/src/components/SettingsFeaturesTab.test.tsx`
- Modify: `desktop/src/components/DynamicIsland.test.tsx`
- Modify: `desktop/src/components/ToolCallCard.test.tsx`
- Modify: `desktop/src/components/ConfigCard.test.tsx`
- Modify: `desktop/src/components/ApprovalDialog.test.tsx`
- Modify: `desktop/src/components/ProcessStatusIcon.test.tsx`
- Modify: `desktop/src/components/MessageInput.test.tsx`
- Modify: `desktop/src/components/ModelPicker.test.tsx`
- Modify: `desktop/src/components/ChatView.test.tsx`

- [ ] **Step 1: 清理跨文件重复的 Context 引用稳定用例与框架透传测试**

1. `SettingsDialog.test.tsx` 与 `ThreadSidebar.test.tsx`：删除与 `AppServicesContext.test.tsx` 重复的 `hands consumers the identical value object across parent re-renders`。
2. `WorkspaceActionsContext.test.tsx` 与 `AppServicesContext.test.tsx`：精简重复的“透传同引用”用例，仅各保留 1 条 Provider 缺失抛错 + 1 条引用稳定/可选 capability 契约。

- [ ] **Step 2: 合并组件微变体并移除脆弱的纯 Tailwind `className` 断言**

1. `SettingsGeneralTab.test.tsx`：主题（3→1）、字号（3→1）、语言（2→1）合并为参数化按钮组交互用例。
2. `SettingsFeaturesTab.test.tsx`：同构的 `shows the X toggle as checked` 合并为 `it.each`。
3. `DynamicIsland.test.tsx`、`ToolCallCard.test.tsx`、`ConfigCard.test.tsx`：合并仅换输入验可见文本的微变体（去重 `renders booleans as 是/否` 与 `yolo:false as 否` 重叠）。
4. `ApprovalDialog.test.tsx`（6 条只测 `rounded-*`/`flex-wrap`）、`ProcessStatusIcon.test.tsx`（纯颜色类名）、`ThreadSidebar.test.tsx:286-331`（`FONT_PX` 类名换算像素）与 `MessageInput.test.tsx`/`ModelPicker.test.tsx`/`ChatView.test.tsx` 中纯视觉断点/阴影类名断言：删除纯视觉类名断言，保留或保留语义属性（`role`/`aria-*`/`data-*`）与交互行为测试。

- [ ] **Step 3: 全量验证 Desktop 类型检查与完整测试套件**

Run:
```bash
cd desktop && npx tsc --noEmit && npm test
```
Expected: 0 TypeScript errors，全部测试文件 PASS，总用例数净减少 300+ 条。

- [ ] **Step 4: Commit**

```bash
git add -A desktop/src/
git commit -m "test(desktop): consolidate component variants and drop fragile className assertions"
```
