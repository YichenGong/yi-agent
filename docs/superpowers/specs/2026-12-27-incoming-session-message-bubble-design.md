# 跨会话来信气泡 UI 美化设计

## 1. 背景与目标

### 1.1 现状问题
在 `yi-agent` 中，一个会话可以通过三种路径向另一个会话投递消息：

1. **普通会话互聊（`send_to_session`）**：后端 `format_peer_message()`（`yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs:156`）将正文拼装为：
   - `[来自会话 <threadId> | <title> @ <project>] <message>`
   - `[来自会话 <threadId> | <title>] <message>`（无项目名）
   - `[来自会话 <threadId> @ <project>] <message>`（无标题）
   - `[来自会话 <threadId>] <message>`（无标题且无项目名）
2. **普通会话向组长提问（`ask_lead`）**：后端 `launcher.rs:556` 将正文拼装为 `[来自会话 <threadId>] <message>`。
3. **项目组长向普通会话下发消息（`lead_create_thread` / `lead_send_message`）**：后端 `lead_actions.rs:305,529` 将正文拼装为 `[来自项目组长] <message>`。

以上消息在接收方均以普通 `Item::UserMessage`（运行中插话为 `UserInterjection`，进入桌面端 `Session` 前在 `desktop/src/lib/session.ts:571` 归一化为 `userMessage`）落地。桌面端 `ChatView` 目前将其直接渲染成右侧深蓝底白字的普通用户气泡，存在三个问题：

- 与“用户本人发出的消息”视觉上完全混同，第一眼分不清是自己发的话还是别的会话发来的消息；
- 原始方括号前缀 `[来自会话 thread-xxx | 标题 @ 项目]` 与正文黏在一起，元信息噪音大、层次杂乱；
- 看到其他会话发来消息时，无法从气泡直接跳回发送方会话查看上下文。

### 1.2 设计目标
- **统一覆盖全部跨会话来源**：普通会话互聊、`ask_lead`、项目组长来信统一以「对方来信对话气泡」形态渲染。
- **清晰的对话三方视觉层次**：
  - 用户本人消息：右对齐、深蓝底白字气泡（保持原样）；
  - 跨会话来信：左对齐、带柔和底色与细边框的对方气泡（左上角微收角），顶部展示结构化来源栏；
  - 当前 Agent 回复：左对齐、无框正文排版（保持原样）。
- **零后端/协议改动、历史消息即开即生效**：采用纯前端前缀解析（方案 A），不修改 Rust 协议、持久化格式和模型上下文。
- **支持点击跳转发送方会话**：来源带 `threadId` 的普通会话来信，点击头部来源可跳转到该会话并在侧栏定位高亮；项目组长来信（无 `threadId`）展示静态暖色徽标，不渲染无效按钮。
- **完整保留既有能力**：附件 chip、图片、内联链接（按正文字节偏移平移）、会话内搜索高亮（正文与来源头均参与）、深浅双主题与 WCAG 对比度门禁、流式渲染 memo 性能、以及 `collapsibleTurnProcess` 折叠分组兼容。

---

## 2. 架构与模块边界

改动完全收口在 `desktop/src/`，新增两个聚焦的模块并做最小接线：

| 模块 | 路径 | 职责 |
|---|---|---|
| 前缀解析纯函数 | `desktop/src/lib/incomingSessionMessage.ts` | 解析 `userMessage.text` 的跨会话前缀，拆出结构化来源、剥离后正文与 UTF-8 字节偏移；提供 `links` 偏移平移纯函数 |
| 来信气泡组件 | `desktop/src/components/IncomingSessionBubble.tsx` | 渲染左对齐对话气泡、来源头（徽标 / 名称 / `@ project` 胶囊 / 可点击跳转）、附件、图片与正文 |
| 转录接线 | `desktop/src/components/ChatView.tsx` | `ChatItem` 的 `userMessage` 分支先调解析函数，命中则渲染 `IncomingSessionBubble`，否则保持原蓝色用户气泡；逐层透传稳定引用 `onOpenThread` |
| 主布局接线 | `desktop/src/components/MainLayout.tsx` | 用 `useCallback` 包装 `selectThread(id, { reveal: true })` 传给主视图 `ChatView`（旁支只读快照不传） |
| 语义色 token | `desktop/src/index.css` & `desktop/src/themeContrast.test.ts` | 为深浅双主题新增来信气泡底色、边框、头衔前景色与组长徽标色，并纳入自动化对比度门禁 |
| 国际化文案 | `desktop/src/lib/i18n/messages/{zh,en}/shell.ts` | 新增 `chat.incoming.*` 中英文文案 |

---

## 3. 详细设计

### 3.1 前缀解析规则（`desktop/src/lib/incomingSessionMessage.ts`）

#### 类型定义
```ts
export type IncomingSessionOrigin =
  | {
      kind: "peer";
      threadId: string;
      title?: string;
      project?: string;
    }
  | {
      kind: "lead";
    };

export interface ParsedIncomingSessionMessage {
  origin: IncomingSessionOrigin;
  /** 剥离前缀与紧随分隔空白后的正文。 */
  body: string;
  /** `body` 在原始 `text` 中的 UTF-8 字节起点，供 `InlineLink` 平移使用。 */
  bodyByteOffset: number;
}
```

#### 精确匹配规范
仅当 `text` **从索引 0 开始**满足以下两种头部格式之一时返回 `ParsedIncomingSessionMessage`，否则返回 `null`：

1. **项目组长前缀**：
   - 头部：`[来自项目组长]` 后紧跟单个空格或换行（`/[ ]|\r?\n/`），且剥离后的正文非空（允许正文首部含额外空格/多行文本，只吃掉紧接 `]` 后的那个分隔符；为兼容极端情况，正文 `trim().length === 0` 时不命中，返回 `null`，避免渲染空气泡）。
   - 产出：`{ origin: { kind: "lead" }, body, bodyByteOffset }`。

2. **普通会话前缀**：
   - 头部：`[来自会话 <headerContent>]` 后紧跟单个空格或换行，`<headerContent>` 不可含换行或 `]`。
   - 解析 `<headerContent>`：
     1. 先取第一个空白前的 token 作为 `threadId`（`threadId` 必须非空，若 `<headerContent>` 以空白开头或无 token 则返回 `null`）。
     2. 剩余部分 `rest`（trim 后）：
        - 为空：`title = undefined`, `project = undefined`。
        - 含 ` @ `（取最后一个 ` @ ` 以兼容标题中偶现 `@`）：右侧非空部分为 `project`，左侧若以 `|` 开头则去掉 `|` 并 trim 得 `title`（非空才保留）。
        - 不含 ` @ ` 但以 `|` 开头：去掉 `|` 并 trim 得 `title`（非空才保留）。
        - 其他无法识别的残余格式（例如既不以 `|` 开头又不以 `@ ` 开头）：返回 `null`（宁可不识别，绝不误伤用户手打的普通消息）。
   - 剥离后的正文 `trim().length === 0` 时返回 `null`。

#### `InlineLink` 偏移平移
提供纯函数 `shiftLinksForBody(links: InlineLink[] | undefined, bodyByteOffset: number): InlineLink[] | undefined`：
- 若 `!links || links.length === 0` 返回 `undefined`。
- 过滤掉 `link.start < bodyByteOffset` 的区间（落在被剥离前缀内），将其余区间映射为 `{ ...link, start: link.start - bodyByteOffset, end: link.end - bodyByteOffset }`。
- `bodyByteOffset` 使用 `new TextEncoder().encode(prefix).length` 计算，确保中文字符（如 `[来自会话 `）的 UTF-8 字节数精确无误。

### 3.2 视觉与交互设计（`desktop/src/components/IncomingSessionBubble.tsx`）

#### 语义色 Token（`desktop/src/index.css`）
全部使用 6 位十六进制颜色，放在 `:root` 与 `[data-theme="light"]` 的首个 `}` 之前，并在 `@theme inline` 中映射为 `--color-*`：

| Token | Dark (`:root`) | Light (`[data-theme="light"]`) | 用途 |
|---|---|---|---|
| `--incoming-peer-bg` | `#18212d` | `#eef3fa` | 普通会话来信气泡底色（冷灰蓝微染） |
| `--incoming-peer-border` | `#2b3b4e` | `#ccd8ea` | 普通会话来信气泡边框 |
| `--incoming-peer-accent` | `#7dd3fc` | `#0369a1` | 普通会话来信图标与来源头强调色 |
| `--incoming-peer-chip-bg` | `#223042` | `#dde7f5` | `@ project` 胶囊与附件 chip 底色 |
| `--incoming-lead-bg` | `#241f16` | `#fdf6e7` | 项目组长来信气泡底色（暖琥珀微染） |
| `--incoming-lead-border` | `#4a3c22` | `#ebd5a7` | 项目组长来信气泡边框 |
| `--incoming-lead-accent` | `#fbbf24` | `#92400e` | 项目组长徽标与来源头强调色 |
| `--incoming-lead-chip-bg` | `#332b1c` | `#f5e6c4` | 组长气泡内附件 chip 底色 |

对比度要求（由 `themeContrast.test.ts` 强制守护）：
- 两套主题下 `--fg` 对 `--incoming-peer-bg` 与 `--incoming-lead-bg` 对比度 ≥ 4.5:1；
- 两套主题下 `--incoming-peer-accent` 对 `--incoming-peer-bg` 对比度 ≥ 4.5:1；
- 两套主题下 `--incoming-lead-accent` 对 `--incoming-lead-bg` 对比度 ≥ 4.5:1；
- 两套主题下 `--fg-muted` 对 `--incoming-peer-chip-bg` 与 `--incoming-lead-chip-bg` 对比度 ≥ 4.5:1。

#### 气泡结构与样式
- 外层容器：`data-testid="incoming-session-bubble"`、`data-incoming-kind={origin.kind}`，类名：
  - `my-1.5 max-w-[82%] self-start rounded-2xl rounded-tl-sm border px-3.5 py-2.5 text-sm text-fg shadow-xs`
  - `peer` 态：`bg-incoming-peer-bg border-incoming-peer-border`
  - `lead` 态：`bg-incoming-lead-bg border-incoming-lead-border`
- **顶部来源栏**（`mb-1.5 flex flex-wrap items-center gap-1.5 text-xs`）：
  - **普通会话（`kind === "peer"`）**：
    - 图标：14×14 内联 SVG 对话气泡/消息箭头图标，着 `text-incoming-peer-accent`。
    - 主显示名：`origin.title` 优先；若无 `title`，显示截断后的短 ID（超过 12 字符取前 8 位 + `…`，如 `thread-1…`）。
    - 项目胶囊（`origin.project` 存在时）：`rounded-full bg-incoming-peer-chip-bg px-1.5 py-0.5 text-[11px] font-medium text-fg-muted`，文本为 `@ <project>`（经 `<HighlightText>` 渲染）。
    - 交互态：
      - 当 `onOpenThread` 已传入时：来源图标 + 主显示名包裹在 `<button type="button" data-testid="incoming-session-jump">` 中，末尾带一个精致的 `12×12` 右上跳转箭头 SVG，hover 时主显示名出现下划线且不透明度提升，`title` 提示 `t("chat.incoming.jumpToSessionTitle", { target: origin.title ?? origin.threadId })`，`aria-label` 使用 `t("chat.incoming.jumpToSessionAria", { target: origin.title ?? origin.threadId })`，focus-visible 使用 `outline-2 outline-offset-1 outline-fg-subtle`（已通过 `themeContrast` 焦点环门禁）；点击调用 `onOpenThread(origin.threadId)`。
      - 当 `onOpenThread` 未传入（如旁支只读快照）时：渲染为静态 `<span>`，`title` 仍显示完整 `origin.threadId`，不渲染跳转箭头。
  - **项目组长（`kind === "lead"`）**：
    - 图标：14×14 内联 SVG 徽章/星标图标，着 `text-incoming-lead-accent`。
    - 标签：`<span className="font-semibold text-incoming-lead-accent">{t("chat.incoming.leadLabel")}</span>`（中文「项目组长」/ 英文「Project Lead」）。
    - 无点击跳转按钮。
- **附件与图片区**（若有）：
  - 附件 chip 使用 `bg-incoming-peer-chip-bg` / `bg-incoming-lead-chip-bg` + `text-fg-muted`，保持 `data-testid="bubble-attachment"`，兼容既有测试语义。
  - 图片沿用现有 `<BubbleImage>` 渲染，不改变图片读取链路。
- **正文区**：
  - `<div className="whitespace-pre-wrap break-words leading-relaxed">` 包裹 `<UserMessageText text={parsed.body} links={shiftedLinks} query={query} tone="surface" />`。
  - 为 `UserMessageText` 增加可选参数 `tone?: "user" | "surface"`（默认 `"user"` 保持普通深蓝用户气泡的白底半透明链接样式 `bg-white/20 decoration-white/60 hover:bg-white/30` 不变；`"surface"` 态用于浅/深语义底色气泡，使用 `bg-raised/80 text-fg underline decoration-fg-subtle hover:bg-raised` 保证两套主题下内联链接清晰可读）。

### 3.3 转录与主布局接线

#### `ChatView.tsx`
- 新增可选 prop `onOpenThread?: (threadId: string) => void`，透传给：
  - `HistoryWindow`（并在其 `memo` 比较器中加入 `prev.onOpenThread === next.onOpenThread`）
  - `GroupedHistoryWindow`
  - `LiveTail`
  - `ChatItem`（并在其 `memo` 比较器中加入 `prev.onOpenThread === next.onOpenThread`）
- `ChatItem` 的 `case "userMessage"` 分支：
  - 调用 `parseIncomingSessionMessage(item.text)`；
  - 命中时返回 `<IncomingSessionBubble item={item} parsed={parsed} threadId={threadId} call={call} query={query} onOpenThread={onOpenThread} />`；
  - 未命中时走原有右侧深蓝用户气泡，逐字节不变。
- `collapsibleTurnProcess` 分组逻辑（`desktop/src/lib/turnProcessGroup.ts`）无需修改：跨会话来信底层仍是 `userMessage`，自然继续作为回合起点，后续的思考与工具调用仍按原规则归组折叠。

#### `MainLayout.tsx`
- 在 `MainLayout` 中定义稳定回调：
  ```ts
  const handleOpenIncomingThread = useCallback(
    (targetThreadId: string) => {
      void selectThread(targetThreadId, { reveal: true });
    },
    [selectThread],
  );
  ```
- 仅传给主视图 `<ChatView onOpenThread={handleOpenIncomingThread} ... />`；旁支视图 `<ChatView>` 保持不传。

### 3.4 国际化文案（`desktop/src/lib/i18n/messages/{zh,en}/shell.ts`）

在 `chat.*` 区块新增以下 4 个 key（严格遵守 `i18n.test.tsx` 与 `i18nCoverage.test.ts` 约束）：

| Key | zh-CN | en |
|---|---|---|
| `chat.incoming.leadLabel` | `项目组长` | `Project Lead` |
| `chat.incoming.peerAria` | `来自会话 {target} 的消息` | `Message from session {target}` |
| `chat.incoming.jumpToSessionTitle` | `跳转到会话：{target}` | `Jump to session: {target}` |
| `chat.incoming.jumpToSessionAria` | `跳转到发送方会话 {target}` | `Jump to sender session {target}` |

---

## 4. 边界情况与兼容性

1. **流式插话（`UserInterjection`）**：在 `Session` 入口已归一化为 `userMessage`，无需额外分支，运行中收到的跨会话插话同样会以左对齐来信气泡渲染。
2. **会话内搜索（`useTranscriptSearch`）**：
   - 搜索匹配底层扫描 `itemText(item)`（仍为完整 `item.text`），DOM 渲染中正文经 `UserMessageText -> HighlightText`、来源头标题与项目名经 `HighlightText` 均会产生 `<mark class="search-hit">`，保证搜索高亮与跳转命中一致。
3. **长文本与窄视口**：气泡设置 `max-w-[82%]` 与 `break-words`，头部 `flex-wrap`，窄屏或超长标题/项目名不会撑破 `max-w-3xl` 列宽导致横向滚动条。
4. **普通用户手打方括号文本**：如 `[todo] fix bug`、`[来自会话] hi`（缺 `threadId`）、`[来自会话 t1]`（无正文）均不命中解析规则，继续按普通蓝色用户气泡渲染。
5. **旁支只读快照与历史记录**：不传 `onOpenThread` 时自动降级为静态来源头，历史已落盘的跨会话消息无需任何数据迁移即可按新气泡样式展示。

---

## 5. 验证策略

1. **单元测试**：
   - `desktop/src/lib/incomingSessionMessage.test.ts`：覆盖全部 5 种前缀组合、多行正文、标题含 `@` 或 `|`、空白/非法前缀不误判、UTF-8 多字节 `links` 偏移平移与过滤。
   - `desktop/src/components/UserMessageText.test.tsx`：补充 `tone="surface"` 样式断言，确认默认 `"user"` 态不变。
   - `desktop/src/components/ChatView.test.tsx`：覆盖普通会话来信（左对齐、`peer` 态、剥离前缀、点击跳转触发 `onOpenThread`、无 `onOpenThread` 不渲染跳转按钮）、项目组长来信（`lead` 态、无跳转按钮）、普通用户气泡不受影响、搜索高亮命中正文与来源标题、附件保留。
   - `desktop/src/themeContrast.test.ts`：新增 `incoming session bubble semantic contrast` 用例，覆盖深浅两套主题 8 个新 token 的 6 位 hex 校验与 ≥ 4.5:1 对比度门禁。
2. **国际化与类型检查**：
   - 运行 `cd desktop && npm test`（覆盖 `i18n.test.tsx`、`i18nCoverage.test.ts`、`themeContrast.test.ts`、`ChatView.test.tsx` 等全部前端单测）与 `npm run build`（含 TypeScript 类型检查）。
3. **视觉回归截图验收**：
   - 在 `desktop/scripts/browser/session-view.tsx` 或临时验收中用 `npm run shot -- --page session-view`（深色 + 浅色）确认实际渲染观感、圆角比例、对比度与间距。
