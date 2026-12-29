# Collapsible Turn Process Inline UI Redesign Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Redesign `TurnProcessFold`'s top toggle and bottom collapse buttons from boxed miniature bars into frameless, body-sized (`text-base`) muted text lines with a right-side thin SVG chevron that transitions to `text-fg` on hover.

**Architecture:** All visual changes are localized to `desktop/src/components/TurnProcessFold.tsx` (adding a small internal inline-SVG chevron helper and updating Tailwind classes/element order on the top and bottom buttons) without touching `ChatView.tsx`, `turnProcessGroup.ts`, or i18n copy. A standalone browser fixture (`turn-process-fold`) is added under `desktop/scripts/browser/` and registered in `shot.mjs` for light/dark visual verification.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`@theme inline` design tokens in `desktop/src/index.css`), Vitest + Testing Library, headless Chrome screenshot runner (`desktop/scripts/browser/shot.mjs`).

## Global Constraints

- Do **not** modify any i18n copy (`chat.turnProcess.*`) or remove the `data-turn-process-steps` (`toolCallCount`) meta label.
- Preserve all existing DOM and accessibility contracts: `data-turn-process-fold`, `data-collapsed`, `data-turn-process-top-toggle`, `data-turn-process-spinner`, `data-turn-process-steps`, `data-turn-process-body`, `data-turn-process-bottom-toggle`, `aria-expanded`, no `aria-label` on buttons, and never emit `data-item-id` / `data-item-index` / `data-transcript-region`.
- Keep the expanded body's left vertical guide line (`mt-1 ml-2 border-l border-line pl-2.5`) and keep the bottom collapse button when expanded.
- Do not add external icon packages; use inline SVG with `stroke="currentColor"`, `strokeWidth="1.5"`, `viewBox="0 0 16 16"`, `className="size-4 shrink-0"`.
- Both buttons must use `text-base` (matching `.prose` `--text-base` scaling), `text-fg-muted`, `hover:text-fg`, `inline-flex`, transparent background, and zero border at rest.

---

### Task 1: Redesign `TurnProcessFold` to frameless inline text + right-side SVG chevron

**Files:**
- Modify: `desktop/src/components/TurnProcessFold.tsx:100-164`
- Test: `desktop/src/components/TurnProcessFold.test.tsx`

**Interfaces:**
- Consumes: `TurnProcessFoldProps`, `TurnProcessToggleSource` (unchanged exports from `desktop/src/components/TurnProcessFold.tsx`).
- Produces: Same `TurnProcessFold` component export and DOM contract, plus `data-turn-process-chevron="top" | "bottom"` on the inline SVG chevrons.

- [x] **Step 1: Write failing unit tests for the frameless inline UI and right-side SVG chevrons**

Append the following tests inside `describe("TurnProcessFold", ...)` in `desktop/src/components/TurnProcessFold.test.tsx`:

```tsx
  it("renders frameless body-sized top and bottom toggles with hover foreground transition", () => {
    const { container } = renderFold({
      isActive: false,
      expanded: true,
      timing: { turnId: "t1", startedAt: 1_000, durationMs: 66_000 },
      stepCount: 4,
      toolCallCount: 2,
    });

    const topBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!;
    const bottomBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;

    for (const btn of [topBtn, bottomBtn]) {
      expect(btn.className).toContain("inline-flex");
      expect(btn.className).toContain("text-base");
      expect(btn.className).toContain("text-fg-muted");
      expect(btn.className).toContain("hover:text-fg");
      expect(btn.className).toContain("bg-transparent");
      expect(btn.className).not.toContain("border-line");
      expect(btn.className).not.toContain("bg-raised");
      expect(btn.className).not.toContain("rounded-md");
      expect(btn.className).not.toContain("text-xs");
    }

    const stepsMeta = topBtn.querySelector<HTMLElement>("[data-turn-process-steps]")!;
    expect(stepsMeta.className).toContain("text-base");
    expect(stepsMeta.className).toContain("group-hover:text-fg");
  });

  it("places inline SVG chevrons on the right and rotates the top chevron when expanded", () => {
    const { container, rerender, props } = renderFold({
      isActive: false,
      expanded: false,
      timing: { turnId: "t1", startedAt: 1_000, durationMs: 66_000 },
      stepCount: 4,
      toolCallCount: 2,
    });

    const topBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!;
    const topChevronCollapsed = topBtn.querySelector<SVGSVGElement>(
      'svg[data-turn-process-chevron="top"]',
    )!;
    expect(topChevronCollapsed).toBeTruthy();
    expect(topChevronCollapsed.getAttribute("aria-hidden")).toBe("true");
    // Chevron must be the last element inside the top toggle (right side of text + steps meta).
    expect(topBtn.lastElementChild).toBe(topChevronCollapsed);
    expect(topChevronCollapsed.getAttribute("class") ?? "").not.toContain("rotate-90");

    rerender(<TurnProcessFold {...props} expanded={true} />);

    const topChevronExpanded = topBtn.querySelector<SVGSVGElement>(
      'svg[data-turn-process-chevron="top"]',
    )!;
    expect(topChevronExpanded.getAttribute("class") ?? "").toContain("rotate-90");

    const bottomBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;
    const bottomChevron = bottomBtn.querySelector<SVGSVGElement>(
      'svg[data-turn-process-chevron="bottom"]',
    )!;
    expect(bottomChevron).toBeTruthy();
    expect(bottomChevron.getAttribute("aria-hidden")).toBe("true");
    expect(bottomBtn.lastElementChild).toBe(bottomChevron);
  });
```

- [x] **Step 2: Run the tests to verify they fail**

Run:
```bash
cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx
```
Expected: FAIL on the two newly added tests (top/bottom buttons still have `border-line`, `bg-raised`, `text-xs`, and Unicode `▸`/`▾`/`▴` instead of right-side SVG chevrons).

- [x] **Step 3: Implement the frameless inline style and SVG chevron helper in `TurnProcessFold.tsx`**

In `desktop/src/components/TurnProcessFold.tsx`, add the internal SVG chevron helper right before `export function TurnProcessFold`:

```tsx
function FoldChevron({
  direction,
  rotated = false,
  reduced = false,
  slot,
}: {
  direction: "right" | "up";
  rotated?: boolean;
  reduced?: boolean;
  slot: "top" | "bottom";
}) {
  const path =
    direction === "right" ? "M6 3.5L10.5 8L6 12.5" : "M3.5 10L8 5.5L12.5 10";
  const classes = [
    "size-4 shrink-0",
    !reduced && direction === "right" ? "motion-safe:transition-transform" : "",
    rotated ? "rotate-90" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <svg
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      data-turn-process-chevron={slot}
      className={classes}
    >
      <path d={path} />
    </svg>
  );
}
```

Then replace the `return (...)` JSX in `TurnProcessFold` (`desktop/src/components/TurnProcessFold.tsx:102-163`) with:

```tsx
  return (
    <div
      data-turn-process-fold={groupKey}
      data-collapsed={expanded ? "false" : "true"}
      className="my-1 self-start"
    >
      <button
        type="button"
        data-turn-process-top-toggle=""
        aria-expanded={expanded}
        onClick={() => onToggle("top")}
        className="group inline-flex max-w-full cursor-pointer items-center gap-1.5 border-0 bg-transparent px-0 py-0.5 text-left text-base leading-normal text-fg-muted transition-colors hover:text-fg focus-visible:rounded-sm focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-fg-muted/40"
      >
        {isActive && (
          <span
            aria-hidden="true"
            data-turn-process-spinner=""
            className={[
              "size-2 shrink-0 rounded-full bg-trace-warning",
              !reduced ? "motion-safe:animate-pulse" : "",
            ]
              .filter(Boolean)
              .join(" ")}
          />
        )}
        <span className="min-w-0 truncate">{title}</span>
        {showStepsMeta && (
          <span
            data-turn-process-steps=""
            className="shrink-0 text-base text-fg-faint transition-colors group-hover:text-fg"
          >
            {stepsMeta}
          </span>
        )}
        <FoldChevron
          direction="right"
          rotated={expanded}
          reduced={reduced}
          slot="top"
        />
      </button>
      {expanded && (
        <div
          data-turn-process-body=""
          className="mt-1 ml-2 border-l border-line pl-2.5"
        >
          {children}
          <div className="mt-1.5 flex items-center">
            <button
              type="button"
              data-turn-process-bottom-toggle=""
              aria-expanded={true}
              onClick={() => onToggle("bottom")}
              className="inline-flex cursor-pointer items-center gap-1.5 border-0 bg-transparent px-0 py-0.5 text-left text-base leading-normal text-fg-muted transition-colors hover:text-fg focus-visible:rounded-sm focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-fg-muted/40"
            >
              <span>{t("chat.turnProcess.collapseBottom")}</span>
              <FoldChevron direction="up" reduced={reduced} slot="bottom" />
            </button>
          </div>
        </div>
      )}
    </div>
  );
```

- [x] **Step 4: Run unit tests and typecheck to verify Task 1 passes**

Run:
```bash
cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx src/components/ChatView.test.tsx && npx tsc --noEmit
```
Expected: All tests in `TurnProcessFold.test.tsx` and `ChatView.test.tsx` PASS, `tsc --noEmit` exits 0.

- [x] **Step 5: Commit Task 1**

```bash
git add desktop/src/components/TurnProcessFold.tsx desktop/src/components/TurnProcessFold.test.tsx
git commit -m "feat(desktop): redesign TurnProcessFold to frameless inline text style"
```

---

### Task 2: Add browser visual-verification fixture and capture light/dark screenshots

**Files:**
- Create: `desktop/scripts/browser/turn-process-fold.html`
- Create: `desktop/scripts/browser/turn-process-fold.tsx`
- Modify: `desktop/scripts/browser/shot.mjs:20-43`

**Interfaces:**
- Consumes: `TurnProcessFold` from `desktop/src/components/TurnProcessFold.tsx`, `AgentMessage` from `desktop/src/components/MarkdownText.tsx`, `I18nProvider` from `desktop/src/lib/i18n`.
- Produces: Registered `"turn-process-fold"` page in `desktop/scripts/browser/shot.mjs` runnable via `npm run shot -- --page turn-process-fold`.

- [x] **Step 1: Create `desktop/scripts/browser/turn-process-fold.html`**

```html
<!doctype html>
<html data-theme="light" data-font-scale="standard">
  <head>
    <meta charset="utf-8" />
    <title>turn process fold fixture</title>
  </head>
  <body class="bg-surface text-fg">
    <div id="root"></div>
    <script type="module" src="/scripts/browser/turn-process-fold.tsx"></script>
  </body>
</html>
```

- [x] **Step 2: Create `desktop/scripts/browser/turn-process-fold.tsx`**

```tsx
import { useState } from "react";
import { createRoot } from "react-dom/client";
import { AgentMessage } from "../../src/components/MarkdownText";
import { TurnProcessFold } from "../../src/components/TurnProcessFold";
import { I18nProvider } from "../../src/lib/i18n";
import "../../src/index.css";

const NOW = Date.now();

function Fixture() {
  const [collapsedTurnExpanded, setCollapsedTurnExpanded] = useState(false);
  const [expandedTurnExpanded, setExpandedTurnExpanded] = useState(true);
  const [activeTurnExpanded, setActiveTurnExpanded] = useState(true);

  return (
    <I18nProvider language="zh-CN">
      <div className="min-h-screen bg-surface px-4 py-6 text-fg">
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-4">
          <section className="flex flex-col">
            <TurnProcessFold
              groupKey="turn-collapsed"
              isActive={false}
              expanded={collapsedTurnExpanded}
              onToggle={() => setCollapsedTurnExpanded((v) => !v)}
              timing={{ turnId: "t1", startedAt: NOW - 66_000, durationMs: 66_000 }}
              stepCount={4}
              toolCallCount={2}
            >
              <AgentMessage text="已查阅相关配置文件并定位到目标组件。" />
            </TurnProcessFold>
            <AgentMessage text="这是一个紧跟在折叠行下方的正文段落，用来直观核对字号、左对齐与视觉层次是否协调。" />
          </section>

          <section className="flex flex-col">
            <TurnProcessFold
              groupKey="turn-expanded"
              isActive={false}
              expanded={expandedTurnExpanded}
              onToggle={() => setExpandedTurnExpanded((v) => !v)}
              timing={{ turnId: "t2", startedAt: NOW - 154_000, durationMs: 154_000 }}
              stepCount={6}
              toolCallCount={3}
            >
              <AgentMessage text="我会先查一下组件和主题 token 定义，再对比正文排版和 hover 交互。" />
              <div className="my-1 text-sm text-fg-faint">已读取 desktop/src/index.css</div>
            </TurnProcessFold>
            <AgentMessage text="展开状态下保留左侧细竖线与底部无框收起按钮，确保长执行过程易于收起且与最终答复边界清晰。" />
          </section>

          <section className="flex flex-col">
            <TurnProcessFold
              groupKey="turn-active"
              isActive={true}
              expanded={activeTurnExpanded}
              onToggle={() => setActiveTurnExpanded((v) => !v)}
              timing={{ turnId: "t3", startedAt: NOW - 12_000 }}
              stepCount={2}
              toolCallCount={1}
            >
              <AgentMessage text="正在运行单元测试并检查桌面端渲染效果。" />
            </TurnProcessFold>
          </section>
        </div>
      </div>
    </I18nProvider>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
```

- [x] **Step 3: Register `"turn-process-fold"` in `desktop/scripts/browser/shot.mjs`**

Add the entry to `PAGES` in `desktop/scripts/browser/shot.mjs`:

```js
  "turn-process-fold": "/scripts/browser/turn-process-fold.html",
```

- [x] **Step 4: Capture light and dark screenshots and visually inspect them**

Run:
```bash
cd desktop && \
  npm run shot -- --page turn-process-fold --theme light --viewport 1000x800 --out ../.artifacts/shots/turn-process-fold-light.png && \
  npm run shot -- --page turn-process-fold --theme dark --viewport 1000x800 --out ../.artifacts/shots/turn-process-fold-dark.png
```
Expected: Both PNGs are written with exit code 0. Use `view_image` on both PNGs to confirm:
- Collapsed and expanded top toggles are frameless, muted gray, flush-left with body prose, same font size as body prose, with right-side `>` / `v` chevrons.
- Expanded turn shows the left vertical guide line and the frameless bottom collapse button with right-side `^` chevron.
- Active turn shows the pulsing dot + live timer inline with the same typography.

- [x] **Step 5: Run full desktop verification and commit Task 2**

Run:
```bash
cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx src/components/ChatView.test.tsx && npx tsc --noEmit
```
Expected: All tests pass, `tsc --noEmit` exits 0.

Commit:
```bash
git add desktop/scripts/browser/turn-process-fold.html desktop/scripts/browser/turn-process-fold.tsx desktop/scripts/browser/shot.mjs
git commit -m "test(desktop): add turn-process-fold browser screenshot fixture"
```
