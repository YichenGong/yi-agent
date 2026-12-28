# 会话划词引用、批注附件与右侧并排侧边聊天设计

- 日期：2026-12-28
- 状态：待评审
- 涉及范围：`yi-agent-app-server`（协议、输入解析、Prompt 拼装、SQLite 持久化）、`desktop`（划词气泡、非侵入式高亮与评论浮层、引用附件芯片、历史引用卡片、右侧并排侧边聊天面板）

---

## 1. 背景与目标

在长对话中，用户经常需要针对 AI 回复或自己历史消息中的某一段话做两类高频动作：

1. **精准引用并附带批注继续主对话**：无需手动复制粘贴，直接把选中的原文片段作为结构化附件加入当前输入框，并可选择性地在原文旁边写下针对该片段的评论/修改要求；发送后由大模型准确理解「引用原文 + 批注 + 本轮指令」的关系，且在历史消息气泡中保留可回溯高亮的结构化卡片。
2. **在不离开主对话上下文的前提下旁路深挖**：选中某段话后一键在右侧并排面板中进入 `/side` 旁支会话，一边对照左侧主会话原文，一边在右侧独立追问与多轮互动，不污染主会话上下文。

### 核心目标

- 在主会话的 **AI 回复正文（`AgentMessage`）与用户消息正文（`UserMessage`）** 内支持划词弹出双动作悬浮气泡（「添加到对话」|「在侧边聊天中提问」）。
- 点击「添加到对话」后：
  - 该选区立即成为当前输入框的一条**引用附件**（支持同一次发送前添加多条）；
  - 原文片段保持淡色高亮，并在其旁弹出**可选评论编辑框**（含删除图标按钮、取消按钮、保存按钮）；
  - 点击输入框里的引用附件芯片时，自动滚动并强调高亮原文对应片段，同时在旁弹出评论编辑框供查看、编辑或删除；
  - 发送消息时，引用与批注以结构化协议传给服务端并持久保存于 `Item::UserMessage.quotes`，同时由服务端拼装进发给大模型的 Prompt。
- 点击「在侧边聊天中提问」后：
  - 桌面端在主会话右侧展开并排侧边聊天面板（`SideChatPanel`），自动进入 `/side` 旁支会话；
  - 划选的文字作为待发引用卡片挂在侧边输入框上方，光标自动聚焦侧边输入框，用户输入问题后发送并可继续多轮互动；
  - 现有 `/side`、`/btw` 命令在桌面端统一复用该右侧并排面板（移动端窄屏保持整页切换 + `SideBackBar`）。

### 非目标（明确不做）

- 不在思考过程（`ReasoningBlock`）、工具调用卡片（`ToolCallCard`）或系统通知卡片上触发划词气泡。
- 不修改 `side/turnStart` 的纯文本 RPC 契约（继续保持 `deny_unknown_fields` 与零附件边界，引用由前端拼装为文本发送）。
- 不支持在主会话运行中通过 `turn/interject` 发送引用附件（与文件/图片附件策略一致）。
- 不修改 React 管理的 Markdown DOM 节点来插入 `<mark>` 标签。

---

## 2. 交互体验与状态流转

### 2.1 划词悬浮气泡（`SelectionPopover`）

- **触发范围**：主会话中带有 `data-quotable="true"` 标记的文本容器，仅挂载在：
  - `AgentMessage` 的 Markdown 正文容器；
  - `UserMessage` 的文本正文容器（不含气泡内的文件附件芯片、引用卡片或图片）。
- **触发条件**：
  - 用户通过鼠标拖选产生非折叠选区（`!selection.isCollapsed`），且选中文本 `trim()` 后非空；
  - 选区的 `anchorNode` 与 `focusNode` 必须落在**同一个** `[data-item-id]` 内的 `[data-quotable="true"]` 容器中（跨消息划选或跨出可划词区域时静默忽略，不弹出气泡）；
  - 桌面端生效（移动端窄屏不启用桌面鼠标划词气泡）。
- **展示与定位**：
  - 横向胶囊悬浮气泡，包含两个按钮，中间以 1px 细分隔线隔开：
    1. **添加到对话**（带引用图标）
    2. **在侧边聊天中提问**（带侧栏/对话图标）
  - 锚定在选区包围盒（`Range.getBoundingClientRect()`）正上方居中，距选区顶部 8px；若上方空间不足（距视口顶部 < 48px），自动翻转至选区下方 8px；水平方向自动钳制在滚动容器可见范围内，避免裁切。
- **关闭条件**：点击气泡外任意区域、选区清空、按 `Esc`、主会话滚动超过 24px 或切换会话时自动隐藏。

### 2.2 「添加到对话」与可选评论浮层（`QuoteCommentPopover`）

点击气泡中的「添加到对话」后：

1. **立即创建待发引用附件**：
   - 捕获选区的 `{ id, itemId, text, prefix, suffix, textOffset }`，以 `comment: undefined` 加入当前会话的 `pendingQuotes` 列表；
   - 清除浏览器原生文本选区（`window.getSelection()?.removeAllRanges()`），隐藏 `SelectionPopover`；
   - 原文对应片段立即进入高亮态（此时为**激活强调高亮**）；
   - 输入框附件行立即出现对应的引用附件芯片（即使不写评论，该附件也已经生效）。
2. **同步在原文旁弹出评论浮层（`QuoteCommentPopover`）**：
   - 锚定在该引用片段高亮矩形的右侧（右侧空间不足时翻转至下方或上方，并钳制在视口内）。
   - 内部布局：
     - 顶部轻量标题/摘录提示（单行截断，表明正在为哪段话写批注）；
     - 多行文本输入框（`textarea`，auto-focus，placeholder：「添加针对这段内容的评论或要求（可选）…」）；
     - 底部操作栏：
       - **左侧**：删除图标按钮（垃圾桶 SVG 图标，`aria-label` 为「删除引用」）；
       - **右侧**：「取消」次按钮 + 「保存」主按钮。
3. **按钮与快捷键行为（严格无歧义）**：
   - **删除图标按钮**：立即从 `pendingQuotes` 中移除该引用附件，取消原文高亮，关闭浮层。
   - **保存按钮**（或 `Cmd/Ctrl + Enter`）：将输入框内容经 `trim()` 处理（空字符串归一为 `undefined`，即允许清空评论变回纯引用）写回该条 `PendingQuote.comment`，关闭浮层，原文高亮退回淡色常驻态，输入框对应芯片同步刷新批注状态。
   - **取消按钮**（或 `Esc` / 点击浮层外部）：放弃本次未保存的编辑草稿，关闭浮层，**保留该引用附件及其上一次已保存的 `comment`**（刚创建时点取消即保留纯引用附件，不删除附件）。

### 2.3 输入框引用附件芯片与点击回溯编辑

- **渲染位置**：在 `MessageInput` 的附件区与现有文件/图片 `AttachmentChips` 并列渲染（若只有引用附件无文件附件，同样展开该附件区）。
- **单条芯片内容（`QuoteChips`）**：
  - 左侧：引用徽标图标（若已附带 `comment`，徽标带小圆点或副行展示截断后的评论预览，让用户一眼区分是否已写批注）；
  - 中部：引用原文单行截断预览（`max-w-[12rem] truncate`，`title` 展示完整摘录与批注）；
  - 右上角：与现有文件附件一致的圆形 `×` 按钮，点击直接移除该引用附件（不触发定位）。
- **点击芯片主体**：
  - 将该引用设为当前激活态 `activeQuoteId`；
  - 触发 `ChatView` 定位并高亮该 `itemId` 内的对应选区（若已被虚拟化卸载则先聚焦挂载再平滑滚入视口中央）；
  - 在高亮选区旁打开 `QuoteCommentPopover`，回填该引用当前的 `comment`，用户可编辑保存、取消或点击删除图标移除。
  - 若原消息已不存在于当前对话列表（例如执行过 `/compact` 或历史未加载），仍打开 `QuoteCommentPopover`（锚定于输入框上方居中，附轻提示「原文不在当前视图」），确保用户始终能查看/编辑评论或删除附件。

### 2.4 已发送用户消息中的引用展示

- 消息发送成功后，`Item::UserMessage` 携带 `quotes: TextQuote[]`。
- `ChatView` 在用户消息气泡顶部（正文文本上方、与现有文件附件芯片风格统一）通过 `UserMessageQuotes` 渲染每条引用卡片：
  - 左侧 2px 竖线引用条 + 截断后的原文摘录（最多 2 行）；
  - 若存在 `comment`，下方以清晰标签展示用户批注内容；
  - 点击卡片时，自动滚动定位并短暂强调高亮原消息中的对应文本片段（持续 2000ms 后自动恢复，不弹出编辑框）。

### 2.5 「在侧边聊天中提问」与右侧并排面板（`SideChatPanel`）

- **桌面端右侧并排布局（`!isMobile`）**：
  - 在 `MainLayout.tsx` 中，`SideChatPanel` 与现有的 `ThreadDetailPanel` 共享主会话右侧分栏槽位，宽度默认 `400px`（`w-[400px] shrink-0 border-l border-line`，窄桌面窗口下自适应 `max-w-[45vw]`）。
  - **互斥规则**：
    - 当打开侧边聊天（无论通过划词气泡还是主会话输入 `/side` / `/btw`）时，若 `ThreadDetailPanel` 正处于打开状态，自动收起 `ThreadDetailPanel` 并展示 `SideChatPanel`；
    - 侧边聊天开启期间，若用户主动点击顶部工具栏的详情栏开关，先调用 `closeSide("panel-switch")` 关闭侧边聊天再展开 `ThreadDetailPanel`，保证右侧始终只有一个面板。
  - **移动端（`isMobile`）**：继续沿用现有的整页切换 + `SideBackBar`，不渲染右侧并排分栏。
- **点击划词气泡「在侧边聊天中提问」的完整流程**：
  1. 隐藏 `SelectionPopover`，清除原生选区；
  2. 将 `{ itemId, text }` 写入 `pendingSideQuote` 状态；
  3. 若当前尚未开启旁支会话（`sideSession.active === null && sideSession.phase === "idle"`），自动调用 `sideSession.open("")` 建立 `/side` 旁支会话（与后端 `side/open` 对齐，此时不自动发送第一轮消息）；
  4. 若侧边面板已开启，不重复调用 `side/open`，直接更新 `pendingSideQuote`；
  5. 右侧 `SideChatPanel` 展开显示，侧边输入框顶部渲染「待发引用卡片」（展示摘录预览 + 右侧 `×` 取消按钮），光标自动聚焦到侧边输入框，用户输入想问的问题后按回车或点击发送；
  6. 发送时，前端通过 `formatSideQuoteMessage(quote, question)` 将引用片段与用户问题拼装成纯文本提交给 `sideSession.submit(formattedText)`，发送成功后清空 `pendingSideQuote`，失败则回滚恢复 `pendingSideQuote` 与草稿文本。
  7. 若用户只保留待发引用卡片而未输入额外问题，允许直接点击发送（默认以引用原文作为提问内容发送给旁支模型）。

---

## 3. 数据模型与服务端协议

### 3.1 `yi-agent-app-server` 协议类型（`protocol.rs`）

新增 `TextQuote` 类型并通过 `ts-rs` 同步导出至 `desktop/src/lib/generated/TextQuote.ts`：

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TextQuote {
    pub id: String,
    pub item_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
}
```

扩展 `Item::UserMessage` 与 `Item::UserInterjection`：

```rust
UserMessage {
    id: String,
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<ImageRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<InlineLink>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    quotes: Vec<TextQuote>,
},
```

`Item::UserInterjection` 同样添加 `#[serde(default, skip_serializing_if = "Vec::is_empty")] quotes: Vec<TextQuote>`（插话路径始终为空数组），保持两个用户消息变体字段对称。

### 3.2 `turn/start` 输入解析与校验

在 `yi-agent-app-server/src/attachments.rs` 中新增 `parse_quote_inputs(params: &Value) -> Result<Vec<TextQuote>, QuoteParseError>`（或合并进 `parse_input_full`）：

- 识别 `input` 数组中 `"type": "quote"` 的元素：
  - `text`（必填字符串）：`trim()` 后为空则跳过忽略；超过 `MAX_QUOTE_TEXT_BYTES = 16 * 1024`（16 KiB）返回 `invalid_params`；
  - `itemId`（字符串，缺省为空字符串）；
  - `id`（字符串，缺省由服务端兜底生成 `quote-<index>`）；
  - `comment`（可选字符串）：`trim()` 后为空归一化为 `None`，超过 `MAX_QUOTE_COMMENT_BYTES = 8 * 1024`（8 KiB）返回 `invalid_params`；
  - `prefix` / `suffix`（可选字符串）：超过 128 字节自动按 UTF-8 字符边界安全截断，避免冗余 payload。
- 单次 `turn/start` 最多允许 `MAX_QUOTES_PER_TURN = 20` 条引用，超限返回 `invalid_params`。
- 空轮次判定更新（`server/turn/mod.rs`）：
  ```rust
  if display_text.trim().is_empty()
      && attachment_paths.is_empty()
      && image_inputs.is_empty()
      && quotes.is_empty()
  {
      return Err(PrepareTurnError::EmptyInput);
  }
  ```

### 3.3 大模型 Prompt 拼装（`prompt_with_quotes`）

在 `prepare_turn_core` 中，保持 `display_text`（供气泡与 `thread_items` 持久化）与 `prompt`（供 LLM 消费）严格分离：

1. `prompt_base = inline_links::rewrite_links_for_prompt(&display_text, &links)`；
2. 若 `quotes` 非空，通过纯函数 `format_quotes_for_prompt(&quotes)` 生成确定性文本块：
   ```text
   Referenced excerpts from the conversation:

   [Quote 1]
   > <text 的每一行前加 "> ">
   User comment: <comment>

   [Quote 2]
   > <text>
   ```
   - 当 `comment` 为 `None` 时不输出 `User comment:` 行；
   - 若 `prompt_base` 非空，结果为 `<quotes_block>\n\n<prompt_base>`；若 `prompt_base` 为空，结果为 `<quotes_block>`；
3. 最后继续经过现有的 `prompt_with_attachments(prompt_with_quotes, &attachments)` 拼入文件附件清单。

### 3.4 持久化与回放

- `TurnPrompt`（`session.rs`）新增 `pub quotes: Vec<TextQuote>`。
- `opening_user_item`、`build_partial`（checkpoint）与 `persist_and_finish_turn`（`server/turn/persist.rs`）均将 `quotes` 写入 `Item::UserMessage`。
- `thread_db.rs` 直接以 JSON 序列化 `Item` 存入 `thread_items.item_json`，无需修改 SQLite 表结构，天然向后兼容已有历史会话。

### 3.5 前端状态结构

```ts
export interface PendingQuote {
  id: string;
  itemId: string;
  text: string;
  comment?: string;
  prefix?: string;
  suffix?: string;
  /** 捕获时在消息 `[data-quotable="true"]` 文本流中的 UTF-16 字符偏移，仅用于当前会话快速无漂移定位，不发往服务端。 */
  textOffset: number;
}

export interface PendingSideQuote {
  itemId: string;
  text: string;
}
```

- 在 `App.tsx` 中维护 `pendingQuotes: Record<string, PendingQuote[]>`（按 `threadId` 或 `DRAFT_ATTACHMENT_KEY` 分桶，生命周期与 `pending: Record<string, PendingAttachment[]>` 完全一致：发送时乐观清空、失败时原子回滚、新建草稿时重置）。
- 在 `MessageInput` 与 `sideInputPolicy` 中，将 `attachmentCount` 扩展为包含待发引用数量（或单独传入 `quoteCount`），确保主会话运行中带引用附件时不会走 `turn/interject` 静默丢弃，且空闲时仅带引用附件即可激活发送按钮。

---

## 4. 前端模块拆分与非侵入式高亮实现

### 4.1 纯逻辑模块

1. **`desktop/src/lib/textQuoteAnchor.ts`**
   - `captureSelectionQuote(selection: Selection, rootEl: HTMLElement): Omit<PendingQuote, "id" | "comment"> | null`
     - 验证选区非空且起止点位于同一个 `[data-item-id]` 内的 `[data-quotable="true"]` 容器；
     - 使用 `TreeWalker(SHOW_TEXT)` 遍历该 `[data-quotable="true"]` 容器内所有文本节点，计算选区起点在该容器扁平文本流中的精确 UTF-16 偏移 `textOffset`，同时提取前后各 24 个字符作为 `prefix`、`suffix`；
     - 返回提取结果与选区 `Range`。
   - `resolveQuoteRange(itemEl: HTMLElement, quote: Pick<PendingQuote, "text" | "prefix" | "suffix"> & { textOffset?: number }): Range | null`
     - 在 `itemEl.querySelector('[data-quotable="true"]')` 中构建扁平文本与 `(TextNode, startOffset, endOffset)` 映射表；
     - **一级定位**：若存在 `textOffset` 且 `flatText.slice(textOffset, textOffset + quote.text.length) === quote.text`，直接定位该区间；
     - **二级定位（回放/偏移漂移兜底）**：在 `flatText` 中枚举所有 `quote.text` 出现位置，计算每个候选位置与 `prefix`（最长后缀匹配长度）+ `suffix`（最长前缀匹配长度）的综合得分，取最高分位置；
     - 将扁平区间映射回 `(startNode, startNodeOffset)` 与 `(endNode, endNodeOffset)`，构造并返回浏览器 `Range`。
   - `computeRelativeRects(range: Range, containerEl: HTMLElement): Array<{ left: number; top: number; width: number; height: number }>`
     - 将 `range.getClientRects()` 过滤掉零宽高矩形并转换为相对 `containerEl` 的坐标，用于渲染高亮层与计算 `QuoteCommentPopover` 锚点。

2. **`desktop/src/lib/quoteFormat.ts`**
   - `formatSideQuoteMessage(quote: PendingSideQuote, question: string): string`
     - 将引用文本逐行加 `> ` 前缀；若 `question.trim()` 非空，返回 `> ...\n\n<question.trim()>`；若为空，返回 `> ...`。

### 4.2 UI 组件与职责

| 文件 | 职责 |
|---|---|
| `desktop/src/components/SelectionPopover.tsx` | 划词后弹出的双动作悬浮气泡，处理视口边缘翻转与关闭事件 |
| `desktop/src/components/QuoteCommentPopover.tsx` | 原文旁的可选批注编辑浮层（textarea + 删除图标 + 取消/保存 + 快捷键） |
| `desktop/src/components/QuoteChips.tsx` | 输入框附件区中的待发引用芯片列表（支持点击定位编辑与 `×` 移除） |
| `desktop/src/components/UserMessageQuotes.tsx` | 已发送用户消息气泡顶部的结构化引用 + 批注卡片（只读，点击跳回原文高亮） |
| `desktop/src/components/SideChatPanel.tsx` | 桌面端右侧并排侧边聊天面板（顶栏 + 旁支 `ChatView` + 侧边输入框 + 待发引用卡片） |

### 4.3 `ChatView` 非侵入式高亮层与虚拟化跳回

- **容器结构**：在 `ChatView` 的每个 `ChatItem` 外层 `div[data-item-id]` 上增加 `relative` 定位；在 `AgentMessage` 与 `UserMessage` 正文外层标记 `data-quotable="true"`。
- **高亮渲染**：
  - `ChatView` 接收 `pendingQuotes`、`activeQuoteId`、`transientHighlight: { itemId: string; quote: TextQuote } | null`；
  - 仅对**当前已挂载且与上述引用相关**的 `itemId` 计算 `resolveQuoteRange` 与 `computeRelativeRects`，在消息容器内渲染绝对定位、`pointer-events-none` 的高亮色块层：
    - 常驻待发引用：柔和琥珀/主题强调半透明底色（`--quote-highlight-bg`）；
    - 当前点击激活或历史跳回强调态：更高对比度高亮底色 + 底部细线（`--quote-highlight-active-bg` / `--quote-highlight-active-border`）；
  - 使用 `ResizeObserver` 监听正文容器尺寸变化（窗口缩放、右侧面板展开/收起、字体缩放）自动重算高亮矩形。
- **虚拟化跳回**：
  - 点击引用芯片或历史引用卡片时，调用 `scrollToQuote(quote)`：
    1. 若 `[data-item-id="<itemId>"]` 已在 DOM 中，直接平滑滚动至 `block: "center"` 并计算高亮矩形；
    2. 若未挂载，调用 `transcriptWindowRef.current?.requestFocus(itemId)` 触发窗口挂载，待挂载完成后执行滚动与高亮计算；
    3. 草稿态同步打开 `QuoteCommentPopover`；历史态设置 2000ms 定时器自动清除 `transientHighlight`。

### 4.4 主题与国际化

- **双主题 Token（`desktop/src/index.css`）**：在亮色与暗色主题分别定义 `--quote-highlight-bg`、`--quote-highlight-active-bg`、`--quote-highlight-active-border`，确保满足 `themeContrast.test.ts` 对比度要求。
- **双语词条（`desktop/src/lib/i18n/messages/{zh,en}/`）**：补齐所有新增交互文案（气泡按钮、评论 placeholder、删除/取消/保存、无障碍标签、侧边面板标题、原文不在视图提示等），确保通过 `i18nCoverage.test.ts`。

---

## 5. 边界情况与错误处理

1. **流式输出中的消息**：若用户正在对仍在流式增长的尾部 `AgentMessage` 划词，允许正常捕获当前已渲染文本，若后续流式更新导致原文排版微调，通过 `ResizeObserver` + `prefix/suffix` 指纹重定位高亮。
2. **重复短语消歧**：同一条消息多次出现相同短语时，优先用 `textOffset` 精准命中，回放时用前后 24 字符的 `prefix`/`suffix` 打分消歧。
3. **打开侧边聊天失败**：若 `side/open` RPC 失败（例如父会话尚未开始首轮对话、或宿主不支持 `side_conversation_v2`），在主会话提示清晰的错误横幅，保留 `pendingSideQuote` 不静默丢失，并在宿主不支持时隐藏或置灰气泡里的「在侧边聊天中提问」按钮。
4. **重复添加同一选区**：若用户对完全相同的 `(itemId, textOffset, text)` 再次点击「添加到对话」，直接激活已有引用并打开其评论框，避免产生重复芯片。
5. **发送失败回滚**：`turn/start` 失败时，`pendingQuotes[threadId]` 与文本、文件附件一起原子恢复，保证用户不会丢失已写的引用与批注。

---

## 6. 测试与验收计划

### 6.1 后端 Rust 测试（`yi-agent-app-server`）
- `attachments.rs` / `quotes` 单元测试：
  - `quote` 块正常解析、空 `text` 忽略、空 `comment` 归一化为 `None`；
  - 单条文本超 16 KiB、批注超 8 KiB、条数超 20 条返回 `invalid_params`；
  - `format_quotes_for_prompt` 带/不带批注、多行引用、空主文本时的确定性输出格式。
- `server/tests/turn.rs` 集成测试：
  - 仅带 `quote` 块（无正文）允许成功开启 turn；
  - `item/started` / `item/completed` 的 `Item::UserMessage` 携带结构化 `quotes`，同时发给 mock LLM 的 prompt 包含拼装后的引用与批注；
  - 重启/从 SQLite 回放后 `Item::UserMessage.quotes` 完整保留；
  - 不含 `quotes` 字段的旧历史记录反序列化向后兼容。
- `ts-rs` 导出测试验证 `TextQuote.ts` 与 `Item.ts` 与 Rust 定义一致。

### 6.2 前端 Vitest 测试（`desktop`）
- `textQuoteAnchor.test.ts`：跨 inline 标签/多行选区捕获、`textOffset` 精确命中、偏移漂移后 `prefix/suffix` 指纹消歧、跨消息选区拒绝。
- `SelectionPopover.test.tsx`：合法选区弹出、点击两个动作回调、外部点击与 `Esc` 关闭、宿主不支持旁支时的表现。
- `QuoteCommentPopover.test.tsx`：保存（含清空评论）、取消保留原值、删除图标移除、`Cmd/Ctrl+Enter` 与 `Esc` 快捷键。
- `QuoteChips.test.tsx` & `UserMessageQuotes.test.tsx`：芯片渲染、批注标记、点击定位与移除回调。
- `SideChatPanel.test.tsx` & `MainLayout` 集成测试：划词进入右侧并排面板、与 `ThreadDetailPanel` 互斥切换、待发引用卡片展示/取消/拼装发送、关闭面板调用 `side/close`。
- `useComposerActions.test.tsx`：多条引用附件随 `turn/start` 发送、仅带引用允许发送、发送失败回滚、会话切换草稿隔离。
- 回归门禁：`i18nCoverage.test.ts`、`themeContrast.test.ts`。

### 6.3 视觉验收
- 实现完成后使用 `ui-screenshot` 分别在亮色与暗色主题下截图验收：划词气泡、原文高亮 + 评论编辑弹层、输入框引用附件芯片、已发送用户消息引用卡片、右侧并排侧边聊天面板。
