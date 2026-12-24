# 会话主页面状态栏「已连接」单行防折行设计说明

- 日期：2026-12-24
- 范围：`desktop` 前端窗口级状态栏组件（`desktop/src/components/StatusBar.tsx`）及其单测与浏览器回归校验

## 1. 背景与根因分析

在桌面端会话主页面中，底部窗口级状态栏（`StatusBar`，`.app-statusbar`）偶尔会出现连接状态文本「已连接」折行成两行（「已连」/「接」）的现象，尤其是在看板卡片会话中（例如「看板 · 2026-12-24-footer-divider-alignment-design」）。

### 根因拆解

查看 `desktop/src/components/StatusBar.tsx:207-244` 的 DOM 与样式结构：

```tsx
<div className="app-statusbar relative flex items-center gap-3 border-b border-line bg-panel px-4 py-2 text-xs text-fg-muted">
  <span className={`inline-block h-2 w-2 rounded-full ...`} title={status} />
  <span className="text-fg-muted" title={status}>
    {conversationLabel !== undefined && conversationLabel !== null && connected
      ? conversationLabel
      : connectionStatusLabel(status)}
  </span>
  {remoteEnvironment !== null && (
    <span className="inline-flex shrink-0 items-center gap-1 ...">...</span>
  )}
  {cwd && (
    <span className="truncate font-mono" title={cwd}>
      {shortenPath(cwd)}
    </span>
  )}
  <div className="ml-auto flex items-center gap-3">
    {inferenceBadge && <InferenceBadge {...inferenceBadge} />}
    {shown && <button ...>...</button>}
    {onRepair && <button ...>...</button>}
    {actions}
  </div>
</div>
```

同时查看 `desktop/src/index.css:506-508`：

```css
[data-mobile="true"] .app-statusbar {
  white-space: nowrap;
}
```

这里叠加了三个直接原因：

1. **桌面端缺少防折行约束**：`index.css` 仅在手机端选择器 `[data-mobile="true"] .app-statusbar` 下设置了 `white-space: nowrap`，桌面端 `.app-statusbar` 默认允许内部文本折行。
2. **状态文本、连接点与右侧区域均未禁止 flex 收缩**：
   - 连接状态文案 `<span className="text-fg-muted">` 既没有 `shrink-0` 也没有 `whitespace-nowrap`。在中文排版下，每个汉字间均可断行，因此其 `min-content` 宽度仅为单个汉字（约 `12px`），远小于三字自然宽度（约 `36px`）。
   - 连接状态圆点 `<span className="inline-block h-2 w-2 rounded-full">` 缺少 `shrink-0`，极端挤压时可被压扁。
   - 右侧容器 `<div className="ml-auto flex items-center gap-3">` 缺少 `shrink-0` 与 `whitespace-nowrap`，桌面窄列时内部 token 用量 / 速率徽章 / 重连按钮同样会参与收缩与折行。
3. **长 `cwd` 末段触发 Flexbox 按比例收缩**：
   - `shortenPath` 缩写路径时保留首段与完整末级目录名（`~/<first>/…/<last>`）。看板卡片 worktree 的末级目录名极长，例如：
     `~/Documents/…/2026-12-24-footer-divider-alignment-design-2026-12-24-footer-divider-alignment`（91 个等宽字符，约 `660px` 宽）。
   - 根据 CSS Flexbox 收缩规则，当所有子项的 `flex-basis: auto` 之和超出 `.app-statusbar` 容器宽度时，溢出宽度会按 `flex-shrink × flex-basis` 比例分配给**所有 `flex-shrink > 0` 的子项**。
   - 由于 `cwd`（默认 `flex-shrink: 1`）与「已连接」`<span>`（默认 `flex-shrink: 1`）共同参与收缩，只要总自然宽度超过容器宽度，「已连接」就会被扣掉若干像素；`36px` 一旦被压到 `35px` 以下，三个汉字立刻折成两行。

## 2. 目标

1. **状态文本与连接点永不折行、永不收缩变形**：
   - 连接圆点添加 `shrink-0`，保持恒定 `8px × 8px` 圆形。
   - 连接状态文本 `<span>`（同时承载 `connectionStatusLabel(status)` 与旁支 `conversationLabel`）添加 `shrink-0 whitespace-nowrap`，在任何窗口宽度与任意 `cwd` 长度下恒为单行、不被长路径挤压折行。
2. **挤压唯一落在可截断的 `cwd` 上**：
   - `cwd` 的 `<span>` 显式添加 `min-w-0`（即 `min-w-0 truncate font-mono`），明确其作为状态栏中唯一可被弹性压缩并以省略号截断的槽位。
3. **右侧用量 / 推理速率 / 操作区保持单行不收缩**：
   - 右侧容器 `<div className="ml-auto flex shrink-0 items-center gap-3 whitespace-nowrap">` 禁止收缩与折行，防止桌面端窄列（如同时开启左右侧栏时）右侧 `in / cache / out` 或 `tok/s` 出现折行。
   - `remoteEnvironment` SSH 徽章同步保留 `shrink-0` 并补充 `whitespace-nowrap`（其内部 `label` 与 `host` 已有各自 `max-w-* truncate` 兜底）。
4. **保持既有契约与移动端规则完整**：
   - 不改动 `.app-statusbar` 根元素的高度与边框类（避免与 `footer-divider-alignment` 卡片改动产生冲突，也继续保留 `app-statusbar` 类名契约）。
   - 不删除或改弱 `desktop/src/index.css` 中 `[data-mobile="true"] .app-statusbar { white-space: nowrap; }` 规则，确保 `mobileLayout.test.ts` 与手机端行为零回归。

## 3. 非目标（Out of Scope）

- **不改** `shortenPath` 的路径缩写算法（长目录名应通过 CSS 省略号动态适配当前栏宽，而非硬截断目录名本身）。
- **不改** `StatusBar` 根元素的高度（`py-2` / `h-[var(--app-footer-height)]`）与顶部/底部边框。
- **不改** `UsagePanel` 弹出层定位与展示内容。
- **不改**连接状态文案（`connectionStatusLabel`）及 i18n 词条。

## 4. 关键设计细节

1. **`desktop/src/components/StatusBar.tsx`**：
   - 连接圆点（原第 209 行）：
     `inline-block h-2 w-2 shrink-0 rounded-full ${connected ? "bg-emerald-500" : "bg-red-500"}`
   - 状态文本（原第 217 行）：
     `shrink-0 whitespace-nowrap text-fg-muted`
   - 远端环境徽章（原第 226 行）：
     `inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded border border-line-strong bg-raised px-1.5 py-0.5 font-mono text-fg`
   - `cwd` 路径文本（原第 238 行）：
     `min-w-0 truncate font-mono`
   - 右侧容器（原第 242 行）：
     `ml-auto flex shrink-0 items-center gap-3 whitespace-nowrap`
2. **极窄宽度与多组件同屏考量**：
   - 当 `cwd` 极长（如 90+ 字符看板 worktree 路径）且主列宽度为 `480px`、`600px`、`800px` 时：
     - 连接圆点占 `8px`（不压扁）；
     - 「已连接」占自然单行宽度（`getClientRects().length === 1`）；
     - 右侧用量 + 推理徽章占自然单行宽度；
     - `cwd` 自动收缩并在末尾显示 `…` 截断，完整路径仍可通过 `title={cwd}` 悬停查看。

## 5. 验证标准

1. **单元测试（Vitest）**：
   - `desktop/src/components/StatusBar.test.tsx` 新增回归测试：
     - 使用超长看板 worktree 路径（如 `/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/kanban/2026-12-24-footer-divider-alignment-design-2026-12-24-footer-divider-alignment`）配合用量与推理徽章渲染 `StatusBar`；
     - 断言连接状态文案元素带有 `shrink-0` 与 `whitespace-nowrap`；
     - 断言连接圆点带有 `shrink-0`；
     - 断言 `cwd` 元素带有 `min-w-0` 与 `truncate`；
     - 断言右侧操作区容器带有 `shrink-0` 与 `whitespace-nowrap`。
   - `cd desktop && npm test` 全量通过（包含 `StatusBar.test.tsx` 与 `mobileLayout.test.ts`）。
2. **类型检查与构建**：
   - `cd desktop && npm run build` 通过。
3. **真实浏览器几何验证**：
   - 使用 headless Chrome 在桌面视口下（无 `data-mobile="true"`），以长 worktree 路径 + 用量 + 推理速率徽章渲染 `StatusBar`，在 `480px`、`600px`、`800px` 主列宽度下测量：
     - 「已连接」文本节点的 `Range.getClientRects().length === 1`（严格单行，无折行）；
     - 状态元素 `scrollHeight` 与单行行高一致，连接圆点 `width === 8 && height === 8`；
     - `cwd` 的 `scrollWidth > clientWidth`（长路径被正确截断而非挤坏左侧状态文案）。
