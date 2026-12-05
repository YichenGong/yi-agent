# 手机端顶部安全区配色对齐正文与菜单按钮去衬底设计

## 1. 背景与问题

当前手机端（`[data-mobile="true"]`，由 `desktop/src/lib/useIsMobile.ts` 设在 `<html>` 上）存在两处视觉不协调：

1. **顶部安全区与正文色差**：手机端隐藏了 `.app-titlebar`（`desktop/src/index.css:310`），顶部刘海/状态栏安全区由 `[data-mobile="true"] body` 的 `padding-top: env(safe-area-inset-top, 0px)` 与 `background: var(--panel)` 铺色（`desktop/src/index.css:258-271`）。而正文容器 `.app-shell` 使用 `bg-surface`（`desktop/src/App.tsx:5368`）。深色主题下顶部是 `#171717`、正文是 `#0a0a0a`，浅色主题下顶部是 `#f5f5f5`、正文是 `#ffffff`，顶部与正文之间出现一条明显的色带断层。
2. **菜单按钮带衬底色块**：主列左上角的抽屉开关按钮（`aria-label="会话列表"`，`desktop/src/App.tsx:5482`）带有 `bg-panel/80`，在正文背景上形成一个圆角矩形衬底色块，视觉上显得突兀。

## 2. 目标与约束

### 目标

1. 手机端顶部安全区背景色与正文容器 `.app-shell` 保持一致（`var(--surface)`），深色、浅色主题均自动跟随。
2. 手机端底部安全区（Home Indicator 区域）继续保持 `var(--panel)`，与底部的 `MessageInput` / `StatusBar` 接成一片，不引入新的色差底边。
3. 手机端左上角抽屉开关按钮去掉背景衬底色块（移除 `bg-panel/80`），保留透明底、44px 触控尺寸（`size-11`）、定位、图标色与 hover 变色。

### 全局约束

- 所有 CSS 改动必须严格限定在 `[data-mobile="true"]` 选择器下，桌面端布局与配色逐字节不变。
- 不改动 `body` / `#root` / `.app-shell` 的高度与安全区 `padding` 盒模型几何，不影响抽屉（`.app-sidebar`）、设置全屏页、扫码/配对页等 `position: fixed` 浮层。
- 不修改 `desktop/index.html`（该文件为桌面端与手机端共享）。
- 不引入新依赖、不新增 CSS token。

## 3. 设计方案

### 3.1 顶部安全区对齐正文、底部保持面板色

在 `desktop/src/index.css` 的 `[data-mobile="true"] body` 规则中，将单一背景色改为上下各半的硬切渐变：

```css
[data-mobile="true"] body {
  height: 100vh;
  height: 100dvh;
  padding-top: env(safe-area-inset-top, 0px);
  padding-bottom: env(safe-area-inset-bottom, 0px);
  overflow: hidden;
  background: linear-gradient(to bottom, var(--surface) 50%, var(--panel) 50%);
}
```

原理：
- `body` 的 `background` 覆盖整个 border-box（包含上下安全区 padding）。
- 上半部分（`0%` 至 `50%`，涵盖整个顶部 `safe-area-inset-top` 区域）为 `var(--surface)`，与 `.app-shell` 的 `bg-surface` 无缝衔接。
- 下半部分（`50%` 至 `100%`，涵盖整个底部 `safe-area-inset-bottom` 区域）为 `var(--panel)`，与底部的 `MessageInput` / `StatusBar` 无缝衔接。
- `50%` 处的颜色分界线完全位于 `#root` / `.app-shell` 内容区背后，被全不透明的界面遮挡，用户不可见。
- 深浅主题切换时 `var(--surface)` 与 `var(--panel)` 自动更新，无需额外的主题分支或 JS 逻辑。

### 3.2 菜单按钮去掉衬底色块

在 `desktop/src/App.tsx` 左上角抽屉开关按钮（`aria-label="会话列表"`）上移除 `bg-panel/80`：

- 修改前：`className="absolute left-1 top-1 z-10 flex size-11 items-center justify-center rounded-md bg-panel/80 text-fg-muted hover:text-fg"`
- 修改后：`className="absolute left-1 top-1 z-10 flex size-11 items-center justify-center rounded-md text-fg-muted hover:text-fg"`

按钮原有的定位（`absolute left-1 top-1 z-10`）、Apple HIG 44px 触控区域（`size-11`）、图标对齐与颜色交互（`text-fg-muted hover:text-fg`）、以及 `.app-main` 的 `padding-top: 48px` 让位均保持不变。

## 4. 测试与验证策略

1. **`desktop/src/mobileLayout.test.ts`**：
   - 更新原有 `tints the safe-area bands so they read as panel, not as a void` 用例，断言 `[data-mobile="true"] body` 使用 `linear-gradient(to bottom, var(--surface) 50%, var(--panel) 50%)`（上半对齐正文 `--surface`，下半对齐底栏 `--panel`）。
2. **`desktop/src/App.test.tsx`**：
   - 在 `floats the toggle over the chat column instead of a fixed rail` 用例中补充断言：按钮的 `className` 不包含任何 `bg-` 背景填充类（防止衬底色块回归）。
3. **验证命令**：
   - `cd desktop && npx vitest run src/mobileLayout.test.ts src/App.test.tsx`
   - `cd desktop && npm run build`
   - 合并前按仓库规范在 `yi-agent-rs/` 下跑 `just ci`（若仅改前端文件也需确认前端构建与全量检查无回归）。
