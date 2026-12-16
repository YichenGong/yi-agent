# 实时预览台视口等比缩放与侧边栏拖拽修复设计

- **日期**：2026-12-16
- **状态**：待实施
- **关联模块**：`desktop/src/lib/preview.ts`、`desktop/src/components/LivePreviewPanel.tsx`、`desktop/src/components/ThreadDetailPanel.tsx`

---

## 1. 问题与根因

在右侧 `ThreadDetailPanel` 的「实时预览」Tab 中，用户观察到“侧边栏缩放有问题，必须拖拽侧边栏才能看到中心内容”。排查代码确认由三个叠加问题导致：

1. **预览画布缺少等比缩放（主因）**
   - `desktop/src/lib/preview.ts` 定义了四个视口预设：`auto`（`null`）、`desktop`（`1024px`）、`tablet`（`768px`）、`mobile`（`390px`）。
   - `LivePreviewPanel.tsx` 渲染画布时仅在外层写了 `w-full` + `maxWidth: `${preset.width}px``，内层 `<iframe>` 为 `h-full w-full`，没有任何 `ResizeObserver` 或 CSS `transform: scale(...)` 计算。
   - 右侧栏默认宽 `360px`（`DEFAULT_PANEL_WIDTH`）、最大宽 `720px`（`MAX_PANEL_WIDTH`）、演示加宽 `640px`（`DEMO_PREVIEW_WIDTH`）。在 `360px` 栏宽下，所有预设的实际宽度都被压成 `360px`，被预览的桌面/平板页面（或固定宽度居中容器、Canvas 小游戏）按 1:1 像素塞进窄视口后左右溢出，只能看到局部边缘，必须反复拖拽侧栏才能看到中心区域。

2. **拖拽侧栏时跨源 `<iframe>` 吞掉鼠标事件**
   - `ThreadDetailPanel.tsx` 的 `onHandleDown` 只在 `document` 上挂 `mousemove` / `mouseup`，拖拽期间未屏蔽右侧跨源 `<iframe>`（`http://localhost:<port>`）的指针事件。
   - 鼠标向右拖（缩窄侧栏）或划过手柄进入 iframe 后，宿主文档收不到 `mousemove` / `mouseup`，导致拖拽卡顿、脱手或松手后仍滞留在拖拽态。

3. **「演示加宽」态拖拽起点与显示宽度脱节，且不响应窗口 resize**
   - `ThreadDetailPanel.tsx` 在 `demoWide === true` 时显示 `effectiveWidth = viewportSafeWidth(Math.max(width, 640), window.innerWidth)`，但 `onHandleDown` 仍从底层的 `widthRef.current`（如 `360`）起算。只要拖出的新 `width` 小于 `640`，`effectiveWidth` 仍钉在 `640`，用户往左/右拖都看不到反馈。
   - `window.innerWidth` 在 render 中直读且没有监听 `resize`，窗口缩窄或拉宽时 `viewportSafeWidth` 不会自动重算。

---

## 2. 设计目标与非目标

### 目标

- 选中固定宽度视口预设（`desktop 1024px` / `tablet 768px` / `mobile 390px`）时，若画布容器宽度小于预设宽度，iframe 按 `scale = containerWidth / presetWidth` 等比缩小并完整居中展示，用户无需拖拽侧栏即可直接看到页面中心与全貌。
- 视口预设为 `auto`（自适应）或容器宽于预设宽度时，保持 `scale = 1` 不放大失真。
- 拖拽右侧详情栏宽度手柄时，无论鼠标是否划过预览 `<iframe>`，拖拽全程顺滑、松手即止，不丢事件。
- 在 `demoWide` 模式下拖拽手柄立即有视觉反馈，窗口 `resize` 时临时宽度的视口安全上限实时更新。

### 非目标

- 不改变 `DEFAULT_PANEL_WIDTH`（360px）、`MIN_PANEL_WIDTH`（260px）、`MAX_PANEL_WIDTH`（720px）与 `DEMO_PREVIEW_WIDTH`（640px）的既有宽度约定。
- 不新增独立缩放滑块或百分比输入框；缩放严格由视口预设与容器实时尺寸推导，保持顶栏紧凑。
- 不触碰后端 RPC、快照状态机或 CSP 规则。

---

## 3. 详细设计

### 3.1 纯计算函数：`computeViewportLayout`（`desktop/src/lib/preview.ts`）

在 `desktop/src/lib/preview.ts` 新增无副作用纯函数，供组件渲染与单元测试共用：

```ts
export interface ViewportLayout {
  /** 是否处于等比缩放态（仅当固定预设宽 > 容器宽时为 true）。 */
  scaled: boolean;
  /** 缩放系数，范围 `(0, 1]`；未缩放时为 `1`。 */
  scale: number;
  /** iframe 的逻辑宽度（px）；`auto` 模式为 `null`（使用 `100%`）。 */
  frameWidth: number | null;
  /** iframe 的逻辑高度（px）；未缩放或高度未知时为 `null`（使用 `100%`）。 */
  frameHeight: number | null;
  /** 缩放后的视觉占位宽度（px）；`auto` 模式为 `null`。 */
  stageWidth: number | null;
  /** 缩放后的视觉占位高度（px）；未缩放或高度未知时为 `null`。 */
  stageHeight: number | null;
}

export function computeViewportLayout(
  presetWidth: number | null,
  containerWidth: number,
  containerHeight: number,
): ViewportLayout
```

计算规则：
1. **`presetWidth === null`（`auto` 模式）**：返回 `{ scaled: false, scale: 1, frameWidth: null, frameHeight: null, stageWidth: null, stageHeight: null }`，iframe 沿用 `w-full h-full` 自适应撑满容器。
2. **容器宽度未知或非正数（`!Number.isFinite(containerWidth) || containerWidth <= 0`，如 SSR / jsdom 初始帧）**：不强行除以 0，返回 `{ scaled: false, scale: 1, frameWidth: presetWidth, frameHeight: null, stageWidth: presetWidth, stageHeight: null }`。
3. **容器宽度 `>= presetWidth`（无需缩小）**：返回 `{ scaled: false, scale: 1, frameWidth: presetWidth, frameHeight: null, stageWidth: presetWidth, stageHeight: null }`，iframe 居中以 `presetWidth` 渲染、`h-full` 占满高度，不放大。
4. **容器宽度 `< presetWidth`（等比缩小）**：
   - `scale = containerWidth / presetWidth`（严格落在 `(0, 1)`）。
   - `frameWidth = presetWidth`，`stageWidth = containerWidth`。
   - 若 `Number.isFinite(containerHeight) && containerHeight > 0`：
     - `frameHeight = Math.ceil(containerHeight / scale)`（反向补偿高度，使 `transform: scale(scale)` 后正好填满整个画布高度，下方不留大片空白）。
     - `stageHeight = containerHeight`。
   - 否则 `frameHeight = null`、`stageHeight = null`。

### 3.2 画布尺寸观测与缩放渲染（`desktop/src/components/LivePreviewPanel.tsx`）

1. 在主预览画布容器（`data-testid="preview-canvas"`）上挂 `ref`，用 `ResizeObserver` 监听其 `contentRect.width` / `contentRect.height` 存入本地 state `canvasSize`（组件在 `jsdom` 或无 `ResizeObserver` 环境下降级读取 `getBoundingClientRect()`，不报错）。
2. 根据 `computeViewportLayout(preset.width, canvasSize.width, canvasSize.height)` 渲染舞台容器（`data-testid="preview-stage"`）与 `<iframe>`：
   - **未缩放（`auto` 或 `containerWidth >= preset.width`）**：
     - 舞台：`className="relative mx-auto flex min-h-0 w-full flex-1 justify-center"`，`style={preset.width !== null ? { maxWidth: `${preset.width}px` } : undefined}`。
     - iframe：`className="h-full w-full border-0 bg-surface"`，无 `transform`。
   - **等比缩放（`layout.scaled === true`）**：
     - 舞台：固定视觉占位尺寸 `style={{ width: `${layout.stageWidth}px`, height: layout.stageHeight !== null ? `${layout.stageHeight}px` : "100%" }}`，`className="relative mx-auto shrink-0 overflow-hidden"`。
     - iframe：`style={{ width: `${layout.frameWidth}px`, height: layout.frameHeight !== null ? `${layout.frameHeight}px` : "100%", transform: `scale(${layout.scale})`, transformOrigin: "top left" }}`，`className="block border-0 bg-surface"`。
   - **关键约束**：无论是否缩放，`<iframe data-testid="preview-frame">` 始终处于同一 JSX 分支、不换 `key`，确保切换视口预设或拖拽栏宽时 **不卸载重建 iframe**（保留滚动位置、页面交互状态与游戏进度）。
3. **默认视口预设保持不变**：`usePreviewState` 的初始 `viewport` 仍为 `"auto"`，避免破坏已有单测与对响应式网页的自适应体验；但用户在工具栏切换到 `桌面` / `平板` / `手机` 时，能立即在任意栏宽下看到真实的居中缩放画面。同时在画布右上角（与 `Hot Reload` 胶囊不冲突或放在视口按钮组旁）当 `layout.scaled === true` 时显示克制的缩放比例徽标（如 `35%`，`data-testid="preview-scale-badge"`），让用户明确知道当前画面已按比例缩放。

### 3.3 拖拽防 iframe 吞事件与 `demoWide` / `resize` 修复（`desktop/src/components/ThreadDetailPanel.tsx`）

1. **拖拽遮罩层（防跨源 iframe 吞事件）**：
   - 新增组件内状态 `const [dragging, setDragging] = useState(false);`。
   - `onHandleDown` 开始时置 `setDragging(true)`，`cleanup`（涵盖 `mouseup`、`blur` 与 unmount）时置 `setDragging(false)`。
   - 当 `dragging === true` 时，在 `<aside>` 的内容容器（`relative flex min-h-0 flex-1 flex-col`）内渲染一层全覆盖透明遮罩：
     `<div data-testid="detail-panel-drag-shield" className="absolute inset-0 z-20 cursor-col-resize" aria-hidden="true" />`。
   - 该遮罩盖住所有 Tab 内容（包括 `<iframe>`），确保鼠标滑入右侧面板任意区域时事件仍归宿主文档捕获；拖拽结束即卸载，不影响平时与 iframe 的正常点击/键盘交互。

2. **窗口 `resize` 响应**：
   - 新增状态 `const [viewportWidth, setViewportWidth] = useState(() => (typeof window !== "undefined" ? window.innerWidth : 0));`，通过 `useEffect` 订阅 `window.addEventListener("resize", ...)` 更新。
   - `demoWidth` 计算改为使用响应式 `viewportWidth`，窗口大小改变时 `viewportSafeWidth` 自动重算。

3. **`demoWide` 下的拖拽联动**：
   - `onHandleDown` 的起始宽度取当前视觉宽度 `effectiveWidth`（而非可能被 `DEMO_PREVIEW_WIDTH` 掩盖的旧 `widthRef.current`）。
   - 如果拖拽开始时 `tab === "preview" && previewProps?.state.demoWide === true`（或 `tab === "inference" && inferenceProps?.demoMode === true`），一旦用户实际拖动改变了宽度，若处于预览 `demoWide` 态则自动调用 `previewProps.state.toggleDemoWide()` 退出临时加宽，并把用户拖出的真实宽度交由 `width` 接管（且松手后持久化），避免“显示 640px、拖到 500px 却钉在 640px 不动”的割裂感。

---

## 4. 全局约束

- **不重挂 iframe**：切换视口预设、窗口 resize、拖拽侧栏宽度期间，`<iframe data-testid="preview-frame">` 的 DOM 节点身份必须保持不变。
- **不破坏既有宽度持久化契约**：仅进入/退出 `demoWide` 不写入 `localStorage`（`PANEL_WIDTH_STORAGE_KEY`）；只有用户真实拖拽手柄并在 `mouseup`/`blur` 收尾时才持久化。
- **语义色 token**：新增缩放比例徽标只用 `bg-panel` / `bg-raised` / `border-line` / `text-fg-subtle` 等语义 token，不写硬编码色值。
- **测试命令**：所有前端单测在 `desktop/` 下通过 `npm test`（`vitest run`）和 `npm run build`（`tsc && vite build`）验证全绿。

---

## 5. 测试与验收

1. **纯逻辑单测（`desktop/src/lib/preview.test.ts`）**：
   - `auto` 模式返回未缩放布局。
   - 容器宽 `>=` 预设宽时 `scaled = false, scale = 1`。
   - 容器宽 `<` 预设宽（如 `360px` 容器看 `1024px` 桌面预设）时正确算出 `scale = 360 / 1024`、`frameWidth = 1024`、`frameHeight = Math.ceil(containerHeight / scale)`、`stageWidth = 360`、`stageHeight = containerHeight`。
   - 容器宽/高为 `0` 或非有限值时安全降级、不出现 `NaN` / `Infinity`。
2. **组件渲染单测（`desktop/src/components/LivePreviewPanel.test.tsx`）**：
   - mock `ResizeObserver` 给出 `360x600` 容器尺寸：
     - `desktop` 预设下 `preview-frame` 具有 `width: 1024px`、`transform: scale(...)`、`transformOrigin: top left`，且渲染缩放徽标 `35%`。
     - 切换视口预设或容器尺寸变化时，`preview-frame` 为同一个 DOM 节点（不卸载重建）。
     - `auto` 预设下无 `transform` 且不渲染缩放徽标。
3. **侧栏拖拽与 `demoWide` 单测（`desktop/src/components/ThreadDetailPanel.test.tsx`）**：
   - 拖拽开始时渲染 `detail-panel-drag-shield`，`mouseup` / `blur` 后移除。
   - `demoWide` 激活时从视觉宽度起拖，实际拖动后会退出 `demoWide` 并平滑更新栏宽。
   - `window` 触发 `resize` 事件后，`demoWide` 宽度按新的 `window.innerWidth` 重新受 `viewportSafeWidth` 约束。
