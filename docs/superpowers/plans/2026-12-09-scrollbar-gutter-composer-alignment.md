# 修复经典滚动条导致底部对话框相对正文右移 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate the 7.5px horizontal misalignment between the centered transcript column and the bottom composer card when a classic (layout-taking) vertical scrollbar appears on `[data-transcript-scroller]`.

**Architecture:** Add `md:[scrollbar-gutter:stable_both-edges]` to `[data-transcript-scroller]` in `ChatView.tsx` so desktop viewports (`>= 768px`) reserve symmetric scrollbar gutters on both horizontal edges, keeping the centered `max-w-3xl` transcript column on the exact same centerline as the composer card below it without squeezing narrow/mobile viewports (`< 768px`). Extend the real-browser geometry check (`composer-alignment-check.mjs`) to assert edge equality when the transcript actually overflows vertically.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest + `@testing-library/react`, headless Chrome CDP check (`desktop/scripts/browser/composer-alignment-check.mjs`).

## Global Constraints

- Spec source: `docs/superpowers/specs/2026-12-09-scrollbar-gutter-composer-alignment-design.md`
- Scope the gutter rule to `md:` (`>= 768px`) via `md:[scrollbar-gutter:stable_both-edges]` so narrow/mobile viewports (`< 768px`) never lose 30px to dual gutters.
- Both wide non-overflowing AND wide overflowing states (`1280x800`) must satisfy `card.left === content.left`, `card.right === content.right`, `width === 768`, and `leftSlack === rightSlack`.
- Narrow viewport (`420x800`) keeps exact `16px` left/right gutters (`content.left === 16`, `content.right === 404`).
- No emoji in code comments, UI copy, or commit messages.
- Commit messages follow conventional commits without `Co-Authored-By` trailers.

---

### Task 1: Add `md:[scrollbar-gutter:stable_both-edges]` to `ChatView` scroller

**Files:**
- Modify: `desktop/src/components/ChatView.tsx:1170-1177`
- Test: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes: `[data-transcript-scroller]` in `desktop/src/components/ChatView.tsx`.
- Produces: `[data-transcript-scroller]` with `className="flex min-w-0 flex-1 flex-col overflow-x-hidden overflow-y-auto px-4 py-3 md:[scrollbar-gutter:stable_both-edges]"`.

- [ ] **Step 1: Add failing unit test assertion in `desktop/src/components/ChatView.test.tsx`**

Inside `describe("ChatView centered content column", ...)` in `desktop/src/components/ChatView.test.tsx`, add an assertion verifying the symmetric scrollbar gutter class on `[data-transcript-scroller]`:

```tsx
    // 桌面宽屏下对称预留滚动条槽位，避免经典占宽滚动条把正文列中心线左移半个滚动条宽，
    // 导致下方无滚动条的输入卡片相对正文右移。窄屏 (< md) 不启用，避免双侧槽位挤压。
    expect(scroller!.className).toContain("md:[scrollbar-gutter:stable_both-edges]");
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx -t "centers transcript content inside max-w-3xl"`
Expected: FAIL (`scroller.className` does not contain `md:[scrollbar-gutter:stable_both-edges]`).

- [ ] **Step 3: Update `[data-transcript-scroller]` in `desktop/src/components/ChatView.tsx`**

In `desktop/src/components/ChatView.tsx` line 1176, change:

```tsx
      className="flex min-w-0 flex-1 flex-col overflow-x-hidden overflow-y-auto px-4 py-3"
```

to:

```tsx
      className="flex min-w-0 flex-1 flex-col overflow-x-hidden overflow-y-auto px-4 py-3 md:[scrollbar-gutter:stable_both-edges]"
```

- [ ] **Step 4: Run `ChatView.test.tsx` to verify it passes**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "fix(desktop): reserve symmetric scrollbar gutters on wide transcript scroller"
```

---

### Task 2: Cover vertical-overflow alignment in `composer-alignment-check.mjs`

**Files:**
- Modify: `desktop/scripts/browser/composer-alignment-check.mjs:27-156`

**Interfaces:**
- Consumes: `desktop/scripts/browser/composer-alignment.html` fixture and `ChatView`'s `md:[scrollbar-gutter:stable_both-edges]`.
- Produces: real-browser CDP check covering three cases:
  1. `wide` (`1280x800`, no vertical overflow)
  2. `wide-overflow` (`1280x800`, forced `2000px` vertical overflow inside `[data-transcript-content]` so a classic scrollbar is active)
  3. `narrow` (`420x800`, no overflow, 16px gutters)

- [ ] **Step 1: Add the `wide-overflow` check to `desktop/scripts/browser/composer-alignment-check.mjs`**

Update `VIEWPORTS` to include an `overflow` boolean and inject/remove a temporary `2000px` `data-overflow-probe` spacer inside `[data-transcript-content]` for each case:

```js
const VIEWPORTS = [
  { name: "wide", width: 1280, height: 800, contentWidth: 768, centered: true, overflow: false },
  {
    name: "wide-overflow",
    width: 1280,
    height: 800,
    contentWidth: 768,
    centered: true,
    overflow: true,
  },
  { name: "narrow", width: 420, height: 800, contentWidth: 420 - 32, centered: false, overflow: false },
];
```

Inside the `for (const viewport of VIEWPORTS)` loop, right after `Emulation.setDeviceMetricsOverride` and before `await delay(150)`:

```js
    await cdp.evaluate(`(() => {
      const content = document.querySelector("[data-transcript-content]");
      if (!content) return;
      content.querySelector("[data-overflow-probe]")?.remove();
      if (${JSON.stringify(viewport.overflow)}) {
        const probe = document.createElement("div");
        probe.setAttribute("data-overflow-probe", "");
        probe.style.height = "2000px";
        probe.style.flexShrink = "0";
        content.appendChild(probe);
      }
    })()`);
```

Also verify in `wide-overflow` that `scroller.scrollHeight > scroller.clientHeight` so the test cannot pass vacuously without triggering vertical overflow. Include `overflows: scroller.scrollHeight > scroller.clientHeight` in `MEASURE` and assert:

```js
    if (viewport.overflow) {
      assert.equal(
        measured.overflows,
        true,
        `${viewport.name}: scroller must actually overflow vertically`,
      );
    }
```

- [ ] **Step 2: Run the real-browser alignment check**

Run: `cd desktop && npm run test:browser:composer-alignment`
Expected: PASS for all three cases (`wide`, `wide-overflow`, `narrow`), with `card.left === content.left` and `card.right === content.right` in `wide-overflow`.

- [ ] **Step 3: Commit**

```bash
git add desktop/scripts/browser/composer-alignment-check.mjs
git commit -m "test(desktop): verify composer alignment when transcript overflows with scrollbar"
```

---

### Task 3: Full desktop verification and CI gate

**Files:**
- Verify only (no code edits expected).

**Interfaces:**
- Consumes: `desktop/package.json` scripts and `yi-agent-rs/justfile`.
- Produces: green desktop unit tests, browser regression checks, build, and `just ci`.

- [ ] **Step 1: Run desktop unit tests, build, and browser regression scripts**

Run:
```bash
cd desktop
npm test
npm run build
npm run test:browser:composer-alignment
node scripts/browser/session-view-check.mjs
node scripts/browser/transcript-window-check.mjs
```
Expected: all commands exit 0.

- [ ] **Step 2: Run repository CI gate (`just ci`)**

Run: `cd yi-agent-rs && just ci`
Expected: exit 0.
