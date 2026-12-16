# 对话输入框行内链接（`@XXX` 原子引用）设计文档

- **日期**：2026-12-16
- **范围**：桌面端对话输入框（`desktop/src/`）+ 服务端消息协议与转写管线（`yi-agent-rs/crates/yi-agent-app-server/`）
- **参考架构**：OpenAI `codex`（`codex-rs/protocol/src/user_input.rs` 的 `TextElement` + `ByteRange`、`codex-rs/tui/src/bottom_pane/textarea.rs` 的原子区间编辑、`codex-rs/tui/src/mention_codec.rs` 的按位置链接重写）

---

## 1. 背景与目标

用户在对话输入框（`MessageInput`）中划取一段文本（如 `接口文档`）并为其绑定一个外部链接时：

1. 输入框中该段文本立刻转变为**原子高亮的 `@接口文档`**，同时在状态层绑定对应的 URL，代表“这个词指代该链接”。
2. 发送后，**用户消息气泡与历史回放**展示干净、可点击的高亮 `@接口文档`（悬停可见完整 URL，点击在外部浏览器打开），不暴露冗长 URL。
3. **发给模型的 prompt** 按位置将该区间重写为 Markdown 链接 `[@接口文档](https://...)`，让模型精准理解每个 `@XXX` 所指代的目标，即使同一条消息里出现多个同名的 `@XXX` 也不会冲突。

### 明确的非目标（YAGNI）

- 不引入 ProseMirror / TipTap / Lexical 等富文本引擎，保持现有受控 `<textarea>` 与 macOS WKWebView / iOS IME 的稳定性。
- 不实现 `@file` / `@skill` 补全菜单（本次只做“划选文本添加外部 URL 链接”）。
- 不修改旁支会话（`side/turnStart`）协议（其 `SideTurnStartParams` 仍只接收纯文本 `text`）。
- 不允许 `http://` / `https://` 以外的 URL 协议（拒绝 `javascript:`、`data:`、`file:` 等）。

---

## 2. 数据模型与跨端协议

### 2.1 前端编辑态模型（`desktop/src/lib/inlineLinks.ts`）

在每个会话草稿中，除 `draft: string` 外并行维护一组有序、互不重叠的 `DraftInlineLink`：

```ts
/** 编辑态链接：使用 UTF-16 code unit 偏移，与 HTMLTextAreaElement 的 selectionStart/End 对齐。 */
export interface DraftInlineLink {
  id: string;    // 稳定唯一 ID（用于 React key 与编辑浮层定位）
  start: number; // 起始偏移（含），对应 "@" 的位置
  end: number;   // 结束偏移（不含），对应 "@label" 末尾
  label: string; // 不含前导 "@" 的展示文案
  url: string;   // 规范化后的合法 http(s) URL
}
```

**不变量**：
1. `links` 按 `start` 严格升序，且互不重叠：`links[i].end <= links[i + 1].start`。
2. `0 <= link.start < link.end <= text.length`。
3. `text.slice(link.start, link.end) === "@" + link.label`（其中 `label.length > 0`）。
4. 同一条消息允许多个相同 `label` 绑定不同 `url`，按区间独立追踪。

### 2.2 Wire 协议与后端持久化（`yi-agent-app-server/src/protocol.rs`）

新增协议结构体 `InlineLink`（使用 `ts-rs` 导出到 `desktop/src/lib/generated/InlineLink.ts`）：

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct InlineLink {
    /// UTF-8 字节起始偏移（含），指向 `text` 中 `@label` 的起始字节。
    #[ts(type = "number")]
    pub start: usize,
    /// UTF-8 字节结束偏移（不含），指向 `text` 中 `@label` 的结束字节。
    #[ts(type = "number")]
    pub end: usize,
    /// 合法的 `http://` 或 `https://` URL。
    pub url: String,
}
```

> 跨端协议统一使用 **UTF-8 字节偏移**（与 Codex `ByteRange` 一致），前端在发送与接收边界通过 `utf16ToUtf8Offset` / `utf8ToUtf16Offset` 做双向转换，确保中文与 Emoji（UTF-16 代理对）零错位。

#### 客户端请求格式（`turn/start` 与 `turn/interject`）

在 `input` 数组的 `{ "type": "text", ... }` 块中新增可选字段 `links`（无链接时省略，向后兼容）：

```jsonc
{
  "threadId": "<id>",
  "input": [
    {
      "type": "text",
      "text": "请参考 @接口文档 和 @设计稿",
      "links": [
        { "start": 10, "end": 23, "url": "https://example.com/api" },
        { "start": 28, "end": 38, "url": "https://example.com/design" }
      ]
    }
  ]
}
```

#### 服务端 `Item` 与持久化

`Item::UserMessage` 和 `Item::UserInterjection` 增加可选字段：

```rust
#[serde(default, skip_serializing_if = "Vec::is_empty")]
links: Vec<InlineLink>,
```

- 历史消息 JSON 中缺少 `links` 时自动反序列化为空数组，老数据完全兼容。
- 服务端 `display_text` 保持用户原文（`"请参考 @接口文档 和 @设计稿"`），`opening_user_item`、`build_partial`、`persist_and_finish_turn` 以及 `translate.rs` 的 `UserInterjection` 均透传校验后的 `links`。

#### 服务端发送给模型的 Prompt 重写

新增纯函数 `rewrite_links_for_prompt(text: &str, links: &[InlineLink]) -> String`（位于 `yi-agent-app-server/src/inline_links.rs`）：

1. 先经 `sanitize_links(text, links)` 过滤非法项：要求 `start < end <= text.len()`、`text.is_char_boundary(start)`、`text.is_char_boundary(end)`、严格不重叠（`start >= prev_end`）、`url` 经 trim 后以 `http://` 或 `https://` 开头且不含空白或控制字符。
2. 按区间顺序把 `text[start..end]`（即 `@XXX`）原地替换为 Markdown 链接 `[@XXX](url)`：
   - 对 label 里的 `\`、`[`、`]` 做反斜杠转义；
   - 对 url 里的 `)` 做 `%29` 编码，防止提前闭合 Markdown 链接语法。
3. 在 `prepare_turn_core` 中：
   - 先把 `display_text` 经 `rewrite_links_for_prompt` 得到 `linked_text`；
   - 再传入 `prompt_with_attachments(&linked_text, &attachments)` 生成最终 `prompt`。
4. 在 `turn/interject` 中同样使用 `parse_input_with_links` 解析 `display_text` 与 `links`：
   - 送入 `InterjectionRequest` 时携带 `prompt_text = rewrite_links_for_prompt(&display_text, &links)`（发给模型）以及 `display_text`、`links`（用于 `UserInterjection` 回显与落盘）。

---

## 3. 输入框交互、原子编辑与镜像渲染

### 3.1 触发添加链接的两种方式

1. **选中文本后直接粘贴 URL（`onPaste`）**
   - 当 `selectionStart < selectionEnd`，且剪贴板纯文本 `trim()` 后是合法单个 `http://` / `https://` URL（不含空白）时：
     - 阻止默认粘贴；
     - 对选中子串剥离首尾空白，仅把中间非空部分转为 `@<label>`（若该非空部分已以 `@` 开头且其后有内容，则不重复添加 `@`）；
     - 若选区全部为空白或包含换行符，不触发链接转换，退回普通粘贴；
     - 若选区与已有 `DraftInlineLink` 相交，先按原子边界扩展选区再替换绑定；
     - 转换完成后光标停在 `@<label>` 右侧边界。
   - 若剪贴板不是合法 URL，走原生粘贴（并先按原子边界处理与已有 token 的相交）。

2. **快捷键 `Cmd+K`（macOS） / `Ctrl+K`（Windows/Linux）**
   - **有非空单行选区**：在输入框上方锚定打开 `LinkPopover`（新增模式），URL 输入框自动聚焦，按 `Enter` 或点击确定应用链接，按 `Esc` 取消并恢复 `<textarea>` 焦点与选区。用户输入无协议域名（如 `example.com/doc`）时自动规范化为 `https://example.com/doc`；明显非法时在浮层内显示校验提示并阻止确认。
   - **无选区，但光标落在某已有 `@XXX` 的边界上（或点击该 `@XXX`）**：打开 `LinkPopover`（编辑模式），回填当前 URL，提供三个动作：
     - **保存**（更新该 token 的 URL）
     - **打开链接**（走 `openExternalLink`）
     - **取消链接**（移除绑定并将 `@XXX` 还原为普通文本 `XXX`，光标留在末尾）
   - **无选区且未命中任何已有 `@XXX`**：不弹窗、不打断输入。

### 3.2 原子编辑引擎（`desktop/src/lib/inlineLinks.ts`）

所有区间计算封装为纯函数：

- **原子光标与选区**：
  - `stepCursorLeft(caret, links)` / `stepCursorRight(caret, links)`：若目标位置进入某 token 内部，直接跳到该 token 的另一侧边界（支持 `Shift+Arrow` 扩选）。
  - `normalizeSelection(start, end, links)`：
    - 折叠光标落在 token 内部时夹到最近的 token 边界；
    - 非空选区与任意 token 部分相交时向外扩展至完整包住相交 token（循环迭代直至收敛，同 Codex `expand_range_to_element_boundaries`）。
- **原子删除**：
  - 光标紧邻 token 右侧（`caret === link.end`）按 `Backspace` → 整块删除 `[link.start, link.end)` 并移除该绑定，后续链接偏移左移 `-(link.end - link.start)`。
  - 光标紧邻 token 左侧（`caret === link.start`）按 `Delete` → 整块删除并平移后续链接。
  - 有非空选区按 `Backspace` / `Delete` 或键入字符 → 先扩展选区至原子边界，再替换文本并更新后续链接偏移。
- **普通编辑与 IME 对账**：
  - `reconcileLinksAfterTextChange(prevText, nextText, prevLinks)`：计算新旧字符串最长公共前后缀，求出变更区间 `[prefix, prevLen - suffix)` 与新文本长度差 `delta`：
    - 位于变更区间左侧的链接保持不变；
    - 位于变更区间右侧的链接整体平移 `+delta`；
    - 与变更区间相交或内容不再匹配 `"@" + label` 的链接自动移除（安全降级，永不越界或崩溃）。
  - IME 组合期间（`compositionstart` ~ `compositionend`）不强制改写 DOM selection，待 `compositionend` 时统一对账。
- **草稿 Undo / Redo 栈**：
  - 每个输入框实例维护容量上限 64 步的 `{ text, links, selectionStart, selectionEnd }` 快照栈；接管 `Cmd+Z` / `Cmd+Shift+Z`（`Ctrl+Z` / `Ctrl+Y`），确保撤销/重做时文本与 `links` 严格同步。

### 3.3 同步镜像层渲染（`MessageInput.tsx` + `LinkPopover.tsx`）

- 将 `<textarea>` 与底层镜像 `<div>` 叠放在同一 `relative` 容器中，两者共享完全一致的字体族、字号、行高、内边距、边框宽、`white-space: pre-wrap`、`word-break: break-word` 和滚动偏移（监听 `<textarea>` 的 `onScroll` 同步镜像层 `scrollTop`）。
- 镜像层把每个 `DraftInlineLink` 渲染为 `<span data-inline-link-id={link.id}>`，样式采用主题强调色 + 淡色圆角底纹，**水平 padding/margin 必须为 0**，保证字符宽度与原生 `<textarea>` 光标零像素偏差。
- `<textarea>` 文字颜色在存在 `links` 时设为 `transparent`（保留 `caret-color` 与半透明 `::selection`）；无 `links` 时退回普通可见文字，零视觉风险。
- 在 `<textarea>` 上监听 `onMouseMove` / `onClick`，遍历镜像层 `[data-inline-link-id]` 的 `getClientRects()` 判断指针命中：
  - Hover 命中：展示轻量 URL tooltip（完整 URL）。
  - 单击命中（非拖选）：打开编辑态 `LinkPopover`。

### 3.4 会话状态隔离

- `ThreadStore` 的 `ThreadView` 增加 `draftLinks: DraftInlineLink[]`（默认 `[]`）及 `setDraftLinks(id, links)` / `setDraftState(id, text, links)`。
- 切换会话时 `draft` 与 `draftLinks` 一起切换，互不串稿。
- 发送成功清稿时同步清空 `draftLinks`；发送失败保留 `draft` 与 `draftLinks`。
- 拖放路径插入（`insertDroppedPaths`）通过 `reconcileLinksAfterTextChange` 自动平移已有链接偏移。

---

## 4. 聊天记录气泡渲染与乐观回显

### 4.1 用户气泡渲染（`desktop/src/components/UserMessageText.tsx` & `ChatView.tsx`）

在 `ChatView.tsx` 的 `case "userMessage"` 中用 `<UserMessageText text={item.text} links={item.links} query={query} />` 替换原有 `<HighlightText>`：

- `links` 为空时直接渲染 `<HighlightText text={text} query={query} />`。
- `links` 非空时：
  1. 将服务端 UTF-8 `InlineLink[]` 转为 UTF-16 区间并做安全过滤（忽略越界或重叠项）。
  2. 将 `text` 切分为普通文本段与链接段：
     - 普通文本段走 `<HighlightText>`；
     - 链接段渲染为 `<a href={link.url} title={link.url} data-testid="user-inline-link">`，内部包裹 `<HighlightText>`（保证会话搜索高亮仍生效）。
  3. 样式：蓝色用户气泡内采用高对比度半透明亮底圆角标记（如 `rounded bg-white/20 px-1 underline decoration-white/60 hover:bg-white/30`），悬停显示完整 URL。
  4. 点击链接调用 `e.preventDefault()` 后走项目既有 `openExternalLink(link.url, { remote: isRemoteClient(), native: openUrl })`，桌面端调 Tauri opener、iOS 远端回退 `window.open`。

### 4.2 乐观回显与回放

- `Session.addUserMessage(text, attachments, links)` 接收 UTF-8 `InlineLink[]`（无链接时省略该字段）。
- `useComposerActions.send` 发送 `turn/start` 或 `turn/interject` 时，把当前会话的 `draftLinks` 转为 UTF-8 `InlineLink[]` 一并放入 `{ type: "text", text, links }`，同时传给 `session.addUserMessage` 做即时回显。
- 服务端 `item/started` / `item/completed`（含 `userInterjection` 归一化为 `userMessage`）带回权威 `links`，就地替换本地乐观项。

---

## 5. 错误处理与安全约束

1. **URL 白名单**：前后端双重校验，仅允许 `http://` 和 `https://`，拒绝 `javascript:`、`data:`、`vbscript:`、`file:` 等协议。
2. **越界与多字节安全**：Rust 侧严格检查 `is_char_boundary` 与单调不重叠；前端渲染层同样过滤非法区间，永不抛出异常。
3. **Markdown 转义**：服务端生成 `[@XXX](url)` 时对 label 中的 `\ [ ]` 和 url 中的 `)` 做转义，避免破坏 Markdown 结构。
4. **i18n**：所有新增 UI 文案（浮层标题、placeholder、保存/取消/移除/打开按钮、URL 非法提示）同步补齐 `zh` 与 `en` 词条。

---

## 6. 测试与验证标准

1. **Rust 单元测试（`yi-agent-app-server`）**：
   - `inline_links.rs`：`sanitize_links`（合法、越界、非 UTF-8 边界、重叠、非法协议、中英文与 Emoji）、`rewrite_links_for_prompt`（单链接、多链接、同名不同链、Markdown 特殊字符转义）。
   - `turn/start` 与 `turn/interject` 集成测试：验证发给模型的 prompt 包含 `[@XXX](url)`，而 `Item::UserMessage` / `Item::UserInterjection` 广播与 transcript 持久化保留 `display_text`（`@XXX`）与 `links`。
   - `ts-rs` 绑定一致性检查（`just bindings-check`）。
2. **前端单元测试（Vitest）**：
   - `inlineLinks.test.ts`：UTF-16 ↔ UTF-8 互转（中文、Emoji）、URL 规范化与协议拦截、粘贴 URL 转换选区、原子光标跳转、原子 Backspace/Delete、选区扩展、外部文本变更对账、同名多链接独立追踪、Undo/Redo 栈。
   - `MessageInput.test.tsx`：选中文本粘贴 URL、`Cmd+K` 新增/编辑/取消链接、原子删除、镜像层渲染、`onSend` 携带 `links`。
   - `UserMessageText.test.tsx` / `ChatView.test.tsx`：气泡渲染 `@XXX`、点击走 `openExternalLink`、搜索高亮兼容、非法区间安全降级。
3. **视觉与全量门禁**：
   - 使用 `ui-screenshot` 验证输入框镜像层高亮对齐与聊天记录气泡中 `@XXX` 的视觉对比度。
   - 在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci` 全绿，在 `desktop/` 下跑 `npm test` 与 `npm run build` 全绿。
