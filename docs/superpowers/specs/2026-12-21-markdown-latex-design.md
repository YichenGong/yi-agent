# 会话正文 LaTeX 数学公式渲染设计

**日期：** 2026-12-21
**状态：** 已确认，待实现

## 1. 背景与目标

当前桌面端（及复用同一 React 前端的 iOS 远程端）的会话正文统一经由 `desktop/src/components/MarkdownText.tsx`（`react-markdown` + `remark-gfm` + `rehype-highlight` + `rehypeSearchMark`）渲染，不支持 LaTeX 数学公式。大模型回复中的 `$...$`、`$$...$$`、`\(...\)`、`\[...\]` 均按纯文本展示，公式与推导难以阅读。

本次改动在桌面端 Markdown 渲染管线中引入 KaTeX 数学公式支持，一次覆盖所有使用 `MarkdownText` 的场景（主会话 `AgentMessage`、子 agent 轨迹 `TraceEvent`、设置页技能详情 `SettingsSkillsTab` 以及 iOS 远程端）：

1. **支持四种主流 LaTeX 分隔符**：
   - 行内公式：`$...$` 与 `\(...\)`
   - 块级公式：`$$...$$` 与 `\[...\]`
2. **防止普通文本与货币金额误判**：
   - 不把 `$100`、`$5 to $10`、`价格是 $50 和 $80`、`foo$bar$baz` 等普通货币或路径中的 `$` 误渲染为数学公式。
   - 不转换围栏代码块（`` ``` `` / `~~~`）、行内代码（`` `...` ``）及转义字符（`\$`、`\\(`、`\\[`）中的内容。
3. **优雅容错与流式兼容**：
   - 未闭合分隔符（如流式生成中途的 `$$\sum_{i=1}^n`）和非法 LaTeX 语法（如 `$\unknowncmd$`）不得抛出未捕获异常或导致组件白屏；渲染器在 `throwOnError: false` 下平滑降级，或保持原文可读。
4. **保持既有安全、主题、字号、搜索与移动端收口**：
   - 不启用 `rehype-raw`，保持 XSS 防护；KaTeX 字体随 Vite 同源打包，满足现有 Tauri CSP `font-src 'self' data:`，不改 CSP、不发外网请求。
   - 兼容深色/浅色双主题、三档字号（`small` / `standard` / `large`）与窄屏/移动端（超长块级公式在自身容器内横向滚动，不撑破会话列或 `.subagent-trace` 面板）。
   - 与会话内搜索高亮 `rehypeSearchMark` 兼容，避免在 KaTeX 隐藏 MathML 子树中产生重复 `<mark>` 或非法 HTML 嵌套。
5. **非目标**：
   - 不改动用户消息气泡（`UserMessageText` 纯文本渲染，不经过 Markdown）。
   - 不改动 CLI / TUI（`yi-agent-rs/crates/yi-agent/src/tui/markdown.rs` 已通过 `pulldown-cmark` 的 `ENABLE_MATH` 独立支持）。
   - 不新增设置开关（数学公式渲染默认开启，与代码高亮、GFM 表格一致）。

## 2. 依赖选型与版本约束

在 `desktop/package.json` 的 `dependencies` 中新增：

- `remark-math`: `^6.0.0`（依赖 `unified ^11.0.0`，与当前 `unified 11.0.5`、`react-markdown 10.1.0` 同主版本）
- `rehype-katex`: `^7.0.1`（依赖 `katex ^0.16.0`、`vfile ^6.0.0`、`@types/hast ^3.0.0`）
- `katex`: `^0.16.22`（必须锁定 `0.16.x`，与 `rehype-katex@7` 和 `micromark-extension-math@3` 的 `katex ^0.16.0` 对齐，避免顶层与嵌套并存双份 `katex`）

样式与字体打包：

- 在 `desktop/src/components/MarkdownText.tsx`（与既有 `import "highlight.js/styles/github-dark.css"` 并列）引入 `import "katex/dist/katex.min.css";`。
- Vite 自动将 CSS 中 `url()` 引用的 KaTeX 字体（`.woff2` / `.woff` / `.ttf`）打包到 `dist/assets/`，由同源加载，天然满足 `desktop/src-tauri/tauri.conf.json` 中 `font-src 'self' data:` 与 `style-src 'self' 'unsafe-inline'`，无需修改 `tauri.conf.json` 或 `vite.config.ts`。

## 3. 分隔符归一化与防误判预处理

### 3.1 模块边界：`desktop/src/lib/preprocessMath.ts`

新增纯函数模块 `preprocessMath(markdown: string): string`，在传入 `ReactMarkdown` 之前对原始 Markdown 文本做轻量的、代码感知的预处理，将大模型常用的 `\(...\)` 与 `\[...\]` 归一化为 `remark-math` 原生识别的 `$...$` 与 `$$...$$`，并对单美元符 `$...$` 做防货币误判保护。

### 3.2 代码块与转义保护规则

`preprocessMath` 必须按状态机单遍扫描（禁止对全文直接做全局正则替换），严格跳过以下区域并原样保留：

1. **围栏代码块**：行首（允许最多 3 个前导空格）以 3 个及以上 `` ` `` 或 `~` 开启的块，直到匹配同字符、长度不少于开启符的闭合围栏或文本末尾。
2. **行内代码 span**：按 CommonMark 规则，匹配长度 `N` 的连续反引号开启并直到下一个恰好长度 `N` 的连续反引号关闭；若未闭合则仅将当前反引号序列按普通文本处理，继续扫描后续内容。
3. **转义序列**：`\\` 后紧跟任一字符（如 `\$`、`\\(`、`\\[`、`\\` 本身）作为整体跳过，不触发分隔符转换；`\\` 后紧跟 `(` 时，前半 `\\` 是被转义的反斜杠，因此 `\\(` 不应被当作 `\(` 数学起始符。

### 3.3 分隔符归一化规则

在非代码、非转义区域内：

1. **块级 `\[ ... \]`**：
   - 匹配 `\[` 到其后最近的未转义 `\]`（支持跨行，内部不含未闭合围栏）。
   - 转换为独立块级公式：前后保证换行，写作 `\n$$\n<inner.trim()>\n$$\n`（若 `inner.trim()` 为空则原样保留，不转换）。
   - 若 `\[` 未闭合（如流式输出中途），原样保留不转换。
2. **行内 `\( ... \)`**：
   - 匹配 `\(` 到其后最近的未转义 `\)`（不允许跨空行 `\n\n`）。
   - 转换为 `$<inner.trim()>$`（若 `inner.trim()` 为空则原样保留）。
   - 若 `\(` 未闭合，原样保留不转换。
3. **原生 `$$ ... $$`**：
   - 直接放行交给 `remark-math` 处理（扫描器跳过整段 `$$...$$`，避免内部再被单 `$` 规则拆坏）。
4. **单美元符 `$ ... $` 防货币误判（Pandoc / GitHub 风格启发式）**：
   - 为避免普通货币金额（如 `Costs $5 and $10.`、`$100`、`$50 / $80`）被 `remark-math` 误解析为行内数学，对单 `$` 采用以下判定：
     - 开启 `$`：紧随其后的字符**不能是空白**（空格/制表/换行）；且开启 `$` 的前一个字符若为字母或数字（如 `foo$x$`）则不视为数学开启。
     - 闭合 `$`：前一个字符**不能是空白**；且闭合 `$` 紧随其后的字符**不能是数字**（如 `$5 and $10` 中第二个 `$` 后紧跟 `1`，拒绝作为闭合符）。
     - 内部内容不能跨空行（`\n\n`）。
     - 若一对单 `$...$` 满足上述条件，则视为合法行内公式原样保留给 `remark-math`；若某个独立 `$` 无法构成合法行内公式（或因紧跟数字/空白等原因被判为非公式货币符号），则将其转义为 `\$`，防止 `remark-math` 把两个相隔较远的货币符号（如 `It costs $5 today and $10 tomorrow.`）误配成一段斜体数学公式。
   - **典型用例对照**：
     - `$E = mc^2$` → 渲染为行内公式
     - `$x$`、`$\alpha + \beta$`、`$a_1 + a_2$` → 渲染为行内公式
     - `价格是 $100` → 保持纯文本 `价格是 $100`
     - `It costs $5 and $10.` → 保持纯文本 `It costs $5 and $10.`
     - `预算 $50 到 $80 之间` → 保持纯文本 `预算 $50 到 $80 之间`
     - `\(a^2 + b^2 = c^2\)` → 渲染为行内公式
     - `\[\int_0^1 x^2 \, dx = \frac{1}{3}\]` → 渲染为块级公式
     - `` `$x$` `` 与 `` `\(...\)` `` → 保持行内代码，不渲染为公式
     - 围栏代码块内的 `$$x$$`、`\[x\]` → 保持代码块，不渲染为公式

### 3.4 `remark-math` 配置

`remarkPlugins` 配置为：

```ts
const REMARK_PLUGINS: PluggableList = [remarkGfm, [remarkMath, { singleDollarTextMath: true }]];
```

将该数组提升为模块级常量（无动态参数），避免每次渲染重建插件数组。

## 4. 渲染管线顺序与 `rehypeSearchMark` 兼容

### 4.1 `rehypePlugins` 顺序

在 `desktop/src/components/MarkdownText.tsx` 中，`rehypePlugins` 顺序定为：

```ts
const rehypePlugins = useMemo(
  (): PluggableList => [
    [rehypeKatex, { throwOnError: false, strict: "ignore" }],
    rehypeHighlight,
    [rehypeSearchMark, { query }],
  ],
  [query],
);
```

顺序设计理由：

1. **`rehypeKatex` 在 `rehypeHighlight` 之前**：` ```math ` 围栏代码块会被 `rehypeKatex` 直接替换为 KaTeX 节点，避免 `rehypeHighlight` 对 `language-math` 代码块做无谓的语法高亮分词。
2. **`rehypeHighlight` 在 `rehypeSearchMark` 之前**：保持既有行为，普通代码块先切成 `span.hljs-*`，再由 `rehypeSearchMark` 标记命中文本。
3. **`rehypeSearchMark` 显式跳过 KaTeX 子树**：见 4.2。

### 4.2 `rehypeSearchMark` 跳过 `.katex` 子树

KaTeX 渲染的每个公式同时包含隐藏的 `.katex-mathml`（含 `<math>` / `<semantics>` / `<annotation>`）与可视的 `.katex-html`。如果 `rehypeSearchMark` 进入 `.katex` 子树：
- 会在隐藏 MathML 与可视 HTML 中产生**双份 `<mark>`**；
- 会向 `<math>` / `<annotation>` 中插入非法的 HTML `<mark>` 节点；
- 会破坏 KaTeX 精密的排版盒模型与字形基线。

因此，在 `desktop/src/lib/rehypeSearchMark.ts` 中调整遍历逻辑：遍历元素节点时，一旦遇到 `tagName === "mark"` 或 `className` 含 `"katex"`（或 `tagName === "math"`）的元素，直接返回 `SKIP`（来自 `unist-util-visit`），跳过其整棵子树，不向公式 DOM 内注入 `<mark>`。

数据层 `desktop/src/lib/searchIndex.ts` 已在注释中明确说明「命中数 != 可见 mark 数」的已知分叉（如 markdown 语法字符、折叠 reasoning 等），在 `searchIndex.ts` 的注释中补充数学公式（`.katex` 子树跳过 DOM `<mark>`）即可，不改动 `collectHits` 的既有算法。

### 4.3 流式性能与 memo

`MarkdownText` 保持 `memo(..., (prev, next) => prev.text === next.text && prev.query === next.query)`；`preprocessMath(text)` 用 `useMemo(() => preprocessMath(text), [text])` 记忆，只有当 `text` 变化时重新预处理。

## 5. 样式、双主题、字号缩放与移动端收口

在 `desktop/src/index.css` 中新增针对 `.prose` 与 `.trace-prose` 下 KaTeX 元素的样式规则（**不修改**任何现有 `:root`、`[data-theme="light"]`、`[data-font-scale]`、`[data-mobile="true"]` 既有规则块，以免破坏 `themeContrast.test.ts`、`fontScaleCss.test.ts`、`mobileLayout.test.ts` 门禁）：

1. **颜色继承双主题**：
   - KaTeX 默认继承父元素 `color`，而 `.prose` 已在深色与 `[data-theme="light"] .prose` 下正确设置 `--tw-prose-body` 颜色；显式确保 `.prose .katex { color: inherit; }`，在深浅主题下均保持与正文一致的高对比度。
2. **字号跟随 `--font-scale`**：
   - KaTeX 默认 `.katex { font-size: 1.21em; }` 相对父级 `em` 缩放，已随 `html[data-font-scale] .prose { font-size: var(--text-base) }` 自动缩放；将其微调为 `1.1em`（`.prose .katex { font-size: 1.1em; }`），避免行内公式在正文里显得过于突兀并撑高行距。
3. **块级公式横向滚动与窄屏收口**：
   - 块级公式（`.prose .katex-display`）：
     ```css
     .prose .katex-display {
       overflow-x: auto;
       overflow-y: hidden;
       max-width: 100%;
       padding: 0.25rem 0;
     }
     .prose .katex-display > .katex {
       white-space: nowrap;
     }
     ```
   - 超长公式在自身盒子内横向滚动，不会撑宽会话列（桌面与 iOS 390pt 窄屏）或 `.subagent-trace` 260px 窄栏，且 `padding: 0.25rem 0` 防止上下标或积分号在 `overflow-y: hidden` 时被裁切。
   - `.trace-prose .katex-display` 同样受 `max-width: 100%; overflow-x: auto;` 约束。

## 6. 测试与验收标准

### 6.1 单元测试（Vitest）

1. **`desktop/src/lib/preprocessMath.test.ts`**（新建）：
   - `\(...\)` 转 `$...$`、`\[...\]` 转块级 `$$...$$`（含多行公式）。
   - 货币金额与普通 `$` 不误判：`$100`、`It costs $5 and $10.`、`预算 $50 到 $80`、`foo$bar$baz`、`$ 1 + 2 $`（内侧有空白）。
   - 合法单 `$` 公式保留：`$x$`、`$E = mc^2$`、`$\alpha + \beta$`、一行内多个公式 `$a$ and $b$`。
   - 代码保护：行内代码 `` `$x$` ``、`` `\(...\)` ``、双反引号 ```` `` `$x$` `` ``、围栏代码块（`` ``` `` 与 `~~~`）内的 `$` / `\(` / `\[` 原样不变。
   - 转义保护：`\$100`、`\\(x\\)`、`\\[x\\]` 不误转换。
   - 未闭合分隔符（流式半成品）：`$$ \frac{a}{b`、`\[ \sum_i`、`\( x + 1`、`$x + 1` 不崩溃且保留原文。
2. **`desktop/src/lib/rehypeSearchMark.test.ts`**（扩展）：
   - 接入 `remarkMath` + `rehypeKatex` 的管线测试：正文文本正常命中 `<mark class="search-hit">`，但 `.katex` / `.katex-mathml` / `<annotation>` 内 **0 个 `<mark>`**。
3. **`desktop/src/components/MarkdownText.test.tsx`**（扩展）：
   - 渲染行内 `$E = mc^2$` 与 `\(...\)` 产生 `.katex` 元素（不含 `.katex-display`）。
   - 渲染块级 `$$...$$` 与 `\[...\]` 产生 `.katex-display` 与 `.katex` 元素。
   - 货币文本 `It costs $5 and $10.` 不产生 `.katex` 元素，文字保持完整。
   - 非法 LaTeX（如 `$\invalidcommand$`）与未闭合公式不抛异常、正常渲染。
   - 代码块内的 `$x^2$` 仍渲染在 `<code>` 内，不产生 `.katex`。
   - 同时开启 `query` 搜索高亮与公式时，正文命中 `<mark.search-hit>`、公式内部无 `<mark>`。
   - XSS 防护保持有效（`<script>` 仍被丢弃）。

### 6.2 现有门禁与构建验收

在 `desktop/` 下执行并全部通过：
- `npx tsc --noEmit`
- `npx vitest run`（含 `themeContrast.test.ts`、`fontScaleCss.test.ts`、`mobileLayout.test.ts`、`MarkdownText.test.tsx`、`rehypeSearchMark.test.ts`、`preprocessMath.test.ts` 等全量单测）
- `npm run build`（验证 Vite 成功打包且 `dist/assets/` 中包含 KaTeX 字体文件）

### 6.3 项目进度文档更新

按 `CLAUDE.md` 项目进度维护规范，在实现完成后的同一提交/分支内：
- 更新 `docs/project-management/desktop.md`：将「markdown 中的 LaTeX / 数学公式渲染」从「不做什么（非目标）」移出，并在 Features 中登记对应 `[x]` 条目与可验证判据。
- 同步更新 `docs/project-management/README.md` 中 `desktop` 模块的计数与 spec/plan 链接。
