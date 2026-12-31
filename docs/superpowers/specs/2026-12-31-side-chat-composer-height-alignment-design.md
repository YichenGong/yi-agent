# Side Chat 对话框高度对齐主对话框设计（Side Chat Composer Height Alignment）

日期：2026-12-31
状态：已确认

## 1. 背景与根因

桌面端并排打开右侧 `SideChatPanel` 时，虽然底部 41px 状态栏（`StatusBar` 与 `[data-side-chat-footer]`）已经齐平，但左右两栏紧贴底栏上方的**输入卡片（对话框）**高度明显不一致：侧边聊天输入框比主输入框矮约 15–20px，导致两张并排卡片的顶缘错位、视觉失衡。

### 根因定位

逐层对比主输入框（`desktop/src/components/MessageInput.tsx`，`variant="chat"`）与侧边聊天输入框（`desktop/src/components/SideChatPanel.tsx`）：

| 层级 | 主输入框（`MessageInput` chat） | 侧边聊天输入框（`SideChatPanel`） | 高度差异 |
|---|---|---|---|
| 底栏顶缘到输入卡底缘 | `pb-3`（12px） | `pb-3`（12px） | 0px（已对齐） |
| 卡片外框 | `border`（上下共 2px） | `border`（上下共 2px） | 0px |
| 卡片内部布局 | `<div className="relative flex flex-col">`（textarea 为 flex 子项，无基线缝隙） | 无 `flex flex-col`（`<textarea>` 默认 `display: inline-block`，在浏览器中产生约 4–5px 基线 descender 缝隙） | ~+4–5px（且随字体漂移） |
| `<textarea>` 基线行数 | `rows={3}`（3 × 20px + `pt-2.5` 10px + `pb-1` 4px = 74px） | `rows={2}`（2 × 20px + `pt-2.5` 10px + `pb-1` 4px = 54px） | **-20px** |
| 自动增高逻辑 | 接入 `computeComposerTextareaMetrics` + `measureTextareaMinHeight(el, 3)`（`variant: "chat"`） | 无自动增高逻辑，超过 2 行直接出现内部滚动条 | 输入多行时进一步分叉 |
| 底部工具栏 | `px-3 pb-2.5` + `h-8 w-8` 动作按钮（单行 42px） | `px-3 pb-2.5` + `h-8 w-8` 动作按钮（单行 42px） | 0px |

综上，空态/基线态下主输入卡片总高 `2 + 74 + 42 = 118px`，而侧边聊天输入卡片仅有约 `103px`（`rows={2}` 少 20px，叠加 `inline-block` 非确定性基线缝隙 ~5px），导致两张卡片高度与顶缘明显对不齐。

## 2. 目标与非目标

### 目标

- 使桌面端 `SideChatPanel` 的输入卡片在基线态（空稿或 `<= 3` 行文本、无待发引用卡片、主输入工具栏单行）下，与主输入框（`MessageInput` `variant="chat"`）**高度完全一致且上下缘严格齐平**：
  - `deltaHeight === 0`
  - `deltaTop === 0`
  - `deltaBottom === 0`
- 统一 `SideChatPanel` 输入卡片结构与高度计算规则：
  - 为侧边输入卡片添加稳定测试/探针标识 `data-testid="side-composer-card"` 与 `flex flex-col` 布局，消除 `<textarea>` 默认 `inline-block` 的基线 descender 缝隙。
  - 将 `SideChatPanel` 的 `<textarea>` 从 `rows={2}` 调整为 `rows={3}`，与主输入框共享完全相同的 3 行基线高度。
  - 复用 `desktop/src/lib/composerHeight.ts` 的 `measureTextareaMinHeight(el, 3)` 与 `computeComposerTextareaMetrics({ ..., variant: "chat", isMobile: false })`，使侧边聊天输入框在输入多行文本、窗口缩放、右栏拖拽改变宽度、以及从隐藏标签切回 `side_chat` 标签时，拥有与主输入框一致的自动增高与封顶滚动行为。
- 补齐单元测试（`desktop/src/components/SideChatPanel.test.tsx`）与真实浏览器几何/截图验证（`desktop/scripts/browser/quote-side-chat.tsx`），在深浅色主题下核验 `deltaHeight === 0`、`deltaTop === 0`、`deltaBottom === 0`。

### 非目标

- **不**在两栏各自处于不同动态状态时强行联动撑高另一栏（例如：主栏有附件/引用芯片或输入 6 行长文本时，不反向拉高空的侧边输入框；侧边栏有待发引用卡片或输入长文本时，也不反向拉高主输入框；主列被拖至 `< 480px` 触发 `@max-[480px]/main` 工具栏换行时，不强行给侧边栏加空白行）。对齐的目标是**相同基线状态下的结构与几何完全一致**以及**相同的多行增高曲线**。
- **不**改动主输入框 `MessageInput.tsx` 的高度、行数或工具栏布局。
- **不**移除 `SideChatPanel.tsx:239` 既有的输入区顶部分隔线（`border-t border-line`），也不改动 `[data-side-chat-footer]`（41px 底栏）。
- **不**改动移动端 side chat 布局、i18n 文案或 Rust 后端。

## 3. 详细设计

### 3.1 `SideChatPanel` 输入卡片结构与自动增高（`desktop/src/components/SideChatPanel.tsx`）

1. **卡片容器与基线行数**：
   - 将 `.composer-card-surface` 容器更新为：
     ```tsx
     <div
       data-testid="side-composer-card"
       className="composer-card-surface flex flex-col rounded-2xl border border-line bg-surface transition-colors focus-within:border-line-strong"
     >
     ```
   - 将 `<textarea data-testid="side-chat-input" ... />` 的 `rows={2}` 改为 `rows={3}`。
   - 保持 `px-3.5 pb-1 pt-2.5 text-sm` 与底部工具栏 `px-3 pb-2.5` + `h-8 w-8` 动作按钮不变，使其与 `MessageInput`（`variant="chat"`）每一层像素完全对应：
     - 外层容器底部留白：`pb-3`（12px）
     - 卡片边框：`border`（2px）
     - 文本区：`rows={3}` + `text-sm` + `pt-2.5 pb-1`（74px）
     - 工具栏：`h-8`（32px）+ `pb-2.5`（10px）= 42px
     - 总高 = `2 + 74 + 42 = 118px`，底缘距底栏 12px，顶缘距底栏 130px，与主输入卡逐像素一致。

2. **复用 `composerHeight.ts` 实现自动增高**：
   - 引入 `useLayoutEffect` 与 `computeComposerTextareaMetrics`、`measureTextareaMinHeight`（来自 `../lib/composerHeight`）。
   - 定义 `syncTextareaHeight`：
     ```ts
     const syncTextareaHeight = () => {
       const el = inputRef.current;
       if (!el) return;
       const prevScrollTop = el.scrollTop;
       el.style.height = "auto";
       const minHeight = measureTextareaMinHeight(el, 3);
       const viewportHeight = typeof window !== "undefined" ? window.innerHeight : 0;
       const metrics = computeComposerTextareaMetrics({
         scrollHeight: el.scrollHeight,
         minHeight,
         variant: "chat",
         isMobile: false,
         viewportHeight,
       });
       el.style.height = metrics.heightPx === null ? "" : `${metrics.heightPx}px`;
       el.style.overflowY = metrics.overflowY;
       if (metrics.overflowY === "auto") {
         el.scrollTop = prevScrollTop;
       }
     };
     ```
   - 通过 `syncTextareaHeightRef` 保持最新回调引用：
     - `useLayoutEffect(() => { syncTextareaHeight(); }, [text, active, side?.sideId]);`
       - 依赖 `active` 是必要的：`ThreadDetailPanel` 保活 `side_chat` 标签，切走其他标签时容器带 `hidden`（`display: none`），切回 `active === true` 时需立刻按真实宽度重测高度。
     - `useEffect` 注册 `window.addEventListener("resize", ...)` 与 `ResizeObserver`（监听 `inputRef.current` 宽度变化 `Math.abs(width - lastWidthRef.current) > 0.5` 时触发重测），卸载时正确清理监听器与 observer。

### 3.2 测试与可视化验收方案

1. **组件单元测试（`desktop/src/components/SideChatPanel.test.tsx`）**：
   - 断言 `[data-testid="side-composer-card"]` 存在且包含 `flex`、`flex-col` 类，且 `[data-testid="side-chat-input"]` 的 `rows === 3`。
   - 断言自动增高三段行为（参考 `MessageInput.test.tsx` 的 `mockTextareaLayout` 方式）：
     - `scrollHeight <= minHeight` 时重置回原生 `rows={3}`（`style.height === ""`、`style.overflowY === "hidden"`）；
     - `minHeight < scrollHeight <= maxHeight` 时扩展到 `scrollHeight`（`style.height === "${scrollHeight}px"`、`style.overflowY === "hidden"`）；
     - `scrollHeight > maxHeight` 时封顶到 `min(floor(innerHeight * 0.36), 320)` 并开启内部滚动（`style.overflowY === "auto"`）。
   - 断言 `active` 从 `false` 切为 `true` 时重新同步高度。

2. **浏览器几何与视觉夹具（`desktop/scripts/browser/quote-side-chat.tsx`）**：
   - 在 `window.quoteProbe` 上新增 `composerAlignment()` 方法，测量 `[data-testid="composer-card"]` 与 `[data-testid="side-composer-card"]` 的 `top`、`bottom`、`height` 及三项差值 `deltaTop`、`deltaBottom`、`deltaHeight`。
   - 使用 `cd desktop && npm run shot -- --page quote-side-chat --viewport 1200x760` 配合 `window.quoteProbe.sideOpen()`（无待发引用卡片的基线态）在深色与浅色主题下截图目检并验证：
     - `deltaHeight === 0`
     - `deltaTop === 0`
     - `deltaBottom === 0`
     - 同步确认 `footerAlignment().deltaTop === 0` 未回归。
