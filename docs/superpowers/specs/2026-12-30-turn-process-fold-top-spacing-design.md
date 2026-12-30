# 回合执行过程折叠条上方留白设计（TurnProcessFold Top Spacing）

日期：2026-12-30
状态：已确认

## 1. 背景与问题

在开启 `collapsible_turn_process` 的对话视图中，用户发出消息后，紧随其后渲染的是本回合的可折叠执行过程容器 `TurnProcessFold`（例如「正在执行 · 已耗时 58 分 58 秒 172 次工具调用」「已完成开发工作 · 耗时 …」「查看执行过程（N 步）」）。

当前间距计算如下（`ChatView.tsx` 外层 `data-transcript-content` 为 `flex flex-col`，flex 子项外边距不折叠）：

- 普通用户消息气泡（`ChatView.tsx` `userMessage`）外边距为 `my-1`（下边距 `4px`）；
- `TurnProcessFold` 外壳（`desktop/src/components/TurnProcessFold.tsx` `[data-turn-process-fold]`）外边距为 `my-1`（上边距 `4px`），内部顶部按钮仅 `py-0.5`（`2px`），没有 `.prose` 段落自带的 `1.25em`（`20px`）段前距；
- 两者相加，用户气泡底边到折叠条顶边仅有 `8px`，视觉上「正在执行 · 已耗时 …」几乎贴在用户消息气泡下方，缺乏呼吸感与层次分隔。

对比之下，普通助手回复 `AgentMessage` 紧跟在用户气泡下方时，拥有 `4px`（用户气泡 `mb-1`）+ `4px`（`AgentMessage` `mt-1`）+ `20px`（`.prose p` `margin-top: 1.25em`）= `28px` 的视觉空隙，相当于一整行空白。

## 2. 目标与非目标

### 目标

- 在 `TurnProcessFold` 外壳上方留出**一行空白**，与上方用户消息内容形成清晰的视觉分隔。
- 间距口径与正文体系对齐：外壳上边距由 `my-1` 改为 `mt-6 mb-1`（`mt-6` = `1.5rem` = `24px`，恰等于正文 `text-base leading-normal` 的单行行高；叠加上方用户气泡的 `mb-1` `4px` 后，视觉间距恰好为 `28px`，与普通 `AgentMessage` 首段上方的视觉间距完全一致）。
- 覆盖 `TurnProcessFold` 的全部形态：进行中（`isActive = true`）、已完成有耗时、已完成步数兜底，以及折叠态与展开态。
- 保持 `TurnProcessFold` 下边距不变（`mb-1`），不改变折叠条与下方最终答复 `AgentMessage` 之间的间距。
- 同步更新浏览器截图夹具 `desktop/scripts/browser/turn-process-fold.tsx`，在折叠条上方补充代表性用户气泡，以便直观截屏验收浅色/深色主题下的留白效果。

### 非目标

- 不改动用户消息气泡（`userMessage` / `IncomingSessionBubble`）自身的外边距——避免影响未启用 `collapsible_turn_process` 时的平铺布局，或影响没有过程区的回合（用户气泡直接跟 `AgentMessage`）。
- 不改动 `TurnProcessFold` 内部任何交互、文案（i18n）、字号、颜色、左侧细竖线（`mt-1 ml-2 border-l border-line pl-2.5`）及底部收起按钮样式。
- 不改动任何 DOM 契约属性（`data-turn-process-fold`、`data-collapsed`、`data-turn-process-top-toggle`、`data-turn-process-bottom-toggle`、`aria-expanded`，且绝不输出 `data-item-id` / `data-item-index` / `data-transcript-region`）。
- 不改动 `ChatView.tsx` 的窗口化、锚点滚动或 `turnProcessGroup.ts` 分组逻辑。

## 3. 详细设计

### 3.1 `TurnProcessFold` 外壳上边距

在 `desktop/src/components/TurnProcessFold.tsx` 中，将 `[data-turn-process-fold]` 根节点的类名从：

```tsx
className="my-1 self-start"
```

调整为：

```tsx
className="mt-6 mb-1 self-start"
```

间距对比：

| 相邻组合 | 改前间距 | 改后间距 | 说明 |
|---|---|---|---|
| 普通用户气泡 (`mb-1` 4px) → `TurnProcessFold` | 8px (`4 + 4`) | **28px** (`4 + 24`) | 与「用户气泡 → `AgentMessage` 首段 (`4 + 4 + 20 = 28px`)」对齐，视觉上恰为一行空白 |
| 跨会话来信气泡 (`mb-1.5` 6px) → `TurnProcessFold` | 10px (`6 + 4`) | **30px** (`6 + 24`) | 同样具备一行空白分隔 |
| `TurnProcessFold` → 最终答复 `AgentMessage` | `mb-1` (4px) + `AgentMessage` | 不变 | 仅改上边距，不扩大折叠条与最终答复之间的空隙 |

说明：`mt-6` 使用 Tailwind 标准间距 token（`1.5rem` = `24px`），不引入任意值（arbitrary value），在桌面与移动端（`px-4 py-3` 转录容器内）均表现一致。

### 3.2 浏览器视觉夹具更新

`desktop/scripts/browser/turn-process-fold.tsx` 当前三个 `<section>` 均直接以 `<TurnProcessFold>` 开头，无法在截图中核对折叠条与上方用户内容的间距。

在三个 `<section>` 中各补入一条与 `ChatView.tsx` 同样式的模拟用户消息气泡（`my-1 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap text-white`）置于 `<TurnProcessFold>` 之前，使 `npm run shot -- --page turn-process-fold` 可直接验收「用户消息 ↔ 一行空白 ↔ 折叠条」在已折叠、已展开、进行中三种状态下的浅色与深色观感。

### 3.3 受影响的文件

- `desktop/src/components/TurnProcessFold.tsx`：外壳 `className` 由 `my-1 self-start` 改为 `mt-6 mb-1 self-start`。
- `desktop/src/components/TurnProcessFold.test.tsx`：新增外壳上边距回归测试，断言 `mt-6`、`mb-1` 存在且不再使用 `my-1`（覆盖进行中/已完成与折叠/展开态）。
- `desktop/scripts/browser/turn-process-fold.tsx`：在每个演示回合的 `<TurnProcessFold>` 上方加入用户消息气泡以便截图验收。
- `docs/project-management/desktop.md` 与 `docs/project-management/README.md`：实施完成时同步登记并更新计数。

## 4. 风险与边界

- **跨窗口边界场景**：当一个极长展开回合的用户消息已被窗口化卸载、`TurnProcessFold` 成为挂载区首项时，`mt-6` 仅会在顶部 spacer 下方多出 20px，不影响滚动定位与虚拟高度估算（滚动测量层仅采集带 `data-item-id` 的 `ChatItem` 节点）。
- **回归防线**：单测直接断言 `[data-turn-process-fold]` 包含 `mt-6` 与 `mb-1` 且不含 `my-1`，任何误改回 `my-1` 的改动都会立即失败。
- **视觉验收局限**：headless Chrome 截图用于确认留白比例与深浅主题观感，不能替代 macOS WKWebView 原生验收。

## 5. 验收

- 单测：`cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx src/components/ChatView.test.tsx` 全绿。
- 类型与构建：`cd desktop && npx tsc --noEmit && npm run build` 通过。
- 截图（浅色 / 深色各一次）：

  ```bash
  cd desktop
  npm run shot -- --page turn-process-fold --theme light
  npm run shot -- --page turn-process-fold --theme dark
  ```

  确认已折叠、已展开、进行中三种形态下，折叠条上方均与用户气泡保持清晰的一行空白，且折叠条与下方正文间距无异常。
