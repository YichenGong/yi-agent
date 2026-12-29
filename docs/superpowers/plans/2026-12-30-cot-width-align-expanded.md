# Collapsed CoT Card Width Alignment Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the collapsed `ReasoningBlock` card occupy the same `min(100%, 38rem)` width as the expanded state (608px on desktop), instead of shrinking to its ~409px wrapped preview content.

**Architecture:** One layout change in `desktop/src/components/ReasoningBlock.tsx`: drop `self-start` from the outer card and add `w-full`, keeping `max-w-[min(100%,38rem)]`. The flex-column transcript item stretches the card to the 38rem cap, so collapsed, streaming, settled, and expanded states share one width. No changes to `reasoningStream.ts`, copy, animations, or `ChatView.tsx`. Unit class assertions plus real-browser geometry assertions lock the width parity in.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest + Testing Library, headless Chrome CDP harness (`desktop/scripts/browser/reasoning-marquee-check.mjs`).

## Global Constraints

- Do **not** modify `desktop/src/lib/reasoningStream.ts` (`MAX_LINE_UNITS = 64`, `wrapReasoningLines`, `PREVIEW_LINES = 3`, `computeRevealStep`, `sliceHighlightTail`) or `desktop/src/lib/reasoningStream.test.ts`.
- Do **not** change the width cap: the target is the expanded-state width `min(100%, 38rem)` (608px at standard 16px rem), not `max-w-3xl` (768px).
- Do **not** change `ChatView.tsx`, i18n copy, `ReasoningBlock` font size / colors / border / padding / animation, or any `data-reasoning-*` / `data-testid` attribute.
- Keep all existing accessibility contracts: `aria-expanded` on the header button, accessible name “思考”, `aria-hidden="true"` on the preview.
- Follow TDD: add the failing test first, run it to confirm the expected failure, then make the minimal change and re-run.
- Use conventional commits (first line <= 72 chars) without `Co-Authored-By: Claude ...`.
- Do not modify any pre-existing untracked spec/plan files in the repository.

---

### Task 1: Stretch the `ReasoningBlock` outer card to `min(100%, 38rem)` in all states

**Files:**
- Modify: `desktop/src/components/ReasoningBlock.tsx:338-342`
- Test: `desktop/src/components/ReasoningBlock.test.tsx`

**Interfaces:**
- Consumes: existing `ReasoningBlock({ text, streaming, redacted? })` props and DOM contract (unchanged).
- Produces: unchanged `ReasoningBlock` export; `data-testid="reasoning-block"` outer card className now includes `w-full` and `max-w-[min(100%,38rem)]` and no longer includes `self-start`.

- [ ] **Step 1: Write the failing unit test**

Append this test inside `describe("ReasoningBlock", ...)` in `desktop/src/components/ReasoningBlock.test.tsx`, before the closing `});`:

```tsx
  it("stretches the card to the expanded 38rem width cap in both collapsed and expanded states", () => {
    render(
      <ReasoningBlock
        text={"第一行历史思考。\n第二行历史思考。\n第三行历史思考。\n第四行历史思考。"}
        streaming={false}
      />,
    );
    const block = screen.getByTestId("reasoning-block");

    // Collapsed: fill the available width but keep the expanded-state 38rem cap.
    expect(block.className).toContain("w-full");
    expect(block.className).toContain("max-w-[min(100%,38rem)]");
    expect(block.className).not.toContain("self-start");

    // Expanded: the same width rules must stay applied after toggling.
    fireEvent.click(screen.getByRole("button", { name: /思考/ }));
    expect(block.className).toContain("w-full");
    expect(block.className).toContain("max-w-[min(100%,38rem)]");
    expect(block.className).not.toContain("self-start");
  });
```

- [ ] **Step 2: Run the test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/components/ReasoningBlock.test.tsx
```

Expected: the new test fails on `expect(block.className).toContain("w-full")` (received className contains `self-start` and no `w-full`); the other 9 tests pass.

- [ ] **Step 3: Implement the minimal layout change**

In `desktop/src/components/ReasoningBlock.tsx`, change the outer card at lines 338-342 from:

```tsx
  return (
    <div
      data-testid="reasoning-block"
      className="my-1 max-w-[min(100%,38rem)] self-start rounded-md border border-line px-2.5 py-1.5 text-xs text-fg-subtle"
    >
```

to:

```tsx
  return (
    <div
      data-testid="reasoning-block"
      className="my-1 w-full max-w-[min(100%,38rem)] rounded-md border border-line px-2.5 py-1.5 text-xs text-fg-subtle"
    >
```

No other JSX or logic changes.

- [ ] **Step 4: Run the ReasoningBlock and ChatView unit tests to verify they pass**

Run:
```bash
cd desktop && npx vitest run src/components/ReasoningBlock.test.tsx src/components/ChatView.test.tsx src/lib/reasoningStream.test.ts
```

Expected: all tests pass (ReasoningBlock now 10 tests; `reasoningStream.test.ts` unchanged).

- [ ] **Step 5: Commit Task 1**

```bash
git add desktop/src/components/ReasoningBlock.tsx desktop/src/components/ReasoningBlock.test.tsx
git commit -m "fix(desktop): align collapsed CoT card width with expanded state"
```

---

### Task 2: Lock collapsed/expanded width parity in the real-browser geometry regression and update the project ledger

**Files:**
- Modify: `desktop/scripts/browser/reasoning-marquee-check.mjs`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: `probe.measure()` from `desktop/scripts/browser/reasoning-marquee.tsx`, which already returns `cardWidth`, `previewWidth`, `cardHeight`, `expanded`, `previewPresent`, and `overflowsX`. No fixture changes are required.
- Produces: assertions that collapsed and expanded `cardWidth` both equal `38 * 16 = 608` px (±`TOLERANCE`) in the 760px-wide fixture, and that collapsed `previewWidth` spans the card content box (`cardWidth - 22` px: 2 × 1px border + 2 × 10px `px-2.5`).

- [ ] **Step 1: Add the width parity assertions to the browser regression**

In `desktop/scripts/browser/reasoning-marquee-check.mjs`:

1. Update the header comment list (near line 17) to add a sixth asserted item:

```js
//   6. collapsed and expanded cards share the same width: min(100%, 38rem) = 608px
//      in the 760px fixture, and the preview spans the card content box.
```

2. After the `TOLERANCE` constant definition (line ~52), add:

```js
// The fixture column is 760px wide and the card cap is 38rem (608px at the
// standard 16px root font). A collapsed preview card must hit this same cap.
const EXPECTED_CARD_WIDTH = 38 * 16;
// Horizontal border (1px × 2) + px-2.5 padding (10px × 2) of the card.
const CARD_CHROME_X = 22;
```

3. In the streaming block, after the existing `overflowsX` assertion (line ~158), add:

```js
    assert.ok(
      Math.abs(streaming.cardWidth - EXPECTED_CARD_WIDTH) <= TOLERANCE,
      `a collapsed CoT card must span the 38rem width cap (got ${streaming.cardWidth}px, expected ${EXPECTED_CARD_WIDTH}px)`,
    );
    assert.ok(
      Math.abs(streaming.previewWidth - (streaming.cardWidth - CARD_CHROME_X)) <= TOLERANCE,
      `the collapsed preview must span the full card content box (preview ${streaming.previewWidth}px, card ${streaming.cardWidth}px)`,
    );
```

4. In the settled block, after the existing `overflowsX` assertion (line ~178), add:

```js
    assert.ok(
      Math.abs(settled.cardWidth - EXPECTED_CARD_WIDTH) <= TOLERANCE,
      `a settled CoT card must keep the 38rem width cap (got ${settled.cardWidth}px, expected ${EXPECTED_CARD_WIDTH}px)`,
    );
    assert.ok(
      Math.abs(settled.previewWidth - (settled.cardWidth - CARD_CHROME_X)) <= TOLERANCE,
      `the settled preview must span the full card content box (preview ${settled.previewWidth}px, card ${settled.cardWidth}px)`,
    );
```

5. In the expanded block, after the existing `turn/completed` assertion (line ~196), add:

```js
    assert.ok(
      Math.abs(expanded.cardWidth - EXPECTED_CARD_WIDTH) <= TOLERANCE,
      `an expanded CoT card must keep the 38rem width cap (got ${expanded.cardWidth}px, expected ${EXPECTED_CARD_WIDTH}px)`,
    );
    assert.ok(
      Math.abs(expanded.cardWidth - settled.cardWidth) <= TOLERANCE,
      `expanding must not change the card width (collapsed ${settled.cardWidth}px, expanded ${expanded.cardWidth}px)`,
    );
```

6. In the recollapsed block, after the existing height assertion (line ~205), add:

```js
    assert.ok(
      Math.abs(recollapsed.cardWidth - settled.cardWidth) <= TOLERANCE,
      `collapsing must return to the settled card width (settled ${settled.cardWidth}px, recollapsed ${recollapsed.cardWidth}px)`,
    );
```

7. Update the final PASS message (line ~209) to mention the width parity:

```js
  console.log("\nPASS collapsed CoT card shows a 3lh preview, keeps its height when the turn settles," +
    " aligns its width with the expanded 38rem card, and expands without a duplicate preview (dark + light)");
```

- [ ] **Step 2: Run the browser regression in both themes**

Run:
```bash
cd desktop && node scripts/browser/reasoning-marquee-check.mjs
```

Expected: exit 0 and final line starts with `PASS collapsed CoT card shows a 3lh preview...`. The printed `streaming` / `settled` / `expanded` / `recollapsed` measurements all show `"cardWidth":608` (within sub-pixel tolerance), collapsed `"previewWidth":586`-ish (`608 - 22 = 586`), and every theme block passes.

- [ ] **Step 3: Capture before/after visual screenshots for manual confirmation**

Run (collapsed and expanded, light theme; repeat with `--theme dark` if desired):

```bash
cd desktop && \
  npm run shot -- --page reasoning-marquee --theme light --viewport 1000x800 \
    --probe "probe.startTurn('q'); probe.cot(); probe.endTurn()" \
    --out ../.artifacts/shots/cot-collapsed-aligned-light.png && \
  npm run shot -- --page reasoning-marquee --theme light --viewport 1000x800 \
    --probe "probe.startTurn('q'); probe.cot(); probe.endTurn(); probe.expand()" \
    --out ../.artifacts/shots/cot-expanded-aligned-light.png
```

Expected: both PNGs exit 0. Inspect with `view_image` and confirm the collapsed card has the same width and left edge as the expanded card, with no horizontal overflow. (Screenshots under `.artifacts/shots/` are gitignored and must not be committed.)

- [ ] **Step 4: Update the project management ledger**

In `docs/project-management/desktop.md`, add a new section near the CoT-related sections documenting this change, with verifiable criteria and `[x]` checked entries, for example:

```md
## 折叠态 CoT 卡片宽度对齐展开态（spec 2026-12-30-cot-width-align-expanded-design）

设计见 [折叠态 CoT 卡片宽度对齐展开态设计](../superpowers/specs/2026-12-30-cot-width-align-expanded-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-30-cot-width-align-expanded.md)。`ReasoningBlock` 外层由按内容收缩（`self-start`，折叠态实测 409.47px）改为 `w-full max-w-[min(100%,38rem)]`，折叠/流式/结算/展开四态宽度统一为 608px（38rem）；折行内核 `MAX_LINE_UNITS = 64`、动画与 DOM 契约不变。

- [x] `ReasoningBlock` 外层宽度对齐 — `desktop/src/components/ReasoningBlock.tsx:341` 外层 className 改为 `my-1 w-full max-w-[min(100%,38rem)] ...`（移除 `self-start`，保留 38rem 上限）；单测 `desktop/src/components/ReasoningBlock.test.tsx` 新增宽度类名断言（折叠与展开均含 `w-full` / `max-w-[min(100%,38rem)]`、不含 `self-start`）；判据：`cd desktop && npx vitest run src/components/ReasoningBlock.test.tsx src/components/ChatView.test.tsx src/lib/reasoningStream.test.ts`。
- [x] 真实浏览器宽度几何回归 — `desktop/scripts/browser/reasoning-marquee-check.mjs` 新增 `EXPECTED_CARD_WIDTH = 38 * 16` 与 `CARD_CHROME_X = 22`，断言 streaming / settled / expanded / recollapsed 的 `cardWidth` 均为 608px（±0.5px）、折叠态 `previewWidth == cardWidth - 22`、展开与收起宽度不变；判据：`cd desktop && node scripts/browser/reasoning-marquee-check.mjs`（dark + light PASS）。
```

In `docs/project-management/README.md`, update the `desktop` row counts by adding the number of new checklist entries to both numerator and denominator (with 2 entries above: `415 / 447` → `417 / 449`), and append the new spec/plan links to the `desktop` row's link list:

```md
· [折叠态 CoT 卡片宽度对齐展开态 spec](../superpowers/specs/2026-12-30-cot-width-align-expanded-design.md) · [plan](../superpowers/plans/2026-12-30-cot-width-align-expanded.md)
```

- [ ] **Step 5: Run final desktop verification and commit Task 2**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run src/components/ReasoningBlock.test.tsx src/components/ChatView.test.tsx src/lib/reasoningStream.test.ts && node scripts/browser/reasoning-marquee-check.mjs
```

Expected: `tsc --noEmit` exit 0; all vitest suites pass; browser regression prints the PASS summary for dark and light.

Commit:
```bash
git add desktop/scripts/browser/reasoning-marquee-check.mjs docs/project-management/desktop.md docs/project-management/README.md
git commit -m "test(desktop): assert collapsed CoT card width parity with expanded"
```
