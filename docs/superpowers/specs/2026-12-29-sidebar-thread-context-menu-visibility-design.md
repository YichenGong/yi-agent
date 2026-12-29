# 侧栏会话行右键菜单被 `content-visibility: auto` 裁剪修复设计

- **日期**：2026-12-29
- **状态**：已实现（自动验证通过；真实 WKWebView 手工/截图验收见 §3.3，待发布前完成）
- **范围**：`desktop/src/components/ThreadSidebar.tsx`、`desktop/src/index.css`、`desktop/src/components/ThreadSidebar.test.tsx`
- **非目标**：不改写 `Popover` 为 Portal 定位架构；不改变右键菜单的选项集合、多选交互规则或快捷键；不移除未展开会话行的 `content-visibility: auto` 性能优化。

---

## 1. 问题与根因

### 1.1 现象

桌面端侧栏中，在任意会话行上右键点按（或键盘 `Enter`/`Space` 触发、或手机端长按触发）后，原本应当弹出的会话选项菜单（标签、加入/移出分组、创建副本、重命名、置顶、删除等）在屏幕上完全不可见，表现为“会话右键点按可以有选择的功能丢失”。

同一根因也波及侧栏组长会话行内的头像选择器（点击组长头像后弹出的 `LeadAvatarPicker`）。

### 1.2 根因定位

提交 `67abe5797`（`perf(desktop): scope ChatView layout measurements, memoize sidebar, and bound island effect`）在 `desktop/src/index.css:580-583` 为所有侧栏会话行添加了：

```css
[data-thread-row] {
  content-visibility: auto;
  contain-intrinsic-size: auto 36px;
}
```

按 CSS Containment Module Level 2 规范，`content-visibility: auto` 会对匹配元素**持续施加** `layout`、`style` 与 `paint` containment——即使该元素当前处于视口内（视口内仅取消“跳过子内容渲染”，containment 本身不解除）。

`paint` containment 带来两个直接后果：

1. **绘制裁剪**：`[data-thread-row]` 自身成为绘制裁剪边界，所有溢出该行盒子的后代元素均被裁剪不可见。
2. **包含块劫持**：`[data-thread-row]` 成为内部所有 `position: fixed` 与 `position: absolute` 后代的包含块。

而在 `desktop/src/components/ThreadSidebar.tsx` 中，两个基于 `Popover`（`desktop/src/ui/Popover.tsx`）的浮层均渲染在 `<div data-thread-row={thread.thread_id}>` **内部**：

- **会话右键菜单**（`ThreadSidebar.tsx:1793-1995`）：
  - 菜单容器 `<div role="menu" data-thread-menu="" className="absolute top-full left-3 z-20 mt-0.5 ...">` 位于 `top: 100%`（完全落在行盒下边界之外），被 `paint` containment **100% 裁剪**。
  - 透明遮罩（`Popover.tsx:44` 默认 `fixed inset-0 z-10`）被锁在单行盒内，无法覆盖全视口，导致点击行外区域也无法正常关闭。
- **组长头像选择器**（`ThreadSidebar.tsx:1670-1694`）：
  - 面板容器 `<div className="absolute top-full left-0 z-20 mt-1">` 与 `fixed inset-0 z-10` 遮罩同样位于 `[data-thread-row]` 内部，受到完全相同的裁剪与遮罩收缩影响。

### 1.3 为何现有测试未捕获

`ThreadSidebar.test.tsx` 运行在 jsdom 中，jsdom 不执行真实浏览器的 CSS containment 布局与绘制裁剪，因此 DOM 中 `[data-thread-menu]` 节点依然存在，现有测试全部通过。

---

## 2. 修复方案

### 2.1 方案选型

比较三种可行方案：

| 方案 | 做法 | 取舍 |
|---|---|---|
| **方案 A（采用）** | 保留 `[data-thread-row]` 的 `content-visibility: auto`，在行内任一 `Popover` 打开时给该行标记 `data-row-popover-open=""`，CSS 中用 `[data-thread-row][data-row-popover-open]` 将该行切回 `content-visibility: visible` | 改动极小、零副作用；100% 保留其余屏外历史会话行的性能优化；恢复遮罩全视口覆盖与菜单完整展示 |
| 方案 B | 直接删除 `[data-thread-row]` 的 `content-visibility: auto` | 会回退 `67abe5797` 对长会话列表滚动/重排的性能优化 |
| 方案 C | 将 `Popover` 改造为 `createPortal(..., document.body)` 并手写坐标测量/滚动跟随 | 改动大、需同步处理滚动重算与 `useLongPress` 白名单 DOM 结构，过度设计 |

### 2.2 具体设计

1. **行级状态属性（`desktop/src/components/ThreadSidebar.tsx`）**
   - 在 `renderThread` 中显式派生当前行是否有已打开的行内浮层：
     ```ts
     const isAvatarMenuOpen =
       isLead && Boolean(onSetLeadAvatar) && avatarMenuId === thread.thread_id;
     const hasOpenRowPopover = isThreadMenuOpen || isAvatarMenuOpen;
     ```
   - 在 `<div key={thread.thread_id} ... data-thread-row={thread.thread_id} ...>` 上按需挂载：
     ```tsx
     {...(hasOpenRowPopover ? { "data-row-popover-open": "" } : {})}
     ```
   - 边界约束：
     - 同一会话同时出现在置顶区（`rowKind === "pinned"`）和分组区（`rowKind === "group"`）时，`isThreadMenuOpen` 已由 `menu.anchorRowKind === rowKind` 精确限定在被右键点击的那一行，因此只有被点击的那一行会获得 `data-row-popover-open`，另一行不受影响。
     - 菜单关闭（点击遮罩、按 `Escape`、点击任一菜单项、或右键另一行切换目标）后，`data-row-popover-open` 自动移除，该行恢复 `content-visibility: auto`。

2. **CSS 豁免规则（`desktop/src/index.css`）**
   - 紧接 `[data-thread-row]` 规则之后新增：
     ```css
     /*
      * 会话行内渲染了两个锚定 Popover（右键菜单 `data-thread-menu` 与组长头像选择器），
      * 它们用 `absolute top-full` 展开在行盒外、用 `fixed inset-0` 遮罩覆盖视口。
      * `content-visibility: auto` 即使在视口内也会施加 `layout style paint` containment，
      * 会直接裁剪溢出内容并将 `fixed` 包含块锁在单行内。打开任一行内浮层时切回
      * `visible` 解除 containment，其余未展开的屏外行仍保留跳过布局/绘制的收益。
      */
     [data-thread-row][data-row-popover-open] {
       content-visibility: visible;
       contain-intrinsic-size: auto none;
     }
     ```
   - 层叠上下文（stacking context）分析：
     - 打开菜单的行自身为 `position: relative` 且不设 `z-index`（`z-index: auto`），切回 `content-visibility: visible` 后不再创建独立 stacking context。
     - 其内部透明遮罩（`z-10`）与菜单容器（`z-20`）直接参与父层 stacking context，严格高于相邻未展开 `[data-thread-row]`（`content-visibility: auto` 创建的 stacking context 等效 `z-index: 0`），不会被下方相邻会话行遮挡。

---

## 3. 验证与防回归策略

1. **组件单元测试（`desktop/src/components/ThreadSidebar.test.tsx`）**
   - 验证普通状态下 `[data-thread-row]` 不带 `data-row-popover-open`。
   - 验证右键点击会话行（单选、多选）、键盘 `Enter` 触发打开菜单时，目标 `[data-thread-row]` 挂上 `data-row-popover-open`；关闭菜单（点击 `[data-thread-menu-overlay]`、按 `Escape`、点击菜单项）后属性移除。
   - 验证置顶且在分组框内的同一会话，右键其中一行时仅该行带 `data-row-popover-open`，另一行不带。
   - 验证组长行点击头像按钮打开 `LeadAvatarPicker` 时该行带 `data-row-popover-open`，关闭后属性移除。
2. **CSS 契约防回归测试（`desktop/src/components/ThreadSidebar.test.tsx`）**
   - 读取 `desktop/src/index.css` 源码并断言：当规则对 `[data-thread-row]` 设置了 `content-visibility: auto` 时，必须存在 `[data-thread-row][data-row-popover-open]` 将其覆盖为 `content-visibility: visible`，避免后续样式整理误删该豁免规则。
3. **构建与类型检查**
   - `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx`
   - `cd desktop && npm run typecheck && npm run build`
   - 在真实浏览器/桌面端（含 macOS WKWebView）手工或截图确认右键会话行时菜单完整可见、不会被裁切，且点外可关闭。
