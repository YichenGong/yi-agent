# Desktop Inference Speed & Session UI Refresh Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Refresh the desktop Inference Speed panel, main-session `ToolCallCard`, `StatusBar` working directory abbreviation, composer card elevation + dropdown menus, and matching teal/indigo/amber/soft-coral color tokens per the approved spec.

**Architecture:** Introduce theme-aware semantic color & shadow CSS variables in `desktop/src/index.css` first (verified by `themeContrast.test.ts` and `themeTokens.test.ts`), then deliver a pure path-abbreviation helper (`shortenPath.ts`) wired into `StatusBar` and `ToolCallCard`, refactor `ToolCallCard`, upgrade `InferencePanel` (with rolling thousands grouping, Y-axis + area-gradient SVG waveform, 3-color proportion bar, and line-numbered highlighted waterfall without copy button), and finally refresh `ModeChip`, `ModelPicker`, and `MessageInput` elevation/toolbar styling. Every task ends with green unit tests, and the final task runs `npm run build`, `npm run test:browser:composer-alignment`, and `ui-screenshot` visual verification in light and dark themes.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`@theme inline`), Vitest + Testing Library (`jsdom` + `node`), `highlight.js` (already installed in `desktop/package.json`), Playwright / headless Chrome (`npm run shot` and `npm run test:browser:composer-alignment`).

## Global Constraints

- **Worktree only**: Never modify or commit on `main`. Execute all code tasks inside a dedicated feature worktree (e.g. `git worktree add .worktrees/feat-desktop-ui-refresh -b feat/desktop-ui-refresh`).
- **Do NOT add a Light / Dark theme toggle** to the top bar or detail panel.
- **Do NOT add a copy button** to the Code / Token waterfall header.
- **Do NOT fabricate controls without backend state**: No `BOX` badge next to the model name; no `Hybrid` routing dropdown in the composer toolbar.
- **No literal `neutral-*` Tailwind classes** anywhere in `desktop/src/` (`desktop/src/lib/themeTokens.test.ts` enforces this).
- **WCAG AA contrast**: All new foreground/background token pairs must pass `desktop/src/themeContrast.test.ts` (>= 4.5:1 text, >= 3:1 focus ring).
- **No `--` placeholders** in `InferencePanel`.
- **Commit style**: Conventional commits (`feat:`, `style:`, `refactor:`), no `Co-Authored-By` trailer.

---

### Task 1: Semantic Color & Elevation Tokens in `index.css` + Contrast Gate

**Files:**
- Modify: `desktop/src/index.css:12-144`
- Modify: `desktop/src/themeContrast.test.ts:57-115`

**Interfaces:**
- Produces CSS custom properties (both `:root` dark and `[data-theme="light"]`):
  - `--inference-accent`, `--inference-prefill`, `--inference-tool`, `--inference-wave-top`, `--inference-active-row`
  - `--yolo-bg`, `--yolo-border`, `--yolo-fg`
  - `--stop-bg`, `--stop-border`, `--stop-fg`
  - `--composer-shadow`, `--composer-shadow-home`, `--composer-shadow-focus`, `--popover-shadow`
- Produces Tailwind utility tokens via `@theme inline`:
  - `text-inference-accent`, `bg-inference-accent`, `fill-inference-accent`, `border-l-inference-accent`
  - `bg-inference-prefill`, `bg-inference-tool`, `bg-inference-active-row`
  - `bg-yolo-bg`, `border-yolo-border`, `text-yolo-fg`
  - `bg-stop-bg`, `border-stop-border`, `text-stop-fg`
- Produces CSS helper class `.composer-card-surface` in `desktop/src/index.css` supporting default, `[data-composer-variant="home"]`, and `:focus-within` shadow transitions.

- [ ] **Step 1: Add failing contrast assertions to `desktop/src/themeContrast.test.ts`**

Append a new `describe` block after the `semantic text contrast` suite in `desktop/src/themeContrast.test.ts` to assert that `--inference-accent` meets 4.5:1 on `--surface` and `--panel` in both themes, and that light-theme pill pairs (`--yolo-fg` on `--yolo-bg`, `--stop-fg` on `--stop-bg`) meet 4.5:1:

```ts
describe("inference & composer pill semantic contrast", () => {
  for (const theme of themes) {
    it(`${theme.name}: --inference-accent reaches ${FLOOR}:1 on --surface and --panel`, () => {
      const accent = theme.tokens["--inference-accent"];
      expect(accent, `${theme.name} missing --inference-accent`).toMatch(/^#[0-9a-f]{6}$/);
      for (const bg of ["--surface", "--panel"]) {
        expect(
          contrast(accent, theme.tokens[bg]),
          `${theme.name} --inference-accent=${accent} on ${bg}=${theme.tokens[bg]}`,
        ).toBeGreaterThanOrEqual(FLOOR);
      }
    });

    it(`${theme.name}: defines --inference-prefill and --inference-tool hex tokens`, () => {
      expect(theme.tokens["--inference-prefill"]).toMatch(/^#[0-9a-f]{6}$/);
      expect(theme.tokens["--inference-tool"]).toMatch(/^#[0-9a-f]{6}$/);
    });
  }

  it("light: YOLO and Stop pill foreground/background reach 4.5:1", () => {
    expect(contrast(light["--yolo-fg"], light["--yolo-bg"])).toBeGreaterThanOrEqual(FLOOR);
    expect(contrast(light["--stop-fg"], light["--stop-bg"])).toBeGreaterThanOrEqual(FLOOR);
  });
});
```

- [ ] **Step 2: Run contrast test to verify it fails**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts`
Expected: FAIL because `--inference-accent`, `--inference-prefill`, `--inference-tool`, `--yolo-*`, `--stop-*` are not defined yet.

- [ ] **Step 3: Add tokens and `.composer-card-surface` to `desktop/src/index.css`**

In `:root { ... }` (right after `--trace-info`), add:

```css
  /* 推理遥测与主会话状态主色（参考图青绿/靛蓝/琥珀体系） */
  --inference-accent: #2dd4bf;
  --inference-prefill: #818cf8;
  --inference-tool: #fbbf24;
  --inference-wave-top: rgb(45 212 191 / 0.22);
  --inference-active-row: rgb(45 212 191 / 0.14);
  /* 输入区柔和胶囊（YOLO 警示 / Stop 停止） */
  --yolo-bg: rgb(245 158 11 / 0.16);
  --yolo-border: rgb(245 158 11 / 0.38);
  --yolo-fg: #fcd34d;
  --stop-bg: rgb(239 68 68 / 0.18);
  --stop-border: rgb(239 68 68 / 0.38);
  --stop-fg: #fca5a5;
  /* 输入卡片与下拉浮层语义阴影 */
  --composer-shadow: 0 4px 14px -2px rgb(0 0 0 / 0.35), 0 1px 3px rgb(0 0 0 / 0.25);
  --composer-shadow-home: 0 6px 20px -4px rgb(0 0 0 / 0.42), 0 2px 6px rgb(0 0 0 / 0.28);
  --composer-shadow-focus: 0 6px 22px -2px rgb(0 0 0 / 0.48), 0 1px 4px rgb(0 0 0 / 0.32);
  --popover-shadow: 0 12px 32px -6px rgb(0 0 0 / 0.55), 0 2px 10px -2px rgb(0 0 0 / 0.35);
```

In `[data-theme="light"] { ... }` (right after `--trace-info`), add:

```css
  --inference-accent: #0f766e;
  --inference-prefill: #4f46e5;
  --inference-tool: #d97706;
  --inference-wave-top: rgb(15 118 110 / 0.18);
  --inference-active-row: rgb(15 118 110 / 0.10);
  --yolo-bg: #fef3c7;
  --yolo-border: #f5d08a;
  --yolo-fg: #92400e;
  --stop-bg: #fee2e2;
  --stop-border: #fecaca;
  --stop-fg: #b91c1c;
  --composer-shadow: 0 2px 10px -2px rgb(15 23 42 / 0.06), 0 1px 3px rgb(15 23 42 / 0.04);
  --composer-shadow-home: 0 4px 16px -3px rgb(15 23 42 / 0.08), 0 1px 4px rgb(15 23 42 / 0.04);
  --composer-shadow-focus: 0 4px 18px -2px rgb(15 23 42 / 0.10), 0 1px 4px rgb(15 23 42 / 0.05);
  --popover-shadow: 0 10px 28px -6px rgb(15 23 42 / 0.12), 0 2px 8px -2px rgb(15 23 42 / 0.06);
```

In `@theme inline { ... }`, add:

```css
  --color-inference-accent: var(--inference-accent);
  --color-inference-prefill: var(--inference-prefill);
  --color-inference-tool: var(--inference-tool);
  --color-inference-active-row: var(--inference-active-row);
  --color-yolo-bg: var(--yolo-bg);
  --color-yolo-border: var(--yolo-border);
  --color-yolo-fg: var(--yolo-fg);
  --color-stop-bg: var(--stop-bg);
  --color-stop-border: var(--stop-border);
  --color-stop-fg: var(--stop-fg);
```

And add the composer surface shadow utility rule in `desktop/src/index.css`:

```css
.composer-card-surface {
  box-shadow: var(--composer-shadow);
  transition: box-shadow 150ms ease, border-color 150ms ease;
}

[data-composer-variant="home"] .composer-card-surface {
  box-shadow: var(--composer-shadow-home);
}

.composer-card-surface:focus-within {
  box-shadow: var(--composer-shadow-focus);
}
```

- [ ] **Step 4: Run contrast and token tests to verify they pass**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts src/lib/themeTokens.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/index.css desktop/src/themeContrast.test.ts
git commit -m "style(desktop): add semantic inference, pill, and elevation tokens"
```

---

### Task 2: Pure Path Abbreviation Utility (`shortenPath.ts`) + `StatusBar` Integration

**Files:**
- Create: `desktop/src/lib/shortenPath.ts`
- Create: `desktop/src/lib/shortenPath.test.ts`
- Modify: `desktop/src/components/StatusBar.tsx:1-10,235-238`
- Modify: `desktop/src/components/StatusBar.test.tsx`

**Interfaces:**
- Produces: `export function shortenPath(rawPath: string, options?: { maxLength?: number }): string` in `desktop/src/lib/shortenPath.ts`.

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/shortenPath.test.ts`**

```ts
import { describe, expect, it } from "vitest";
import { shortenPath } from "./shortenPath";

describe("shortenPath", () => {
  it("normalizes macOS and Linux home directories to ~", () => {
    expect(shortenPath("/Users/alice")).toBe("~");
    expect(shortenPath("/home/alice")).toBe("~");
    expect(shortenPath("/Users/alice/proj")).toBe("~/proj");
  });

  it("abbreviates long home paths keeping first and last segments", () => {
    expect(
      shortenPath("/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/scratch-proj"),
    ).toBe("~/Documents/…/scratch-proj");
  });

  it("abbreviates long non-home absolute paths keeping first and last segments", () => {
    expect(shortenPath("/var/lib/docker/volumes/production/app-data")).toBe("/var/…/app-data");
  });

  it("keeps short absolute and relative paths untouched", () => {
    expect(shortenPath("/w")).toBe("/w");
    expect(shortenPath("src/App.tsx")).toBe("src/App.tsx");
    expect(shortenPath("~/Documents/app")).toBe("~/Documents/app");
  });

  it("normalizes Windows home paths", () => {
    expect(shortenPath("C:\\Users\\alice\\Documents\\work\\deep\\proj")).toBe(
      "~/Documents/…/proj",
    );
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/shortenPath.test.ts`
Expected: FAIL (module not found).

- [ ] **Step 3: Implement `desktop/src/lib/shortenPath.ts`**

```ts
const DEFAULT_MAX_LENGTH = 36;

/**
 * 将长文件路径缩写为适合状态栏与单行工具卡片展示的紧凑形式：
 * 1. 将 `/Users/<user>`、`/home/<user>`、`C:\Users\<user>` 归一化为 `~`；
 * 2. 短路径或段数 <= 3 的路径原样保留（如 `/w`、`src/App.tsx`）；
 * 3. 超过 `maxLength` 且段数 >= 4 的路径做中段省略，保留首段与末级名称
 *    （如 `~/Documents/…/scratch-proj`）。
 */
export function shortenPath(rawPath: string, options?: { maxLength?: number }): string {
  const maxLength = options?.maxLength ?? DEFAULT_MAX_LENGTH;
  const trimmed = rawPath.trim();
  if (trimmed.length === 0) return rawPath;

  const isWinBackslash = /^[A-Za-z]:\\/.test(trimmed);
  const slashNormalized = isWinBackslash ? trimmed.replace(/\\/g, "/") : trimmed;
  const withoutTrailing =
    slashNormalized.length > 1 ? slashNormalized.replace(/\/+$/, "") : slashNormalized;

  let normalized = withoutTrailing;
  const unixHome = /^\/(?:Users|home)\/[^/]+(\/.*)?$/.exec(withoutTrailing);
  const winHome = /^[A-Za-z]:\/Users\/[^/]+(\/.*)?$/i.exec(withoutTrailing);
  if (unixHome) {
    normalized = unixHome[1] ? `~${unixHome[1]}` : "~";
  } else if (winHome) {
    normalized = winHome[1] ? `~${winHome[1]}` : "~";
  }

  if (normalized.length <= maxLength) return normalized;

  if (normalized.startsWith("~/")) {
    const parts = normalized.slice(2).split("/").filter(Boolean);
    if (parts.length <= 2) return normalized;
    return `~/${parts[0]}/…/${parts[parts.length - 1]}`;
  }

  if (normalized.startsWith("/")) {
    const parts = normalized.slice(1).split("/").filter(Boolean);
    if (parts.length <= 2) return normalized;
    return `/${parts[0]}/…/${parts[parts.length - 1]}`;
  }

  const parts = normalized.split("/").filter(Boolean);
  if (parts.length <= 2) return normalized;
  return `${parts[0]}/…/${parts[parts.length - 1]}`;
}
```

- [ ] **Step 4: Wire `shortenPath` into `StatusBar.tsx` and add `StatusBar.test.tsx` coverage**

In `desktop/src/components/StatusBar.tsx`:
- Import `shortenPath` from `../lib/shortenPath`.
- Replace line 236:
```tsx
{cwd && (
  <span className="truncate font-mono" title={cwd}>
    {shortenPath(cwd)}
  </span>
)}
```

In `desktop/src/components/StatusBar.test.tsx`, add a test verifying that a long macOS home path renders as `~/Documents/…/scratch-proj` while `title` holds the full path, and short `/w` stays `/w`:

```ts
it("abbreviates long cwd paths while keeping the full path in title", () => {
  const full = "/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/scratch-proj";
  render(<StatusBar {...baseProps} cwd={full} />);
  const el = screen.getByText("~/Documents/…/scratch-proj");
  expect(el.getAttribute("title")).toBe(full);
});
```

- [ ] **Step 5: Run tests to verify pass**

Run: `cd desktop && npx vitest run src/lib/shortenPath.test.ts src/components/StatusBar.test.tsx`
Expected: PASS

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/shortenPath.ts desktop/src/lib/shortenPath.test.ts desktop/src/components/StatusBar.tsx desktop/src/components/StatusBar.test.tsx
git commit -m "feat(desktop): abbreviate long session cwd paths in StatusBar"
```

---

### Task 3: `ToolCallCard` Flat Single-Line Header, Icons, Borderless Status & Path Abbreviation

**Files:**
- Modify: `desktop/src/lib/i18n/messages/en/cards.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/cards.ts`
- Modify: `desktop/src/lib/toolSummary.ts:12-78`
- Modify: `desktop/src/components/ToolCallCard.tsx`
- Modify: `desktop/src/components/ToolCallCard.test.tsx`

**Interfaces:**
- Consumes: `shortenPath` from `../lib/shortenPath` (Task 2) and `--inference-accent` / `text-inference-accent` (Task 1).
- Produces: `toolCallSummaryDisplay(name: string, input: unknown): { display: string; full: string } | null` in `desktop/src/lib/toolSummary.ts` (keeps `toolCallSummary` exported unchanged for existing callers).

- [ ] **Step 1: Add i18n keys for tool statuses**

In `desktop/src/lib/i18n/messages/en/cards.ts`, add:
```ts
  "tool.status.running": "Running",
  "tool.status.completed": "Completed",
  "tool.status.failed": "Failed",
```

In `desktop/src/lib/i18n/messages/zh/cards.ts`, add:
```ts
  "tool.status.running": "执行中",
  "tool.status.completed": "已完成",
  "tool.status.failed": "失败",
```

- [ ] **Step 2: Write failing tests in `desktop/src/components/ToolCallCard.test.tsx`**

Add tests for:
1. Borderless status indicator with `data-status="completed"` / `"running"` / `"failed"` (no `rounded-full` pill class on the status element).
2. Tool type icon SVG rendered (`aria-hidden="true"`).
3. Long path argument in `read` / `write` / `edit` abbreviated via `shortenPath` in visible text while `title` keeps the full path.

```ts
  it("renders borderless status with data-status attribute", () => {
    const { container } = render(
      <ToolCallCard item={bash({ command: "echo hi" }, { status: "completed" })} />,
    );
    const status = container.querySelector('[data-status="completed"]');
    expect(status).not.toBeNull();
    expect(status!.className).not.toContain("rounded-full");
    expect(status!.className).not.toContain("border");
  });

  it("abbreviates long file paths in summary while preserving full path in title", () => {
    const full = "/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/scratch-proj/qa.mjs";
    render(<ToolCallCard item={bash({ path: full }, { name: "read" })} />);
    const el = screen.getByText("~/Documents/…/qa.mjs");
    expect(el.getAttribute("title")).toBe(full);
  });
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ToolCallCard.test.tsx`
Expected: FAIL (`data-status` not found, long path not abbreviated).

- [ ] **Step 4: Implement `toolCallSummaryDisplay` and refactor `ToolCallCard.tsx`**

In `desktop/src/lib/toolSummary.ts`:
- Import `shortenPath` from `./shortenPath`.
- Add `export function toolCallSummaryDisplay(name: string, input: unknown): { display: string; full: string } | null`:
  - For `PATH_TOOLS.has(name)`, `full = pick(input, "path")`, `display = full ? truncate(shortenPath(full)) : null` (preserving full unshortened path in `full` for `title`).
  - For all other tools, delegate to `toolCallSummary(name, input)` and return `{ display: s, full: s }`.

In `desktop/src/components/ToolCallCard.tsx`:
- Add pure module-level `ToolKindIcon({ name }: { name: string })` rendering a crisp 14×14 inline SVG (`aria-hidden="true"`, `className="size-3.5 shrink-0 text-fg-subtle"`):
  - Terminal (`bash`, `process_*`): `>_` glyph
  - File write/edit (`write`, `edit`): document-pencil glyph
  - File read/search (`read`, `grep`, `glob`): document/search glyph
  - Image (`view_image`): image frame glyph
  - Default: wrench/box glyph
- Add pure module-level `StatusIndicator({ status }: { status: ToolStatus })`:
  - Renders `<span data-status={status} className="ml-auto inline-flex shrink-0 items-center gap-1 text-xs font-medium ...">`
  - `completed`: checkmark SVG + `t("tool.status.completed")` in `text-inference-accent`
  - `running`: spinner circle SVG (`animate-spin`) + `t("tool.status.running")` in `text-trace-warning`
  - `failed`: cross/alert SVG + `t("tool.status.failed")` in `text-trace-danger`
- Update container & header button classes:
  - Container: `my-1.5 rounded-lg border border-line/80 bg-panel/45 transition-colors hover:border-line-strong/80`
  - Button: `flex w-full items-center gap-2 px-2.5 py-1.5 text-left text-xs hover:bg-raised/40`
  - Chevron SVG (`size-3 shrink-0 text-fg-faint transition-transform ${open ? "rotate-90" : ""}`)
  - Summary span: `className="min-w-0 flex-1 truncate font-mono text-fg-muted"` with `title={summary.full}` and text `{summary.display}`
- Keep `aria-expanded={open}`, `aria-controls={regionId}`, single `<button>` in collapsed state, and all expanded-pane logic intact.

- [ ] **Step 5: Run tests to verify pass**

Run: `cd desktop && npx vitest run src/components/ToolCallCard.test.tsx src/lib/i18n/i18n.test.ts`
Expected: PASS

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/i18n/messages/en/cards.ts desktop/src/lib/i18n/messages/zh/cards.ts desktop/src/lib/toolSummary.ts desktop/src/components/ToolCallCard.tsx desktop/src/components/ToolCallCard.test.tsx
git commit -m "feat(desktop): refresh ToolCallCard to compact single-line flat design"
```

---

### Task 4: `InferencePanel` Refresh (Rolling Thousands, Y-Axis Gradient Wave, 3-Color Bar, Line-Numbered Highlighted Waterfall without Copy Button)

**Files:**
- Modify: `desktop/src/components/RollingNumber.tsx:38-176`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/components/InferencePanel.tsx`
- Modify: `desktop/src/components/InferencePanel.test.tsx`

**Interfaces:**
- Consumes: `--inference-accent`, `--inference-prefill`, `--inference-tool`, `--inference-wave-top`, `--inference-active-row` (Task 1), `highlight.js/lib/core` + common languages (already in `desktop/package.json`).
- Produces: optional `groupThousands?: boolean` prop on `RollingNumber` (default `false` so `StatusBar` compact numbers are unaffected).

- [ ] **Step 1: Add `inference.live` i18n key**

In `desktop/src/lib/i18n/messages/en/shell.ts`: `"inference.live": "Live",`
In `desktop/src/lib/i18n/messages/zh/shell.ts`: `"inference.live": "实时",`

- [ ] **Step 2: Add failing tests in `desktop/src/components/InferencePanel.test.tsx`**

Add tests asserting:
1. No copy button exists in the waterfall header (`screen.queryByRole("button", { name: /copy|复制/i })` is `null`), and no Light/Dark toggle exists (`screen.queryByRole("button", { name: /light|dark/i })` is `null`).
2. Active phase (`phase: "decode"`) renders `data-testid="inference-live"` indicator and highlights the last waterfall row (`data-active-line="true"`), while `phase: "idle"` hides `inference-live` and has no active line highlight.
3. Waterfall renders line numbers (`data-testid="waterfall-lineno"`) matching each line.
4. `ThroughputWave` SVG contains a `<linearGradient>` area fill (`data-testid="inference-wave-area"`), 3 Y-axis tick labels (`data-testid="inference-wave-tick"`), and no `NaN` attributes even when samples are empty or constant.
5. `RateReadout` shows thousands separator comma visually when rate >= 1000 while keeping `aria-label="3200 tok/s"`.
6. `MetaRow` contains `inference-ttft`, `inference-output-tokens`, and `inference-decode-ms` in a single compact row.

- [ ] **Step 3: Run test to verify new cases fail**

Run: `cd desktop && npx vitest run src/components/InferencePanel.test.tsx`
Expected: FAIL on the new assertions.

- [ ] **Step 4: Add optional `groupThousands` to `RollingNumber.tsx`**

In `desktop/src/components/RollingNumber.tsx`, add `groupThousands = false` prop. Inside the `digits.map(...)` fragment, before rendering `<span className="rolling-digit">`, insert a comma separator when `groupThousands && index > 0 && index < pointBefore && (pointBefore - index) % 3 === 0`:

```tsx
{groupThousands && index > 0 && index < pointBefore && (pointBefore - index) % 3 === 0 && (
  <span className="rolling-comma">,</span>
)}
```

- [ ] **Step 5: Upgrade `desktop/src/components/InferencePanel.tsx`**

Implement the 5 sections per spec §2:
1. **Top model bar**: inline chip icon SVG + `data-testid="inference-model"` (`font-semibold text-xs text-fg truncate`), no `BOX` badge; right Demo mode button with inline monitor icon SVG (`rounded-md border border-line-strong px-2 py-0.5 text-[11px]`).
2. **Core readouts (`grid-cols-2`)**:
   - Left `Prefill` (`text-fg`) and Right `Decode` / `Peak` (`text-inference-accent`), separated by `border-l border-line pl-3` on the right column.
   - Pass `groupThousands` to `RollingNumber` inside `RateReadout` while keeping `aria-label={`${formatRate(value)} ${t("inference.tokPerSec")}`}` unchanged.
   - Move `TTFT` (`data-testid="inference-ttft"`) into `MetaRow` alongside `Output tokens` and `Pure inference` (`flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 border-b border-line pb-2.5`). Hide missing items; never render `--`.
3. **`ThroughputWave`**:
   - Daily height `84`, demo height `DEMO_CHART_HEIGHT = 120`.
   - Compute 3 clean Y-axis ticks `[low, mid, high]` from sample min/max (with safe fallback when empty or flat so zero `NaN` values occur).
   - Render 3 horizontal grid lines (`stroke="var(--line)"`) + left tick labels (`data-testid="inference-wave-tick"`).
   - Render `<defs><linearGradient id={gradId} ...>` from `var(--inference-wave-top)` to transparent, closed area `<polygon data-testid="inference-wave-area" fill={`url(#${gradId})`} ... />`, `<polyline>` in `text-inference-accent`, settled dots + latest sample dot (`r={2.5}`, `fill-inference-accent`).
4. **`ProportionBar`**:
   - Colors: `prefill` -> `bg-inference-prefill`, `decode` -> `bg-inference-accent`, `tool` -> `bg-inference-tool`.
   - Bar height `h-2` with `gap-0.5`, legend evenly spaced (`justify-between`), exact ms values (`formatMsExact`, no commas).
5. **`WaterfallStream`**:
   - Header row: `</>` SVG + `t("inference.waterfall")` on left; right side renders ONLY `<span data-testid="inference-live">...</span>` with green pulsing dot when `phase !== "idle"`. **No copy button.**
   - Container: `rounded-lg border border-line bg-panel/50 p-1.5 font-mono text-[11px] leading-5`.
   - Each line: `[data-channel={line.channel}]` flex row with right-aligned non-selectable line number (`data-testid="waterfall-lineno"`), channel left accent border, and content.
   - Last line when `phase !== "idle"`: `data-active-line="true"` + `bg-inference-active-row border-l-2 border-l-inference-accent`.
   - Lightweight syntax highlighting for `decode` lines: use `hljs.highlightAuto(text, ["typescript", "javascript", "rust", "python", "json", "bash"])` cached in a bounded `Map<string, string>` (max 500 entries, keyed by `line.text`), rendered via safe span elements or `dangerouslySetInnerHTML` from `hljs` (which escapes HTML entities). Keep `reasoning` and `text` channels plain text.

- [ ] **Step 6: Run tests to verify pass**

Run: `cd desktop && npx vitest run src/components/InferencePanel.test.tsx src/components/RollingNumber.test.tsx`
Expected: PASS

- [ ] **Step 7: Commit**

```bash
git add desktop/src/components/RollingNumber.tsx desktop/src/lib/i18n/messages/en/shell.ts desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/components/InferencePanel.tsx desktop/src/components/InferencePanel.test.tsx
git commit -m "feat(desktop): redesign InferencePanel metrics, waveform, and code waterfall"
```

---

### Task 5: Composer Elevation, Soft Capsules & Dropdown Popovers (`ModeChip`, `ModelPicker`, `MessageInput`)

**Files:**
- Modify: `desktop/src/components/ModeChip.tsx`
- Modify: `desktop/src/components/ModeChip.test.tsx`
- Modify: `desktop/src/components/ModelPicker.tsx`
- Modify: `desktop/src/components/ModelPicker.test.tsx`
- Modify: `desktop/src/components/MessageInput.tsx`
- Modify: `desktop/src/components/MessageInput.test.tsx`

**Interfaces:**
- Consumes: `.composer-card-surface`, `--popover-shadow`, `bg-yolo-bg` / `border-yolo-border` / `text-yolo-fg`, `bg-stop-bg` / `border-stop-border` / `text-stop-fg` (Task 1).

- [ ] **Step 1: Update failing/contract tests in `MessageInput.test.tsx`, `ModeChip.test.tsx`, and `ModelPicker.test.tsx`**

1. In `desktop/src/components/MessageInput.test.tsx`:
   - Update the two shadow assertions (`home` and `chat` variants around lines 236 & 249) from `shadow-sm` / `shadow-xs` to `composer-card-surface`.
   - Assert the Stop button uses semantic soft-coral classes (`bg-stop-bg`, `text-stop-fg`) rather than `bg-red-600`.
   - Keep `aria-label="附加文件"` / attach button as first toolbar button, `rounded-2xl`, `border-line-strong`, `bg-surface`, `focus-within:border-fg-subtle`, `justify-between`, `max-md:flex-wrap`, `max-md:justify-start`, and Send `max-md:ml-auto`.
2. In `desktop/src/components/ModeChip.test.tsx`:
   - Assert YOLO trigger uses `bg-yolo-bg` and `text-yolo-fg` (soft amber capsule) and menu uses `bg-surface` with `hover:bg-raised/80` items (fixing the invisible hover on `bg-raised`).
3. In `desktop/src/components/ModelPicker.test.tsx`:
   - Assert model & effort triggers are borderless lightweight buttons (`rounded-lg`, no `rounded-full border`) and menu items have `hover:bg-raised/80` inside `bg-surface` popover.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ModeChip.test.tsx src/components/ModelPicker.test.tsx src/components/MessageInput.test.tsx`
Expected: FAIL on the updated style assertions.

- [ ] **Step 3: Refresh `ModeChip.tsx` and `ModelPicker.tsx`**

In `desktop/src/components/ModeChip.tsx`:
- Trigger button:
  - Normal: `inline-flex items-center gap-1 rounded-lg px-2 py-1 text-xs font-medium text-fg-muted hover:bg-raised/70 hover:text-fg disabled:opacity-50`
  - YOLO: `inline-flex items-center gap-1 rounded-lg border border-yolo-border bg-yolo-bg px-2 py-1 text-xs font-medium text-yolo-fg hover:brightness-95 disabled:opacity-50` + small shield SVG (`aria-hidden="true"`)
  - Both append a 12×12 chevron-down SVG (`aria-hidden="true"`).
- Menu container:
  `absolute bottom-full left-0 z-20 mb-1.5 min-w-[8rem] rounded-xl border border-line bg-surface p-1 shadow-[var(--popover-shadow)]`
- Menu items:
  `flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs whitespace-nowrap text-fg transition-colors hover:bg-raised/80 ${m === mode ? "bg-accent-soft font-medium" : ""}`

In `desktop/src/components/ModelPicker.tsx`:
- Model & Effort triggers:
  - Replace `rounded-full border border-line-strong px-2 py-0.5` with `inline-flex items-center gap-1 rounded-lg px-2 py-1 text-xs font-medium text-fg-muted hover:bg-raised/70 hover:text-fg disabled:opacity-50` (keep `max-w-[16rem] max-md:max-w-[8rem]` on model and `max-w-[10rem] max-md:max-w-[8rem]` on effort, with inner `<span className="truncate">{label}</span>` + 12×12 chevron-down SVG).
- Menu containers (both model and effort):
  `absolute right-0 bottom-full z-20 mb-1.5 max-h-64 overflow-y-auto rounded-xl border border-line bg-surface p-1 shadow-[var(--popover-shadow)]`
- Menu items:
  `flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs whitespace-nowrap text-fg transition-colors hover:bg-raised/80 ${option.selected ? "bg-accent-soft font-medium" : ""}`

- [ ] **Step 4: Refresh `MessageInput.tsx`**

1. On `data-testid="composer-card"`, replace `shadow-sm` / `shadow-xs` with `composer-card-surface` (preserving `rounded-2xl border border-line-strong bg-surface focus-within:border-fg-subtle` and `dropActive` ring).
2. Attach button (first button in toolbar): keep `aria-label={t("input.attach")}` and `title={t("input.attach")}`, render a crisp 15×15 paperclip SVG (`aria-hidden="true"`) inside `inline-flex h-7 w-7 items-center justify-center rounded-lg text-fg-subtle hover:bg-raised/70 hover:text-fg disabled:opacity-50`.
3. Stop buttons (desktop & mobile): replace `rounded-md bg-red-600 px-4 py-2 text-sm font-medium text-white hover:bg-red-500` with soft coral capsule `inline-flex items-center gap-1.5 rounded-lg border border-stop-border bg-stop-bg px-3 py-1.5 text-xs font-medium text-stop-fg hover:brightness-95 disabled:opacity-50 max-md:ml-auto` containing a small rounded square stop icon SVG + `{t("input.stop")}`.

- [ ] **Step 5: Run tests to verify pass**

Run: `cd desktop && npx vitest run src/components/ModeChip.test.tsx src/components/ModelPicker.test.tsx src/components/MessageInput.test.tsx`
Expected: PASS

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/ModeChip.tsx desktop/src/components/ModeChip.test.tsx desktop/src/components/ModelPicker.tsx desktop/src/components/ModelPicker.test.tsx desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "feat(desktop): refine composer elevation, soft capsules, and dropdown menus"
```

---

### Task 6: Full Verification — Unit Suite, Build, Browser Alignment & Visual Screenshots

**Files:**
- Verify only (no source edits unless a regression is caught).

- [ ] **Step 1: Run full desktop unit test suite**

Run: `cd desktop && npm test`
Expected: All test files pass (0 failures), including `themeContrast.test.ts` and `themeTokens.test.ts`.

- [ ] **Step 2: Run production build & composer alignment browser test**

Run: `cd desktop && npm run build && npm run test:browser:composer-alignment`
Expected: Build succeeds with 0 errors and browser alignment checks pass.

- [ ] **Step 3: Capture light & dark visual screenshots via `ui-screenshot`**

Run:
```bash
cd desktop && \
  npm run shot -- --page inference-panel --theme light --viewport 900x800 && \
  npm run shot -- --page inference-panel --theme dark --viewport 900x800 && \
  npm run shot -- --page session-view --theme light --viewport 900x800 && \
  npm run shot -- --page session-view --theme dark --viewport 900x800 && \
  npm run shot -- --page composer-alignment --theme light --viewport 900x600 && \
  npm run shot -- --page composer-alignment --theme dark --viewport 900x600
```

Inspect each generated PNG with `view_image` to confirm:
- InferencePanel: teal Decode readout & gradient waveform with Y-axis ticks, 3-color proportion bar (indigo/teal/amber), line-numbered code waterfall with active last row and NO copy button, NO Light/Dark toggle.
- ToolCallCard: compact single-line flat row with chevron + icon + monospace name + summary + borderless `Completed` status.
- Composer: soft diffused elevation shadow, paperclip attach icon, soft amber YOLO pill, borderless model/effort triggers with chevrons, soft coral Stop pill.

- [ ] **Step 4: Fix any visual regressions found (if any) and re-run Steps 1–3**
