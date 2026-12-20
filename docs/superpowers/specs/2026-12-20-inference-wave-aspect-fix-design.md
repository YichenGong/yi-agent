# Inference Speed 折线图文字横向拉伸修复设计说明

- 日期：2026-12-20
- 范围：`desktop` 前端推理速度面板波形图（`desktop/src/components/InferencePanel.tsx` 及 `desktop/src/components/InferencePanel.test.tsx`）

## 1. 背景与根因

在右侧会话详情栏的 `Inference speed` Tab（`InferencePanel`）中，吞吐折线图 `ThroughputWave`（`desktop/src/components/InferencePanel.tsx:407-491`）存在明显的视觉畸变：左侧 Y 轴刻度文字被横向拉得很宽（同时折线上的圆点也被横向拉成椭圆）。

### 根因分析

1. `ThroughputWave` 在 `<svg>` 上固定了逻辑坐标系 `viewBox="0 0 240 ${height}"`（`CHART_WIDTH = 240`，`height` 为 `84` 或演示态 `120`），同时设置了 `className="w-full"` 和 `preserveAspectRatio="none"`（`InferencePanel.tsx:424-428`）。
2. 右侧面板默认宽度为 `DEFAULT_PANEL_WIDTH = 360px`（范围 `260px`–`720px`，见 `desktop/src/lib/panelWidth.ts:4-6`），演示态宽度为 `DEMO_PANEL_WIDTH = 520px`（`ThreadDetailPanel.tsx:43`）。扣除面板内边距 `p-3`（24px）与波形卡片内边距 `p-1`（8px）后，SVG 实际渲染宽度约：
   - 日常默认：~328px（相对 `CHART_WIDTH = 240` 横向拉伸约 **1.37×**）
   - 演示态：~488px（横向拉伸约 **2.03×**）
   - 拖拽至最大宽度 `720px`：~688px（横向拉伸约 **2.87×**）
3. `preserveAspectRatio="none"` 会对整个 `<svg>` 的非等比坐标系做 X 轴独立缩放（`scaleX = renderedWidth / 240`，`scaleY = 1`）。`vectorEffect="non-scaling-stroke"` 只作用于 `<line>` / `<polyline>` 的描边宽度，对 SVG `<text>` 字符形体与 `<circle>` 填充几何完全不起作用，导致：
   - `<text data-testid="inference-wave-tick">` 的字体被直接按 `scaleX` 拉宽（1.37× 到 2.87×）；
   - 结算点与末点 `<circle>` 被压成扁椭圆；
   - 左侧 `TICK_GUTTER = 26` 留白也随 `scaleX` 无谓变宽。

## 2. 目标与方案

### 2.1 目标

1. 无论侧边栏处于最小宽度（260px）、默认宽度（360px）、演示态（520px）还是最大拖拽宽度（720px），Y 轴刻度文字始终以原生 1:1 比例渲染，绝不被横向或纵向拉伸。
2. 折线图上的结算点与末点圆点始终渲染为正圆，不被压成椭圆。
3. 折线、面积渐变填充、3 条水平网格线与 3 档 Y 轴刻度严格对齐，且在侧栏宽度动态变化（拖拽、切换 demo 模式、窗口缩放）时实时重算并铺满容器宽度。

### 2.2 架构方案：HTML 刻度列 + 1:1 实测宽度 SVG 画布

将 `ThroughputWave` 拆分为「左侧 HTML 刻度列 + 右侧 1:1 坐标 SVG 画布」的横向 flex 容器，并移除 `preserveAspectRatio="none"`：

1. **右侧 SVG 画布按容器实测宽度 1:1 建系**：
   - 在 SVG 宿主容器上挂载 `ResizeObserver`（附初始同步读取 `getBoundingClientRect().width`，并在 jsdom / 不可测量环境或测量值 `<= 0` 时回退到 `CHART_WIDTH = 240`）。
   - 对测量宽度做取整并设安全下限（`Math.max(1, Math.round(measuredWidth))`），将实测宽度 `plotWidth` 传入 `computeWave(samples, plotWidth, height)`。
   - `<svg>` 使用 `width={plotWidth}`、`height={height}`、`viewBox={`0 0 ${plotWidth} ${height}`}`，**不再使用 `preserveAspectRatio="none"`**。
   - 因为 SVG 逻辑像素与 CSS 像素 1:1 对应：
     - `<circle>` 天然为正圆；
     - `<polyline>` 与网格线 `<line>` 描边天然无拉伸畸变；
     - 折线与渐变面积填充从 `x = 0`（或极小左右安全边距，如 `PLOT_PAD_X = 3`，避免最左/最右圆点半径 `2.5` 被 SVG 边界裁切）铺展至 `plotWidth - PLOT_PAD_X`。
2. **左侧 Y 轴 3 档刻度改为原生 HTML 文本**：
   - 在 SVG 左侧放置固定/紧凑的 HTML 刻度列（`relative shrink-0 select-none text-right font-mono text-[9px] leading-none text-fg-faint`，宽度约 `min-w-[24px]` 或 `w-7`，与右侧 SVG `height` 等高）。
   - 3 个刻度项沿用 `data-testid="inference-wave-tick"`，以 `position: absolute; right: 4px` 配合 `top: ${clampedY}px` + `transform: translateY(-50%)` 精准对齐对应的水平网格线 `gridLines[index].y`（首末刻度夹紧在 `[5, height - 5]` 内避免贴边溢出）。
   - HTML 文本永远由浏览器原生排版引擎按 1:1 像素渲染，彻底与 SVG 缩放解耦；且 4 位数刻度（如 `3200`）也能自然右对齐而不截断。
3. **几何函数 `computeWave` 保持纯函数与防御性**：
   - 签名更新为 `computeWave(samples, width, height)`，其中 `plotLeft = PLOT_PAD_X`（例如 `3`），`plotRight = Math.max(plotLeft + 1, width - PLOT_PAD_X)`。
   - 保留原有空采样、单采样、平坦采样、全零采样及非有限值的防御逻辑，确保任意输入下绝不产生 `NaN`。

### 2.3 为什么同时做两件事（HTML 刻度 + 实测宽度 1:1 SVG）

- 仅移除 `<text>` 到 HTML 但保留 `preserveAspectRatio="none"`：文字不再拉伸，但 `<circle>` 圆点仍会被拉成 2×–3× 扁椭圆。
- 仅靠 `ResizeObserver` 让 SVG 1:1 建系而保留 SVG `<text>`：在首帧未观测到真实宽度或 jsdom/SSR 回退宽度与 CSS 宽度存在 1 帧差异时仍可能短暂闪烁拉伸；而 HTML 刻度列天然免受任何 SVG viewBox 缩放影响，且字体抗锯齿、subpixel 渲染与面板内其它 `font-mono` 文字完全一致。
- 两者结合成本极低（都在 `InferencePanel.tsx` 的 `ThroughputWave` 内，约 40 行改动），从结构上根除两类畸变。

## 3. 非目标

- **不改** `computeWave` 的 3 档刻度取值规则（`[tickLow, tickMid, tickHigh]`、空/平坦退化为 `[0, peak/2, peak]`、Y 映射域及 1.25× 顶部余量）。
- **不改** `CHART_HEIGHT = 84`、`DEMO_CHART_HEIGHT = 120` 高度规格，不改 `InferencePanel` 其它区块（顶栏、核心读数区、`MetaRow`、`ProportionBar`、`WaterfallStream`）。
- **不改** `data-testid` 契约：`inference-wave`、`inference-wave-area`、`inference-wave-tick` 均保持原名与原语义（注意：既有测试中 `emptySvg.querySelectorAll('[data-testid="inference-wave-tick"]')` 需按新结构调整为在波形容器或 `screen` 内断言，同时保留 `inference-wave` 上的 `role="img"`、`aria-label`、`height`、`width`、`linearGradient` 等契约）。
- **不引入**第三方图表库。

## 4. 验证标准

1. **单元测试（`desktop/src/components/InferencePanel.test.tsx`）**：
   - 断言 `<svg data-testid="inference-wave">` **不再包含** `preserveAspectRatio="none"`。
   - 断言 3 个 `data-testid="inference-wave-tick"` 刻度为原生 HTML 元素（不在 `<svg>` 内部），且展示与 `computeWave` 一致的 3 档刻度值。
   - 模拟 `ResizeObserver` 将波形宿主宽度调整为典型宽幅值（如 `488px`），断言 `<svg>` 的 `width` 与 `viewBox` 同步更新为 `488`（`0 0 488 84` / 演示态 `0 0 488 120`），且折线与圆点坐标按新宽度重新分布、不包含 `NaN`。
   - 既有空采样、常量采样、全零采样、演示态切换、瀑布流贴底等全部测试保持通过。
2. **完整测试与构建**：
   - `cd desktop && npm test -- InferencePanel.test.tsx` 全绿。
   - `cd desktop && npm run build` 类型检查与打包通过。
