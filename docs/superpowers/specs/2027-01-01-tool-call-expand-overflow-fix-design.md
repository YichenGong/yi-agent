# 会话主画面展开 ToolCall 内容超出视口边界修复设计

## 1. 背景与问题

在桌面端会话主画面（`ChatView`）中，当用户展开任意 `ToolCallCard` 查看其 `Input`（JSON 入参）或 `Result`（工具输出）时，卡片整体或内部文本存在超出主会话内容列（`max-w-3xl`）乃至超出主会话画面右边界、被外层滚动容器裁切的问题；同时大入参（例如 `write` / `edit` 工具写入长文件）在展开时会将主画面纵向无限撑长。

逐层排查主会话 DOM 链路（`[data-transcript-scroller]` -> `[data-transcript-content]` -> `TurnProcessFold` -> `[data-turn-process-body]` -> `ChatItem` -> `ToolCallCard` -> `<pre>`），确认存在三处叠加根因：

1. **`TurnProcessFold` 外壳缺少宽度约束（最直接的横向溢出源）**：
   - `desktop/src/components/TurnProcessFold.tsx:144` 在 `[data-transcript-content]`（`flex flex-col`）的直接子项上仅写了 `className="mt-6 mb-1 self-start"`，**没有 `w-full`、`min-w-0` 和 `max-w-full`**。
   - 在 CSS Flexbox 列布局中，`align-self: flex-start` 且无宽度上限的容器会按子内容的 `max-content` 尺寸扩张；其子容器 `[data-turn-process-body]`（第 193 行）同样缺少 `min-w-0 max-w-full`。
   - 一旦内部展开的 `ToolCallCard` 含有较长的单行文本（即便包含空格，如长命令行、长 JSON 字段或日志输出），`max-content` 宽度就会将 `TurnProcessFold` 横向撑破 `[data-transcript-content]`（768px）与主会话列宽，右侧内容被 `[data-transcript-scroller]` 的 `overflow-x-hidden` 直接裁切。
   - 同类组件 `ReasoningBlock` 此前已遇到过相同的 `self-start` 宽度失控问题，并改为 `w-full` + `max-w-*` + `[overflow-wrap:anywhere]`。
2. **`ChatItem` 行包裹层缺少 `min-w-0`**：
   - `desktop/src/components/ChatView.tsx:349` 的行包裹元素 `<div className="flex shrink-0 flex-col">` 未声明 `min-w-0 max-w-full`。在平铺模式（`collapsibleTurnProcess={false}`，如旁支视图或独立行）与折叠体内，若子项的 `min-width: auto` 被不可折断的长词撑大，会向上撑破 flex 列。
3. **`ToolCallCard` 自身与展开 `<pre>` 区块缺少防御性约束**：
   - `desktop/src/components/ToolCallCard.tsx:243` 的卡片根容器缺少 `min-w-0 max-w-full overflow-hidden`；展开区（第 294 行）与 Input/Result 包裹层（第 324、339 行）缺少 `min-w-0`。
   - Input `<pre>`（第 328 行）仅写了 `overflow-x-auto whitespace-pre-wrap`，**缺少 `break-words [overflow-wrap:anywhere] max-w-full`**，导致无空格长串（长路径、URL、base64、压缩 JSON）无法在词内折行，并且**缺少 `max-h-64 overflow-y-auto`**，展开大 `write`/`edit` 入参时纵向无限拉长（与第 344 行 Result `<pre>` 的 `max-h-64 overflow-y-auto` 不一致）。
   - Result `<pre>`（第 344 行）仅写了 `break-words`（`overflow-wrap: break-word`），未写 `[overflow-wrap:anywhere]` 与 `max-w-full`。在 CSS 规范中，`overflow-wrap: break-word` 不缩减元素的 `min-content` 宽度，只有 `overflow-wrap: anywhere` 才会在计算最小固有宽度时允许任意字符处断行，防止撑破父级 flex 容器。
   - 截断错误提示（第 296-322 行）与 `ToolImage` 错误提示（第 163 行）也缺少 `break-words [overflow-wrap:anywhere]`。

## 2. 目标与非目标

### 目标
- **横向永不溢出**：无论在宽屏（主列 `max-w-3xl` = 768px）、三栏并开窄主列（380px–520px）还是移动端窄屏下，无论 `ToolCallCard` 位于 `TurnProcessFold` 内还是平铺转录流中，展开含长行、长路径、长 URL、base64 或大 JSON 的 `Input` / `Result` 时，卡片与内容严格约束在主会话内容列宽度之内，绝不超出 `[data-transcript-content]` 与 `[data-transcript-scroller]` 的右边界。
- **纵向有界滚动**：`ToolCallCard` 的 `Input` `<pre>` 与 `Result` `<pre>` 统一使用 `max-h-64 overflow-y-auto`，大入参展开时在区块内独立滚动，不把整页主会话纵向撑爆、不把 `Result` 顶出几屏之外。
- **折叠态观感不变**：`TurnProcessFold` 的顶部触发按钮仍为 `inline-flex max-w-full` 左对齐，点击热区与视觉样式保持既有设计，不产生额外背景或边框。
- **保持既有行为与性能**：不破坏 `ToolCallRow` 的 `memo` 稳定性、不改变 `data-item-id` / `data-item-index` / `data-transcript-region` / `data-turn-process-fold` 属性归属、不破坏虚拟窗口测量（`transcriptGeometry`）。

### 非目标
- 不改变 `ToolCallCard` 的信息架构、字段排版（Input / Images / Result 顺序）或交互逻辑（展开/收起、按需 `onLoadFullItem` 加载）。
- 不修改后端协议、JSON 序列化策略或 `compactToolCalls` 截断阈值。
- 不修改主会话外层滚动容器 `[data-transcript-scroller]` 的块级滚动结构（保留既有针对 macOS WKWebView `scrollbar-gutter` 的块级约束）。

## 3. 核心设计

### 3.1 `TurnProcessFold`：从 `self-start` 改为有界全宽容器

文件：`desktop/src/components/TurnProcessFold.tsx`

- 外壳容器（第 144 行）：
  - 原：`className="mt-6 mb-1 self-start"`
  - 改：`className="mt-6 mb-1 w-full min-w-0 max-w-full"`
  - 说明：外层铺满 `[data-transcript-content]` 宽度并封顶 `max-w-full`、`min-w-0`；顶部折叠按钮本身已是 `inline-flex max-w-full`，视觉上仍紧贴左侧文字自然宽度，同时展开态下的过程内容（`ToolCallCard`、`ReasoningBlock`、`AgentMessage`）获得稳定且有界的列宽，不再因 `self-start` 的 `max-content` 行为被长文本撑出主画面。
- 过程内容容器 `[data-turn-process-body]`（第 193 行）：
  - 原：`className="mt-1 ml-2 border-l border-line pl-2.5"`
  - 改：`className="mt-1 ml-2 min-w-0 max-w-full border-l border-line pl-2.5"`

### 3.2 `ChatItem`：行级容器增加 `min-w-0 max-w-full`

文件：`desktop/src/components/ChatView.tsx`

- `ChatItem` 外壳（第 349 行）：
  - 原：`className="flex shrink-0 flex-col"`
  - 改：`className="flex min-w-0 max-w-full shrink-0 flex-col"`
  - 说明：在折叠态内部与平铺模式（`collapsibleTurnProcess={false}`）下同时阻断子元素 `min-width: auto` 向上传递，且不影响子项（如用户气泡 `self-end`、来信气泡 `self-start`、notice `self-center`）的既有对齐方式。

### 3.3 `ToolCallCard`：全链路宽度防御 + Input/Result 双向有界

文件：`desktop/src/components/ToolCallCard.tsx`

- 卡片根容器（第 243 行）：
  - 原：`className="my-1.5 rounded-lg border border-line/80 bg-panel/45 transition-colors hover:border-line-strong/80"`
  - 改：`className="my-1.5 min-w-0 max-w-full overflow-hidden rounded-lg border border-line/80 bg-panel/45 transition-colors hover:border-line-strong/80"`
- 头部按钮（第 249 行）：
  - 原：`className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left text-xs hover:bg-raised/40"`
  - 改：`className="flex w-full min-w-0 items-center gap-2 px-2.5 py-1.5 text-left text-xs hover:bg-raised/40"`
- 展开区容器（第 294 行）：
  - 原：`className="space-y-2 border-t border-line px-3 py-2"`
  - 改：`className="min-w-0 space-y-2 border-t border-line px-3 py-2"`
- `truncated` 状态提示区（第 296 行）：
  - 原：`className="text-xs text-fg-subtle"`
  - 改：`className="min-w-0 break-words [overflow-wrap:anywhere] text-xs text-fg-subtle"`
- `Input` 分组（第 324、328 行）：
  - 包裹 `<div>` 增加 `className="min-w-0"`。
  - `<pre>`：
    - 原：`className="overflow-x-auto rounded bg-surface p-2 font-mono text-xs whitespace-pre-wrap text-fg-muted"`
    - 改：`className="max-h-64 max-w-full overflow-x-auto overflow-y-auto break-words [overflow-wrap:anywhere] rounded bg-surface p-2 font-mono text-xs whitespace-pre-wrap text-fg-muted"`
- `ToolImage` 错误提示（第 163 行）与图片容器（第 333 行）：
  - 错误提示增加 `break-words [overflow-wrap:anywhere]`；图片容器增加 `min-w-0`。
- `Result` 分组（第 339、344 行）：
  - 包裹 `<div>` 增加 `className="min-w-0"`。
  - `<pre>`：
    - 原：`className="max-h-64 overflow-x-auto overflow-y-auto break-words rounded bg-surface p-2 font-mono text-xs whitespace-pre-wrap text-fg-muted"`
    - 改：`className="max-h-64 max-w-full overflow-x-auto overflow-y-auto break-words [overflow-wrap:anywhere] rounded bg-surface p-2 font-mono text-xs whitespace-pre-wrap text-fg-muted"`

### 3.4 边界条件与行为矩阵

| 场景 | 预期行为 |
|---|---|
| `TurnProcessFold` 内展开 `ToolCallCard`，`input` 含超长命令行（带空格，> 300 字符） | 卡片严格保持在 `[data-turn-process-body]` 内，不超出 `[data-transcript-content]` 右边界 |
| `TurnProcessFold` 内展开 `ToolCallCard`，`input` 或 `result` 含超长无空格 token（如 400 字符连续路径 / URL / base64） | `[overflow-wrap:anywhere]` 在列宽内折行，不撑破卡片，也不出现右侧裁切 |
| `write` / `edit` 工具的 `input` 含数百行代码 | Input `<pre>` 高度封顶 `max-h-64` 并内部纵向滚动，`Result` 与后续消息保持可达 |
| 窄主会话列（同时打开左右侧栏，主列宽 ~420px）或移动端（~375px） | 展开卡片的 `getBoundingClientRect().right <= content.getBoundingClientRect().right`，`scroller.scrollWidth <= scroller.clientWidth` |
| 平铺模式（`collapsibleTurnProcess={false}`，如旁支聊天）展开含超长入参的 `ToolCallCard` | `ChatItem` 与 `ToolCallCard` 的 `min-w-0 max-w-full` 同样防止溢出 |
| `TurnProcessFold` 处于折叠态 | 顶部折叠按钮左对齐、文案与图标样式不变，不改变 `data-turn-process-fold` / `data-collapsed` 契约 |

## 4. 验证策略

1. **组件单元测试（Vitest + jsdom）**：
   - `desktop/src/components/TurnProcessFold.test.tsx`：验证外壳使用 `w-full min-w-0 max-w-full`（不再使用无界 `self-start`），且 `[data-turn-process-body]` 具备 `min-w-0 max-w-full`；保留 `mt-6`、`mb-1` 及所有属性契约。
   - `desktop/src/components/ToolCallCard.test.tsx`：验证卡片根容器具备 `min-w-0 max-w-full overflow-hidden`，Input `<pre>` 与 Result `<pre>` 均具备 `max-h-64`、`max-w-full`、`overflow-y-auto`、`overflow-x-auto`、`break-words`、`[overflow-wrap:anywhere]`。
   - `desktop/src/components/ChatView.test.tsx`：验证渲染的 `[data-item-id]` 行容器具备 `min-w-0 max-w-full`。
2. **真实浏览器几何与视觉验证（headless Chrome）**：
   - 扩展 `desktop/scripts/browser/turn-process-fold.tsx`（或新增展开态含超长 `ToolCallCard` 的用例），使用 `cd desktop && npm run shot -- --page turn-process-fold --viewport 900x900` 截图并人工/工具视觉检查，确保展开的 `ToolCallCard`（含超长有空格命令与超长无空格 token）在桌面宽屏与窄屏下均无横向溢出或右侧裁切。
3. **前端与仓库门禁**：
   - `cd desktop && npx tsc --noEmit && npm test`
   - `cd yi-agent-rs && just desktop-check && just ci-fast`
