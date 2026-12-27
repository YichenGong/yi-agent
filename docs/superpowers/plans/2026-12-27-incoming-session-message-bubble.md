# 跨会话来信气泡 UI 美化 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将接收方会话里由其他会话（`send_to_session` / `ask_lead`）与项目组长（`lead_create_thread` / `lead_send_message`）发来的 `userMessage` 美化为左对齐对话气泡，支持结构化来源头与点击跳转发送方会话。

**Architecture:** 采用纯前端前缀解析（方案 A），零后端/协议改动、历史消息即开即生效。新增 `incomingSessionMessage.ts` 纯函数解析前缀并平移 `InlineLink` 字节偏移；新增 `IncomingSessionBubble.tsx` 渲染左对齐气泡（深浅双主题语义色 token 经 `themeContrast.test.ts` 守护）；在 `ChatView.tsx` 与 `MainLayout.tsx` 中做最小接线，透传稳定的 `onOpenThread` 回调并保持既有 memo 性能优化。

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`@theme inline`), Vitest, React Testing Library, headless Chrome screenshot runner (`npm run shot`).

## Global Constraints

- 严禁在 `main` 分支上直接修改或提交；所有改动在 worktree 内完成验证与提交。
- 零后端/协议/持久化改动：不修改 `yi-agent-rs/` 任何文件。
- 所有新增 UI 可见文案必须进入 `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `desktop/src/lib/i18n/messages/en/shell.ts`，组件内不得出现硬编码中文（`i18nCoverage.test.ts` 强制门禁）。
- 所有新增颜色 token 必须使用 6 位十六进制（`#rrggbb`），置于 `desktop/src/index.css` 的 `:root {` 与 `[data-theme="light"] {` 第一个 `}` 之前，并在 `@theme inline` 映射为 `--color-*`，同时在 `desktop/src/themeContrast.test.ts` 加入 ≥ 4.5:1 对比度门禁。
- 焦点环仅可使用已过 3:1 门禁的 `outline-fg-subtle`（`themeContrast.test.ts` 静态扫描所有 `.tsx` 里的 `outline-*` 类名）。
- 提交前在 `desktop/` 下跑 `npm test` 与 `npm run build` 全绿，并用 `npm run shot` 做深浅主题视觉核验。

---

### Task 1: 前缀解析与 `InlineLink` 偏移平移纯函数

**Files:**
- Create: `desktop/src/lib/incomingSessionMessage.ts`
- Test: `desktop/src/lib/incomingSessionMessage.test.ts`

**Interfaces:**
- Consumes: `InlineLink` from `./protocol`
- Produces:
  - `export type IncomingSessionOrigin = { kind: "peer"; threadId: string; title?: string; project?: string } | { kind: "lead" };`
  - `export interface ParsedIncomingSessionMessage { origin: IncomingSessionOrigin; body: string; bodyByteOffset: number; }`
  - `export function parseIncomingSessionMessage(text: string): ParsedIncomingSessionMessage | null`
  - `export function shiftLinksForBody(links: InlineLink[] | undefined, bodyByteOffset: number): InlineLink[] | undefined`
  - `export function shortenThreadId(threadId: string): string`

- [ ] **Step 1: Write the failing test**

Create `desktop/src/lib/incomingSessionMessage.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import {
  parseIncomingSessionMessage,
  shiftLinksForBody,
  shortenThreadId,
} from "./incomingSessionMessage";

const encoder = new TextEncoder();

describe("parseIncomingSessionMessage", () => {
  it("parses peer message with title and project", () => {
    const raw = "[来自会话 thread-1 | 后端 API 调整 @ backend] 请同步更新接口类型";
    const parsed = parseIncomingSessionMessage(raw);
    expect(parsed).toEqual({
      origin: {
        kind: "peer",
        threadId: "thread-1",
        title: "后端 API 调整",
        project: "backend",
      },
      body: "请同步更新接口类型",
      bodyByteOffset: encoder.encode("[来自会话 thread-1 | 后端 API 调整 @ backend] ").length,
    });
  });

  it("parses peer message with project only", () => {
    const raw = "[来自会话 thread-1 @ backend] hi";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: { kind: "peer", threadId: "thread-1", project: "backend" },
      body: "hi",
      bodyByteOffset: encoder.encode("[来自会话 thread-1 @ backend] ").length,
    });
  });

  it("parses peer message with title only", () => {
    const raw = "[来自会话 thread-1 | 标题] hi";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: { kind: "peer", threadId: "thread-1", title: "标题" },
      body: "hi",
      bodyByteOffset: encoder.encode("[来自会话 thread-1 | 标题] ").length,
    });
  });

  it("parses peer message with threadId only (ask_lead format)", () => {
    const raw = "[来自会话 thread-abc] 需要确认发布方案";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: { kind: "peer", threadId: "thread-abc" },
      body: "需要确认发布方案",
      bodyByteOffset: encoder.encode("[来自会话 thread-abc] ").length,
    });
  });

  it("handles title containing @ and multiline body", () => {
    const raw = "[来自会话 t-2 | review @foo PR @ web-app]\n第一行\n第二行";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: {
        kind: "peer",
        threadId: "t-2",
        title: "review @foo PR",
        project: "web-app",
      },
      body: "第一行\n第二行",
      bodyByteOffset: encoder.encode("[来自会话 t-2 | review @foo PR @ web-app]\n").length,
    });
  });

  it("parses project lead message", () => {
    const raw = "[来自项目组长] 先跑一遍测试";
    expect(parseIncomingSessionMessage(raw)).toEqual({
      origin: { kind: "lead" },
      body: "先跑一遍测试",
      bodyByteOffset: encoder.encode("[来自项目组长] ").length,
    });
  });

  it("returns null for ordinary user text and malformed headers", () => {
    expect(parseIncomingSessionMessage("普通消息")).toBeNull();
    expect(parseIncomingSessionMessage("前缀 [来自项目组长] 正文")).toBeNull();
    expect(parseIncomingSessionMessage("[todo] fix bug")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话] hi")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话  ] hi")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话 t1]   ")).toBeNull();
    expect(parseIncomingSessionMessage("[来自项目组长]")).toBeNull();
    expect(parseIncomingSessionMessage("[来自会话 t1 unexpected] hi")).toBeNull();
  });
});

describe("shiftLinksForBody", () => {
  it("shifts UTF-8 byte offsets and drops links inside prefix", () => {
    const prefix = "[来自会话 t1 | 标题 @ app] ";
    const body = "看这里文档";
    const offset = encoder.encode(prefix).length;
    const docStart = offset + encoder.encode("看这里").length;
    const docEnd = docStart + encoder.encode("文档").length;

    const shifted = shiftLinksForBody(
      [
        { start: 0, end: 4, url: "https://ignored.example" },
        { start: docStart, end: docEnd, url: "https://docs.example" },
      ],
      offset,
    );
    expect(shifted).toEqual([
      {
        start: encoder.encode("看这里").length,
        end: encoder.encode("看这里文档").length,
        url: "https://docs.example",
      },
    ]);
  });

  it("returns undefined when input is empty", () => {
    expect(shiftLinksForBody(undefined, 10)).toBeUndefined();
    expect(shiftLinksForBody([], 10)).toBeUndefined();
  });
});

describe("shortenThreadId", () => {
  it("keeps short ids intact and truncates long ids", () => {
    expect(shortenThreadId("thread-1")).toBe("thread-1");
    expect(shortenThreadId("0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b")).toBe("0196a1b2…");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/incomingSessionMessage.test.ts`
Expected: FAIL because `src/lib/incomingSessionMessage.ts` does not exist.

- [ ] **Step 3: Write minimal implementation**

Create `desktop/src/lib/incomingSessionMessage.ts`:

```ts
import type { InlineLink } from "./protocol";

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

const LEAD_PREFIX = "[来自项目组长]";
const PEER_PREFIX = "[来自会话 ";
const utf8Encoder = new TextEncoder();

function separatorLengthAt(text: string, index: number): number {
  if (text[index] === " ") return 1;
  if (text[index] === "\n") return 1;
  if (text[index] === "\r" && text[index + 1] === "\n") return 2;
  return 0;
}

/**
 * 解析由后端 `format_peer_message` / `ask_lead` / `lead_send_message` 拼装的
 * 跨会话来源前缀。仅从索引 0 精确匹配，避免误伤普通用户手打的方括号文本。
 */
export function parseIncomingSessionMessage(
  text: string,
): ParsedIncomingSessionMessage | null {
  if (text.startsWith(LEAD_PREFIX)) {
    const sepLen = separatorLengthAt(text, LEAD_PREFIX.length);
    if (sepLen === 0) return null;
    const prefixEnd = LEAD_PREFIX.length + sepLen;
    const body = text.slice(prefixEnd);
    if (body.trim().length === 0) return null;
    return {
      origin: { kind: "lead" },
      body,
      bodyByteOffset: utf8Encoder.encode(text.slice(0, prefixEnd)).length,
    };
  }

  if (!text.startsWith(PEER_PREFIX)) return null;

  const closeIdx = text.indexOf("]", PEER_PREFIX.length);
  if (closeIdx === -1) return null;

  const headerContent = text.slice(PEER_PREFIX.length, closeIdx);
  if (headerContent.includes("\n") || headerContent.includes("\r")) return null;

  const sepLen = separatorLengthAt(text, closeIdx + 1);
  if (sepLen === 0) return null;

  const prefixEnd = closeIdx + 1 + sepLen;
  const body = text.slice(prefixEnd);
  if (body.trim().length === 0) return null;

  const origin = parsePeerHeader(headerContent);
  if (!origin) return null;

  return {
    origin,
    body,
    bodyByteOffset: utf8Encoder.encode(text.slice(0, prefixEnd)).length,
  };
}

function parsePeerHeader(headerContent: string): Extract<IncomingSessionOrigin, { kind: "peer" }> | null {
  if (headerContent.length === 0 || /^\s/.test(headerContent)) return null;

  const firstSpace = headerContent.search(/\s/);
  const threadId = firstSpace === -1 ? headerContent : headerContent.slice(0, firstSpace);
  if (threadId.length === 0) return null;

  const rest = firstSpace === -1 ? "" : headerContent.slice(firstSpace).trim();
  if (rest.length === 0) {
    return { kind: "peer", threadId };
  }

  let titlePart = rest;
  let project: string | undefined;

  const atIdx = rest.lastIndexOf(" @ ");
  if (atIdx !== -1) {
    const candidateProject = rest.slice(atIdx + 3).trim();
    if (candidateProject.length === 0) return null;
    project = candidateProject;
    titlePart = rest.slice(0, atIdx).trim();
  } else if (rest.startsWith("@ ")) {
    const candidateProject = rest.slice(2).trim();
    if (candidateProject.length === 0) return null;
    project = candidateProject;
    titlePart = "";
  }

  let title: string | undefined;
  if (titlePart.length > 0) {
    if (!titlePart.startsWith("|")) return null;
    const candidateTitle = titlePart.slice(1).trim();
    if (candidateTitle.length === 0) return null;
    title = candidateTitle;
  }

  const origin: Extract<IncomingSessionOrigin, { kind: "peer" }> = {
    kind: "peer",
    threadId,
  };
  if (title !== undefined) origin.title = title;
  if (project !== undefined) origin.project = project;
  return origin;
}

/**
 * 将原本基于完整 `item.text` 的 UTF-8 字节链接区间平移到剥离前缀后的 `body` 坐标系。
 */
export function shiftLinksForBody(
  links: InlineLink[] | undefined,
  bodyByteOffset: number,
): InlineLink[] | undefined {
  if (!links || links.length === 0) return undefined;
  const shifted: InlineLink[] = [];
  for (const link of links) {
    if (link.start < bodyByteOffset) continue;
    shifted.push({
      ...link,
      start: link.start - bodyByteOffset,
      end: link.end - bodyByteOffset,
    });
  }
  return shifted.length > 0 ? shifted : undefined;
}

/** 无标题时展示的紧凑 threadId：不超过 12 字符原样显示，否则取前 8 位加省略号。 */
export function shortenThreadId(threadId: string): string {
  return threadId.length <= 12 ? threadId : `${threadId.slice(0, 8)}…`;
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/incomingSessionMessage.test.ts`
Expected: PASS (all 10 tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/incomingSessionMessage.ts desktop/src/lib/incomingSessionMessage.test.ts
git commit -m "feat(desktop): add incoming session message prefix parser"
```

---

### Task 2: 深浅主题语义色 Token、对比度门禁与国际化文案

**Files:**
- Modify: `desktop/src/index.css:80-105`, `desktop/src/index.css:145-205`
- Modify: `desktop/src/themeContrast.test.ts:160-170`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts:350-363`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts:333-346`

**Interfaces:**
- Produces CSS tokens (and Tailwind `@theme inline` colors):
  - `bg-incoming-peer-bg`, `border-incoming-peer-border`, `text-incoming-peer-accent`, `bg-incoming-peer-chip-bg`
  - `bg-incoming-lead-bg`, `border-incoming-lead-border`, `text-incoming-lead-accent`, `bg-incoming-lead-chip-bg`
- Produces i18n keys:
  - `chat.incoming.leadLabel`
  - `chat.incoming.peerAria`
  - `chat.incoming.jumpToSessionTitle`
  - `chat.incoming.jumpToSessionAria`

- [ ] **Step 1: Add failing contrast test in `desktop/src/themeContrast.test.ts`**

Append a new `describe` block right after `describe("attachment badge contrast", ...)` (around line 166):

```ts
describe("incoming session bubble semantic contrast", () => {
  const INCOMING_TOKENS = [
    "--incoming-peer-bg",
    "--incoming-peer-border",
    "--incoming-peer-accent",
    "--incoming-peer-chip-bg",
    "--incoming-lead-bg",
    "--incoming-lead-border",
    "--incoming-lead-accent",
    "--incoming-lead-chip-bg",
  ];

  for (const theme of themes) {
    it(`${theme.name}: incoming bubble tokens are 6-digit hex and reach ${FLOOR}:1 text contrast`, () => {
      for (const token of INCOMING_TOKENS) {
        expect(theme.tokens[token], `${theme.name} missing ${token}`).toMatch(/^#[0-9a-f]{6}$/);
      }
      expect(
        contrast(theme.tokens["--fg"], theme.tokens["--incoming-peer-bg"]),
        `${theme.name} --fg on --incoming-peer-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
      expect(
        contrast(theme.tokens["--fg"], theme.tokens["--incoming-lead-bg"]),
        `${theme.name} --fg on --incoming-lead-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
      expect(
        contrast(theme.tokens["--incoming-peer-accent"], theme.tokens["--incoming-peer-bg"]),
        `${theme.name} --incoming-peer-accent on --incoming-peer-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
      expect(
        contrast(theme.tokens["--incoming-lead-accent"], theme.tokens["--incoming-lead-bg"]),
        `${theme.name} --incoming-lead-accent on --incoming-lead-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
      expect(
        contrast(theme.tokens["--fg-muted"], theme.tokens["--incoming-peer-chip-bg"]),
        `${theme.name} --fg-muted on --incoming-peer-chip-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
      expect(
        contrast(theme.tokens["--fg-muted"], theme.tokens["--incoming-lead-chip-bg"]),
        `${theme.name} --fg-muted on --incoming-lead-chip-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
    });
  }
});
```

- [ ] **Step 2: Run contrast test to verify it fails**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts`
Expected: FAIL with `dark missing --incoming-peer-bg`.

- [ ] **Step 3: Add CSS tokens to `desktop/src/index.css` and i18n keys to `shell.ts`**

1. In `desktop/src/index.css` inside `:root {` (before its closing `}`):
```css
  /* 跨会话来信气泡（左对齐对方消息：普通会话冷灰蓝 / 项目组长暖琥珀） */
  --incoming-peer-bg: #18212d;
  --incoming-peer-border: #2b3b4e;
  --incoming-peer-accent: #7dd3fc;
  --incoming-peer-chip-bg: #223042;
  --incoming-lead-bg: #241f16;
  --incoming-lead-border: #4a3c22;
  --incoming-lead-accent: #fbbf24;
  --incoming-lead-chip-bg: #332b1c;
```

2. In `desktop/src/index.css` inside `[data-theme="light"] {` (before its closing `}`):
```css
  --incoming-peer-bg: #eef3fa;
  --incoming-peer-border: #ccd8ea;
  --incoming-peer-accent: #0369a1;
  --incoming-peer-chip-bg: #dde7f5;
  --incoming-lead-bg: #fdf6e7;
  --incoming-lead-border: #ebd5a7;
  --incoming-lead-accent: #92400e;
  --incoming-lead-chip-bg: #f5e6c4;
```

3. In `desktop/src/index.css` inside `@theme inline {`:
```css
  --color-incoming-peer-bg: var(--incoming-peer-bg);
  --color-incoming-peer-border: var(--incoming-peer-border);
  --color-incoming-peer-accent: var(--incoming-peer-accent);
  --color-incoming-peer-chip-bg: var(--incoming-peer-chip-bg);
  --color-incoming-lead-bg: var(--incoming-lead-bg);
  --color-incoming-lead-border: var(--incoming-lead-border);
  --color-incoming-lead-accent: var(--incoming-lead-accent);
  --color-incoming-lead-chip-bg: var(--incoming-lead-chip-bg);
```

4. In `desktop/src/lib/i18n/messages/zh/shell.ts` under `chat.*`:
```ts
  // —— 跨会话来信气泡 ——
  "chat.incoming.leadLabel": "项目组长",
  "chat.incoming.peerAria": "来自会话 {target} 的消息",
  "chat.incoming.jumpToSessionTitle": "跳转到会话：{target}",
  "chat.incoming.jumpToSessionAria": "跳转到发送方会话 {target}",
```

5. In `desktop/src/lib/i18n/messages/en/shell.ts` under `chat.*`:
```ts
  // —— Incoming session message bubble ——
  "chat.incoming.leadLabel": "Project Lead",
  "chat.incoming.peerAria": "Message from session {target}",
  "chat.incoming.jumpToSessionTitle": "Jump to session: {target}",
  "chat.incoming.jumpToSessionAria": "Jump to sender session {target}",
```

- [ ] **Step 4: Run contrast & i18n tests to verify they pass**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts src/lib/i18n/i18n.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/index.css desktop/src/themeContrast.test.ts desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): add incoming session bubble theme tokens and i18n strings"
```

---

### Task 3: `UserMessageText` 支持语义底色链接变体与 `IncomingSessionBubble` 组件

**Files:**
- Modify: `desktop/src/components/UserMessageText.tsx`
- Modify: `desktop/src/components/UserMessageText.test.tsx`
- Create: `desktop/src/components/IncomingSessionBubble.tsx`
- Test: `desktop/src/components/IncomingSessionBubble.test.tsx`

**Interfaces:**
- Consumes:
  - `ParsedIncomingSessionMessage`, `shiftLinksForBody`, `shortenThreadId` from `../lib/incomingSessionMessage`
  - `UserMessageText` from `./UserMessageText`
  - `HighlightText` from `./HighlightText`
  - `useI18n` from `../lib/i18n`
  - `Item` from `../lib/protocol`
  - `ImageReadCall` from `../hooks/useImageData`
- Produces:
  - `UserMessageText` prop `tone?: "user" | "surface"` (default `"user"`)
  - `export function IncomingSessionBubble(props: { item: Extract<Item, { type: "userMessage" }>; parsed: ParsedIncomingSessionMessage; threadId: string | null; call: ImageReadCall; query: string; onOpenThread?: (threadId: string) => void; renderImage: (path: string) => ReactNode; fileNameOf: (path: string) => string; })`

- [ ] **Step 1: Write failing tests for `UserMessageText` tone and `IncomingSessionBubble`**

1. Add a test case to `desktop/src/components/UserMessageText.test.tsx`:
```tsx
it("uses surface-readable link styling when tone is surface", () => {
  const text = "see doc";
  const { getByTestId } = render(
    <UserMessageText
      text={text}
      links={[{ start: 4, end: 7, url: "https://example.com" }]}
      tone="surface"
    />,
  );
  const link = getByTestId("user-inline-link");
  expect(link.className).toContain("bg-raised/80");
  expect(link.className).not.toContain("bg-white/20");
});
```

2. Create `desktop/src/components/IncomingSessionBubble.test.tsx`:
```tsx
import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { parseIncomingSessionMessage } from "../lib/incomingSessionMessage";
import { IncomingSessionBubble } from "./IncomingSessionBubble";

const noopCall = vi.fn();

function renderBubble(
  text: string,
  opts: {
    onOpenThread?: (id: string) => void;
    query?: string;
    attachments?: Array<{ path: string; name?: string }>;
  } = {},
) {
  const parsed = parseIncomingSessionMessage(text);
  if (!parsed) throw new Error(`expected valid incoming message: ${text}`);
  return render(
    <IncomingSessionBubble
      item={{
        type: "userMessage",
        id: "u-in-1",
        text,
        attachments: opts.attachments,
      }}
      parsed={parsed}
      threadId="t-current"
      call={noopCall}
      query={opts.query ?? ""}
      onOpenThread={opts.onOpenThread}
      renderImage={(p) => <img data-testid="mock-img" alt={p} />}
      fileNameOf={(p) => p.split("/").pop() ?? p}
    />,
  );
}

describe("IncomingSessionBubble", () => {
  it("renders peer message as left-aligned bubble with title, project chip, stripped body, and jump button", () => {
    const onOpenThread = vi.fn();
    renderBubble("[来自会话 thread-42 | 后端重构 @ api-server] 请帮忙看下接口字段", {
      onOpenThread,
    });

    const bubble = screen.getByTestId("incoming-session-bubble");
    expect(bubble.getAttribute("data-incoming-kind")).toBe("peer");
    expect(bubble.className).toContain("self-start");
    expect(bubble.textContent).toContain("后端重构");
    expect(bubble.textContent).toContain("@ api-server");
    expect(bubble.textContent).toContain("请帮忙看下接口字段");
    expect(bubble.textContent).not.toContain("[来自会话");

    const jumpBtn = screen.getByTestId("incoming-session-jump");
    fireEvent.click(jumpBtn);
    expect(onOpenThread).toHaveBeenCalledWith("thread-42");
  });

  it("omits jump button when onOpenThread is not provided", () => {
    renderBubble("[来自会话 0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b] 同步进度");
    expect(screen.queryByTestId("incoming-session-jump")).toBeNull();
    expect(screen.getByTestId("incoming-session-bubble").textContent).toContain("0196a1b2…");
  });

  it("renders lead message with lead label and no jump button", () => {
    const onOpenThread = vi.fn();
    renderBubble("[来自项目组长] 先完成单元测试", { onOpenThread });

    const bubble = screen.getByTestId("incoming-session-bubble");
    expect(bubble.getAttribute("data-incoming-kind")).toBe("lead");
    expect(bubble.className).toContain("self-start");
    expect(bubble.textContent).toContain("项目组长");
    expect(bubble.textContent).toContain("先完成单元测试");
    expect(bubble.textContent).not.toContain("[来自项目组长]");
    expect(screen.queryByTestId("incoming-session-jump")).toBeNull();
  });

  it("highlights search query in both header and body and preserves attachments", () => {
    const { container } = renderBubble("[来自会话 t1 | 搜索目标 @ backend] 正文里的目标", {
      query: "目标",
      attachments: [{ path: "/tmp/spec.md", name: "spec.md" }],
    });
    const marks = container.querySelectorAll("mark.search-hit");
    expect(marks.length).toBe(2);
    expect(screen.getByTestId("bubble-attachment").textContent).toBe("spec.md");
  });
});
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/UserMessageText.test.tsx src/components/IncomingSessionBubble.test.tsx`
Expected: FAIL because `tone` prop and `IncomingSessionBubble.tsx` do not exist yet.

- [ ] **Step 3: Implement `UserMessageText` tone prop and `IncomingSessionBubble.tsx`**

1. Update `desktop/src/components/UserMessageText.tsx` to accept `tone = "user"`:
```tsx
export function UserMessageText({
  text,
  links,
  query = "",
  tone = "user",
}: {
  text: string;
  links?: InlineLink[];
  query?: string;
  tone?: "user" | "surface";
}) {
```
And compute link class:
```tsx
const linkClassName =
  tone === "surface"
    ? "rounded bg-raised/80 px-1 text-fg underline decoration-fg-subtle hover:bg-raised"
    : "rounded bg-white/20 px-1 underline decoration-white/60 hover:bg-white/30";
```

2. Create `desktop/src/components/IncomingSessionBubble.tsx`:
```tsx
import type { ReactNode } from "react";
import type { ImageReadCall } from "../hooks/useImageData";
import { useI18n } from "../lib/i18n";
import {
  shiftLinksForBody,
  shortenThreadId,
  type ParsedIncomingSessionMessage,
} from "../lib/incomingSessionMessage";
import type { Item } from "../lib/protocol";
import { HighlightText } from "./HighlightText";
import { UserMessageText } from "./UserMessageText";

type UserMessageItem = Extract<Item, { type: "userMessage" }>;

function PeerMessageIcon() {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      className="h-3.5 w-3.5 shrink-0 text-incoming-peer-accent"
    >
      <path d="M2.5 4.5A2 2 0 0 1 4.5 2.5h7a2 2 0 0 1 2 2v5a2 2 0 0 1-2 2H6.5l-3 2.5V11.5h-.5a.5.5 0 0 1-.5-.5v-6.5Z" />
    </svg>
  );
}

function LeadBadgeIcon() {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      className="h-3.5 w-3.5 shrink-0 text-incoming-lead-accent"
    >
      <path d="m8 2.2 1.75 3.55 3.92.57-2.84 2.77.67 3.91L8 11.15 4.5 13l.67-3.91-2.84-2.77 3.92-.57L8 2.2Z" />
    </svg>
  );
}

function JumpArrowIcon() {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 12 12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      className="h-3 w-3 shrink-0 opacity-75 transition-opacity group-hover:opacity-100"
    >
      <path d="M3.5 8.5 8.5 3.5M4.5 3.5h4v4" />
    </svg>
  );
}

/**
 * 跨会话来信气泡：左对齐对话气泡形态，顶部展示来源会话或项目组长徽标，
 * 正文剥离后端拼装的 `[来自会话 ...]` / `[来自项目组长]` 前缀。
 */
export function IncomingSessionBubble({
  item,
  parsed,
  query,
  onOpenThread,
  renderImage,
  fileNameOf,
}: {
  item: UserMessageItem;
  parsed: ParsedIncomingSessionMessage;
  threadId: string | null;
  call: ImageReadCall;
  query: string;
  onOpenThread?: (threadId: string) => void;
  renderImage: (path: string) => ReactNode;
  fileNameOf: (path: string) => string;
}) {
  const { t } = useI18n();
  const { origin, body, bodyByteOffset } = parsed;
  const isLead = origin.kind === "lead";
  const shiftedLinks = shiftLinksForBody(item.links, bodyByteOffset);

  const bubbleToneClass = isLead
    ? "border-incoming-lead-border bg-incoming-lead-bg"
    : "border-incoming-peer-border bg-incoming-peer-bg";
  const chipBgClass = isLead ? "bg-incoming-lead-chip-bg" : "bg-incoming-peer-chip-bg";

  const peerTargetLabel =
    origin.kind === "peer" ? (origin.title ?? shortenThreadId(origin.threadId)) : "";
  const peerTooltipTarget =
    origin.kind === "peer" ? (origin.title ?? origin.threadId) : "";

  return (
    <div
      data-testid="incoming-session-bubble"
      data-incoming-kind={origin.kind}
      aria-label={
        origin.kind === "peer"
          ? t("chat.incoming.peerAria", { target: peerTooltipTarget })
          : t("chat.incoming.leadLabel")
      }
      className={`my-1.5 max-w-[82%] self-start rounded-2xl rounded-tl-sm border px-3.5 py-2.5 text-sm text-fg shadow-xs ${bubbleToneClass}`}
    >
      <div className="mb-1.5 flex flex-wrap items-center gap-1.5 text-xs">
        {origin.kind === "lead" ? (
          <span className="inline-flex items-center gap-1 font-semibold text-incoming-lead-accent">
            <LeadBadgeIcon />
            <span>{t("chat.incoming.leadLabel")}</span>
          </span>
        ) : (
          <>
            {onOpenThread ? (
              <button
                type="button"
                data-testid="incoming-session-jump"
                onClick={() => onOpenThread(origin.threadId)}
                title={t("chat.incoming.jumpToSessionTitle", { target: peerTooltipTarget })}
                aria-label={t("chat.incoming.jumpToSessionAria", { target: peerTooltipTarget })}
                className="group inline-flex min-w-0 max-w-full cursor-pointer items-center gap-1 rounded px-0.5 font-semibold text-incoming-peer-accent hover:underline focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
              >
                <PeerMessageIcon />
                <span className="truncate">
                  <HighlightText text={peerTargetLabel} query={query} />
                </span>
                <JumpArrowIcon />
              </button>
            ) : (
              <span
                title={origin.threadId}
                className="inline-flex min-w-0 max-w-full items-center gap-1 font-semibold text-incoming-peer-accent"
              >
                <PeerMessageIcon />
                <span className="truncate">
                  <HighlightText text={peerTargetLabel} query={query} />
                </span>
              </span>
            )}
            {origin.project && (
              <span
                className={`rounded-full px-1.5 py-0.5 text-[11px] font-medium text-fg-muted ${chipBgClass}`}
              >
                @ <HighlightText text={origin.project} query={query} />
              </span>
            )}
          </>
        )}
      </div>

      {item.attachments && item.attachments.length > 0 && (
        <div className="mb-1.5 flex flex-wrap gap-1">
          {item.attachments.map((a) => (
            <span
              key={a.path}
              className={`rounded px-1.5 py-0.5 text-xs text-fg-muted ${chipBgClass}`}
              title={a.path}
              data-testid="bubble-attachment"
            >
              {a.name || fileNameOf(a.path)}
            </span>
          ))}
        </div>
      )}

      {item.images && item.images.length > 0 && (
        <div className="mb-1.5 flex flex-col gap-1">
          {item.images.map((img) => (
            <div key={img.path}>{renderImage(img.path)}</div>
          ))}
        </div>
      )}

      <div className="whitespace-pre-wrap break-words leading-relaxed">
        <UserMessageText text={body} links={shiftedLinks} query={query} tone="surface" />
      </div>
    </div>
  );
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/UserMessageText.test.tsx src/components/IncomingSessionBubble.test.tsx src/themeContrast.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/UserMessageText.tsx desktop/src/components/UserMessageText.test.tsx desktop/src/components/IncomingSessionBubble.tsx desktop/src/components/IncomingSessionBubble.test.tsx
git commit -m "feat(desktop): add IncomingSessionBubble component and surface link tone"
```

---

### Task 4: `ChatView` 与 `MainLayout` 接线及端到端单测

**Files:**
- Modify: `desktop/src/components/ChatView.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes: `parseIncomingSessionMessage` from `../lib/incomingSessionMessage`, `IncomingSessionBubble` from `./IncomingSessionBubble`
- Produces: `ChatView` optional prop `onOpenThread?: (threadId: string) => void`

- [ ] **Step 1: Write failing tests in `desktop/src/components/ChatView.test.tsx`**

Append a new `describe("ChatView incoming session messages", ...)` block to `desktop/src/components/ChatView.test.tsx`:

```tsx
describe("ChatView incoming session messages", () => {
  it("renders peer incoming userMessage as IncomingSessionBubble and forwards click to onOpenThread", () => {
    const onOpenThread = vi.fn();
    render(
      <ChatView
        items={[
          {
            type: "userMessage",
            id: "u-peer",
            text: "[来自会话 thread-src | 前端联调 @ desktop] 麻烦看下按钮样式",
          },
          { type: "userMessage", id: "u-normal", text: "好的，我马上看" },
        ]}
        onOpenThread={onOpenThread}
      />,
    );

    const bubble = screen.getByTestId("incoming-session-bubble");
    expect(bubble.getAttribute("data-incoming-kind")).toBe("peer");
    expect(bubble.textContent).toContain("前端联调");
    expect(bubble.textContent).toContain("@ desktop");
    expect(bubble.textContent).toContain("麻烦看下按钮样式");
    expect(bubble.textContent).not.toContain("[来自会话");

    fireEvent.click(screen.getByTestId("incoming-session-jump"));
    expect(onOpenThread).toHaveBeenCalledWith("thread-src");

    // 普通用户消息仍保持右侧蓝色气泡
    expect(screen.getByText("好的，我马上看").closest("div")?.className).toContain("self-end");
  });

  it("renders project lead userMessage as lead bubble without jump button", () => {
    render(
      <ChatView
        items={[
          { type: "userMessage", id: "u-lead", text: "[来自项目组长] 优先修这个回归" },
        ]}
        onOpenThread={vi.fn()}
      />,
    );
    const bubble = screen.getByTestId("incoming-session-bubble");
    expect(bubble.getAttribute("data-incoming-kind")).toBe("lead");
    expect(bubble.textContent).toContain("优先修这个回归");
    expect(screen.queryByTestId("incoming-session-jump")).toBeNull();
  });

  it("also renders incoming bubble in collapsibleTurnProcess mode", () => {
    const onOpenThread = vi.fn();
    render(
      <ChatView
        items={[
          { type: "userMessage", id: "u-peer-fold", text: "[来自会话 t-9] 跑一下单测" },
          { type: "agentMessage", id: "a-1", text: "已完成" },
        ]}
        collapsibleTurnProcess
        turnActive={false}
        onOpenThread={onOpenThread}
      />,
    );
    fireEvent.click(screen.getByTestId("incoming-session-jump"));
    expect(onOpenThread).toHaveBeenCalledWith("t-9");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx -t "ChatView incoming session messages"`
Expected: FAIL because `ChatView` renders `userMessage` as the plain blue bubble and has no `onOpenThread` prop.

- [ ] **Step 3: Wire `IncomingSessionBubble` and `onOpenThread` in `ChatView.tsx` and `MainLayout.tsx`**

1. In `desktop/src/components/ChatView.tsx`:
   - Import `parseIncomingSessionMessage` from `../lib/incomingSessionMessage` and `IncomingSessionBubble` from `./IncomingSessionBubble`.
   - Add `onOpenThread?: (threadId: string) => void;` to `ChatItem`, `LiveTail`, `HistoryWindow`, `GroupedHistoryWindow`, and `ChatView` props.
   - Include `prev.onOpenThread === next.onOpenThread` in both `ChatItem` and `HistoryWindow` custom `memo` comparators.
   - In `ChatItem`'s `case "userMessage":`:
     ```tsx
      case "userMessage": {
        const incoming = parseIncomingSessionMessage(item.text);
        if (incoming) {
          return (
            <IncomingSessionBubble
              item={item}
              parsed={incoming}
              threadId={threadId}
              call={call}
              query={query}
              onOpenThread={onOpenThread}
              renderImage={(path) => (
                <BubbleImage path={path} threadId={threadId} call={call} />
              )}
              fileNameOf={fileNameOf}
            />
          );
        }
        return (
          <div className="my-1 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap text-white">
            {/* existing user bubble unchanged */}
          </div>
        );
      }
     ```
2. In `desktop/src/components/MainLayout.tsx`:
   - Create a stable callback near `selectThread`:
     ```ts
     const handleOpenIncomingThread = useCallback(
       (targetThreadId: string) => {
         void selectThread(targetThreadId, { reveal: true });
       },
       [selectThread],
     );
     ```
   - Pass `onOpenThread={handleOpenIncomingThread}` to the main `<ChatView ... />` (around line 1121), leaving the side-conversation `<ChatView>` without `onOpenThread`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/MainLayout.tsx desktop/src/components/ChatView.test.tsx
git commit -m "feat(desktop): render incoming session messages as left-aligned chat bubbles"
```

---

### Task 5: 全量验证与深浅主题视觉截图验收

**Files:**
- Verify: `desktop/` test suite, production build, and `ui-screenshot` visual check (optional temporary fixture check or `session-view` inspection; do not leave unintended fixture diffs).

- [ ] **Step 1: Run full desktop test suite and production build**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: All tests PASS (including `i18n.test.tsx`, `i18nCoverage.test.ts`, `themeContrast.test.ts`, `ChatView.test.tsx`, `IncomingSessionBubble.test.tsx`, `incomingSessionMessage.test.ts`) and Vite + TypeScript build succeeds with 0 errors.

- [ ] **Step 2: Visual inspection via headless Chrome screenshot**

Use the project's `ui-screenshot` skill (`npm run shot -- --page session-view`) or inspect both dark and light themes with incoming peer + lead bubbles alongside normal user/agent messages to confirm:
- 左对齐气泡圆角、边框、阴影与三方对话层次清晰；
- 深色与浅色主题文字、徽标、`@ project` 胶囊、跳转箭头均无裁切或对比度问题；
- 无横向滚动条。

- [ ] **Step 3: Final git status check**

Run: `git status --short`
Expected: Working tree clean, no leftover temporary files.
