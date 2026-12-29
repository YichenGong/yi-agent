# Collapsible Turn Process Inline UI Redesign

Date: 2026-12-30
Status: Approved

## 1. Background & Problem

The experimental `collapsible_turn_process` feature renders each turn's intermediate process inside `TurnProcessFold` (`desktop/src/components/TurnProcessFold.tsx`). Currently, both its top toggle button and bottom collapse button use a boxed card style (`rounded-md border border-line bg-raised/40 px-2.5 py-1 text-xs`), a full-width layout (`flex w-full`), and Unicode solid triangles (`▸` / `▾` / `▴`) placed on the left.

In the chat transcript, this boxed miniature bar looks visually heavy and disconnected from the assistant's prose (`text-base`). The desired visual language is a quiet, frameless inline line of body-sized muted text with a subtle right-side chevron (`>` when collapsed, `v` when expanded) that darkens/brightens to the primary foreground color on hover.

## 2. Goals & Non-Goals

### Goals
- Replace the boxed card styling on `TurnProcessFold`'s top toggle and bottom collapse buttons with a frameless, body-sized inline text style.
- Match assistant prose font size (`text-base`, which scales with `--font-scale`).
- Use muted gray (`text-fg-muted`) at rest and primary foreground (`text-fg`, near-black in light mode and near-white in dark mode) on hover.
- Place a thin line SVG chevron on the right side of the text (`>` collapsed, `v` expanded on top toggle; `^` on bottom collapse toggle).
- Restrict the clickable/hoverable area to the text and chevron (`inline-flex`) rather than stretching across the empty right margin of the transcript column.
- Provide a dedicated browser screenshot fixture to visually verify collapsed, expanded, and active states in both light and dark themes.

### Non-Goals
- Do **not** change existing i18n copy (`chat.turnProcess.*`) or remove the `toolCallCount` meta label (`N 次工具调用` / `N tool calls`).
- Do **not** change turn grouping logic (`turnProcessGroup.ts`), expand/collapse state management (`ChatView.tsx`), or `collapsible_turn_process` feature flag behavior.
- Do **not** remove the expanded body's left guide line (`border-l border-line pl-2.5`) or the bottom collapse button (`data-turn-process-bottom-toggle`).
- Do **not** alter `ReasoningBlock` or other fold components outside `TurnProcessFold`.

## 3. Visual & Interaction Design

### 3.1 Top Toggle Button (`[data-turn-process-top-toggle]`)
- **Container & sizing**:
  - `group inline-flex max-w-full cursor-pointer items-center gap-1.5 border-0 bg-transparent px-0 py-0.5 text-left text-base leading-normal text-fg-muted transition-colors hover:text-fg focus-visible:rounded-sm focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-fg-muted/40`
  - No border, no background fill, no rounded box, no horizontal padding. Left edge aligns flush with assistant prose inside `max-w-3xl`.
  - `inline-flex max-w-full` ensures hover activates only over the text + chevron, while long titles still truncate cleanly inside narrow viewports.
- **Child order (left to right)**:
  1. Active pulsing indicator (`[data-turn-process-spinner]`, only when `isActive === true`): unchanged `size-2 shrink-0 rounded-full bg-trace-warning` with `motion-safe:animate-pulse` when `!prefersReducedMotion()`.
  2. Title text (`<span className="min-w-0 truncate">{title}</span>`): inherits `text-base` and button text color (`text-fg-muted` -> `hover:text-fg`).
  3. Tool-call meta label (`[data-turn-process-steps]`, rendered under the existing `!titleIsStepsOnly && toolCallCount > 0` condition): `shrink-0 text-base text-fg-faint transition-colors group-hover:text-fg`.
  4. Right-side SVG chevron (`data-turn-process-chevron="top"`, `aria-hidden="true"`): thin-stroke `16x16` chevron pointing right (`>`), rotated `90deg` (`rotate-90`) when `expanded === true` to point down (`v`), with `motion-safe:transition-transform` (omitted when `prefersReducedMotion()` is true).

### 3.2 Expanded Body (`[data-turn-process-body]`)
- Keeps the existing subtle left guide line and indentation: `mt-1 ml-2 border-l border-line pl-2.5`.
- Renders `{children}` followed by the bottom collapse row (`mt-1.5 flex items-center`).

### 3.3 Bottom Collapse Button (`[data-turn-process-bottom-toggle]`)
- **Container & sizing**:
  - `inline-flex cursor-pointer items-center gap-1.5 border-0 bg-transparent px-0 py-0.5 text-left text-base leading-normal text-fg-muted transition-colors hover:text-fg focus-visible:rounded-sm focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-fg-muted/40`
- **Child order (left to right)**:
  1. Collapse label (`<span>{t("chat.turnProcess.collapseBottom")}</span>`).
  2. Right-side SVG chevron pointing up (`^`, `data-turn-process-chevron="bottom"`, `aria-hidden="true"`).

### 3.4 Inline SVG Chevron Specification
A small internal helper component in `TurnProcessFold.tsx` (no external icon library needed):
- `viewBox="0 0 16 16"`, `fill="none"`, `stroke="currentColor"`, `strokeWidth="1.5"`, `strokeLinecap="round"`, `strokeLinejoin="round"`, `aria-hidden="true"`.
- Class: `size-4 shrink-0`.
- Paths:
  - Right chevron (`>`): `d="M6 3.5L10.5 8L6 12.5"` (rotates `rotate-90` when expanded to render `v`).
  - Up chevron (`^`): `d="M3.5 10L8 5.5L12.5 10"`.

### 3.5 Theme & Font-Scale Behavior
- **Light theme** (`[data-theme="light"]` in `desktop/src/index.css`):
  - Rest: `--fg-muted` (`#525760`), meta `--fg-faint` (`#5d636c`).
  - Hover: `--fg` (`#121417`, near-black, matching `.prose` body text).
- **Dark theme** (`:root` in `desktop/src/index.css`):
  - Rest: `--fg-muted` (`#b2b9c5`), meta `--fg-faint` (`#8f99a8`).
  - Hover: `--fg` (`#f3f5f8`, primary foreground).
- **Font scale**: Because `text-base` resolves to `--text-base: calc(1rem * var(--font-scale))` (`small` 15px / `standard` 16px / `large` 18px), the toggle text stays identical in size to `.prose` assistant text across all font-scale settings.

## 4. Invariants & Accessibility Contracts

All existing DOM and accessibility contracts in `TurnProcessFold` must remain intact:
1. Outer wrapper keeps `data-turn-process-fold={groupKey}` and `data-collapsed={expanded ? "false" : "true"}`.
2. Neither the wrapper nor any button or body element ever emits `data-item-id`, `data-item-index`, or `data-transcript-region`.
3. Top button keeps `data-turn-process-top-toggle=""`, `aria-expanded={expanded}`, `onClick={() => onToggle("top")}`, and no `aria-label` attribute (so the accessible name always includes the visible title).
4. Bottom button renders only when `expanded === true`, keeps `data-turn-process-bottom-toggle=""`, `aria-expanded={true}`, and `onClick={() => onToggle("bottom")}`.
5. When `expanded === false`, `children` are not mounted.
6. Live timer behavior (`useLiveElapsed`) and interval cleanup on settle/unmount remain unchanged.

## 5. Verification Plan

1. **Unit tests (`desktop/src/components/TurnProcessFold.test.tsx`)**:
   - All existing assertions continue to pass unchanged.
   - Add assertions verifying:
     - Top and bottom buttons are frameless (`inline-flex`, `text-base`, `text-fg-muted`, `hover:text-fg`, and contain no `border-line` / `bg-raised` / `rounded-md` / `text-xs` classes).
     - Top button renders an `aria-hidden` SVG chevron after the title (and after `[data-turn-process-steps]` when present), toggling `rotate-90` based on `expanded`.
     - Bottom button renders an `aria-hidden` SVG chevron after the collapse label.
2. **Typecheck & unit suite**:
   - `cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx src/components/ChatView.test.tsx`
   - `cd desktop && npm run typecheck` (or `npx tsc --noEmit`)
3. **Visual verification via `ui-screenshot`**:
   - Add a dedicated fixture `desktop/scripts/browser/turn-process-fold.html` + `turn-process-fold.tsx` and register `"turn-process-fold"` in `desktop/scripts/browser/shot.mjs`.
   - Fixture renders a realistic transcript column (`max-w-3xl`) showing: (a) a collapsed completed turn above assistant prose, (b) an expanded completed turn with intermediate prose/steps and bottom collapse button, and (c) an active turn with spinner + live timer.
   - Capture screenshots via `cd desktop && npm run shot -- --page turn-process-fold --theme light` and `--theme dark` at `1000x800`, and inspect visually with `view_image` to confirm font-size parity with body text, frameless appearance, left alignment, and chevron proportions.
