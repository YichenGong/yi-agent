# 对话时间线浮窗视觉精简设计（Turn Milestone Popover Cleanup）

日期：2026-12-31
状态：已确认

## 1. 背景与问题

桌面端对话区左侧的对话时间线组件（`desktop/src/components/TurnMilestoneRail.tsx`）在鼠标悬停或键盘聚焦刻度轨道时，会在轨道右侧展开一个最大高度 360px 的时间线浮窗（`[data-turn-milestone-popover]`）。当前浮窗存在两处视觉冗余：

1. **浮窗内右侧原生滚动条累赘**：当对话轮次较多、列表容器 `[data-turn-milestone-list]` 超出 360px 产生纵向溢出时，浏览器会在浮窗右侧绘制一条原生滚动条；而浮窗紧贴左侧已有的竖向刻度轨道，右侧再出现一条滚动条既显杂乱又挤压行内文字空间。
2. **浮窗标题栏右上角的「最新」跳转按钮冗余**：标题栏右侧当前放了一颗带边框的按钮（文案「最新」/「Latest」，`border border-line bg-raised/70`），点击跳转到最后一轮；但在时间线列表底部及右侧本身即可直接定位到最新轮次，右上角这颗带边框的「最新」按钮显得突兀且占用了标题栏视觉焦点。

## 2. 目标与非目标

### 目标

- 隐藏时间线浮窗内列表 `[data-turn-milestone-list]` 的原生纵向滚动条（同时覆盖标准 `scrollbar-width: none` 与 WebKit `::-webkit-scrollbar { display: none; }`），**完整保留**滚轮、触控板以及鼠标在左侧刻度上移动时的自动滚动定位能力。
- 整颗移除浮窗标题栏右上角的「最新」跳转按钮（包括文字「最新」/「Latest」与包裹它的边框、背景），标题栏仅保留左侧标题 `对话时间线 · 共 {count} 轮`（英文 `Timeline · {count} turns`）与底部分隔线。
- 同步清理仅被该按钮使用的死 i18n 键（`chat.milestones.jumpLatest`、`chat.milestones.jumpLatestAria`）以及组件中未再使用的局部常量 `latest`。
- 同步更新 Vitest 单测与截图验收，确保无回归。

### 非目标

- **不移除**列表最后一项行内的「最新」/「Latest」小徽标（`chat.milestones.latestBadge`，位于行尾、无边框、仅用于标识最后一轮）。
- **不改动**左侧收起态的竖向刻度轨道（`[data-turn-milestone-track]` / `[data-turn-milestone-ticks]`）、波浪放大动效、抽样策略与点击跳转逻辑。
- **不改动**浮窗的展开/收起时序（140ms 离开缓冲、Escape 关闭、焦点离开关闭、切会话自动收起）与列表自动滚入视野（`useLayoutEffect`）逻辑。
- **不改动**浮窗标题栏底部分隔线（`border-b border-line`）及 `hasOlder` 提示文案。

## 3. 详细设计

### 3.1 隐藏浮窗列表原生滚动条

1. 在 `desktop/src/components/TurnMilestoneRail.tsx` 的 `[data-turn-milestone-list]` 容器上保留 `overflow-y-auto`，并补充 `[scrollbar-width:none]`：

   ```tsx
   <div
     ref={listRef}
     data-turn-milestone-list=""
     className="relative flex max-h-[360px] min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto [scrollbar-width:none]"
   >
   ```

2. 在 `desktop/src/index.css` 中补充针对 `[data-turn-milestone-list]` 的跨引擎规则，确保 macOS WKWebView（含 Safari < 18.2）、Chromium 与 Windows WebView2 均不绘制原生滚动条：

   ```css
   /* 对话时间线浮窗列表隐藏原生滚动条，保留滚轮/触控板与左侧刻度联动滚动能力。 */
   [data-turn-milestone-list] {
     scrollbar-width: none;
   }
   [data-turn-milestone-list]::-webkit-scrollbar {
     display: none;
   }
   ```

   - 滚动能力仍由 `overflow-y-auto` 与 `max-h-[360px]` 驱动，`list.scrollTop` 写入（`useLayoutEffect`）和用户滚轮/触控板滑动不受影响。

### 3.2 移除浮窗标题栏右上角「最新」按钮

1. 在 `desktop/src/components/TurnMilestoneRail.tsx` 中：
   - 删除渲染区第 439 行仅服务于该按钮的 `const latest = milestones[milestones.length - 1];`（`useLayoutEffect` 内部自带独立的局部变量 `latest`，不受影响）。
   - 将浮窗标题栏简化为仅保留标题文本与底部分隔线：

     ```tsx
     <div className="mb-1.5 flex items-center border-b border-line pb-1.5">
       <span className="truncate text-xs font-medium text-fg-muted">
         {t("chat.milestones.header", { count: milestones.length })}
       </span>
     </div>
     ```

   - 保留列表最后一项行内的 `m.isLatest` 徽标（`chat.milestones.latestBadge`），逻辑与样式均不变。

### 3.3 清理死 i18n 键

从以下两份文案表中删除不再被引用的 `chat.milestones.jumpLatest` 与 `chat.milestones.jumpLatestAria`（保留 `chat.milestones.latestBadge` 及其余 `chat.milestones.*` 键）：

- `desktop/src/lib/i18n/messages/zh/shell.ts`
- `desktop/src/lib/i18n/messages/en/shell.ts`

### 3.4 受影响的文件

- `desktop/src/components/TurnMilestoneRail.tsx`：移除右上角「最新」按钮及冗余 `latest` 常量；列表容器增加 `[scrollbar-width:none]`。
- `desktop/src/index.css`：为 `[data-turn-milestone-list]` 添加 `scrollbar-width: none` 与 `::-webkit-scrollbar { display: none; }` 规则。
- `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `desktop/src/lib/i18n/messages/en/shell.ts`：移除 `chat.milestones.jumpLatest` 与 `chat.milestones.jumpLatestAria`。
- `desktop/src/components/TurnMilestoneRail.test.tsx`：更新用例——移除对右上角「跳转到上一次交互」按钮的点击/存在性断言，补充断言「浮窗不再渲染右上角最新按钮」与「列表容器同时具备 `overflow-y-auto` 与 `[scrollbar-width:none]`」。
- `docs/project-management/desktop.md` 与 `docs/project-management/README.md`：实施完成时同步登记并更新计数。

## 4. 风险与边界

- **跨引擎滚动条兼容**：部分 macOS 版本的 WKWebView 仅认 `::-webkit-scrollbar`，而 Firefox / 新版 Chromium 认 `scrollbar-width: none`；两者同时声明可覆盖所有桌面端宿主（macOS Tauri WKWebView、Windows WebView2、浏览器 Web UI）。
- **无障碍与键盘导航**：浮窗内每一轮本身仍是可聚焦的 `<button>`，且列表最后一项可通过列表滚动或左侧轨道最后一个刻度直达，移除右上角按钮不会破坏键盘可达性。
- **i18n 完整性门禁**：`desktop/src/lib/i18n` 单测会校验中英文键集合完全一致；同步从 `zh/shell.ts` 和 `en/shell.ts` 删除同一对键，不会破坏对齐断言。
- **视觉验收局限**：headless Chrome 截图用于核验浮窗右上角按钮已移除、列表右侧无滚动条且行内「最新」徽标保留，不能替代原生 WKWebView 最终观感验收。

## 5. 验收

- 单测：`cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx src/lib/i18n` 全绿。
- 类型与构建：`cd desktop && npx tsc --noEmit && npm run build` 通过。
- 截图（使用既有 `turn-milestone-rail` fixture，浅色 / 深色各一次，视口宽 1200 以留足左侧空白展示轨道与浮窗）：

  ```bash
  cd desktop
  npm run shot -- --page turn-milestone-rail --viewport 1200x760 --probe "window.railProbe.open()" --theme light
  npm run shot -- --page turn-milestone-rail --viewport 1200x760 --probe "window.railProbe.open()" --theme dark
  ```

  确认：
  1. 浮窗标题栏仅显示「对话时间线 · 共 N 轮」，右上角不再出现「最新」文字及边框按钮；
  2. 浮窗列表右侧无原生滚动条，且列表内容未截断异常；
  3. 列表最后一项行内的「最新」小徽标保持原样。
