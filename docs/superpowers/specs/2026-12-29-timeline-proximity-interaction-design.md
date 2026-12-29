# 对话时间线刻度轨道就近吸附与波浪交互设计

- 日期：2026-12-29
- 范围：桌面端对话时间线 `TurnMilestoneRail`（`desktop/src/components/TurnMilestoneRail.tsx` 及纯函数辅助模块）

## 1. 背景与问题

当前 `TurnMilestoneRail` 的收起态竖向刻度轨道由 `gap-1.5`（6px）分隔的多个 `<button>`（`h-2.5`，10px 高）组成，轨道容器带有 `px-1.5 py-2` 内边距。这导致两个交互问题：

1. **点击与悬停死区**：鼠标落在两根刻度线之间的 6px 间隙、短刻度线右侧的胶囊内空白、或轨道上下 `py-2` 边缘时，无法触发任何刻度按钮的 hover，点击也不会产生跳转。
2. **缺少连续跟随反馈**：现有的 `group-hover` 仅对鼠标直接压到的单根线生效，在密集刻度上快速上下扫过时，视觉反馈断续。

## 2. 目标与非目标

### 目标
1. **零死区命中**：鼠标位于刻度轨道容器任意位置（线间、短线右侧、上下边缘）时，按与各刻度线中心的垂直距离自动选中最近的一根线，点击即跳转到该轮次。
2. **连续波浪 / 磁吸动效**：根据鼠标指针 Y 坐标到每根刻度中心的连续距离，计算平滑衰减权重，使最近刻度最长最亮，上下紧邻的 1~2 根刻度呈波浪状平滑过渡。
3. **右侧浮层同步联动**：鼠标在左侧刻度轨道滑动时，右侧展开的浮层列表同步高亮当前吸附的轮次并在需要时将其滚入浮层可视区；鼠标移入浮层后交还控制权给浮层自身悬停。
4. **无障碍与键盘兼容**：保留每个 `<button>` 的语义、`aria-label`、`aria-current` 与键盘 `Tab` / `Enter` / `Escape` 操作，尊重 `prefers-reduced-motion`。

### 非目标
- 不改变时间线的出现阈值（`MIN_RAIL_SLACK_PX = 48`）、抽样上限（`MAX_RAIL_TICKS = 32`）或滚动追踪活跃轮次的判定逻辑。
- 不触碰主对话滚动区（`transcript scroller`）的 `scrollTop`。

## 3. 详细设计

### 3.1 几何布局与零死区命中

- 轨道刻度列表容器（`[data-turn-milestone-track]`）去掉 `gap-1.5`，保留 `px-1.5 py-2` 的胶囊外边距。
- 每个刻度 `<button>` 采用固定高度 `h-4`（16px）且 `w-full`（撑满轨道内容区宽度），内部的 `2px` 高（`h-0.5`）视觉刻度线在按钮内垂直居中。
  - 原先单个按钮 10px + 间隙 6px = 16px 步长；改为无间隙 `16px` 槽位后，相邻刻度中心距保持 `16px` 不变，视觉密度完全一致，同时彻底消除线间与短线右侧死区。
- 轨道胶囊容器统一监听 `onMouseMove`、`onMouseLeave`、`onClick`：
  - 以刻度列表区域（`[data-turn-milestone-ticks]`，不含外层 `py-2`）的 `getBoundingClientRect()` 作为坐标系基准：`pointerY = event.clientY - ticksRect.top`。
  - 当鼠标落在上下 `py-2` 边缘时，`pointerY` 可能 `< 0` 或 `> ticksRect.height`，计算函数自动 clamp 到首/尾刻度，确保连上下边缘也能命中并点击跳转。
  - 若点击发生在轨道胶囊容器（非按钮本身，例如上下 `py-2` 边缘），根据当前事件坐标（或已计算的 `nearestIndex`）直接触发 `handleSelect(milestones[sampledIndices[nearestIndex]])`。
  - 按钮自身点击仍直接触发 `handleSelect(m)`，并阻止冒泡避免容器重复触发。

### 3.2 纯函数距离与波浪权重计算

在 `desktop/src/lib/railProximity.ts` 中提供纯函数与常量，与 React DOM 解耦，便于单元测试：

```ts
export const RAIL_TICK_STRIDE_PX = 16;
export const RAIL_WAVE_RADIUS_TICKS = 2.2;
export const RAIL_BASE_WIDTH_PX = 10;
export const RAIL_LATEST_WIDTH_PX = 14;
export const RAIL_ACTIVE_WIDTH_PX = 16;
export const RAIL_MAX_WIDTH_PX = 22;
```

1. **最近刻度下标 `findNearestTickIndex(pointerY: number, tickCount: number, stridePx = RAIL_TICK_STRIDE_PX): number | null`**
   - `tickCount <= 0` 或 `!Number.isFinite(pointerY)` 返回 `null`。
   - 第 `i` 根刻度中心位于 `centerY(i) = (i + 0.5) * stridePx`。
   - 将 `raw = pointerY / stridePx - 0.5` 四舍五入并 clamp 到 `[0, tickCount - 1]`；为了在精确中点（`0.5` 边界，即与上下两根线完全等距）时行为确定，采用严格最小距离遍历（若距离严格小于当前最小值才替换，因此精确等距时稳定归属偏上的刻度）。
2. **单根刻度衰减权重 `computeTickWaveWeight(pointerY: number, tickIndex: number, stridePx = RAIL_TICK_STRIDE_PX, radiusTicks = RAIL_WAVE_RADIUS_TICKS): number`**
   - `distTicks = Math.abs(pointerY - (tickIndex + 0.5) * stridePx) / stridePx`。
   - 若 `distTicks >= radiusTicks` 返回 `0`。
   - 否则返回平滑余弦权重：`0.5 * (1 + Math.cos((Math.PI * distTicks) / radiusTicks))`，值域 `(0, 1]`，在中心处为 `1`，在 `radiusTicks` 处平滑归 `0` 且一阶导数为 `0`。
3. **视觉宽度计算 `computeTickWidthPx(options: { isActive: boolean; isLatest: boolean; waveWeight: number; isKeyboardFocused: boolean }): number`**
   - `baseWidth = isActive ? RAIL_ACTIVE_WIDTH_PX : isLatest ? RAIL_LATEST_WIDTH_PX : RAIL_BASE_WIDTH_PX`。
   - 若 `isKeyboardFocused` 为 `true`，目标宽度为 `RAIL_MAX_WIDTH_PX`（保证键盘聚焦时同样有明确伸长）。
   - 若 `waveWeight > 0`，波浪目标宽度为 `RAIL_BASE_WIDTH_PX + waveWeight * (RAIL_MAX_WIDTH_PX - RAIL_BASE_WIDTH_PX)`，最终取 `Math.max(baseWidth, waveWidth)`（保留小数或取整至 0.5px，确保移动顺滑）。

### 3.3 视觉状态与动效细节

- **轨道宽度预留**：刻度列表容器设 `w-6`（24px）以容纳最大 `22px` 的伸长刻度线，防止鼠标划过时轨道胶囊自身水平抖动或顶推右侧浮层。
- **颜色层级**：
  - `isNearest`（当前被指针就近选中或键盘聚焦）：
    - `isLatest` → `bg-blue-500`
    - 其他 → `bg-fg`
  - `waveWeight >= 0.25`（紧邻受波及的 1~2 根线，非 `isNearest`）：
    - `isActive` → `bg-fg`
    - `isLatest` → `bg-blue-500/90`
    - 其他 → `bg-fg-muted`
  - 默认态（无波及）：与现有样式一致（`isActive` → `bg-fg`，`isLatest` → `bg-blue-500/80`，其他 → `bg-fg-faint/55`）。
- **过渡策略**：
  - 指针在轨道内连续移动时（`pointerY !== null`），宽度直接随 `pointerY` 实时渲染（不使用 `transition-all` 拖慢跟手度，仅颜色可保留 `transition-colors duration-100`）；
  - 当指针离开轨道（`pointerY === null`）时，启用 `transition-[width,background-color] duration-150 ease-out`，让波浪平滑收回默认长度。
  - 使用 Tailwind `motion-reduce:transition-none`（并在 `prefers-reduced-motion: reduce` 时不做邻居波浪放大，仅保留 `isNearest` 的明确长度与颜色高亮，确保无眩晕且零死区点击可用）。
- **DOM 语义属性**：在当前被就近选中的刻度 `<button>` 上附加 `data-turn-milestone-nearest="true"`，方便样式核对与自动化测试断言。

### 3.4 右侧浮层联动

- 新增状态：
  - `pointerY: number | null`（鼠标在左侧刻度轨道内的相对 Y 坐标）
  - `focusedTickIndex: number | null`（键盘聚焦在某根刻度 `<button>` 时的下标）
- 派生 `previewedMilestoneId: string | null`：
  - 优先使用 `pointerY !== null` 对应的 `nearestIndex`；
  - 否则使用 `focusedTickIndex`；
  - 映射为 `milestones[sampledIndices[idx]].id`（下标越界时回退 `null`）。
- 浮层渲染与滚动：
  - 在浮层列表项 `<button data-turn-milestone-item={m.id}>` 上：
    - 若 `m.id === previewedMilestoneId`，添加 `data-turn-milestone-previewed="true"` 及预选高亮样式（`bg-raised/85 text-fg ring-1 ring-inset ring-line-strong`），与当前视口活跃项的左侧蓝色竖条（`bg-blue-500`）共存且易于区分。
  - `useLayoutEffect` 浮层自动滚动：
    - 当 `open` 为 `true` 时，优先把 `previewedMilestoneId` 滚入浮层列表可视区（若 `previewedMilestoneId` 为 `null`，保持现有行为：滚到 `activeId ?? latest?.id`）。
    - 仅修改 `listRef.current.scrollTop`，绝不触碰主对话滚动区。
- 控制权交接与清理：
  - 右侧浮层容器 `[data-turn-milestone-popover]` 监听 `onMouseEnter`：一旦鼠标移入浮层，立即清空 `pointerY`（设为 `null`）与 `focusedTickIndex`，浮层交还给用户自身的鼠标悬停。
  - 左侧轨道 `[data-turn-milestone-track]` 监听 `onMouseLeave`：清空 `pointerY`（注：此时整个 `<nav>` 的延迟关闭定时器逻辑不受影响，鼠标从轨道横移到浮层时浮层仍保持打开）。
  - 浮层关闭（离开 `<nav>` 超时、按 `Escape`、点击跳转、切换会话）时，清空 `pointerY` 与 `focusedTickIndex`。

## 4. 边界情况处理

- **单条里程碑（`milestones.length === 1`）**：`findNearestTickIndex` 恒返回 `0`，点击轨道任意位置均跳转到第 1 轮，波浪权重在中心处达到最大值。
- **超长会话抽样（`milestones.length > MAX_RAIL_TICKS`）**：`sampledIndices` 为抽样后的轮次下标，左侧吸附某根抽样刻度时，`previewedMilestoneId` 对应 `milestones[sampledIndices[nearestIndex]].id`，右侧浮层会直接定位并高亮完整列表中的该轮次。
- **会话切换 / 轮次增删**：若 `sampledIndices.length` 变化导致 `focusedTickIndex` 越界，安全回退为 `null`；切换会话收起浮层时一并重置 `pointerY` 与 `focusedTickIndex`。
- **jsdom / 无布局环境**：若 `ticksRect.height === 0` 且无法测得有效坐标时，按钮自身的 `onClick` / `onFocus` 仍正常工作，不破坏现有单测。

## 5. 测试计划

1. **纯函数单测（`desktop/src/lib/railProximity.test.ts`）**：
   - `findNearestTickIndex`：空列表返回 `null`、单刻度任意 Y 返回 `0`、两线之间偏上归上、偏下归下、精确中点稳定归上、超出上下边界自动 clamp。
   - `computeTickWaveWeight`：中心处为 `1`、随距离严格单调递减、超出 `RAIL_WAVE_RADIUS_TICKS` 归 `0`。
   - `computeTickWidthPx`：普通 / 最新 / 活跃基础宽度、波浪插值不低于基础宽度、键盘聚焦达最大宽度。
2. **组件交互单测（`desktop/src/components/TurnMilestoneRail.test.tsx`）**：
   - 鼠标在两根线之间移动时，按距离偏上/偏下正确标记 `data-turn-milestone-nearest="true"`，且最近线宽度大于紧邻线、紧邻线宽度大于远端线。
   - 点击两线之间空白或轨道上下边缘时，准确跳转到最近的那一根刻度对应轮次。
   - 鼠标在左侧刻度滑动时，右侧浮层同步标记 `data-turn-milestone-previewed="true"` 并将目标项滚入浮层可视区（且不写 `scroller.scrollTop`）。
   - 鼠标移入右侧浮层后，清除左侧预选态（`data-turn-milestone-previewed` 消失）。
   - 键盘 `focus` 某根刻度线时同步触发预选与浮层联动，失去焦点后清理。
3. **验证命令**：在 worktree 中执行 `desktop` 单元测试与类型检查，合并前后按仓库 CI 规范执行 `just ci-fast` / `just ci`。
