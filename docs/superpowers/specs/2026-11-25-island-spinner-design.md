# 灵动岛运行中指示器：改用仓库一致的旋转圆环

2026-11-25 · 在 [2026-11-24-dynamic-island-design.md](./2026-11-24-dynamic-island-design.md)
与 [2026-11-25-island-marquee-paging-design.md](./2026-11-25-island-marquee-paging-design.md)
基础上的增量设计

## 1. 问题

走马灯改好之后，真机试用提出最后一条观感问题：

> 灵动岛的运行中左侧可以是一个动画。现在是一个不动的图标。

现状是 `RunningMarquee.tsx:93-95` 的一个 `◐` 字符，套 `motion-safe:animate-pulse`：

```tsx
<span aria-hidden="true" className="shrink-0 text-fg-muted motion-safe:animate-pulse">
  ◐
</span>
```

`animate-pulse` 是**透明度呼吸**（1 → 0.5 → 1），不是转动。在半码宽的 `◐` 字符上，这个呼吸几乎看不出来——用户的原话是「不动的图标」。而侧栏同一个「正在跑」语义用的是**旋转圆环**，两处观感不一致也削弱了「这两个是同一件事」的暗示。

## 2. 已拍板的决策

用户确认了两条：

1. **和仓库里的旋转指示器一致。** 即 `ThreadSidebar.tsx` 的 `StatusBadge` /
   `ActiveSessionCount` 那个圆环。
2. **尺寸用 `size-3`（12px），与侧栏完全一致**；「减少动态效果」时圆环**静止保留**，
   不隐藏、不换图标。

## 3. 决策 1：用哪个圆环

仓库里有现成的形态，三处（`StatusBadge` 运行态、`ActiveSessionCount`、`CacheNotice`）：

```
size-3 rounded-full border-2 border-line-strong border-t-fg
```

- `border-2` 四边都是 `line-strong`，只有顶边换成 `fg`（亮得多）→ 圆环顶边高亮，亮边朝上（12 点方向）。
- 转起来就是「亮边绕着圈跑」，是「正在处理」的通用语义。
- 12px 圆环放进 24px 行高（`1lh`，`text-xs`）居中，不撑高、不影响翻页几何。

**选它而不是别的**：

| 方案 | 否决理由 |
|---|---|
| 继续用字符 + 更明显的动画（如 `animate-spin` 转 `◐`） | `◐` 是半填充圆，转起来只有填充方向在变，读不出「旋转」；且字符渲染在 WKWebView 与 Chrome 下宽度不一致，会影响固定宽度下的对齐 |
| 三点省略号跳动 | 仓库无先例；三点需要额外占位，12px 里挤三个点看不清 |
| 进度条 / 不确定进度 | 灵动岛不知道真实进度，假装进度条是撒谎 |
| 圆环（本方案） | 与侧栏同一形态、同一尺寸、同一驱动机制，三处一致 |

## 4. 决策 2：旋转怎么驱动（关键）

**用 `useSpinPhase`（WAAPI），不用 CSS `animate-spin`。**

理由有两条，都**不是**「CSS 在这里会重置 `currentTime`」——这一点最初写错了，已
按代码复核更正：

1. **驱动机制一致。** 用户要的是「和仓库里的旋转指示器一致」，而侧栏
   `StatusBadge` 的旋转由 `useSpinPhase` 驱动。一致不只是长得像、同一个尺寸，
   也包括同一个驱动；否则会出现「侧栏不跳、岛上跳」的新不一致。
2. **防御。** WAAPI 的 `Animation` 挂在元素上，节点被移动也不重启；CSS 动画会。
   今天这个圆环节点不会被移动（见下），但把驱动换成 CSS 就等于赌它永远不被移动。

**为什么「每秒重渲染」和「翻页重排」不算理由：**

- 每秒 `now` 变化确实会让 `DynamicIsland` / `RunningMarquee`（两者都非 memo）
  连同圆环一起重新渲染。但 React 是按「同类型、同位置、同类名」就地复用那个
  `<span>`，不卸载也不重插；**纯重渲染不会重启 CSS 动画**。
- 翻页落地时 `rows` 从两行变一行，但那些行在 `[data-marquee-track]` 里，而它是
  圆环的**兄弟子树**（`button > 圆环`、`button > 计数`、`button > 裁切窗口 > 轨道 >
  行`）。圆环节点既没被移除也没被移动。

今天真正会重置的路径只有一条：`running → 0 → 非 0`。`DynamicIsland` 在模型为空
时返回 `null`，整个 `RunningMarquee` 随之卸载再挂载。这是预期且无害的——卸载后
新动画同样按墙钟相位挂号，视觉上仍然无缝。

`useSpinPhase` 的解法是 `element.animate()` + 把 `currentTime` 锚到墙钟相位
（`now % 1000`）：
- 元素不移动时，`Animation` 实例不变，时间轴连续；
- 即便真的重挂，新动画落在与全局一致的相位上，视觉无缝。

复用它，不新写一份。

### 4.1 回退

`supportsWaapi()` 为 false（jsdom、极老 webview）时用 CSS 兜底，但**必须带
`motion-safe:` 前缀**：

```
motion-safe:animate-spin
```

不能照抄侧栏的裸 `animate-spin`，因为灵动岛有既有测试
`does not animate unconditionally`（`DynamicIsland.test.tsx:155-168`）会扫出任何
以 `animate-` 开头的裸类名并判失败。这条测试是设计文档 §8.4「动效必须遵守减少
动态效果」的执行者，不能为了照抄侧栏而放宽它。

## 5. 决策 3：减少动态效果

命中 `prefers-reduced-motion: reduce` 时：**圆环静止保留**（`useSpinPhase` 的
`active` 传 false，且不加兜底类名）。

- 不隐藏：圆环本身是「有任务在跑」的状态指示，隐藏会让这一行失去左侧锚点，
  且宽度会跳（固定宽度下内容仍然居中靠左，视觉上会缩进）。
- 不换图标：换成一个静态点会让「同一语义两种形态」，而侧栏在同样设置下仍是
  圆环（侧栏目前**没有**处理减少动态效果，见 §8 风险）。

判断用 Task 3 已抽出的 `prefersReducedMotion()`（`desktop/src/lib/prefersReducedMotion.ts`），
不要复制第五份实现。

## 6. 不改的部分

- **翻页状态机不动**：`index` / `phase` / 定时器 / `1lh` 几何一律不动。
- **岛宽不动**：仍是 472px；圆环 `size-3` 在既有 `gap-2` 布局里不改变最大宽度
  （原 `◐` 字符约 12px，同宽）。
- **数据源、点击跳转、完成列表排版**都不动。
- **不改 `ThreadSidebar`**：不趁这次统一侧栏的减少动态效果处理（那是另一件事，
  且会改变侧栏既有行为）。

## 7. 测试

### 7.1 组件测试（vitest + testing-library，jsdom）

在 `DynamicIsland.test.tsx` 的 `RunningMarquee` 相关 describe 里追加：

1. **有旋转圆环**：渲染后存在 `[data-island-spinner]` 节点，且类名含
   `size-3`、`rounded-full`、`border-t-fg`。
2. **旧的 `◐` 字符已移除**：`container.textContent` 不含 `◐`（防止改了一半）。
3. **减少动态效果时不转**：`matchMedia` mock 命中 reduce 时，该节点**仍然存在**
   （静止保留），且类名不含 `animate-spin`。
4. **不减少时 jsdom 走兜底**：jsdom 无 WAAPI，故类名应含
   `motion-safe:animate-spin`（同时验证没写裸 `animate-spin`）。
5. **WAAPI 真的被接线**：桩 `Element.prototype.animate`（必须装在 `render()` 之前，
   因为 `useSpinPhase` 在 `useLayoutEffect` 里就调用它），断言被记录的元素里含
   `[data-island-spinner]`，且其类名不含 `animate-spin`；`finally` 里删掉桩。
   这一条是**唯一**能发现「`useSpinPhase` 调用被删」的用例——删掉后其余四例仍全绿。
6. **既有测试保持绿**：`does not animate unconditionally` 必须继续通过（它会在
   写成裸 `animate-spin` 时失败）。

WAAPI 的相位算术已在 `src/lib/spinPhase.test.ts` 有 7 例覆盖；第 5 条测的不是算术，
是「组件有没有把它接上」，两者不重复。

### 7.2 截图（人工看一眼）

`npm run shot -- --page island-running --viewport 720x400 --probe "islandProbe.running()"`，
确认：圆环在左侧、12px、与标题基线大致居中、胶囊宽度仍是 472 的内容宽。

### 7.3 回归

`cd desktop && npx vitest run src/components/DynamicIsland.test.tsx && npx tsc --noEmit`；
收尾时 `npx vitest run` 全量。

## 8. 风险与代价

| 风险 | 说明 | 缓解 |
|---|---|---|
| 侧栏自己没处理减少动态效果 | `StatusBadge` 在 reduce 下照常转 | 本轮不改侧栏（会改既有行为）；记录在案。岛上遵守、侧栏不遵守确实是新的不一致，但**方向是变好**，且侧栏那处属独立改动 |
| WAAPI 在 WKWebView 上偶发不生效 | 理论上 `supportsWaapi()` 会兜住 | 已确定回退路径，且回退仍遵守减少动态效果 |
| 圆环与「已完成」行的 ✓/✗ 混在一起看乱 | 圆环是顶边高亮、会转的；✓ 是实心勾 | 真机确认；如果不适，圆环可降到 `border-line`（更淡）——一个类名的事 |
| 12px 在大字号下偏小 | 字号缩放只影响文字，不影响图标尺寸 | 侧栏也是固定 12px，保持一致优先 |

## 9. 不做

- 不做「按任务数显示多个圆环」。
- 不做进度环（不知道真实进度）。
- 不做侧栏同款的 `role="img" aria-label="Thread status"`：岛的走马灯整体是
  `aria-hidden` + 按钮静态 `aria-label`，圆环再加一个可访问名会与既有播报策略冲突。
- 不动 `FinishedRow` 的结果图标。
