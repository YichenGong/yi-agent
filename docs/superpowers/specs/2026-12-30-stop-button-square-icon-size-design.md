# 停止按钮方块图标放大设计（Stop Square Icon Size）

日期：2026-12-30
状态：已确认（用户选定方案 B）

## 1. 背景与问题

大模型运行期间，输入框主动作槽位上的停止按钮是一个 32×32 的圆形按钮，圆内居中画一个实心圆角方块。外圈尺寸与发送按钮完全一致，尺寸本身没有问题；问题出在内外比例——方块图标只有 12×12 的 SVG 盒子，盒子里的方块实体又只占 8×8，视觉上在 32px 的圆里显得过小、发虚，用户第一眼很难把它当成一个明确的「停止」符号。

同类停止图标在代码里有两处独立实现，形态完全相同（都是 12×12 盒子 + 8×8 方块）：

- 主输入框 `desktop/src/components/MessageInput.tsx`（桌面与手机共用，包含静止方块与「停止中…」转圈两种状态）。
- 旁支输入框 `desktop/src/components/SideChatPanel.tsx`（旁支运行中只显示停止按钮）。

两处必须同步调整，否则主会话和旁支的停止按钮会出现大小不一致。

## 2. 目标与非目标

### 目标

- 在**不改动外圈按钮尺寸**（保持 32×32，`h-8 w-8`）的前提下，把方块图标实体从 8px 放大到 12px，让停止符号在圆里更醒目。
- 双状态一致：「停止中…」的环形加载图标同步放大到与发送按钮的加载/箭头图标同一尺寸（16px），避免静止方块变大后、点击瞬间转圈反而变小。
- 主输入框与旁支输入框两处同步，视觉一致。
- 用单测与浏览器截图把「12px 方块」「外圈仍 32px」「工具栏几何无回归」钉住。

### 非目标

- 不放大外圈按钮（33px→36px 的方案 C 已否决）：那会让停止按钮比相邻的发送按钮大一圈，并在窄主列 / 右侧栏拖宽时多占 4px 工具栏宽度，牵动 `composer-alignment` 对齐门禁。
- 不改发送按钮、附加文件按钮、Mode / 模型控件的任何尺寸。
- 不改 `TraceComposer` 的文字型「停止任务」按钮、`ProcessDetail` 的结束进程按钮。
- 不改颜色变量（`--stop-bg` / `--stop-hover` / `--stop-fg`）、不改 i18n 文案、不改 `aria-label` / `title` / `aria-busy` 契约。
- 不改变任何交互行为（Stop 显示条件、`stopping` 禁用逻辑、点击回调）。

## 3. 详细设计

### 3.1 方块图标（静止态）

两处实现的 SVG 统一改为：

```tsx
<svg viewBox="0 0 16 16" aria-hidden="true" className="h-4 w-4 shrink-0">
  <rect x="2" y="2" width="12" height="12" rx="2" fill="currentColor" />
</svg>
```

尺寸换算：

| 项 | 改前 | 改后 | 效果 |
|---|---|---|---|
| SVG 盒子 | `viewBox 0 0 12 12`，`h-3 w-3`（12px） | `viewBox 0 0 16 16`，`h-4 w-4`（16px） | 与发送按钮 `h-4 w-4` 同盒子尺寸 |
| 方块实体 | `rect 8×8` / viewBox 12 → **8px** | `rect 12×12` / viewBox 16 → **12px** | 放大 1.5 倍 |
| 方块圆角 | `rx=1.5` / 8 → 1.5px | `rx=2` / 12 → 2px | 圆角比例基本不变（18.75% → 16.7%） |
| 方块到盒子边距 | 2/12 → 2px | 2/16 → 2px | 居中不变 |

外圈按钮类名保持不变（`flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-stop-bg ...`），因此工具栏中该槽位占位 32×32 不变，布局计算零变化。

### 3.2 转圈图标（`stopping` 态，`MessageInput`）

`MessageInput.tsx` 的 `stopIcon` 在 `stopping === true` 时渲染的环形加载 SVG，其类名从 `h-3 w-3 shrink-0 animate-spin` 改为 `h-4 w-4 shrink-0 animate-spin`，与旁边发送按钮 `compacting` 态的加载 SVG（`h-4 w-4 animate-spin`）对齐。SVG 自身（`viewBox="0 0 16 16"`、`strokeWidth={2}`、`circle r=5.5`）不改。

旁支 `SideChatPanel.tsx` 的 `stopping` 态沿用静止方块（仅 `disabled` + 文案变化），本设计不改变该行为，只改它渲染方块图标的尺寸。

### 3.3 受影响的文件

- `desktop/src/components/MessageInput.tsx`：`stopIcon` 的转圈 SVG 类名、静止方块 SVG 的 `viewBox` / 类名 / `rect` 属性。
- `desktop/src/components/SideChatPanel.tsx`：停止按钮内方块 SVG 的 `viewBox` / 类名 / `rect` 属性。
- `desktop/src/components/MessageInput.test.tsx`：补尺寸断言（桌面 / 手机 / `stopping` 三处）。
- `desktop/src/components/SideChatPanel.test.tsx`：补停止按钮图标尺寸断言。
- `docs/project-management/desktop.md` 与 `docs/project-management/README.md`：实施完成时同步登记并更新计数。

## 4. 风险与边界

- **工具栏对齐门禁**：外圈 32×32 不变，`composer-alignment` 的几何断言（按钮在卡片内、同一行、宽窄视口不溢出）预期不受影响；实施后仍要求跑一次 `npm run test:browser:composer-alignment` 确认。
- **视觉验收局限**：headless Chrome 截图只能证明方块变大、居中、与外圈比例正确，不能替代原生 WKWebView 观感验收。
- **红色回归防线**：单测断言方块 `rect` 的 `width`/`height` 为 `12`、`rx` 为 `2`、`viewBox` 为 `0 0 16 16`、SVG 类名含 `h-4` 与 `w-4`，并断言外圈按钮类名仍含 `h-8` 与 `w-8`。回退任一项即红。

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

  确认停止按钮在圆内居中、方块明显大于改前，且工具栏其余控件位置不变。
