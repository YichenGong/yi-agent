# 停止按钮方块图标微调为 10px 设计（Stop Square Icon 10px）

日期：2026-12-30
状态：已确认

## 1. 背景与问题

前序改动（[2026-12-30-stop-button-square-icon-size-design.md](./2026-12-30-stop-button-square-icon-size-design.md)）将停止按钮内的实心圆角方块从 8×8px 放大到了 12×12px（位于 16×16 的 `viewBox="0 0 16 16"` / `h-4 w-4` SVG 盒子中，外圈按钮保持 32×32px 圆形）。

实际观感上，12×12px 的方块在 32×32px 的圆内略显偏大、偏满。用户希望把方块边长缩小 2px，调整为 **10×10px**（居中于同一 16×16 SVG 盒子内，四周留白从 2px 增加到 3px），在「清晰可辨」与「圆内呼吸感」之间取得更均衡的比例。

全仓的方形停止按钮图标共有两处独立实现，必须同步调整以保持主会话与旁支会话一致：

- 主输入框：`desktop/src/components/MessageInput.tsx`（桌面与手机共用）
- 旁支输入框：`desktop/src/components/SideChatPanel.tsx`

## 2. 目标与非目标

### 目标

- 在不改动外圈按钮尺寸（保持 32×32px，`h-8 w-8`）和 SVG 盒子尺寸（保持 16×16px，`viewBox="0 0 16 16"`、`h-4 w-4`）的前提下，将两处静止态停止方块实体从 `12×12`（`x="2" y="2"`）缩小 2px 到 **`10×10`（`x="3" y="3"`）**。
- 保持正方形比例（宽、高同步减 2px，仍为正方形）与整数像素居中（`(16 - 10) / 2 = 3`，无亚像素模糊）。
- 主输入框与旁支输入框两处同步，单测与浏览器截图门禁同步更新。

### 非目标

- 不改外圈按钮尺寸（`h-8 w-8`、`rounded-full`）与工具栏布局。
- 不改 `MessageInput.tsx` 中 `stopping` 态的环形加载图标（保持 `h-4 w-4 shrink-0 animate-spin`，与发送按钮 `compacting` 态加载图标保持同尺寸）。
- 不改发送按钮、附加文件按钮、Mode / 模型控件、`TraceComposer` 文字型「停止任务」按钮、`ProcessDetail` 结束进程按钮。
- 不改颜色 token（`--stop-bg` / `--stop-hover` / `--stop-fg`）、i18n 文案（`input.stop` / `input.stopping`）、`aria-label` / `title` / `aria-busy` 契约，也不改任何交互行为。

## 3. 详细设计

### 3.1 静止态方块图标

两处实现（`MessageInput.tsx` 与 `SideChatPanel.tsx`）的静止态方块 SVG 统一改为：

```tsx
<svg viewBox="0 0 16 16" aria-hidden="true" className="h-4 w-4 shrink-0">
  <rect x="3" y="3" width="10" height="10" rx="2" fill="currentColor" />
</svg>
```

尺寸对照：

| 项 | 改前（12px） | 改后（10px） | 说明 |
|---|---|---|---|
| 外圈按钮 | `h-8 w-8`（32×32px） | `h-8 w-8`（32×32px） | 不变，工具栏占位零变化 |
| SVG 盒子 | `viewBox="0 0 16 16"`，`h-4 w-4`（16×16px） | `viewBox="0 0 16 16"`，`h-4 w-4`（16×16px） | 不变，1 user unit = 1 CSS px |
| 方块实体 | `width="12" height="12"`（12×12px） | `width="10" height="10"`（10×10px） | 边长缩小 2px，保持正方形 |
| 方块坐标 | `x="2" y="2"` | `x="3" y="3"` | `(16 - 10) / 2 = 3`，整数像素严格居中 |
| 方块圆角 | `rx="2"` | `rx="2"` | 保持 2px 整数圆角（占边长 20%，与最初 1.5/8 = 18.75% 接近） |

### 3.2 转圈图标（`stopping` 态，`MessageInput`）

`MessageInput.tsx` 的 `stopIcon` 在 `stopping === true` 时的环形加载 SVG（`viewBox="0 0 16 16"`、`h-4 w-4 shrink-0 animate-spin`）保持不变。

### 3.3 受影响的文件

- `desktop/src/components/MessageInput.tsx`：`stopIcon` 静止方块 `rect` 属性（`x`/`y`/`width`/`height`）与紧邻 `stopButton` 的注释说明。
- `desktop/src/components/SideChatPanel.tsx`：停止按钮内方块 `rect` 属性（`x`/`y`/`width`/`height`）。
- `desktop/src/components/MessageInput.test.tsx`：更新桌面端与手机端 Stop 方块尺寸断言（`x="3"`、`y="3"`、`width="10"`、`height="10"`），保留外圈 `h-8 w-8`、盒子 `h-4 w-4` 与 `stopping` 态断言。
- `desktop/src/components/SideChatPanel.test.tsx`：更新旁支停止按钮方块尺寸断言（`x="3"`、`y="3"`、`width="10"`、`height="10"`）。
- `docs/project-management/desktop.md` 与 `docs/project-management/README.md`：实施完成时同步登记并更新计数。

## 4. 风险与边界

- **工具栏对齐门禁**：外圈 32×32 与 SVG 盒子 16×16 均不变，对 `composer-alignment` 几何断言无影响；实施后仍执行 `npm run test:browser:composer-alignment` 确认无回归。
- **视觉验收局限**：headless Chrome 截图用于确认方块缩小 2px 且在圆内居中，不能替代原生 WKWebView 观感验收。
- **回归防线**：单测同时钉住 `x="3"`、`y="3"`、`width="10"`、`height="10"`、`rx="2"`、`viewBox="0 0 16 16"`、`h-4`/`w-4` 与外圈 `h-8`/`w-8`，防止后续误改导致偏移或回退。

## 5. 验收

- 单测：`cd desktop && npx vitest run src/components/MessageInput.test.tsx src/components/SideChatPanel.test.tsx` 全绿。
- 类型与构建：`cd desktop && npx tsc --noEmit && npm run build` 通过。
- 几何门禁：`cd desktop && npm run test:browser:composer-alignment` 通过。
- 截图（浅色 / 深色各一次）：

  ```bash
  cd desktop
  npm run shot -- --page composer-alignment --probe "probe.setDesktopSqueeze({ turnActive: true })" --theme light
  npm run shot -- --page composer-alignment --probe "probe.setDesktopSqueeze({ turnActive: true })" --theme dark
  ```

  确认停止按钮内方块相对 32px 圆形外圈比例适中、居中，且工具栏其余控件位置不变。
