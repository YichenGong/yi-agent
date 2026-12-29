# Collapsed CoT Card Width Alignment with Expanded State

Date: 2026-12-30
Status: Approved

## 1. Background & Problem

`ReasoningBlock`（`desktop/src/components/ReasoningBlock.tsx`）渲染大模型的 CoT（思考）块。它的外层容器当前为：

```
my-1 max-w-[min(100%,38rem)] self-start rounded-md border border-line px-2.5 py-1.5 text-xs text-fg-subtle
```

`self-start` 让这个 flex 子项按内容收缩，而不是拉伸到可用宽度：

- **折叠态**：预览行由 `desktop/src/lib/reasoningStream.ts` 的 `wrapReasoningLines` 按 `MAX_LINE_UNITS = 64`（ASCII 1 单位、CJK/全角 2 单位，约 32 个汉字）预折行，`text-xs` 下内容自然宽度约 384px；加上卡片内边距与边框，实测卡片宽约 **409.47px**。
- **展开态**：完整正文 `whitespace-pre-wrap` 没有预折行限制，内容自然撑满外层 `max-w-[min(100%,38rem)]`，实测卡片宽 **608px**（16px × 38rem）。

因此同一个 CoT 块在点击展开/收起时，卡片宽度会从 ~409px 跳到 608px。用户反馈“大模型回复过程中的 COT 的宽度感觉有点小，可以对齐展开后的那个宽度”，即折叠态也应占用展开态的宽度上限，避免视觉上的收缩与跳动。

**实测依据**（`cd desktop && node scripts/browser/reasoning-marquee-check.mjs`，fixture 容器宽 760px，真实 `ChatView` + `index.css`）：

| 状态 | cardWidth | previewWidth |
|---|---:|---:|
| streaming + collapsed | 409.47px | 387.47px |
| settled + collapsed | 409.47px | 387.47px |
| expanded | 608px（38rem） | n/a |

**“展开后的那个宽度”= 608px = 38rem**，不是 `ChatView` 正文列的 `max-w-3xl`（768px，`desktop/src/components/ChatView.tsx:2286`）。卡片始终保留 38rem 上限。

## 2. Goals & Non-Goals

### Goals
- 让折叠态 `ReasoningBlock` 的外层盒宽与展开态一致：占用 `min(100%, 38rem)`（常规桌面列宽下为 608px），而不是随预览内容收缩。
- 保持左对齐，不居中、不改变转录列的左边界。
- 保持展开态宽度不变（仍为 `min(100%, 38rem)`）。
- 保持三个预览行高度（`3lh`）、零竖向抖动、无横向溢出、点击展开/收起行为不变。
- 在既有 jsdom 单测和真实浏览器几何回归里锁住“折叠宽度 == 展开宽度 == min(100%, 38rem)”。

### Non-Goals
- **不改变** `desktop/src/lib/reasoningStream.ts` 的折行算法：不改 `MAX_LINE_UNITS`（64）、`wrapReasoningLines`、`PREVIEW_LINES`（3）、`computeRevealStep`、`sliceHighlightTail`。
- **不改变** `desktop/src/lib/reasoningStream.test.ts` 里关于 32 汉字/64 视觉单位的断言。
- 不把宽度上限改到 `max-w-3xl`（768px）或任何其它数值；“展开后的宽度”由当前 38rem 决定。
- 不改折叠态字号（`text-xs`）、颜色、圆角、边框、内边距、顶部雾化遮罩、4 行上推动画、逐字弹出动效。
- 不改 `ChatView` 的转录列布局、其它卡片（用户气泡、工具卡、notice）的宽度或对齐方式。
- 不新增/修改 i18n 文案；不改 RPC/协议/服务端；不引入新依赖。
- 不修改现有的 `2026-12-30-collapsible-turn-process-inline-ui-design.md` 等其它文档。

## 3. Design

### 3.1 外层容器
`desktop/src/components/ReasoningBlock.tsx:339-342` 的外层 `div`（`data-testid="reasoning-block"`）：

- 现状：`my-1 max-w-[min(100%,38rem)] self-start ...`
- 改为：`my-1 w-full max-w-[min(100%,38rem)] ...`（移除 `self-start`）

理由：

1. 父级 `ChatView` 把每个条目包在 `className="flex shrink-0 flex-col"` 的 `div` 中。`flex-col` 的默认 `align-items: stretch` 会让子项横向拉伸；`self-start` 覆盖为按内容收缩，正是折叠态只有 ~409px 的根因。
2. `w-full` 使盒宽取父级可用宽度的 100%，再由 `max-w-[min(100%,38rem)]` 截到 38rem（或更窄视口下的 100%）。
3. 不再需要 `self-start`：去掉后子项由 `align-items: stretch` 拉伸，达到同一效果；同时避免 `self-start` 与 `w-full` 并存带来的语义混淆。
4. 卡片不再居中：父级默认拉伸使卡片左缘与转录列左缘对齐，与当前观看一致。

### 3.2 宽度语义

设转录内容列宽为 `C`（常规桌面 `max-w-3xl` 下为 768px，窄视口下可能更小），则折叠态和展开态卡片外宽均为：

```
min(C, 38rem)   // 标准字号下 1rem = 16px → 608px
```

- 窄视口 / 手机端（`C < 608px`）：宽度为 `C`，仍不产生横向溢出（依赖 `min(100%, 38rem)` 而非固定 608px）。
- 预览内容不足 608px 时，卡片右侧留白；这是有意的宽度对齐，不用内容收缩。
- 展开后正文仍按 `whitespace-pre-wrap` 渲染在同一个 608px（或 `C`）上限内，宽度不发生跳变。

### 3.3 不改 `MAX_LINE_UNITS` 的理由

`MAX_LINE_UNITS = 64` 是“单行视觉宽度预算”，原先注释里写“贴合 38rem 容器”。折叠态宽度改为 38rem 后，64 单位的预折行文字（约 384–400px）会位于 608px 卡片左侧，右侧自然留白。如果同时把 `MAX_LINE_UNITS` 调大：

- 会改变 `reasoningStream.test.ts` 中多条精确折行断言（如 40 汉字 → 32+8）；
- 与字号档位 `--font-scale`（large 1.125 下 `text-xs` 变 13.5px，64 单位约 432px）以及未来宽度调整耦合，风险大于收益；
- 属于“预览每行能显示更多字”的另一个需求，不应与本次宽度对齐捆绑。

因此本次严格只改容器布局，保持折行内核与所有动画/状态机契约不动。

### 3.4 不受影响的契约
- `data-testid="reasoning-block"`、`data-reasoning-preview`、`data-reasoning-track`、`data-reasoning-masked`、`data-reasoning-spinner`、`data-reasoning-cursor`、`data-reasoning-fresh` 全部保留。
- 按钮 `aria-expanded`、无障碍名“思考”、预览 `aria-hidden` 不变。
- 折叠态预览 `3lh` 高度、`rowHeights = 1lh`、流式→结算同高（零抖动）、展开时预览消失并显示全文、收起回到原预览，全部保持。
- `ChatView` 的 memo / `structuralVersion` / 展开状态保留逻辑不变（只改 className）。

## 4. Verification Plan

1. **组件单测（`desktop/src/components/ReasoningBlock.test.tsx`）**
   - 新增一条测试断言 `reasoning-block` 外层 className 包含 `w-full` 与 `max-w-[min(100%,38rem)]`，且不包含 `self-start`。
   - 既有 9 条测试必须原样通过。
2. **浏览器几何回归（`desktop/scripts/browser/reasoning-marquee-check.mjs`）**
   - 在已测量的 `streaming`、`settled`、`expanded`、`recollapsed` 上增加断言：
     - `streaming.cardWidth`、`settled.cardWidth`、`recollapsed.cardWidth` 与 `expanded.cardWidth` 的差 ≤ `TOLERANCE`（0.5px）；
     - 折叠态 `cardWidth` 等于 `Math.min(760, 38 * 16)`（fixture 容器宽 760 → 608px），误差 ≤ `TOLERANCE`；
     - `streaming.previewWidth`、`settled.previewWidth` 与折叠态卡片内容宽一致（即 `cardWidth - 2 * border - 2 * padding`，约 587.47px），证明预览视窗真正撑满卡片而不是仅文字变长。
   - 既有 3lh / 零抖动 / 无横向溢出 / 展开/收起断言全部保留。
3. **类型与单测**
   - `cd desktop && npx vitest run src/components/ReasoningBlock.test.tsx src/components/ChatView.test.tsx src/lib/reasoningStream.test.ts`
   - `cd desktop && npx tsc --noEmit`
4. **视觉验收（ui-screenshot）**
   - 用 `reasoning-marquee` fixture 重拍折叠态/展开态浅色与深色截图（`npm run shot -- --page reasoning-marquee --theme light --viewport 1000x800`，probe 驱动 `probe.startTurn / probe.cot / probe.endTurn [; probe.expand()]`），肉眼确认折叠态卡片与展开态同宽、左缘对齐、无右侧溢出。
   - 浏览器回归本身输出主判据：`node scripts/browser/reasoning-marquee-check.mjs` 深浅双主题 PASS，且实测折叠 `cardWidth` 与展开 `cardWidth` 一致。

**Acceptance criteria：**
- `ReasoningBlock.test.tsx` 新增宽度类名用例通过，原 9 条不变。
- `node scripts/browser/reasoning-marquee-check.mjs` 深/浅主题 PASS，折叠与展开 `cardWidth` 均为 608px（±0.5px，760px fixture 下），`overflowsX === false`。
- `npx tsc --noEmit` exit 0；相关 vitest 文件全绿。
