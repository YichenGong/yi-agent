# Side Chat Footer Alignment Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an empty bottom bar to desktop `SideChatPanel` whose height (`--app-footer-height: 41px`), top border (`border-t border-line`), and background (`bg-panel`) strictly align with the main session `StatusBar`.

**Architecture:** Place a `shrink-0` decorative footer element (`[data-side-chat-footer]`) at the bottom of `SideChatPanel` (immediately after the composer container) so it lives inside the `side_chat` tab pane without affecting other `ThreadDetailPanel` tabs. Reuse the existing `--app-footer-height` CSS custom property and semantic theme tokens (`border-line`, `bg-panel`), verify DOM/class contracts in Vitest, and verify real-browser pixel alignment (`deltaTop === 0`, height `41px`) via the `quote-side-chat` browser fixture.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`desktop/src/index.css`), Vitest + Testing Library (`jsdom`), headless Chrome screenshot & probe harness (`desktop/scripts/browser/shot.mjs`).

## Global Constraints

- Only add the empty bottom bar inside `SideChatPanel` (`desktop/src/components/SideChatPanel.tsx`). Do NOT place a footer on `ThreadDetailPanel`'s `<aside>` shell.
- The bottom bar MUST remain empty (no text, icons, or buttons) and have `aria-hidden="true"` and `data-side-chat-footer=""`.
- Height MUST reuse `h-[var(--app-footer-height)]` (`41px`) with `shrink-0`, `border-t`, `border-line`, and `bg-panel`.
- Do NOT add the `.app-statusbar` class to the side chat footer (that class is a mobile CSS hook in `desktop/src/index.css:604-606` and uniquely identifies `StatusBar` in tests/probes).
- Do NOT modify `SideChatPanel.tsx:239`'s existing composer `border-t border-line`, `ChatView` scrolling logic, mobile side-chat layout, i18n, or Rust backend.
- Update `docs/project-management/desktop.md` and `docs/project-management/README.md` in the same branch/PR when completing the implementation.

---

### Task 1: Add empty aligned footer to `SideChatPanel` with unit tests

**Files:**
- Modify: `desktop/src/components/SideChatPanel.tsx:350-357`
- Modify: `desktop/src/index.css:125-126`
- Test: `desktop/src/components/SideChatPanel.test.tsx:81-93`

**Interfaces:**
- Produces:
  - DOM element `[data-side-chat-footer]` inside `[data-testid="side-chat-panel"]` as its last direct child, with `aria-hidden="true"` and classes `flex h-[var(--app-footer-height)] shrink-0 items-center border-t border-line bg-panel px-3`.

- [ ] **Step 1: Write the failing unit test in `desktop/src/components/SideChatPanel.test.tsx`**

In `desktop/src/components/SideChatPanel.test.tsx`, right after the first `it("renders as an embedded tab pane without an internal header or fixed width", ...)` block (around line 92), add:

```tsx
  it("anchors an empty bottom bar to the shared footer height token after the composer", () => {
    const { container } = renderPanel();
    const panel = screen.getByTestId("side-chat-panel");
    const footer = container.querySelector<HTMLElement>("[data-side-chat-footer]");
    expect(footer).not.toBeNull();
    expect(footer!.parentElement).toBe(panel);
    expect(panel.lastElementChild).toBe(footer);
    expect(footer!.getAttribute("aria-hidden")).toBe("true");
    expect(footer!.textContent).toBe("");

    const tokens = footer!.className.split(/\s+/);
    expect(tokens).toContain("h-[var(--app-footer-height)]");
    expect(tokens).toContain("shrink-0");
    expect(tokens).toContain("border-t");
    expect(tokens).toContain("border-line");
    expect(tokens).toContain("bg-panel");
    expect(tokens).not.toContain("app-statusbar");
  });
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/components/SideChatPanel.test.tsx -t "anchors an empty bottom bar"`
Expected: FAIL with `expected null not to be null` (no `[data-side-chat-footer]` rendered yet).

- [ ] **Step 3: Implement the empty bottom bar in `desktop/src/components/SideChatPanel.tsx` and update the comment in `desktop/src/index.css`**

In `desktop/src/components/SideChatPanel.tsx`, immediately after the closing `</div>` of the composer wrapper (line 354) and before the closing `</div>` of `[data-testid="side-chat-panel"]` (line 355), add:

```tsx
      <div
        data-side-chat-footer=""
        aria-hidden="true"
        className="flex h-[var(--app-footer-height)] shrink-0 items-center border-t border-line bg-panel px-3"
      />
```

In `desktop/src/index.css`, update line 125 from:

```css
  /* 左右底栏（侧栏设置区与主区 StatusBar）共享高度，保证两侧 border-t 严格齐平。 */
```

to:

```css
  /* 底部三栏（侧栏设置区、主区 StatusBar、侧边聊天底栏）共享高度，保证底栏 border-t 严格齐平。 */
```

- [ ] **Step 4: Run `SideChatPanel.test.tsx` and `ThreadDetailPanel.test.tsx` to verify pass**

Run: `cd desktop && npx vitest run src/components/SideChatPanel.test.tsx src/components/ThreadDetailPanel.test.tsx`
Expected: PASS (all tests in both suites pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SideChatPanel.tsx desktop/src/index.css desktop/src/components/SideChatPanel.test.tsx
git commit -m "feat(desktop): add aligned empty footer bar to SideChatPanel"
```

---

### Task 2: Wire `StatusBar` and `footerAlignment()` probe into `quote-side-chat` browser fixture and visually verify

**Files:**
- Modify: `desktop/scripts/browser/quote-side-chat.tsx:16-25, 134-183, 245-265`

**Interfaces:**
- Consumes: `[data-side-chat-footer]` from Task 1 and `.app-statusbar` from `StatusBar`.
- Produces: `window.quoteProbe.footerAlignment()` returning `{ statusBarTop, statusBarHeight, sideChatTop, sideChatHeight, deltaTop, statusBarBg, sideChatBg } | null`.

- [ ] **Step 1: Import `StatusBar` and add `footerAlignment()` + layout parity in `desktop/scripts/browser/quote-side-chat.tsx`**

1. Add `StatusBar` import alongside `SideChatPanel` in `desktop/scripts/browser/quote-side-chat.tsx`:

```tsx
import { SideChatPanel } from "../../src/components/SideChatPanel";
import { StatusBar } from "../../src/components/StatusBar";
```

2. Add `footerAlignment()` and `setTheme(theme: "dark" | "light")` to `window.quoteProbe` inside `Object.assign(window, { quoteProbe: { ... } })`:

```tsx
      setTheme(theme: "dark" | "light"): void {
        if (theme === "light") {
          document.documentElement.dataset.theme = "light";
        } else {
          delete document.documentElement.dataset.theme;
        }
      },
      footerAlignment(): {
        statusBarTop: number;
        statusBarHeight: number;
        sideChatTop: number;
        sideChatHeight: number;
        deltaTop: number;
        statusBarBg: string;
        sideChatBg: string;
      } | null {
        const statusBar = document.querySelector<HTMLElement>(".app-statusbar");
        const sideFooter = document.querySelector<HTMLElement>("[data-side-chat-footer]");
        if (!statusBar || !sideFooter) return null;
        const b = statusBar.getBoundingClientRect();
        const s = sideFooter.getBoundingClientRect();
        return {
          statusBarTop: b.top,
          statusBarHeight: b.height,
          sideChatTop: s.top,
          sideChatHeight: s.height,
          deltaTop: Math.abs(b.top - s.top),
          statusBarBg: getComputedStyle(statusBar).backgroundColor,
          sideChatBg: getComputedStyle(sideFooter).backgroundColor,
        };
      },
```

3. Inside `.app-main`, immediately after the session content `</div>` (around line 247) and before closing `.app-main` (`</div>` at line 248), render `StatusBar`:

```tsx
          <StatusBar
            cwd="/Users/you/Code/api-server"
            status="connected"
            totals={{ input: 12_400, output: 3_200, cacheRead: 48_000, cacheWrite: 0 }}
            subagentTotals={{ input: 0, output: 0, cacheRead: 0 }}
            subagentCount={0}
            fallbackUsage={null}
          />
```

4. Wrap the rendered `<SideChatPanel ... />` (lines 249-262) in a right-panel `<aside>` matching `ThreadDetailPanel.tsx:610-614`:

```tsx
        {side !== null && (
          <aside className="relative flex min-h-0 w-[380px] shrink-0 flex-col border-l border-line bg-surface">
            <SideChatPanel
              side={side}
              phase="open"
              active={true}
              pendingSideQuote={sideQuote}
              quoteRevision={sideQuoteRevision}
              onClearQuote={() => flushSync(() => setSideQuote(null))}
              onSubmit={noopAsync}
              onStop={noop}
              draft=""
              onDraftChange={noop}
            />
          </aside>
        )}
```

- [ ] **Step 2: Run headless Chrome screenshot & verify visual alignment in dark and light themes**

Load the `ui-screenshot` skill if needed and run:

```bash
cd desktop && npm run shot -- --page quote-side-chat --viewport 1200x760 --eval "window.quoteProbe.side(); JSON.stringify(window.quoteProbe.footerAlignment())" --out ../.artifacts/shots/quote-side-chat-dark.png
cd desktop && npm run shot -- --page quote-side-chat --viewport 1200x760 --eval "window.quoteProbe.setTheme('light'); window.quoteProbe.side(); JSON.stringify(window.quoteProbe.footerAlignment())" --out ../.artifacts/shots/quote-side-chat-light.png
```

Inspect both screenshots with `view_image` and verify:
- `deltaTop === 0`
- `statusBarHeight === 41` and `sideChatHeight === 41`
- `statusBarBg === sideChatBg` in both dark and light themes
- Bottom `border-t` line runs continuously across `.app-main` and the right side-chat pane with no step or gap.

- [ ] **Step 3: Commit**

```bash
git add desktop/scripts/browser/quote-side-chat.tsx
git commit -m "test(desktop): verify side chat footer alignment in quote-side-chat fixture"
```

---

### Task 3: Full desktop verification and project-management docs update

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: completed changes from Task 1 and Task 2.

- [ ] **Step 1: Run desktop typecheck, build, and unit tests**

Run:
```bash
cd desktop && npm run build && npm test
```
Expected: TypeScript build succeeds with 0 errors; all Vitest suites pass.

- [ ] **Step 2: Update project-management tracking**

Record the completed item in `docs/project-management/desktop.md` with verifiable evidence (`desktop/src/components/SideChatPanel.tsx`, `desktop/src/components/SideChatPanel.test.tsx`) and update the counts in `docs/project-management/README.md` per repository rules.

- [ ] **Step 3: Commit**

```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs: record side chat footer alignment in project management"
```
