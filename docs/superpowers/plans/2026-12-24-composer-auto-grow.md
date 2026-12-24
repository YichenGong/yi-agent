# Main Message Composer Auto-Grow Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Automatically expand the main `MessageInput` textarea vertically as the user enters multi-line or long prompts, with scene-specific max heights (higher in empty home view, bounded in chat view, tighter on mobile) and internal scrolling once capped.

**Architecture:** Extract pure height-tier and clamping math into `desktop/src/lib/composerHeight.ts`, wire a layout-effect + width-only `ResizeObserver` + window-resize measurement loop inside `MessageInput.tsx` that immediately syncs `composer-mirror`, and update `MainLayout.tsx` + `HomeHero.tsx` to use flex `mt-auto`/`mb-auto` centering with `overflow-y-auto` so tall home composers never clip the hero on short viewports while preserving `key="composer"` DOM reuse.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest, Testing Library, headless Chrome CDP (`desktop/scripts/browser/`).

## Global Constraints

- MUST keep `<textarea rows={3}` as the compact baseline for empty/short prompts; do NOT alter empty-state card padding, borders, or shadows.
- Height cap tiers MUST match the spec verbatim:
  - Desktop chat (`variant === "chat"`, `!isMobile`): `min(floor(viewportHeight * 0.36), 320)` px.
  - Desktop home (`variant === "home"`, `!isMobile`): `min(floor(viewportHeight * 0.50), 460)` px.
  - Mobile chat (`variant === "chat"`, `isMobile`): `min(floor(viewportHeight * 0.28), 220)` px.
  - Mobile home (`variant === "home"`, `isMobile`): `min(floor(viewportHeight * 0.38), 300)` px.
- MUST NOT use CSS `field-sizing: content`; use controlled JS `scrollHeight` measurement for cross-WebView consistency and unit testability.
- MUST preserve `syncMirrorBox()` synchronization on every height recalculation so inline links (`composer-mirror`) never drift.
- MUST preserve `key="composer"` as a direct child of the shared layout container in `MainLayout.tsx` (do NOT wrap it in a new parent element on only one branch).
- MUST NOT alter existing DOM/class contracts tested in `MessageInput.test.tsx` and `App.test.tsx` (`data-composer-variant`, `composer-card`, `data-composer-toolbar`, `data-composer-inner`, `flex-col`, chat root without `px-`, textarea without `border-line-strong` / `focus:border-`).
- Do NOT touch `TraceComposer`, backend Rust code, RPC schemas, or theme color tokens.
- Verify with `cd desktop && npm test`, `cd desktop && npm run build`, and real headless Chrome geometry + `ui-screenshot` visual check.

---

## File Structure

- Create: `desktop/src/lib/composerHeight.ts`
  - Pure height-tier lookup (`resolveComposerMaxHeight`), clamping & overflow decision (`computeComposerTextareaMetrics`), and computed-style baseline height helper (`measureTextareaMinHeight`).
- Create: `desktop/src/lib/composerHeight.test.ts`
  - Unit tests covering all 4 tiers, clamping, fallback when viewport or `scrollHeight` is 0, and overflow toggling.
- Modify: `desktop/src/components/MessageInput.tsx`
  - Add `syncTextareaHeight()` invoking `computeComposerTextareaMetrics` and `syncMirrorBox()`, trigger on `[value, variant, isMobile, links]`, width-only `ResizeObserver`, and `window` `resize`.
- Test: `desktop/src/components/MessageInput.test.tsx`
  - Add unit tests verifying auto-grow, cap clamping per variant/mobile, shrinking back to baseline on clear, and `composer-mirror` height sync.
- Modify: `desktop/src/components/HomeHero.tsx` & `desktop/src/components/MainLayout.tsx`
  - Switch home empty layout from `justify-center` (which clips overflow tops) to `overflow-y-auto` + `mt-auto` on `HomeHero` + `mb-auto` on the home `key="composer"` wrapper, keeping `key="composer"` at the exact same sibling level.
- Test: `desktop/src/components/HomeHero.test.tsx`
  - Verify `HomeHero` carries `mt-auto` without breaking existing copy assertions.
- Modify: `desktop/scripts/browser/home-page.tsx` & `desktop/scripts/browser/composer-alignment.tsx`
  - Support `?prompt=long` query param to render a realistic multi-paragraph prompt and expose textarea geometry (`height`, `scrollHeight`, `overflowY`, `heroTop`) for automated Chrome verification and `ui-screenshot` visual inspection.

---

### Task 1: Pure composer height calculation module (`composerHeight.ts`)

**Files:**
- Create: `desktop/src/lib/composerHeight.ts`
- Test: `desktop/src/lib/composerHeight.test.ts`

**Interfaces:**
- Consumes: Standard browser `CSSStyleDeclaration` / `HTMLTextAreaElement` types only.
- Produces:
  - `export type ComposerVariant = "chat" | "home";`
  - `export interface ComposerTextareaMetrics { heightPx: number | null; maxHeightPx: number; overflowY: "auto" | "hidden"; }`
  - `export function resolveComposerMaxHeight(variant: ComposerVariant, isMobile: boolean, viewportHeight: number): number`
  - `export function computeComposerTextareaMetrics(params: { scrollHeight: number; minHeight: number; variant: ComposerVariant; isMobile: boolean; viewportHeight: number }): ComposerTextareaMetrics`
  - `export function measureTextareaMinHeight(el: HTMLTextAreaElement, rows?: number): number`

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/composerHeight.test.ts`**

Create `desktop/src/lib/composerHeight.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import {
  computeComposerTextareaMetrics,
  resolveComposerMaxHeight,
} from "./composerHeight";

describe("resolveComposerMaxHeight", () => {
  it("caps desktop chat at min(36vh, 320px)", () => {
    expect(resolveComposerMaxHeight("chat", false, 800)).toBe(288);
    expect(resolveComposerMaxHeight("chat", false, 1200)).toBe(320);
  });

  it("caps desktop home at min(50vh, 460px)", () => {
    expect(resolveComposerMaxHeight("home", false, 800)).toBe(400);
    expect(resolveComposerMaxHeight("home", false, 1200)).toBe(460);
  });

  it("uses tighter caps on mobile for both chat and home", () => {
    expect(resolveComposerMaxHeight("chat", true, 700)).toBe(196);
    expect(resolveComposerMaxHeight("chat", true, 1000)).toBe(220);
    expect(resolveComposerMaxHeight("home", true, 700)).toBe(266);
    expect(resolveComposerMaxHeight("home", true, 1000)).toBe(300);
  });

  it("falls back to maxPx when viewportHeight is invalid or zero", () => {
    expect(resolveComposerMaxHeight("chat", false, 0)).toBe(320);
    expect(resolveComposerMaxHeight("home", false, Number.NaN)).toBe(460);
    expect(resolveComposerMaxHeight("chat", true, -100)).toBe(220);
    expect(resolveComposerMaxHeight("home", true, 0)).toBe(300);
  });
});

describe("computeComposerTextareaMetrics", () => {
  it("returns null height and hidden overflow when scrollHeight is 0 (no-layout env)", () => {
    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 0,
        minHeight: 74,
        variant: "chat",
        isMobile: false,
        viewportHeight: 900,
      }),
    ).toEqual({
      heightPx: null,
      maxHeightPx: 320,
      overflowY: "hidden",
    });
  });

  it("returns null height when content fits within the 3-row baseline", () => {
    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 72,
        minHeight: 74,
        variant: "chat",
        isMobile: false,
        viewportHeight: 900,
      }),
    ).toEqual({
      heightPx: null,
      maxHeightPx: 320,
      overflowY: "hidden",
    });
  });

  it("grows to measured scrollHeight with hidden overflow below the cap", () => {
    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 185.2,
        minHeight: 74,
        variant: "chat",
        isMobile: false,
        viewportHeight: 900,
      }),
    ).toEqual({
      heightPx: 186,
      maxHeightPx: 320,
      overflowY: "hidden",
    });
  });

  it("clamps to maxHeight and enables internal scrolling when content exceeds cap", () => {
    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 520,
        minHeight: 74,
        variant: "chat",
        isMobile: false,
        viewportHeight: 900,
      }),
    ).toEqual({
      heightPx: 320,
      maxHeightPx: 320,
      overflowY: "auto",
    });

    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 520,
        minHeight: 78,
        variant: "home",
        isMobile: false,
        viewportHeight: 1000,
      }),
    ).toEqual({
      heightPx: 460,
      maxHeightPx: 460,
      overflowY: "auto",
    });
  });

  it("never lets maxHeight drop below minHeight on ultra-short viewports", () => {
    expect(
      computeComposerTextareaMetrics({
        scrollHeight: 120,
        minHeight: 80,
        variant: "chat",
        isMobile: false,
        viewportHeight: 150,
      }),
    ).toEqual({
      heightPx: 80,
      maxHeightPx: 80,
      overflowY: "auto",
    });
  });
});
```

- [ ] **Step 2: Run the new test to verify it fails**

Run: `cd desktop && npm test -- composerHeight.test.ts`
Expected: FAIL because `./composerHeight` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/lib/composerHeight.ts`**

Create `desktop/src/lib/composerHeight.ts`:

```ts
export type ComposerVariant = "chat" | "home";

interface ComposerHeightSpec {
  viewportRatio: number;
  maxPx: number;
}

const DESKTOP_SPECS: Record<ComposerVariant, ComposerHeightSpec> = {
  chat: { viewportRatio: 0.36, maxPx: 320 },
  home: { viewportRatio: 0.5, maxPx: 460 },
};

const MOBILE_SPECS: Record<ComposerVariant, ComposerHeightSpec> = {
  chat: { viewportRatio: 0.28, maxPx: 220 },
  home: { viewportRatio: 0.38, maxPx: 300 },
};

export interface ComposerTextareaMetrics {
  /** Pixel height for `textarea.style.height`; `null` resets to native `rows` height. */
  heightPx: number | null;
  /** Effective max height in pixels for the current tier & viewport. */
  maxHeightPx: number;
  /** Internal vertical overflow mode. */
  overflowY: "auto" | "hidden";
}

export function resolveComposerMaxHeight(
  variant: ComposerVariant,
  isMobile: boolean,
  viewportHeight: number,
): number {
  const spec = (isMobile ? MOBILE_SPECS : DESKTOP_SPECS)[variant];
  if (!Number.isFinite(viewportHeight) || viewportHeight <= 0) {
    return spec.maxPx;
  }
  return Math.min(Math.floor(viewportHeight * spec.viewportRatio), spec.maxPx);
}

export function computeComposerTextareaMetrics(params: {
  scrollHeight: number;
  minHeight: number;
  variant: ComposerVariant;
  isMobile: boolean;
  viewportHeight: number;
}): ComposerTextareaMetrics {
  const { scrollHeight, minHeight, variant, isMobile, viewportHeight } = params;
  const effectiveMin = Math.max(0, Number.isFinite(minHeight) ? Math.ceil(minHeight) : 0);
  const rawMax = resolveComposerMaxHeight(variant, isMobile, viewportHeight);
  const effectiveMax = Math.max(effectiveMin, rawMax);

  if (!Number.isFinite(scrollHeight) || scrollHeight <= 0) {
    return { heightPx: null, maxHeightPx: effectiveMax, overflowY: "hidden" };
  }

  const measured = Math.ceil(scrollHeight);
  if (measured <= effectiveMin) {
    return { heightPx: null, maxHeightPx: effectiveMax, overflowY: "hidden" };
  }
  if (measured <= effectiveMax) {
    return { heightPx: measured, maxHeightPx: effectiveMax, overflowY: "hidden" };
  }
  return { heightPx: effectiveMax, maxHeightPx: effectiveMax, overflowY: "auto" };
}

/**
 * Compute the baseline pixel height for `rows` lines using computed typography & box metrics.
 * Returns 0 when computed styles are unavailable (e.g. headless jsdom without layout).
 */
export function measureTextareaMinHeight(el: HTMLTextAreaElement, rows = 3): number {
  if (typeof window === "undefined" || typeof window.getComputedStyle !== "function") {
    return 0;
  }
  const style = window.getComputedStyle(el);
  const fontSize = Number.parseFloat(style.fontSize);
  const parsedLineHeight = Number.parseFloat(style.lineHeight);
  const lineHeight = Number.isFinite(parsedLineHeight)
    ? parsedLineHeight
    : Number.isFinite(fontSize)
      ? fontSize * 1.4
      : 0;
  if (lineHeight <= 0) return 0;

  const num = (v: string) => {
    const parsed = Number.parseFloat(v);
    return Number.isFinite(parsed) ? parsed : 0;
  };
  const verticalChrome =
    num(style.paddingTop) +
    num(style.paddingBottom) +
    num(style.borderTopWidth) +
    num(style.borderBottomWidth);

  return Math.ceil(lineHeight * rows + verticalChrome);
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npm test -- composerHeight.test.ts`
Expected: PASS (all tests in `composerHeight.test.ts` green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/composerHeight.ts desktop/src/lib/composerHeight.test.ts
git commit -m "feat(desktop): add composer auto-grow height calculation helper"
```

---

### Task 2: Wire auto-grow and mirror synchronization into `MessageInput.tsx`

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx` (~lines 20-35 imports, ~lines 636-660 height & mirror sync effects)
- Test: `desktop/src/components/MessageInput.test.tsx`

**Interfaces:**
- Consumes: `computeComposerTextareaMetrics`, `measureTextareaMinHeight` from `../lib/composerHeight`.
- Produces: Controlled vertical auto-sizing on `<textarea>` inside `MessageInput` with synchronized `composer-mirror` height/scroll and `window` resize + width-only `ResizeObserver` reactions.

- [ ] **Step 1: Write failing unit tests in `desktop/src/components/MessageInput.test.tsx`**

Append a new `describe("MessageInput auto-grow", ...)` block at the bottom of `desktop/src/components/MessageInput.test.tsx` (reusing the file's existing `renderInput` / helper props):

```tsx
describe("MessageInput auto-grow", () => {
  const originalInnerHeight = window.innerHeight;

  afterEach(() => {
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: originalInnerHeight,
    });
    vi.restoreAllMocks();
  });

  function mockTextareaLayout(
    textarea: HTMLTextAreaElement,
    scrollHeight: number,
    clientHeight = scrollHeight,
  ) {
    Object.defineProperty(textarea, "scrollHeight", {
      configurable: true,
      get: () => scrollHeight,
    });
    Object.defineProperty(textarea, "clientHeight", {
      configurable: true,
      get: () => clientHeight,
    });
  }

  it("expands textarea height for long content and resets when cleared", () => {
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 900,
    });
    const baseProps = {
      turnActive: false,
      onSend: vi.fn().mockResolvedValue(true),
      onInterrupt: vi.fn(),
      mode: "default" as const,
      onModeChange: vi.fn(),
      onSlashCommand: vi.fn().mockResolvedValue(true),
      onDraftChange: vi.fn(),
      attachments: [],
      onPickAttachments: vi.fn(),
      onRemoveAttachment: vi.fn(),
      call: vi.fn().mockResolvedValue({}),
    };

    const { rerender } = render(<MessageInput {...baseProps} value="" variant="chat" />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(textarea.style.height).toBe("");
    expect(textarea.style.overflowY).toBe("hidden");

    mockTextareaLayout(textarea, 200);
    rerender(<MessageInput {...baseProps} value={"line\n".repeat(10)} variant="chat" />);
    expect(textarea.style.height).toBe("200px");
    expect(textarea.style.overflowY).toBe("hidden");

    mockTextareaLayout(textarea, 520);
    rerender(<MessageInput {...baseProps} value={"line\n".repeat(30)} variant="chat" />);
    expect(textarea.style.height).toBe("320px");
    expect(textarea.style.overflowY).toBe("auto");

    mockTextareaLayout(textarea, 0);
    rerender(<MessageInput {...baseProps} value="" variant="chat" />);
    expect(textarea.style.height).toBe("");
    expect(textarea.style.overflowY).toBe("hidden");
  });

  it("allows a taller cap in home variant and a tighter cap on mobile", () => {
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 1000,
    });
    const baseProps = {
      turnActive: false,
      onSend: vi.fn().mockResolvedValue(true),
      onInterrupt: vi.fn(),
      mode: "default" as const,
      onModeChange: vi.fn(),
      onSlashCommand: vi.fn().mockResolvedValue(true),
      onDraftChange: vi.fn(),
      attachments: [],
      onPickAttachments: vi.fn(),
      onRemoveAttachment: vi.fn(),
      call: vi.fn().mockResolvedValue({}),
    };

    const { rerender } = render(
      <MessageInput {...baseProps} value="x" variant="home" isMobile={false} />,
    );
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    mockTextareaLayout(textarea, 600);
    rerender(<MessageInput {...baseProps} value={"x\n".repeat(30)} variant="home" isMobile={false} />);
    expect(textarea.style.height).toBe("460px");
    expect(textarea.style.overflowY).toBe("auto");

    rerender(<MessageInput {...baseProps} value={"x\n".repeat(30)} variant="chat" isMobile={true} />);
    expect(textarea.style.height).toBe("220px");
    expect(textarea.style.overflowY).toBe("auto");
  });

  it("keeps composer-mirror height synced when textarea grows with inline links", () => {
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 900,
    });
    const baseProps = {
      turnActive: false,
      onSend: vi.fn().mockResolvedValue(true),
      onInterrupt: vi.fn(),
      mode: "default" as const,
      onModeChange: vi.fn(),
      onSlashCommand: vi.fn().mockResolvedValue(true),
      onDraftChange: vi.fn(),
      attachments: [],
      onPickAttachments: vi.fn(),
      onRemoveAttachment: vi.fn(),
      call: vi.fn().mockResolvedValue({}),
      draftLinks: [
        { id: "l1", start: 0, end: 5, label: "docs", url: "https://example.com" },
      ],
    };

    const { rerender } = render(<MessageInput {...baseProps} value="@docs" variant="chat" />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    mockTextareaLayout(textarea, 210, 210);
    rerender(
      <MessageInput {...baseProps} value={`@docs ${"more\n".repeat(12)}`} variant="chat" />,
    );
    const mirror = screen.getByTestId("composer-mirror");
    expect(textarea.style.height).toBe("210px");
    expect(mirror.style.height).toBe("210px");
  });
});
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npm test -- MessageInput.test.tsx -t "MessageInput auto-grow"`
Expected: FAIL (`textarea.style.height` remains `""` instead of `"200px"` / `"320px"` / `"460px"`).

- [ ] **Step 3: Implement `syncTextareaHeight` in `desktop/src/components/MessageInput.tsx`**

1. Import helpers near line 30 of `desktop/src/components/MessageInput.tsx`:

```ts
import {
  computeComposerTextareaMetrics,
  measureTextareaMinHeight,
} from "../lib/composerHeight";
```

2. Replace lines 636-658 (`syncMirrorBox`, its `useLayoutEffect`, and `ResizeObserver`) with:

```ts
  // Keep the mirror's box exactly over the textarea (not the toolbar below it):
  // as the textarea auto-grows and eventually switches to internal scroll, the
  // highlight layer must track its exact clientHeight and scroll offsets.
  const syncMirrorBox = () => {
    const mirror = mirrorRef.current;
    const el = inputRef.current;
    if (!mirror || !el) return;
    mirror.style.height = `${el.clientHeight}px`;
    mirror.scrollTop = el.scrollTop;
    mirror.scrollLeft = el.scrollLeft;
  };

  const lastWidthRef = useRef<number>(0);
  const syncTextareaHeight = () => {
    const el = inputRef.current;
    if (!el) return;
    const prevScrollTop = el.scrollTop;
    el.style.height = "auto";
    const minHeight = measureTextareaMinHeight(el, 3);
    const viewportHeight = typeof window !== "undefined" ? window.innerHeight : 0;
    const metrics = computeComposerTextareaMetrics({
      scrollHeight: el.scrollHeight,
      minHeight,
      variant,
      isMobile,
      viewportHeight,
    });
    el.style.height = metrics.heightPx === null ? "" : `${metrics.heightPx}px`;
    el.style.overflowY = metrics.overflowY;
    if (metrics.overflowY === "auto") {
      el.scrollTop = prevScrollTop;
    }
    syncMirrorBox();
  };

  const syncTextareaHeightRef = useRef(syncTextareaHeight);
  syncTextareaHeightRef.current = syncTextareaHeight;

  useLayoutEffect(() => {
    syncTextareaHeight();
  }, [value, links, variant, isMobile]);

  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    lastWidthRef.current = el.clientWidth;
    const handleWindowResize = () => syncTextareaHeightRef.current();
    window.addEventListener("resize", handleWindowResize);

    if (typeof ResizeObserver === "undefined") {
      return () => window.removeEventListener("resize", handleWindowResize);
    }
    const observer = new ResizeObserver(() => {
      const width = el.clientWidth;
      if (Math.abs(width - lastWidthRef.current) > 0.5) {
        lastWidthRef.current = width;
        syncTextareaHeightRef.current();
      } else {
        syncMirrorBox();
      }
    });
    observer.observe(el);
    return () => {
      window.removeEventListener("resize", handleWindowResize);
      observer.disconnect();
    };
  }, []);
```

- [ ] **Step 4: Run `MessageInput.test.tsx` to verify all new and existing tests pass**

Run: `cd desktop && npm test -- MessageInput.test.tsx`
Expected: PASS (all existing + new auto-grow tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "feat(desktop): auto-grow MessageInput textarea by content and view tier"
```

---

### Task 3: Prevent home-view clipping on short viewports while preserving composer DOM reuse

**Files:**
- Modify: `desktop/src/components/HomeHero.tsx` (~line 12)
- Modify: `desktop/src/components/MainLayout.tsx` (~lines 933-939 and ~line 1145)
- Test: `desktop/src/components/HomeHero.test.tsx`

**Interfaces:**
- Consumes: Existing `HomeHero` component and `MainLayout` `isHomeEmpty` branch.
- Produces: Safe vertical centering via `overflow-y-auto` + `mt-auto` (on `HomeHero`) + `mb-auto` (on home `key="composer"` wrapper) without adding or removing any DOM ancestor of `key="composer"`.

- [ ] **Step 1: Write failing unit test in `desktop/src/components/HomeHero.test.tsx`**

Add a test inside `desktop/src/components/HomeHero.test.tsx`:

```tsx
  it("uses mt-auto so home empty layout centers without clipping top overflow", () => {
    const { container } = render(<HomeHero />);
    const root = container.firstElementChild as HTMLElement;
    expect(root.className.split(/\s+/)).toContain("mt-auto");
  });
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npm test -- HomeHero.test.tsx`
Expected: FAIL (`mt-auto` not present on `HomeHero` root yet).

- [ ] **Step 3: Update `HomeHero.tsx` and `MainLayout.tsx`**

1. In `desktop/src/components/HomeHero.tsx` (~line 12), change the root `<div className="mb-7 text-center select-none">` to:

```tsx
    <div className="mt-auto mb-7 shrink-0 text-center select-none">
```

2. In `desktop/src/components/MainLayout.tsx` (~lines 933-939), replace:

```tsx
                className={
                  isHomeEmpty
                    ? "relative flex min-h-0 flex-1 flex-col items-center justify-center px-6 pb-12"
                    : "relative flex min-h-0 min-w-0 flex-1 flex-col"
                }
```

with:

```tsx
                className={
                  isHomeEmpty
                    ? "relative flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-6 pt-6 pb-12"
                    : "relative flex min-h-0 min-w-0 flex-1 flex-col"
                }
```

3. In `desktop/src/components/MainLayout.tsx` (~line 1145), replace:

```tsx
                <div key="composer" className={isHomeEmpty ? "w-full max-w-3xl" : "w-full px-4"}>
```

with:

```tsx
                <div
                  key="composer"
                  className={isHomeEmpty ? "mb-auto w-full max-w-3xl shrink-0" : "w-full px-4"}
                >
```

- [ ] **Step 4: Run `HomeHero.test.tsx` and `App.test.tsx` to verify zero regressions**

Run: `cd desktop && npm test -- HomeHero.test.tsx App.test.tsx`
Expected: PASS (all existing `App.test.tsx` composer alignment & variant assertions stay green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/HomeHero.tsx desktop/src/components/HomeHero.test.tsx desktop/src/components/MainLayout.tsx
git commit -m "fix(desktop): prevent home hero clipping when composer expands on short viewports"
```

---

### Task 4: Browser geometry verification & visual screenshot check

**Files:**
- Modify: `desktop/scripts/browser/home-page.tsx`
- Modify: `desktop/scripts/browser/composer-alignment.tsx`

**Interfaces:**
- Consumes: Real `MessageInput` and `HomeHero` components rendered in browser fixtures.
- Produces: Optional `?prompt=long` query parameter in both fixtures and probe metrics (`textareaHeight`, `textareaScrollHeight`, `textareaOverflowY`, `heroTop`) for headless Chrome geometry checks and `ui-screenshot` visual verification.

- [ ] **Step 1: Add `?prompt=long` support to `home-page.tsx` and `composer-alignment.tsx`**

In both `desktop/scripts/browser/home-page.tsx` and `desktop/scripts/browser/composer-alignment.tsx`:
- Read `const promptParam = new URLSearchParams(window.location.search).get("prompt");`
- Define a realistic multi-paragraph sample prompt (15-20 lines when wrapped at `max-w-3xl`) used as initial `draft` state when `promptParam === "long"`.
- On `home-page.tsx` (in `window.homePageProbe` or via `document.querySelector("textarea")`), expose current textarea `height`, `scrollHeight`, `overflowY`, and `heroTop` (`document.querySelector("h1")?.getBoundingClientRect().top`).

- [ ] **Step 2: Run full Vitest suite and production build**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: All Vitest suites PASS and `vite build` succeeds with zero TypeScript errors.

- [ ] **Step 3: Capture screenshots and verify real Chrome geometry**

Use the project `ui-screenshot` skill (`cd desktop && npm run shot -- ...`) to capture and visually inspect:
1. `home-page` empty state (dark & light) — compact 3-row composer unchanged.
2. `home-page` with `?prompt=long` (dark & light, viewport `1280x820`) — textarea expands up to `min(50vh, 460px)` cleanly without clipping `HomeHero`.
3. `composer-alignment` with `?prompt=long` (dark & light, viewport `1280x820`) — chat textarea expands up to `min(36vh, 320px)`, enables internal scroll when overflowing, and leaves the transcript above scrollable.
4. `home-page` with `?prompt=long` at a short viewport (`1280x520`) — verify `heroTop >= 0` (no top clipping).

- [ ] **Step 4: Commit fixture updates and update project-management docs**

Update `docs/project-management/` (desktop module progress & `docs/project-management/README.md` if applicable) and commit:

```bash
git add desktop/scripts/browser/home-page.tsx desktop/scripts/browser/composer-alignment.tsx
git commit -m "test(desktop): add long-prompt browser fixture support for composer auto-grow"
```
