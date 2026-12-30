# 会话选择栏与主会话区域极浅细滚动条设计（Subtle Thin Scrollbar）

日期：2026-12-31
状态：已确认

## 1. 背景与问题

桌面端目前两处高频纵向滚动容器均未定义自定义滚动条样式，完全依赖系统/浏览器原生滚动条（仅通过 `:root` 与 `[data-theme="light"]` 的 `color-scheme` 区分深浅色）：

- 会话选择栏列表滚动容器：`desktop/src/components/ThreadSidebar.tsx`（`<div ref={scrollRef} className="flex-1 overflow-y-auto">`）
- 主会话转录滚动容器：`desktop/src/components/ChatView.tsx`（`<div ref={setScroller} data-transcript-scroller="" className="min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-4 py-3 md:[scrollbar-gutter:stable_both-edges]">`）

原生滚动条在视觉上偏粗、颜色偏深，尤其在窄幅侧栏（默认 256px）和留白克制的居中正文列（`max-w-3xl`）旁显得厚重、抢戏。用户希望这两处滚动条**颜色更浅、粗细更细**，并在静止时以极浅形态常驻、悬停与拖拽时微亮以保持可抓取性。

## 2. 目标与非目标

### 目标

- 在 `desktop/src/index.css` 中定义双主题语义色 token（`--scrollbar-thumb`、`--scrollbar-thumb-hover`、`--scrollbar-thumb-active`）与专用工具类 `.subtle-scrollbar`。
- 仅在会话选择栏列表滚动容器（`ThreadSidebar.tsx`）和主会话转录滚动容器（`ChatView.tsx`）上启用 `.subtle-scrollbar`。
- 视觉与交互表现：
  - **常驻极浅 + 悬停微亮**：有内容溢出时以极低透明度细胶囊滑块常驻（轨道与拐角完全透明、不显示上下箭头按钮），hover 时略加深、active 拖拽时再略加深。
  - **更细的尺寸**：WebKit / Blink 引擎下滚动条盒宽 `6px`，滑块配 `1px solid transparent` 透明外框与 `background-clip: content-box`、全圆角（`9999px`），呈现 **4px 视觉粗细 + 两侧各 1px 呼吸边距 + 6px 指针热区**。
  - **跨引擎兼容**：WebKit / Blink（macOS WKWebView、Windows WebView2、Chrome、Safari、Edge）使用 `::-webkit-scrollbar*` 精确控制；Firefox 通过 `@supports not selector(::-webkit-scrollbar)` 回退到 `scrollbar-width: thin` 与 `scrollbar-color: var(--scrollbar-thumb) transparent`，避免 Chromium 121+ / WebKit 因同一元素同时声明标准属性而屏蔽 `::-webkit-scrollbar`。
  - **手机端隔离**：规则限定在 `html:not([data-mobile="true"])` 下，iOS 移动端保持原生叠加滚动条逐字节不变。
- 为侧栏滚动容器补齐稳定只读属性 `data-sidebar-scroller=""`（与主会话区 `data-transcript-scroller=""` 对齐），方便单测与验收脚本定位。

### 非目标

- 不全局覆盖 `*::-webkit-scrollbar`，不改动弹窗、设置页、代码块、子 agent 轨迹栏、旁支聊天面板或其他滚动容器的滚动条。
- 不改动 `ChatView.tsx` 滚动容器的普通块级布局约束（严禁加 `flex`/`flex-col`，保留 `md:[scrollbar-gutter:stable_both-edges]` 与既有注释）。
- 不改动 `ThreadSidebar.tsx` 内层 `data-thread-list-content` 的 `pr-4` 及虚拟/滚动逻辑。
- 不新增设置项、i18n 文案或 Rust 后端改动。

## 3. 详细设计

### 3.1 双主题颜色 Token（`desktop/src/index.css`）

沿用现有 `--surface` / `--panel` / `--composer-shadow` 的中性色体系（深色纯白透明阶、浅色 slate `rgb(15 23 42 / ...)` 透明阶）：

| Token | 深色主题（`:root`） | 浅色主题（`[data-theme="light"]`） | 用途 |
|---|---|---|---|
| `--scrollbar-thumb` | `rgb(255 255 255 / 0.14)` | `rgb(15 23 42 / 0.12)` | 静止态极浅滑块 |
| `--scrollbar-thumb-hover` | `rgb(255 255 255 / 0.26)` | `rgb(15 23 42 / 0.24)` | 悬停态微亮滑块 |
| `--scrollbar-thumb-active` | `rgb(255 255 255 / 0.36)` | `rgb(15 23 42 / 0.34)` | 拖拽按住态滑块 |

说明：
- 以上 token 仅用于滚动条滑块装饰，不进入正文 `themeContrast.test.ts` 的 `BACKGROUNDS`/`FOREGROUNDS` 文本对比度断言集合。
- 无需暴露进 `@theme inline`（不生成 Tailwind 颜色工具类，避免语义污染）。

### 3.2 `.subtle-scrollbar` CSS 规则（`desktop/src/index.css`）

```css
/*
 * 会话选择栏与主会话转录区的极浅细滚动条（仅桌面端与非移动 Web 生效）。
 *
 * - 限定 `html:not([data-mobile="true"])`：iOS 保持原生叠加滚动条逐字节不变。
 * - WebKit / Blink（macOS WKWebView、Windows WebView2、Chrome/Safari）走
 *   `::-webkit-scrollbar*`：总宽 6px，滑块用 1px 透明边框 + `background-clip: content-box`
 *   呈现 4px 视觉胶囊条与两侧 1px 呼吸边距，同时保留 6px 指针命中热区。
 * - 标准 `scrollbar-width` / `scrollbar-color` 必须放进
 *   `@supports not selector(::-webkit-scrollbar)`，否则 Chromium 121+ 与新版
 *   WebKit 会在检测到标准属性时屏蔽 `::-webkit-scrollbar*`，导致粗细与圆角失效。
 */
html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar {
  width: 6px;
  height: 6px;
}

html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-track,
html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-corner {
  background: transparent;
}

html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-button {
  display: none;
  width: 0;
  height: 0;
}

html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-thumb {
  background-color: var(--scrollbar-thumb);
  border-radius: 9999px;
  border: 1px solid transparent;
  background-clip: content-box;
}

html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-thumb:hover {
  background-color: var(--scrollbar-thumb-hover);
}

html:not([data-mobile="true"]) .subtle-scrollbar::-webkit-scrollbar-thumb:active {
  background-color: var(--scrollbar-thumb-active);
}

@supports not selector(::-webkit-scrollbar) {
  html:not([data-mobile="true"]) .subtle-scrollbar {
    scrollbar-width: thin;
    scrollbar-color: var(--scrollbar-thumb) transparent;
  }
}
```

### 3.3 组件接线

1. **`desktop/src/components/ThreadSidebar.tsx`**（约 2716 行）：
   - 原代码：`<div ref={scrollRef} className="flex-1 overflow-y-auto">`
   - 改后：`<div ref={scrollRef} data-sidebar-scroller="" className="subtle-scrollbar flex-1 overflow-y-auto">`
2. **`desktop/src/components/ChatView.tsx`**（约 2338-2349 行）：
   - 原代码：`className="min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-4 py-3 md:[scrollbar-gutter:stable_both-edges]"`
   - 改后：`className="subtle-scrollbar min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-4 py-3 md:[scrollbar-gutter:stable_both-edges]"`
   - 保持 `data-transcript-scroller=""`、普通块级容器、以及 `md:[scrollbar-gutter:stable_both-edges]` 不变。

### 3.4 受影响的文件

- `desktop/src/index.css`：新增深/浅色 `--scrollbar-thumb*` token 与 `.subtle-scrollbar` 规则。
- `desktop/src/components/ThreadSidebar.tsx`：列表滚动容器加 `data-sidebar-scroller=""` 与 `subtle-scrollbar`。
- `desktop/src/components/ChatView.tsx`：转录滚动容器加 `subtle-scrollbar`。
- `desktop/src/components/ThreadSidebar.test.tsx`：新增侧栏滚动容器 `data-sidebar-scroller` / `subtle-scrollbar` 类名断言，以及 `index.css` 中 `.subtle-scrollbar` 与 `--scrollbar-thumb*` / `@supports not selector(::-webkit-scrollbar)` / `html:not([data-mobile="true"])` 契约断言。
- `desktop/src/components/ChatView.test.tsx`：新增主会话转录滚动容器 `[data-transcript-scroller]` 携带 `subtle-scrollbar` 且保留 `overflow-y-auto` 与 `md:[scrollbar-gutter:stable_both-edges]` 的断言。
- `docs/project-management/desktop.md` 与 `docs/project-management/README.md`：实施完成后同步登记并更新计数。

## 4. 风险与边界

- **Chromium / WebKit 标准属性冲突**：若未来有人把 `scrollbar-width: thin` 移出 `@supports not selector(::-webkit-scrollbar)`，会导致 Chromium / WebView2 退化为默认粗细的原生细条并丢失 hover/active 状态；通过 `index.css` 契约单测锁住该隔离结构。
- **`scrollbar-gutter: stable both-edges` 居中对齐**：`ChatView` 的 `6px` 轨道宽度仍由 `both-edges` 对称预留，居中列 `max-w-3xl` 与底部输入卡严格对齐，且实测可通过 `test:browser:composer-alignment`、`test:browser:session-view`、`test:browser:transcript-window` 门禁验证。
- **macOS WKWebView 视觉差异**：headless Chrome 的滚动条渲染与原生 macOS WKWebView 存在差异（例如 WKWebView 叠加/常驻策略与合成层抗锯齿），Chrome 截图仅用于验证样式规则生效与布局无回归，不能替代原生 WKWebView 观感验收。

## 5. 验收

1. 单测：`cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx src/components/ChatView.test.tsx src/themeContrast.test.ts` 全绿。
2. 类型与构建：`cd desktop && npx tsc --noEmit && npm run build` 通过。
3. 浏览器几何门禁：
   - `cd desktop && npm run test:browser:session-view`
   - `cd desktop && npm run test:browser:transcript-window`
   - `cd desktop && npm run test:browser:composer-alignment`
4. 双主题截图（headless Chrome，viewport 宽 ≥ 900）：
   - `cd desktop && npm run shot -- --page session-view --theme light --viewport 1280x800`
   - `cd desktop && npm run shot -- --page session-view --theme dark --viewport 1280x800`
   - `cd desktop && npm run shot -- --page transcript-window --theme light --viewport 1280x800`
   - `cd desktop && npm run shot -- --page transcript-window --theme dark --viewport 1280x800`
   查看截图确认滚动条细、浅、透明轨道且居中布局无偏移（并说明需在 WKWebView 原生窗口复核实际观感）。
