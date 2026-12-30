# 对话时间线磁力条去除悬浮背景设计（Timeline Rail No Hover Background）

日期：2026-12-30
状态：已确认

## 1. 背景与问题

桌面端对话视图左侧的时间线轨道组件 `TurnMilestoneRail`（`desktop/src/components/TurnMilestoneRail.tsx`）已具备基于指针纵向距离的磁力吸附与相邻刻度波浪放大动效（`railProximity.ts`），鼠标悬浮与移动时能清晰反馈当前最接近的轮次刻度并联动展开右侧预览浮层。

当前轨道容器 `[data-turn-milestone-track]` 上保留了早期版本的胶囊悬浮背景类：

```tsx
className="cursor-pointer rounded-full px-1.5 py-2 transition-colors hover:bg-raised/60"
```

在浅色和深色主题下，鼠标移到磁力条上方时都会在刻度背后出现一块半透明胶囊色块（`hover:bg-raised/60`，在视觉上表现为较重的底色遮罩）。由于磁力吸附本身的刻度拉伸与颜色高亮已经提供了充分的交互反馈，额外的悬浮背景反而造成视觉噪音与冗余装饰。

## 2. 目标与非目标

### 目标

- 移除 `[data-turn-milestone-track]` 在鼠标悬浮时的背景色变化（移除 `hover:bg-raised/60` 及已无作用的 `transition-colors`），使磁力条在默认态与悬浮态均保持透明底色。
- 完整保留磁力条既有的命中热区几何（`px-1.5 py-2`、`cursor-pointer`、`rounded-full`）、磁力吸附与波浪放大动效、刻度颜色高亮、键盘聚焦联动与右侧浮层展开/收起交互。
- 在 `TurnMilestoneRail.test.tsx` 中补充回归单测，确保 `[data-turn-milestone-track]` 不含任何背景色或悬浮背景色类名（如 `bg-*`、`hover:bg-*`），同时保留交互指针与热区内边距。

### 非目标

- 不改动刻度横条（`[data-turn-milestone-tick] > span`）自身的磁力宽度计算（`railProximity.ts`）、颜色过渡（`colorClass`、`transitionClass`）及 `prefers-reduced-motion` 降级逻辑。
- 不改动右侧展开浮层 `[data-turn-milestone-popover]` 的背景（`bg-panel/95`）、阴影、边框，也不改动浮层内部列表项的选中态与 `hover:bg-raised/60` 悬停反馈。
- 不改动任何 DOM 契约属性（`data-turn-milestone-rail`、`data-turn-milestone-track`、`data-turn-milestone-ticks`、`data-turn-milestone-tick`、`data-turn-milestone-nearest`、`data-turn-milestone-popover`、`data-turn-milestone-list`、`data-turn-milestone-item`、`data-turn-milestone-previewed`）与无障碍属性（`aria-label`、`aria-current`）。
- 不改动左侧留白测量（`MIN_RAIL_SLACK_PX`）、抽样上限（`MAX_RAIL_TICKS`）及滚轮/点击跳转逻辑。

## 3. 详细设计

### 3.1 轨道容器样式调整

在 `desktop/src/components/TurnMilestoneRail.tsx`（第 456–462 行），将 `[data-turn-milestone-track]` 的 `className` 从：

```tsx
className="cursor-pointer rounded-full px-1.5 py-2 transition-colors hover:bg-raised/60"
```

调整为：

```tsx
className="cursor-pointer rounded-full px-1.5 py-2"
```

说明：
- 移除 `hover:bg-raised/60`：彻底消除鼠标悬浮在磁力条轨道上时的深色/浅色半透明胶囊底色。
- 移除 `transition-colors`：该容器自身不再有任何颜色属性变化，保留它没有作用。
- 保留 `cursor-pointer`、`px-1.5`、`py-2`、`rounded-full`：轨道整体点击热区与上下内边距（点击上下边距时由 `handleTrackClick` 就近吸附至首/末轮次）保持完全不变。

### 3.2 受影响的文件

- `desktop/src/components/TurnMilestoneRail.tsx`：移除 `[data-turn-milestone-track]` 上的 `transition-colors hover:bg-raised/60`。
- `desktop/src/components/TurnMilestoneRail.test.tsx`：新增单元测试，断言 `[data-turn-milestone-track]` 不包含任何 `bg-*` 或 `hover:bg-*` 背景类（且不含 `transition-colors`），同时仍保留 `cursor-pointer`、`px-1.5`、`py-2` 与磁力吸附交互。
- `docs/project-management/desktop.md` 与 `docs/project-management/README.md`：实施完成时同步登记已完成项并更新计数。

## 4. 风险与边界

- **热区退化风险**：仅删除背景与颜色过渡类，不改变 `px-1.5 py-2` 及内部 `w-6` / `h-4` 刻度按钮布局，既有点击间隙和上下边距的就近吸附单测会继续保障命中热区无变化。
- **视觉辨识度**：鼠标移入磁力条时，最近刻度仍会放大至 22px 并切换为主前景色（`bg-fg` / 最新轮 `bg-blue-500`），相邻刻度按波浪权重同步拉伸，同时右侧浮层随即展开，在浅色与深色主题下均有清晰的悬浮反馈。
- **回归防线**：单测直接检查 `[data-turn-milestone-track]` 的类名集合不含 `hover:bg-*` / `bg-*`，防止后续样式重构时无意加回悬浮底色。
- **视觉验收局限**：headless Chrome 截图用于确认浅色/深色主题下轨道与浮层的整体观感，不能替代 macOS WKWebView 原生悬浮验收。

## 5. 验收

- 单测：`cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx` 全绿。
- 类型与构建：`cd desktop && npx tsc --noEmit && npm run build` 通过。
- 截图（浅色 / 深色各一次，利用现有 `turn-milestone-rail` 夹具）：

  ```bash
  cd desktop
  npm run shot -- --page turn-milestone-rail --viewport 1280x800 --theme light
  npm run shot -- --page turn-milestone-rail --viewport 1280x800 --theme dark
  ```

  确认轨道在浅色/深色主题下无额外底色，且磁力吸附与浮层展示正常。
