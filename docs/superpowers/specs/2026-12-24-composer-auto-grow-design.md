# 主消息输入框随内容自动增高设计说明

- 日期：2026-12-24
- 范围：`desktop` 前端主消息输入框（`MessageInput`）、输入框高度计算逻辑、`MainLayout` 首页居中容器及浏览器验收脚本

## 1. 背景与调研结论

### 1.1 现状问题

当前桌面端主消息输入框（`desktop/src/components/MessageInput.tsx`）采用固定高度：

- `<textarea>` 固定为 `rows={3}`（`desktop/src/components/MessageInput.tsx:1246`），没有高度自适应逻辑。
- 当用户输入或粘贴多段长提示词（例如 10-20 行的需求描述、日志或代码片段）时，编辑区被锁死在 3 行高度内，只能通过极窄的内部滚动窗口来回翻看，阅读与校对效率明显受限。
- 参考现代 Agent 桌面端交互（空态保持紧凑，输入长提示词后输入框随内容平滑纵向增高；首页居中态可完整展示大段提示词，对话态在达到视口比例上限后转为内部滚动），输入框应按内容自动增高并按视图分档设限。

### 1.2 现有实现与约束调研

对 `desktop/src` 的源码梳理结论如下：

| 位置 | 现状 | 对自动增高设计的影响 |
|---|---|---|
| `MessageInput.tsx:1018-1031` | 卡片内竖排容器 `<div className="relative flex flex-col">`，内部有 `composer-mirror` 镜像层（`links.length > 0` 时渲染，用于行内链接高亮与点击命中）与 `<textarea>` | 镜像层通过 `syncMirrorBox()`（`L641-L658`）读取 `el.clientHeight`、`el.scrollTop`、`el.scrollLeft` 并同步到 `mirror.style.height`。自动增高后必须在每次重算 textarea 高度之后立即执行 `syncMirrorBox()`，保证镜像层与 textarea 逐像素重合 |
| `MessageInput.tsx:1246,1260-1264` | `<textarea rows={3}`，无显式 `overflow-*` 类，chat 与 home 仅 padding 不同（home `px-4 pt-3.5 pb-1`，chat `px-3.5 pt-2.5 pb-1`） | 空态与短文本继续以 `rows={3}` 对应的自然高度为下限（基线），避免空态视觉跳变；未触顶时隐藏纵向滚动条，触顶后开启 `overflow-y: auto` |
| `MainLayout.tsx:933-939` | 首页容器：`relative flex min-h-0 flex-1 flex-col items-center justify-center px-6 pb-12`；对话态容器：`relative flex min-h-0 min-w-0 flex-1 flex-col` | 对话态内 `ChatView` 为 `flex-1 overflow-y-auto`，输入框长高时会自动压缩对话流可视区而不触发整页滚动；但首页居中容器缺少滚动兜底，在较矮窗口下若输入框长高到 `50vh` + `HomeHero` 可能裁切顶部或底部，需要补充 `overflow-y-auto` 并在极矮视口下防止居中内容被裁切到负偏移 |
| `MessageInput.test.tsx` & `App.test.tsx` | 存在多项结构类名契约（`composer-card`、`data-composer-variant`、`data-composer-inner`、`data-composer-toolbar`、`flex-col`、chat 根节点不含 `px-`、`textarea` 不含 `border-line-strong` / `focus:border-`） | 所有既有 DOM 结构与类名契约保持不变，仅通过受控内联样式 `height` / `overflowY` 与高度测量逻辑实现自适应 |

## 2. 目标

1. **短文本与空态保持紧凑基线**：
   - 保留 `<textarea rows={3}` 作为空态与 1-3 行短文本的自然基线高度，不改变空态下的卡片外观、内边距、阴影与工具栏布局。
2. **随内容自动纵向增高与回落**：
   - 用户输入、换行、粘贴长文本、拖拽插入路径、切换会话草稿（`value` 变更）、清空发送或改变窗口尺寸/字体缩放时，textarea 自动测量内容高度并调整 `style.height`。
   - 内容减少或清空后自动回落到基线高度，不残留旧高度。
3. **按场景分档设置高度上限（触顶后转为内部滚动）**：
   - 通过纯函数 `computeComposerTextareaMetrics` 统一计算上限与目标高度，避免魔法数字散落在组件中：
     - **桌面对话态（`variant === "chat"` 且 `!isMobile`）**：上限 `min(floor(viewportHeight * 0.36), 320)` px（约 12-14 行），保证上方对话流仍有充足可视空间。
     - **桌面首页居中态（`variant === "home"` 且 `!isMobile`）**：上限 `min(floor(viewportHeight * 0.50), 460)` px（约 18-20 行），使长提示词在空会话首页可大面积展开。
     - **移动端对话态（`variant === "chat"` 且 `isMobile`）**：上限 `min(floor(viewportHeight * 0.28), 220)` px，避免软键盘弹出时挤占过多空间。
     - **移动端首页居中态（`variant === "home"` 且 `isMobile`）**：上限 `min(floor(viewportHeight * 0.38), 300)` px。
   - **安全下限兜底**：当视口高度未知或极小（例如 `viewportHeight <= 0` 或极端窄高窗口）时，上限不小于基线高度 `minHeight`（若 `viewportHeight <= 0`，桌面 chat 回退 `320`、home 回退 `460`，移动 chat 回退 `220`、home 回退 `300`）。
   - **滚动条切换**：
     - 当 `scrollHeight <= maxHeight` 时，`style.overflowY = "hidden"`，避免高度贴合时在 WebKit/Chrome 下闪烁 1px 滚动条。
     - 当 `scrollHeight > maxHeight` 时，`style.height = "${maxHeight}px"` 且 `style.overflowY = "auto"`，由 textarea 内部承载纵向滚动。
4. **镜像层（Inline Links）与交互零回归**：
   - 每次重算 textarea 高度后同步执行 `syncMirrorBox()`，保证 `composer-mirror` 的 `height`、`scrollTop`、`scrollLeft` 与 textarea 严格一致，行内 `@link` 高亮、点击编辑与悬停提示不偏移。
   - IME 输入法组合态、斜杠命令弹窗、Enter 发送 / Shift+Enter 换行、光标恢复（`caretSeek` / `pendingSelectionRef`）均保持原行为。
5. **首页容器安全兜底**：
   - `MainLayout.tsx` 中空会话首页容器在保留居中视觉的同时具备纵向溢出兜底（`overflow-y-auto`，且子内容通过 `my-auto` 实现垂直居中而非 `justify-center` 直接裁切顶部），确保极矮窗口下输入框撑满上限时顶部 `HomeHero` 与底部工具栏都可完整滚动访问。

## 3. 非目标（Out of Scope）

- **不改** `TraceComposer`（子代理详情页输入框）的高度策略。
- **不引入**手动拖拽边框调整高度或全屏弹窗编辑器。
- **不依赖** CSS `field-sizing: content`（macOS/iOS WKWebView 兼容性与镜像层联动存在不确定性；统一使用 JS `scrollHeight` 测量保证跨平台一致与可单测）。
- **不改**后端协议、草稿存储结构、附件 chip 布局、`ChatView` 滚动逻辑或主题 token。

## 4. 关键设计细节与约束

### 4.1 独立纯计算模块 `desktop/src/lib/composerHeight.ts`

将分档上限与高度夹逼计算抽成纯函数，便于单测直接覆盖所有边界：

```ts
export type ComposerVariant = "chat" | "home";

export interface ComposerHeightSpec {
  viewportRatio: number;
  maxPx: number;
}

export interface ComposerTextareaMetrics {
  /** 应用到 textarea.style.height 的像素值；为 null 表示恢复自然 rows 高度。 */
  heightPx: number | null;
  /** 本次计算采用的最大高度（px），用于诊断与测试。 */
  maxHeightPx: number;
  /** 是否需要开启内部纵向滚动。 */
  overflowY: "auto" | "hidden";
}
```

规则：
- 档位表：
  - `{ variant: "chat", isMobile: false }` -> `{ viewportRatio: 0.36, maxPx: 320 }`
  - `{ variant: "home", isMobile: false }` -> `{ viewportRatio: 0.50, maxPx: 460 }`
  - `{ variant: "chat", isMobile: true }` -> `{ viewportRatio: 0.28, maxPx: 220 }`
  - `{ variant: "home", isMobile: true }` -> `{ viewportRatio: 0.38, maxPx: 300 }`
- `resolveComposerMaxHeight(variant, isMobile, viewportHeight)`：
  - 若 `Number.isFinite(viewportHeight) && viewportHeight > 0`，返回 `Math.min(Math.floor(viewportHeight * spec.viewportRatio), spec.maxPx)`；
  - 否则返回 `spec.maxPx`。
- `computeComposerTextareaMetrics({ scrollHeight, minHeight, variant, isMobile, viewportHeight })`：
  - 若 `scrollHeight <= 0`（如 jsdom 无布局时 `scrollHeight === 0`），返回 `{ heightPx: null, maxHeightPx, overflowY: "hidden" }`，不写入 `0px` 高度破坏无布局测试环境。
  - `effectiveMin = Math.max(0, Math.ceil(minHeight))`
  - `effectiveMax = Math.max(effectiveMin, resolveComposerMaxHeight(variant, isMobile, viewportHeight))`
  - `measured = Math.ceil(scrollHeight)`
  - 若 `measured <= effectiveMin`：返回 `{ heightPx: null, maxHeightPx: effectiveMax, overflowY: "hidden" }`（清除内联 height，让原生 `rows={3}` 自然撑开，确保字体缩放或 padding 变化时基线自动跟随）。
  - 若 `measured <= effectiveMax`：返回 `{ heightPx: measured, maxHeightPx: effectiveMax, overflowY: "hidden" }`。
  - 否则（`measured > effectiveMax`）：返回 `{ heightPx: effectiveMax, maxHeightPx: effectiveMax, overflowY: "auto" }`。

### 4.2 `MessageInput.tsx` 中的测量与同步流程

在 `MessageInput.tsx` 中实现 `syncTextareaHeight()`：

1. 记录当前 `el.scrollTop`（避免重置 `height: auto` 时引起滚动位置跳动）。
2. 先将 `el.style.height = "auto"`，读取当前 `rows={3}` 基线高度：
   - 为准确拿到当前字体档位与 `variant` padding 下的 3 行基线高度，不需要硬编码像素：利用 `window.getComputedStyle(el)` 计算 `lineHeight * 3 + paddingTop + paddingBottom + borderTop + borderBottom`（在 `lineHeight` 为 `"normal"` 或 `NaN` 时按 `fontSize * 1.4` 估算；若 computedStyle 不可用则回退 `0`）。
3. 读取 `el.scrollHeight` 与 `window.innerHeight`，调用 `computeComposerTextareaMetrics(...)`。
4. 写回样式：
   - `el.style.height = metrics.heightPx === null ? "" : `${metrics.heightPx}px``
   - `el.style.overflowY = metrics.overflowY`
5. 若 `metrics.overflowY === "auto"`，恢复先前记录的 `el.scrollTop`；否则滚动位置自然归零。
6. 立即调用 `syncMirrorBox()` 同步行内链接镜像层的高度与滚动偏移。

触发时机：
- `useLayoutEffect([value, variant, isMobile, links])`：每次草稿文本、视图形态、移动端状态或链接变化时在绘制前同步重算，避免闪动。
- `ResizeObserver`（监听 `el` 宽度变化，而非仅监听高度变化）：当窗口拉窄/拉宽或侧栏拖拽导致 textarea 宽度变化、文本折行数改变时重算高度。注意在 `ResizeObserver` 回调中记录上一次 `lastWidthRef.current`，仅在 `Math.abs(el.clientWidth - lastWidthRef.current) > 0.5` 时触发 `syncTextareaHeight()`，避免自己改 `style.height` 引发 ResizeObserver 递归循环；无论宽度是否变化，都调用 `syncMirrorBox()`。
- `window.addEventListener("resize", ...)`：视口高度变化时重新按 `vh` 比例计算上限并重算高度。

### 4.3 `MainLayout.tsx` 首页居中容器安全兜底

当前 `MainLayout.tsx:933-939` 的首页容器为：

```tsx
isHomeEmpty
  ? "relative flex min-h-0 flex-1 flex-col items-center justify-center px-6 pb-12"
  : "relative flex min-h-0 min-w-0 flex-1 flex-col"
```

在 Flex 列布局中使用 `justify-center` + `overflow-y-auto` 时，若内容超出容器高度，顶部会被推到负坐标区域导致无法滚动看到。因此首页分支改为：

- 外层容器保留 `relative flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-6 py-8`（去掉 `justify-center`），内部把 `<HomeHero />` 与输入卡外层包裹在一个 `my-auto flex w-full max-w-3xl flex-col items-center` 的居中块中——或者更小改动：保持原有 React 子节点结构（**必须保持 `key="composer"` 在两套布局下位于同一层级，确保切换布局时不重挂 `MessageInput`**，见 `MainLayout.tsx:929-931` 注释！）。
- **关键不变量**：`MainLayout.tsx:929-931` 明确依赖 `isHomeEmpty` 与对话态下 `<div key="composer">` 是同一个父级 `<div>` 的直接子节点，否则从空会话发送第一条消息切到对话态时会卸载重挂 `MessageInput`，丢掉焦点与状态。
- 因此不新增包裹层，而是利用 Flex margin-auto 技巧在**不改变 DOM 层级**的前提下解决 `justify-center` 顶部裁切问题：
  - 首页父容器改为：`relative flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-6 pb-12 pt-6`（移除 `justify-center`）。
  - 首页 `<HomeHero />`（`HomeHero.tsx`）或外层加上 `mt-auto`（`MainLayout` 里给首页 `<HomeHero />` 传或保留原结构），`key="composer"` 外层在 `isHomeEmpty` 时加上 `mb-auto`：`isHomeEmpty ? "mb-auto w-full max-w-3xl" : "w-full px-4"`。
  - 效果：空间充足时 `HomeHero` 上方的 `mt-auto` 与 `composer` 下方的 `mb-auto` 将两者整体垂直居中（与原 `justify-center` 视觉一致）；空间不足时 auto margin 自动收缩为 0，顶部 `HomeHero` 紧贴 `pt-6`，用户可顺畅向下滚动看到完整输入卡与工具栏，且 `key="composer"` 仍是父级的直接子节点，绝不触发重挂！

### 4.4 既有测试与契约保护

- `MessageInput.tsx` 的 `data-composer-variant`、`data-testid="composer-card"`、`data-composer-toolbar`、`flex-col`、`border-line-strong`、`focus-within:border-fg-subtle`、chat 根节点不含 `px-` 等全部保持不动。
- `App.test.tsx:12245-12280` 对 `data-composer-inner` 与外层 `w-full px-4` 的断言仅测对话态（`!isHomeEmpty`），首页给外层加 `mb-auto` 不影响对话态任何类名，也不破坏 `key="composer"` 复用。

## 5. 验证标准

1. **单元测试（Vitest）**：
   - 新增 `desktop/src/lib/composerHeight.test.ts`：覆盖 `resolveComposerMaxHeight` 与 `computeComposerTextareaMetrics` 的全部分档（桌面 chat/home、移动 chat/home）、短文本回落、中等文本自动撑高、超长文本触顶切换 `overflowY: "auto"`、零/非法视口高度回退、jsdom `scrollHeight === 0` 安全返回 `null`。
   - 更新 `desktop/src/components/MessageInput.test.tsx`：
     - 模拟 `scrollHeight` 与 `window.innerHeight`，验证输入长文本时 `textarea.style.height` 自动增高、超限时夹逼到对应档位上限并设置 `overflowY: "auto"`、清空后恢复空内联高度与 `overflowY: "hidden"`；
     - 验证 `variant="home"` 上限高于 `variant="chat"`，`isMobile={true}` 上限低于桌面端；
     - 验证有行内链接时 `composer-mirror` 的 `style.height` 同步更新。
   - 运行 `cd desktop && npm test` 全量通过。
2. **类型检查与构建**：
   - `cd desktop && npm run build` 通过。
3. **真实浏览器几何校验与视觉验收**：
   - 扩展 `desktop/scripts/browser/home-page.tsx`（或 `composer-alignment.tsx`）支持注入长提示词 query 参数（例如 `?prompt=long`），使用真实 headless Chrome 实测：
     - 空态下 textarea 高度维持 3 行紧凑高度；
     - 长提示词下首页（`home`）textarea 高度显著增高且 `<= min(50vh, 460px)`，对话态（`chat`）textarea 高度增高且 `<= min(36vh, 320px)`，超出后出现内部滚动且外层无页面滚动条；
     - 极矮窗口下首页顶部 `HomeHero` 不会被裁切到负坐标。
   - 使用项目级 `ui-screenshot` skill 对首页空态、首页长提示词、对话态长提示词（深/浅双主题）截图视觉验收。
