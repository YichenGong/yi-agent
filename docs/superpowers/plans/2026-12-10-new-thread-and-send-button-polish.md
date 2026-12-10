# New Thread Button Color & Circular Send Button Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Calibrate the sidebar New Thread button surface to the reference cool light-gray tone (`#eff1f3` light / `#242933` dark) and turn the message composer Send button into a circular up-arrow icon button matching the reference design.

**Architecture:** Update the existing `--accent-soft*` semantic CSS variables in `desktop/src/index.css` so both themes stay under the `themeTokens` and `themeContrast` gates without adding literal neutral classes. Refactor only the Send button branches inside `desktop/src/components/MessageInput.tsx` to render a `rounded-full` circular button with an inline SVG up-arrow (and a compact spinner icon while `compacting`), preserving accessible names via `aria-label`/`title` so all existing test selectors continue to work.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`@theme inline`), Vitest + Testing Library.

## Global Constraints

- Do not add or remove any product functionality.
- Never use emoji anywhere in UI copy or code comments.
- Components must use semantic color tokens (no literal `*-neutral-*` Tailwind utilities); both light and dark themes must pass `desktop/src/lib/themeTokens.test.ts` and `desktop/src/themeContrast.test.ts` (WCAG AA `>= 4.5:1` on every registered background).
- Preserve existing accessible button names: `Send` (`t("input.send")`) when idle and `压缩中…` (`t("input.compacting")`) when `compacting` is true.
- Do not modify Stop or Run Command buttons.
- Work in an isolated git worktree branch; never commit directly to `main`.

---

### Task 1: Calibrate New Thread button semantic surface tokens

**Files:**
- Modify: `desktop/src/index.css:26-36` (dark theme `--accent-soft*`)
- Modify: `desktop/src/index.css:84-92` (light theme `--accent-soft*`)
- Test: `desktop/src/themeContrast.test.ts`
- Test: `desktop/src/lib/themeTokens.test.ts`

**Interfaces:**
- Consumes: Existing `--accent-soft`, `--accent-soft-hover`, `--accent-soft-border` tokens referenced by `desktop/src/components/ThreadSidebar.tsx`.
- Produces: Calibrated hex values for those three tokens in both `:root` (dark) and `[data-theme="light"]`, verified by `themeContrast.test.ts` and `themeTokens.test.ts`.

- [ ] **Step 1: Write a failing test asserting the calibrated light-theme New Thread surface token**

Add a focused test at the bottom of `desktop/src/themeContrast.test.ts` verifying that `--accent-soft` is lighter than `--panel-top` in light theme (matching the reference card-over-header hierarchy) and darker/distinct in dark theme:

```ts
describe("new thread button surface hierarchy", () => {
  it("keeps --accent-soft lighter than --panel-top in both themes", () => {
    expect(luminance(light["--accent-soft"])).toBeGreaterThan(luminance(light["--panel-top"]));
    expect(luminance(dark["--accent-soft"])).toBeGreaterThan(luminance(dark["--panel-top"]));
    expect(light["--accent-soft"]).toBe("#eff1f3");
    expect(light["--accent-soft-border"]).toBe("#d2d3d6");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts`
Expected: FAIL because `light["--accent-soft"]` is currently `#e4eafa` instead of `#eff1f3`.

- [ ] **Step 3: Update `--accent-soft*` tokens in `desktop/src/index.css`**

In `:root` (dark theme):

```css
  /*
   * 侧栏「新建会话」按钮的柔和表面色：
   * 浅色主题取参考原图 #eff1f3（略亮于 --panel-top #dfe1e8），
   * 深色主题取同构冷炭灰 #242933（悬停 #2a303b），均通过 WCAG 4.5:1 门禁。
   */
  --accent-soft: #242933;
  --accent-soft-hover: #2a303b;
  --accent-soft-border: #39414f;
```

In `[data-theme="light"]`:

```css
  --accent-soft: #eff1f3;
  --accent-soft-hover: #f6f7f9;
  --accent-soft-border: #d2d3d6;
```

- [ ] **Step 4: Run token, contrast, and sidebar tests to verify they pass**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts src/lib/themeTokens.test.ts src/components/ThreadSidebar.test.tsx`
Expected: PASS (all tests green, including WCAG >= 4.5:1 contrast for all 4 foreground tokens on `--accent-soft` and `--accent-soft-hover` in both themes).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/index.css desktop/src/themeContrast.test.ts
git commit -m "style(desktop): match new thread button surface to reference palette"
```

---

### Task 2: Convert MessageInput Send button to a circular up-arrow icon button

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx:685-719`
- Test: `desktop/src/components/MessageInput.test.tsx`

**Interfaces:**
- Consumes: `t("input.send")`, `t("input.compacting")`, `sendDisabled`, `compacting`, `handleSendClick`, `isMobile`, `isSideView`, `turnActive`.
- Produces: Circular `button[type="button"]` with `rounded-full`, `aria-label` and `title` set to `compacting ? t("input.compacting") : t("input.send")`, rendering an inline SVG up-arrow icon (or a compact circular spinner SVG while `compacting`).

- [ ] **Step 1: Write failing tests for the circular Send button in `desktop/src/components/MessageInput.test.tsx`**

Add tests inside `describe("MessageInput", ...)` right after the existing `compacting` test:

```tsx
  it("renders the Send button as a circular up-arrow icon button with accessible label", () => {
    renderInput({ value: "hello" });
    const btn = screen.getByRole("button", { name: /send/i });
    expect(btn.className).toContain("rounded-full");
    expect(btn.querySelector("svg")).not.toBeNull();
    expect(btn.textContent?.trim()).toBe("");
  });

  it("keeps the Send button circular on mobile with accessible label", () => {
    renderInput({ isMobile: true, value: "hello" });
    const btn = screen.getByRole("button", { name: /send/i });
    expect(btn.className).toContain("rounded-full");
    expect(btn.querySelector("svg")).not.toBeNull();
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: FAIL because the Send button currently uses `rounded-md` with visible text `"Send"` and no `svg`.

- [ ] **Step 3: Implement the circular Send button in `desktop/src/components/MessageInput.tsx`**

Extract a small local JSX helper or inline element for the Send button shared by both mobile and desktop branches (around lines 685-718):

```tsx
  const sendLabel = compacting ? t("input.compacting") : t("input.send");
  const sendButton = (
    <button
      type="button"
      onClick={handleSendClick}
      disabled={sendDisabled}
      aria-label={sendLabel}
      title={sendLabel}
      className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-blue-600 text-white transition-colors hover:bg-blue-500 disabled:cursor-not-allowed disabled:bg-blue-600/35 disabled:hover:bg-blue-600/35 max-md:ml-auto"
    >
      {compacting ? (
        <svg
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth={2}
          aria-hidden="true"
          className="h-4 w-4 animate-spin"
        >
          <circle cx="8" cy="8" r="5.5" className="opacity-30" />
          <path d="M13.5 8a5.5 5.5 0 0 0-5.5-5.5" strokeLinecap="round" />
        </svg>
      ) : (
        <svg
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth={2}
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          className="h-4 w-4"
        >
          <path d="M8 12.5V3.5" />
          <path d="M4.25 7.25 8 3.5l3.75 3.75" />
        </svg>
      )}
    </button>
  );
```

Replace both Send `<button>` occurrences (mobile fallback branch and desktop `!(isSideView && turnActive)` branch) with `{sendButton}`. Keep Stop and Run Command buttons untouched.

- [ ] **Step 4: Run MessageInput, App, and token tests plus production build**

Run:
```bash
cd desktop && npx vitest run src/components/MessageInput.test.tsx src/components/ThreadSidebar.test.tsx src/lib/themeTokens.test.ts src/themeContrast.test.ts src/App.test.tsx && npm run build
```
Expected: All test suites PASS and `tsc && vite build` exits 0.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "feat(desktop): style composer send button as circular up-arrow icon"
```
