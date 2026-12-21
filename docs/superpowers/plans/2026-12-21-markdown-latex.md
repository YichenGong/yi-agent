# Session Message LaTeX Rendering Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable LaTeX math rendering (`$...$`, `$$...$$`, `\(...\)`, `\[...\]`) in desktop/iOS session markdown bodies via `remark-math`, `rehype-katex`, and `katex`, with currency false-positive protection, safe search highlighting, dual-theme/font-scale/mobile overflow styling, and full unit/build verification.

**Architecture:** Add a pure, single-pass code-aware preprocessor (`desktop/src/lib/preprocessMath.ts`) that normalizes `\(...\)` / `\[...\]` into `$...$` / `$$...$$` and escapes non-math currency `$` signs while skipping fenced code blocks, inline code spans, and escaped sequences. Wire `remark-math`, `rehype-katex`, and `katex/dist/katex.min.css` into `desktop/src/components/MarkdownText.tsx`, update `desktop/src/lib/rehypeSearchMark.ts` to skip `.katex`/`math` subtrees via `SKIP`, and add minimal theme/font-scale/overflow CSS rules in `desktop/src/index.css`.

**Tech Stack:** TypeScript, React 19, `react-markdown@10`, `unified@11`, `remark-math@^6.0.0`, `rehype-katex@^7.0.1`, `katex@^0.16.22`, Vitest 3, Vite 8, Tailwind CSS v4.

## Global Constraints

- `katex` MUST be locked to `^0.16.22` (matching `rehype-katex@7` and `micromark-extension-math@3`'s `katex ^0.16.0` requirement; do NOT install `katex@0.19+`).
- Do NOT enable `rehype-raw` in `MarkdownText.tsx`; XSS protection must remain intact.
- Do NOT modify `desktop/src-tauri/tauri.conf.json` CSP (`font-src 'self' data:` and `style-src 'self' 'unsafe-inline'` already permit Vite-bundled KaTeX fonts and styles) or `desktop/vite.config.ts`.
- Do NOT modify existing `:root`, `[data-theme="light"]`, `html[data-font-scale]`, or `[data-mobile="true"]` CSS blocks in `desktop/src/index.css` so `themeContrast.test.ts`, `fontScaleCss.test.ts`, and `mobileLayout.test.ts` remain green.
- Do NOT touch `UserMessageText` (user bubbles remain plain text) or Rust TUI (`yi-agent-rs/crates/yi-agent/src/tui/markdown.rs`).
- Commit messages must use conventional commits (first line <= 72 chars) and must NOT include `Co-Authored-By: Claude ...`.
- Spec reference: `docs/superpowers/specs/2026-12-21-markdown-latex-design.md`.

---

### Task 1: Install `remark-math`, `rehype-katex`, and `katex@0.16` dependencies

**Files:**
- Modify: `desktop/package.json`
- Modify: `desktop/package-lock.json`

**Interfaces:**
- Consumes: existing `desktop/package.json` (`react-markdown@^10.1.0`, `unified@^11.0.5`).
- Produces: installed packages `remark-math@^6.0.0`, `rehype-katex@^7.0.1`, `katex@^0.16.22` in `desktop/package.json` and `desktop/package-lock.json`.

- [ ] **Step 1: Install packages with exact major/minor constraints**

Run:
```bash
cd desktop && npm install remark-math@^6.0.0 rehype-katex@^7.0.1 katex@^0.16.22
```
Expected: `npm install` succeeds cleanly; `desktop/package.json` lists `"katex": "^0.16.22"`, `"rehype-katex": "^7.0.1"`, `"remark-math": "^6.0.0"` under `dependencies`.

- [ ] **Step 2: Verify single `katex` 0.16.x resolution and existing tests still pass**

Run:
```bash
cd desktop && npm ls katex && npx tsc --noEmit && npx vitest run src/components/MarkdownText.test.tsx
```
Expected: `npm ls katex` shows only `0.16.x` (no duplicate `0.19.x`), `tsc --noEmit` exits 0, `MarkdownText.test.tsx` passes.

- [ ] **Step 3: Commit dependency update**

```bash
git add desktop/package.json desktop/package-lock.json
git commit -m "chore(desktop): add remark-math, rehype-katex, and katex 0.16"
```

---

### Task 2: Implement code-aware LaTeX delimiter preprocessor (`preprocessMath.ts`)

**Files:**
- Create: `desktop/src/lib/preprocessMath.ts`
- Create: `desktop/src/lib/preprocessMath.test.ts`

**Interfaces:**
- Consumes: none (pure TypeScript string scanner).
- Produces: `export function preprocessMath(markdown: string): string` in `desktop/src/lib/preprocessMath.ts`.

- [ ] **Step 1: Write the failing unit tests**

Create `desktop/src/lib/preprocessMath.test.ts`:

```ts
import { describe, it, expect } from "vitest";
import { preprocessMath } from "./preprocessMath";

describe("preprocessMath", () => {
  it("converts inline \\(...\\) to $...$", () => {
    expect(preprocessMath("Value is \\(a^2 + b^2 = c^2\\).")).toBe("Value is $a^2 + b^2 = c^2$.");
    expect(preprocessMath("Both \\( x \\) and \\( y \\).")).toBe("Both $x$ and $y$.");
  });

  it("converts block \\[...\\] to multiline $$...$$", () => {
    expect(preprocessMath("Result:\n\\[\\int_0^1 x^2 \\, dx = \\frac{1}{3}\\]\nDone.")).toBe(
      "Result:\n$$\n\\int_0^1 x^2 \\, dx = \\frac{1}{3}\n$$\nDone.",
    );
    expect(preprocessMath("\\[\na + b\n\\]")).toBe("\n$$\na + b\n$$\n");
  });

  it("keeps valid single-dollar inline math intact", () => {
    expect(preprocessMath("Einstein wrote $E = mc^2$.")).toBe("Einstein wrote $E = mc^2$.");
    expect(preprocessMath("$x$, $\\alpha + \\beta$, and $a_1 + a_2$")).toBe(
      "$x$, $\\alpha + \\beta$, and $a_1 + a_2$",
    );
  });

  it("keeps native $$...$$ block math intact without touching inner $", () => {
    const src = "$$\n\\sum_{i=1}^n i = \\frac{n(n+1)}{2}\n$$";
    expect(preprocessMath(src)).toBe(src);
  });

  it("escapes currency amounts and prevents false-positive pairing", () => {
    expect(preprocessMath("价格是 $100")).toBe("价格是 \\$100");
    expect(preprocessMath("It costs $5 and $10.")).toBe("It costs \\$5 and \\$10.");
    expect(preprocessMath("预算 $50 到 $80 之间")).toBe("预算 \\$50 到 \\$80 之间");
    expect(preprocessMath("foo$bar$baz")).toBe("foo\\$bar\\$baz");
    expect(preprocessMath("spaced $ 1 + 2 $ stays text")).toBe(
      "spaced \\$ 1 + 2 \\$ stays text",
    );
  });

  it("does not transform math inside inline code spans", () => {
    expect(preprocessMath("Use `$x$` and `\\(y\\)` and `\\[z\\]`")).toBe(
      "Use `$x$` and `\\(y\\)` and `\\[z\\]`",
    );
    expect(preprocessMath("Double backticks `` `$x$` and \\(a\\) `` end")).toBe(
      "Double backticks `` `$x$` and \\(a\\) `` end",
    );
  });

  it("does not transform math inside fenced code blocks (backticks and tildes)", () => {
    const fencedBacktick = "```tex\n\\(a + b\\)\n\\[c + d\\]\n$100\n```";
    expect(preprocessMath(fencedBacktick)).toBe(fencedBacktick);

    const fencedTilde = "~~~\n\\(x\\)\n$5 and $10\n~~~";
    expect(preprocessMath(fencedTilde)).toBe(fencedTilde);
  });

  it("respects backslash escapes", () => {
    expect(preprocessMath("Escaped \\$100 and \\\\(not math\\\\) and \\\\[not block\\\\]")).toBe(
      "Escaped \\$100 and \\\\(not math\\\\) and \\\\[not block\\\\]",
    );
  });

  it("leaves unclosed delimiters intact for streaming tolerance", () => {
    expect(preprocessMath("Streaming $$\\frac{a}{b")).toBe("Streaming $$\\frac{a}{b");
    expect(preprocessMath("Streaming \\[\\sum_i")).toBe("Streaming \\[\\sum_i");
    expect(preprocessMath("Streaming \\(x + 1")).toBe("Streaming \\(x + 1");
    expect(preprocessMath("Streaming $x + 1")).toBe("Streaming \\$x + 1");
  });

  it("leaves empty \\(\\) and \\[\\] intact", () => {
    expect(preprocessMath("Empty \\(  \\) and \\[   \\]")).toBe("Empty \\(  \\) and \\[   \\]");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/lib/preprocessMath.test.ts
```
Expected: FAIL because `./preprocessMath` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/lib/preprocessMath.ts`**

Create `desktop/src/lib/preprocessMath.ts`:

```ts
/**
 * 代码感知的 LaTeX 数学分隔符预处理：
 * 1. 把大模型常用的 `\(...\)` 与 `\[...\]` 归一化为 `remark-math` 识别的 `$...$` / `$$...$$`。
 * 2. 对单 `$` 做货币防误判保护：不符合行内公式边界规则的独立 `$` 转义为 `\$`，
 *    避免 `It costs $5 and $10.` 被 `remark-math` 误配对成公式。
 * 3. 严格跳过围栏代码块（``` / ~~~）、行内代码 span（任意长度反引号）与反斜杠转义序列。
 * 4. 未闭合的流式半成品公式原样保留，绝不抛异常。
 */

const isWhitespace = (ch: string | undefined): boolean =>
  ch === " " || ch === "\t" || ch === "\n" || ch === "\r";

const isAsciiAlphaNum = (ch: string | undefined): boolean =>
  ch !== undefined && /[A-Za-z0-9]/.test(ch);

const isDigit = (ch: string | undefined): boolean => ch !== undefined && /[0-9]/.test(ch);

/** 检查位置 `pos` 是否处于行首（允许最多 3 个前导空格），若是且遇到 >=3 个 ` 或 ~ 则返回围栏信息。 */
function matchFenceOpen(
  text: string,
  pos: number,
): { char: "`" | "~"; count: number; lineEnd: number } | null {
  if (pos > 0 && text[pos - 1] !== "\n") return null;
  let i = pos;
  let spaces = 0;
  while (i < text.length && text[i] === " " && spaces < 3) {
    i++;
    spaces++;
  }
  const ch = text[i];
  if (ch !== "`" && ch !== "~") return null;
  let count = 0;
  while (i < text.length && text[i] === ch) {
    i++;
    count++;
  }
  if (count < 3) return null;
  // CommonMark: backtick fence info string cannot contain backticks.
  let lineEnd = i;
  while (lineEnd < text.length && text[lineEnd] !== "\n") {
    if (ch === "`" && text[lineEnd] === "`") return null;
    lineEnd++;
  }
  return { char: ch, count, lineEnd };
}

/** 从 `pos`（行首）判断是否匹配闭合围栏。 */
function isFenceClose(text: string, pos: number, char: "`" | "~", minCount: number): number {
  let i = pos;
  let spaces = 0;
  while (i < text.length && text[i] === " " && spaces < 3) {
    i++;
    spaces++;
  }
  let count = 0;
  while (i < text.length && text[i] === char) {
    i++;
    count++;
  }
  if (count < minCount) return -1;
  while (i < text.length && (text[i] === " " || text[i] === "\t" || text[i] === "\r")) {
    i++;
  }
  if (i === text.length || text[i] === "\n") {
    return i < text.length ? i + 1 : i;
  }
  return -1;
}

/** 在 `start` 之后查找未转义的 `closeSeq`（`\)` 或 `\]`），可选禁止跨空行。 */
function findUnescapedClose(
  text: string,
  start: number,
  closeSeq: "\\)" | "\\]",
  allowBlankLine: boolean,
): number {
  let i = start;
  while (i < text.length) {
    if (!allowBlankLine && text[i] === "\n" && text[i + 1] === "\n") {
      return -1;
    }
    if (text[i] === "\\" && i + 1 < text.length) {
      if (text[i] === closeSeq[0] && text[i + 1] === closeSeq[1]) {
        return i;
      }
      // 跳过被转义的两个字符（如 \\ 或 \) 以外的转义）
      i += 2;
      continue;
    }
    i++;
  }
  return -1;
}

/** 查找与单 `$` 匹配的闭合 `$`（Pandoc / GitHub 启发式防货币误判）。 */
function findValidSingleDollarClose(text: string, openPos: number): number {
  // 开启 `$` 之前不能是字母/数字（如 foo$x$）
  if (openPos > 0 && isAsciiAlphaNum(text[openPos - 1])) return -1;
  // 开启 `$` 紧随其后不能是空白或另一个 `$`
  const nextCh = text[openPos + 1];
  if (nextCh === undefined || isWhitespace(nextCh) || nextCh === "$") return -1;

  let i = openPos + 1;
  while (i < text.length) {
    const ch = text[i];
    if (ch === "\n" && text[i + 1] === "\n") return -1;
    if (ch === "\\" && i + 1 < text.length) {
      i += 2;
      continue;
    }
    if (ch === "$") {
      // 不把 `$$` 当作单 `$` 闭合符
      if (text[i + 1] === "$") return -1;
      const prevCh = text[i - 1];
      const afterCh = text[i + 1];
      // 闭合 `$` 前不能是空白，后不能紧跟数字（防 `$5 and $10`）
      if (!isWhitespace(prevCh) && !isDigit(afterCh)) {
        return i;
      }
      return -1;
    }
    i++;
  }
  return -1;
}

export function preprocessMath(markdown: string): string {
  if (!markdown.includes("$") && !markdown.includes("\\(") && !markdown.includes("\\[")) {
    return markdown;
  }

  let out = "";
  let i = 0;
  const n = markdown.length;

  while (i < n) {
    // 1. 围栏代码块（行首 ``` 或 ~~~）
    const fence = matchFenceOpen(markdown, i);
    if (fence) {
      let cursor = fence.lineEnd < n ? fence.lineEnd + 1 : n;
      while (cursor < n) {
        const closeEnd = isFenceClose(markdown, cursor, fence.char, fence.count);
        if (closeEnd !== -1) {
          cursor = closeEnd;
          break;
        }
        const nextNl = markdown.indexOf("\n", cursor);
        cursor = nextNl === -1 ? n : nextNl + 1;
      }
      out += markdown.slice(i, cursor);
      i = cursor;
      continue;
    }

    const ch = markdown[i];

    // 2. 行内代码 span（CommonMark 任意长度反引号）
    if (ch === "`") {
      let ticks = 0;
      while (i + ticks < n && markdown[i + ticks] === "`") ticks++;
      const closePattern = "`".repeat(ticks);
      let search = i + ticks;
      let closePos = -1;
      while (search < n) {
        const idx = markdown.indexOf(closePattern, search);
        if (idx === -1) break;
        const beforeOk = idx === 0 || markdown[idx - 1] !== "`";
        const afterOk = idx + ticks >= n || markdown[idx + ticks] !== "`";
        if (beforeOk && afterOk) {
          closePos = idx + ticks;
          break;
        }
        search = idx + 1;
      }
      if (closePos !== -1) {
        out += markdown.slice(i, closePos);
        i = closePos;
      } else {
        out += markdown.slice(i, i + ticks);
        i += ticks;
      }
      continue;
    }

    // 3. 反斜杠转义与 \( / \[ 分隔符
    if (ch === "\\" && i + 1 < n) {
      const next = markdown[i + 1];
      if (next === "[") {
        const closeIdx = findUnescapedClose(markdown, i + 2, "\\]", true);
        if (closeIdx !== -1) {
          const inner = markdown.slice(i + 2, closeIdx).trim();
          if (inner.length > 0) {
            const needLeadingNl = out.length > 0 && !out.endsWith("\n");
            const prefix = needLeadingNl ? "\n" : out.length === 0 ? "\n" : "";
            const nextChar = markdown[closeIdx + 2];
            const suffix = nextChar === "\n" ? "" : "\n";
            out += `${prefix}$$\n${inner}\n$$${suffix}`;
            i = closeIdx + 2;
            continue;
          }
        }
        out += "\\[";
        i += 2;
        continue;
      }

      if (next === "(") {
        const closeIdx = findUnescapedClose(markdown, i + 2, "\\)", false);
        if (closeIdx !== -1) {
          const inner = markdown.slice(i + 2, closeIdx).trim();
          if (inner.length > 0) {
            out += `$${inner}$`;
            i = closeIdx + 2;
            continue;
          }
        }
        out += "\\(";
        i += 2;
        continue;
      }

      // 其他转义（如 \$、\\、\( 前的 \\）：整对原样跳过
      out += markdown.slice(i, i + 2);
      i += 2;
      continue;
    }

    // 4. 块级 $$...$$ 原样跳过，避免内部触发单 $ 规则
    if (ch === "$" && markdown[i + 1] === "$") {
      let j = i + 2;
      let closeIdx = -1;
      while (j < n) {
        if (markdown[j] === "\\" && j + 1 < n) {
          j += 2;
          continue;
        }
        if (markdown[j] === "$" && markdown[j + 1] === "$") {
          closeIdx = j + 2;
          break;
        }
        j++;
      }
      if (closeIdx !== -1) {
        out += markdown.slice(i, closeIdx);
        i = closeIdx;
      } else {
        // 流式未闭合 $$，原样保留到末尾
        out += markdown.slice(i);
        i = n;
      }
      continue;
    }

    // 5. 单 $ 行内公式 vs 货币防误判
    if (ch === "$") {
      const closeIdx = findValidSingleDollarClose(markdown, i);
      if (closeIdx !== -1) {
        out += markdown.slice(i, closeIdx + 1);
        i = closeIdx + 1;
      } else {
        out += "\\$";
        i += 1;
      }
      continue;
    }

    out += ch;
    i += 1;
  }

  return out;
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run:
```bash
cd desktop && npx vitest run src/lib/preprocessMath.test.ts
```
Expected: PASS (all 10 tests green).

- [ ] **Step 5: Commit `preprocessMath`**

```bash
git add desktop/src/lib/preprocessMath.ts desktop/src/lib/preprocessMath.test.ts
git commit -m "feat(desktop): add code-aware LaTeX delimiter preprocessor"
```

---

### Task 3: Skip KaTeX subtrees in `rehypeSearchMark` and document divergence in `searchIndex`

**Files:**
- Modify: `desktop/src/lib/rehypeSearchMark.ts:1-63`
- Modify: `desktop/src/lib/rehypeSearchMark.test.ts:1-61`
- Modify: `desktop/src/lib/searchIndex.ts:30-45`

**Interfaces:**
- Consumes: `SKIP` from `unist-util-visit`, `remark-math`, `rehype-katex` (in test).
- Produces: updated `rehypeSearchMark` that never inserts `<mark>` inside `.katex` or `<math>` subtrees.

- [ ] **Step 1: Add failing test in `desktop/src/lib/rehypeSearchMark.test.ts`**

Update `desktop/src/lib/rehypeSearchMark.test.ts` to add `remarkMath` and `rehypeKatex` tests:

```ts
import remarkMath from "remark-math";
import rehypeKatex from "rehype-katex";
```

Add helper and test cases at the bottom of `describe("rehypeSearchMark", ...)`:

```ts
async function toHastWithMath(markdown: string, query: string) {
  const processor = unified()
    .use(remarkParse)
    .use(remarkGfm)
    .use(remarkMath)
    .use(remarkRehype)
    .use(rehypeKatex, { throwOnError: false, strict: "ignore" })
    .use(rehypeSearchMark, { query });
  return processor.run(processor.parse(markdown));
}

  it("skips KaTeX formula subtrees so hidden MathML and glyphs get no marks", async () => {
    const tree = await toHastWithMath("alpha $alpha + beta$ alpha", "alpha");
    expect(marks(tree)).toEqual(["alpha", "alpha"]);
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/lib/rehypeSearchMark.test.ts
```
Expected: FAIL because `rehypeSearchMark` currently visits `.katex-mathml` (`<annotation>`) and `.katex-html`, producing extra `<mark>` hits beyond `["alpha", "alpha"]`.

- [ ] **Step 3: Update `desktop/src/lib/rehypeSearchMark.ts` to skip `.katex` and `<math>` elements**

Update `desktop/src/lib/rehypeSearchMark.ts`:

```ts
import { visit, SKIP } from "unist-util-visit";
import { findMatches } from "./searchHits";
import type { Root, Element, Text } from "hast";

/** 命中片段的标签名。样式在 `index.css` 里按它取。 */
export const SEARCH_HIT_TAG = "mark";
/** 命中片段的 class，测试与样式共用。 */
export const SEARCH_HIT_CLASS = "search-hit";

function makeMark(value: string): Element {
  return {
    type: "element",
    tagName: SEARCH_HIT_TAG,
    properties: { className: [SEARCH_HIT_CLASS] },
    children: [{ type: "text", value }],
  };
}

function hasClass(el: Element, cls: string): boolean {
  const raw = el.properties?.className;
  if (Array.isArray(raw)) return raw.includes(cls);
  if (typeof raw === "string") return raw.split(/\s+/).includes(cls);
  return false;
}

function shouldSkipSubtree(el: Element): boolean {
  return el.tagName === SEARCH_HIT_TAG || el.tagName === "math" || hasClass(el, "katex");
}
```

In `rehypeSearchMark`, visit all nodes (or check elements before descending) so `.katex`, `<math>`, and `<mark>` subtrees are skipped cleanly:

```ts
export function rehypeSearchMark(options: { query: string }) {
  const query = options?.query ?? "";
  return (tree: Root): void => {
    if (query.trim() === "") return;
    visit(tree, (node, index, parent) => {
      if (node.type === "element" && shouldSkipSubtree(node as Element)) {
        return SKIP;
      }
      if (node.type !== "text") return;
      if (index === undefined || parent === undefined) return;
      const textNode = node as Text;
      const value = textNode.value;
      const matches = findMatches(value, query);
      if (matches.length === 0) return;

      const replacement: Array<Text | Element> = [];
      let cursor = 0;
      for (const m of matches) {
        if (m.start > cursor) {
          replacement.push({ type: "text", value: value.slice(cursor, m.start) });
        }
        replacement.push(makeMark(value.slice(m.start, m.end)));
        cursor = m.end;
      }
      if (cursor < value.length) {
        replacement.push({ type: "text", value: value.slice(cursor) });
      }
      parent.children.splice(index, 1, ...replacement);
      return index + replacement.length;
    });
  };
}
```

Also append one bullet in `desktop/src/lib/searchIndex.ts` comment (lines 31–44):
```ts
 * - LaTeX 数学公式渲染出的 `.katex` / `<math>` 子树被 `rehypeSearchMark` 整体跳过，
 *   避免在隐藏 MathML 与可见字形里产生双份 `<mark>` 或非法嵌套 → 有命中但没有 mark。
```

- [ ] **Step 4: Run tests to verify they pass**

Run:
```bash
cd desktop && npx vitest run src/lib/rehypeSearchMark.test.ts src/lib/searchIndex.test.ts
```
Expected: PASS (all tests green).

- [ ] **Step 5: Commit `rehypeSearchMark` KaTeX guard**

```bash
git add desktop/src/lib/rehypeSearchMark.ts desktop/src/lib/rehypeSearchMark.test.ts desktop/src/lib/searchIndex.ts
git commit -m "fix(desktop): skip KaTeX subtrees in rehypeSearchMark"
```

---

### Task 4: Wire KaTeX pipeline into `MarkdownText.tsx` and add CSS rules in `index.css`

**Files:**
- Modify: `desktop/src/components/MarkdownText.tsx:1-96`
- Modify: `desktop/src/index.css` (append KaTeX `.prose` / `.trace-prose` rules without altering existing blocks)
- Modify: `desktop/src/components/MarkdownText.test.tsx`

**Interfaces:**
- Consumes: `preprocessMath` from `../lib/preprocessMath`, `remark-math`, `rehype-katex`, `katex/dist/katex.min.css`, updated `rehypeSearchMark`.
- Produces: `MarkdownText` and `AgentMessage` with full LaTeX rendering support.

- [ ] **Step 1: Add failing tests in `desktop/src/components/MarkdownText.test.tsx`**

Append a new `describe("MarkdownText LaTeX rendering", ...)` block to `desktop/src/components/MarkdownText.test.tsx`:

```tsx
describe("MarkdownText LaTeX rendering", () => {
  it("renders inline $...$ and \\(...\\) math with KaTeX", () => {
    const { container } = render(
      <MarkdownText text={"Inline $E = mc^2$ and \\(a^2 + b^2 = c^2\\)."} />,
    );
    const katexNodes = container.querySelectorAll(".katex");
    expect(katexNodes.length).toBe(2);
    expect(container.querySelector(".katex-display")).toBeNull();
  });

  it("renders block $$...$$ and \\[...\\] math with .katex-display", () => {
    const { container } = render(
      <MarkdownText text={"$$\n\\sum_{i=1}^n i\n$$\n\n\\[\\int_0^1 x^2 \\, dx\\]"} />,
    );
    const displays = container.querySelectorAll(".katex-display");
    expect(displays.length).toBe(2);
  });

  it("does not misparse currency amounts as math", () => {
    const { container } = render(<MarkdownText text={"It costs $5 and $10, or $100 total."} />);
    expect(container.querySelector(".katex")).toBeNull();
    expect(container.textContent).toContain("$5");
    expect(container.textContent).toContain("$10");
    expect(container.textContent).toContain("$100");
  });

  it("does not throw on invalid LaTeX or unclosed streaming delimiters", () => {
    expect(() =>
      render(<MarkdownText text={"Bad $\\nonexistentcmd{x}$ and unclosed $$\\frac{1}{2"} />),
    ).not.toThrow();
  });

  it("keeps math syntax untouched inside code blocks and inline code", () => {
    const { container } = render(
      <MarkdownText text={"Inline `$x^2$`\n\n```tex\n\\[y = mx + b\\]\n```"} />,
    );
    expect(container.querySelector(".katex")).toBeNull();
    expect(container.querySelector("code")?.textContent).toContain("$x^2$");
  });

  it("highlights prose search matches without injecting marks inside KaTeX", () => {
    const { container } = render(
      <MarkdownText text={"alpha $alpha + 1$ alpha"} query="alpha" />,
    );
    const hits = container.querySelectorAll("mark.search-hit");
    expect(hits.length).toBe(2);
    expect(container.querySelector(".katex mark.search-hit")).toBeNull();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/components/MarkdownText.test.tsx
```
Expected: FAIL because `MarkdownText` does not yet use `preprocessMath`, `remark-math`, or `rehype-katex`.

- [ ] **Step 3: Wire `preprocessMath`, `remark-math`, `rehype-katex`, and `katex.min.css` in `desktop/src/components/MarkdownText.tsx`**

Update `desktop/src/components/MarkdownText.tsx`:
- Add imports:
  ```ts
  import remarkMath from "remark-math";
  import rehypeKatex from "rehype-katex";
  import "katex/dist/katex.min.css";
  import { preprocessMath } from "../lib/preprocessMath";
  ```
- Define module-level constant:
  ```ts
  const REMARK_PLUGINS: PluggableList = [remarkGfm, [remarkMath, { singleDollarTextMath: true }]];
  ```
- Inside `MarkdownText`:
  ```ts
  const normalizedText = useMemo(() => preprocessMath(text), [text]);
  const rehypePlugins = useMemo(
    (): PluggableList => [
      [rehypeKatex, { throwOnError: false, strict: "ignore" }],
      rehypeHighlight,
      [rehypeSearchMark, { query }],
    ],
    [query],
  );
  ```
- Pass `remarkPlugins={REMARK_PLUGINS}` and `{normalizedText}` to `<ReactMarkdown>`.

- [ ] **Step 4: Add KaTeX styling rules to `desktop/src/index.css`**

Append the following block at the end of `desktop/src/index.css` (do NOT modify any existing rules):

```css
/* KaTeX 数学公式：继承双主题正文色、跟随 --font-scale、超长块级公式在自身盒内横向滚动。 */
.prose .katex {
  color: inherit;
  font-size: 1.1em;
}

.prose .katex-display {
  overflow-x: auto;
  overflow-y: hidden;
  max-width: 100%;
  padding: 0.25rem 0;
}

.prose .katex-display > .katex {
  white-space: nowrap;
}

.trace-prose .katex-display {
  max-width: 100%;
  overflow-x: auto;
}
```

- [ ] **Step 5: Run full desktop verification suite and build**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run && npm run build
```
Expected:
- `tsc --noEmit` exits 0
- `vitest run` passes all suites (including `MarkdownText.test.tsx`, `themeContrast.test.ts`, `fontScaleCss.test.ts`, `mobileLayout.test.ts`)
- `npm run build` exits 0 and emits KaTeX font files (`KaTeX_*.woff2`) into `desktop/dist/assets/`.

Verify font bundling:
```bash
ls desktop/dist/assets/KaTeX_*.woff2 | head -n 5
```
Expected: lists bundled `KaTeX_*.woff2` files.

- [ ] **Step 6: Commit `MarkdownText` and CSS changes**

```bash
git add desktop/src/components/MarkdownText.tsx desktop/src/components/MarkdownText.test.tsx desktop/src/index.css
git commit -m "feat(desktop): render LaTeX math formulas in MarkdownText via KaTeX"
```

---

### Task 5: Update project management docs and run final verification

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: completed implementation and test evidence from Tasks 1–4.
- Produces: updated `docs/project-management/desktop.md` (removing LaTeX from non-goals and adding `[x]` feature entry with verifiable evidence) and updated `desktop` count + links in `docs/project-management/README.md`.

- [ ] **Step 1: Update `docs/project-management/desktop.md`**

1. In `## 范围边界` → `**做什么：**`, update the markdown line to note LaTeX math support (`react-markdown + remark-gfm + remark-math + rehype-katex + rehype-highlight`).
2. In `**不做什么（非目标）：**`, remove the line `- markdown 中的 LaTeX / 数学公式渲染`.
3. Under `## Features`, add a new subsection `### 会话正文 LaTeX 数学公式渲染（spec 2026-12-21-markdown-latex-design）` with a `[x]` checklist item summarizing:
   - `desktop/src/lib/preprocessMath.ts`（代码感知 `\(...\)`/`\[...\]` 归一化与单 `$` 货币防误判）
   - `desktop/src/components/MarkdownText.tsx`（`remark-math` + `rehype-katex` + `katex/dist/katex.min.css`）
   - `desktop/src/lib/rehypeSearchMark.ts`（跳过 `.katex` / `<math>` 子树避免双份 `<mark>`）
   - `desktop/src/index.css`（双主题颜色继承、`1.1em` 字号随 `--font-scale`、`.katex-display` 横向滚动收口）
   - Verifiable command & actual test/build output from Task 4 (`cd desktop && npx tsc --noEmit && npx vitest run && npm run build`)
   - Spec & plan links.

- [ ] **Step 2: Update `docs/project-management/README.md`**

1. Recount `desktop.md` top-level checklist items (`grep -cE "^- \[x\]" docs/project-management/desktop.md` and `grep -cE "^- \[( |x|-)\]" docs/project-management/desktop.md`).
2. Update the `desktop` row in `docs/project-management/README.md` with the exact new count and append links to `[会话正文 LaTeX 渲染 spec](../superpowers/specs/2026-12-21-markdown-latex-design.md) · [plan](../superpowers/plans/2026-12-21-markdown-latex.md)`.

- [ ] **Step 3: Run final desktop check and commit**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run
```
Expected: exit 0, all tests pass.

Commit:
```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs: record desktop session LaTeX math rendering"
```
