# 侧栏搜索栏底色与边框对齐 New Thread 按钮设计说明

- 日期：2026-12-17
- 范围：`desktop` 前端侧栏会话搜索栏（`ThreadSidebar.tsx`）

## 1. 背景与问题

在侧栏（`ThreadSidebar`）中，`+ New Thread` 按钮与会话搜索输入框（`searchBar`）同处侧栏容器内，但两者的表面色与边框未统一：

- `+ New Thread` 按钮（`desktop/src/components/ThreadSidebar.tsx:2611`）：使用柔和表面色与对应边框 `border border-accent-soft-border bg-accent-soft`（对应 `desktop/src/index.css` 中的 `--accent-soft` 与 `--accent-soft-border`）。
- 侧栏会话搜索输入框（`desktop/src/components/ThreadSidebar.tsx:2176`）：当前使用 `border border-line bg-surface`。

视觉上，搜索输入框与同在侧栏里的 `+ New Thread` 按钮表面色与边框层级不一致。

## 2. 目标

将侧栏会话搜索输入框的底色与边框对齐 `+ New Thread` 按钮：

- 底色：`bg-surface` 改为 `bg-accent-soft`
- 边框：`border-line` 改为 `border-accent-soft-border`
- 桌面端与手机端共用同一份 `searchBar` DOM，改动同时覆盖双端，深色主题与浅色主题均通过既有 CSS 变量自动生效。

## 3. 非目标

- **不改**会话内查找条（`desktop/src/components/SearchBar.tsx`，Cmd+F 触发）或看板搜索框（`KanbanHeader.tsx`）。
- **不改**搜索输入框的尺寸、圆角（`rounded-lg`）、内边距（`py-1.5 pr-8 pl-7`）、字体、图标、占位符色（`placeholder:text-fg-faint`）、清除按钮或聚焦态边框（`focus:border-fg-subtle`）。
- **不改**移动端 `[data-mobile="true"] .app-sidebar input[type="search"]` 的字号、最小高度与顶部外边距规则。
- **不新增或修改** CSS 主题变量值（复用已通过 WCAG 4.5:1 对比度门禁的 `--accent-soft` 与 `--accent-soft-border`）。

## 4. 主题与可访问性依据

`desktop/src/index.css` 中已有 token 定义：

- 深色主题：`--accent-soft: #242933`，`--accent-soft-border: #39414f`
- 浅色主题：`--accent-soft: #eff1f3`，`--accent-soft-border: #d2d3d6`

`desktop/src/themeContrast.test.ts` 已将 `--accent-soft` 纳入 `BACKGROUNDS` 门禁，确保 `text-fg`、`text-fg-subtle` 与 `text-fg-faint` 在双主题的 `--accent-soft` 底色上均满足对比度要求，不会因切换底色引入可读性回归。

## 5. 验证标准

1. 单元测试（`desktop/src/components/ThreadSidebar.test.tsx`）：在桌面端与手机端均断言侧栏搜索输入框同时具备 `border`、`border-accent-soft-border`、`bg-accent-soft`，且不再使用 `bg-surface` / `border-line`，并验证其与 `+ New Thread` 按钮共享相同的底色与边框类名。
2. 既有侧栏与主题对比度测试全部通过（`cd desktop && npm test -- ThreadSidebar.test.tsx themeContrast.test.ts`）。
3. 前端构建与类型检查无错误（`cd desktop && npm run build`）。
