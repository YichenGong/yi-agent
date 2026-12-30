# 设置页「网页搜索」保存按钮文字不可见修复与语义色 Token 门禁 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix the invisible Save button text in Settings → 网页搜索 (plus the 7 other undefined semantic color utility classes across `desktop/src/`) and add a static test gate in `themeContrast.test.ts` so undefined custom semantic color classes can never silently land again.

**Architecture:** Replace undefined Tailwind custom color utilities (`bg-accent`, `text-accent`, `bg-base`) with the repository's existing contrast-verified semantic tokens (`bg-fg text-surface` for primary Settings Save buttons, `bg-surface` for form inputs, `text-accent-fg` for accent foregrounds, `text-trace-warning` for warning text). Add a static scanner in `desktop/src/themeContrast.test.ts` that parses `@theme inline` in `desktop/src/index.css` and verifies every semantic-prefix color utility used in `desktop/src/**/*.{ts,tsx}` is actually declared.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`@theme inline`), Vitest, React Testing Library.

## Global Constraints

- Do NOT add `--color-accent` or `--color-base` to `desktop/src/index.css`; reuse existing semantic tokens.
- Do NOT change any backend/RPC contract (`websearch/get`, `websearch/set`, `websearch/test`).
- Do NOT add any new dependencies.
- All code changes must happen on a branch/worktree (never directly on `main`).
- Before committing, run targeted desktop tests + `cd desktop && npm run typecheck && npm run build`; before merge, run `cd yi-agent-rs && just ci`.

---

### Task 1: Add static semantic-color-token gate in `themeContrast.test.ts` and fix non-websearch violations

**Files:**
- Modify: `desktop/src/themeContrast.test.ts:360-386`
- Modify: `desktop/src/components/SettingsFlagsTab.tsx:165-172`
- Modify: `desktop/src/components/WorkspaceBubble.tsx:120-132`

**Interfaces:**
- Consumes: `desktop/src/index.css` (`@theme inline { --color-*: ... }` block)
- Produces: Static test suite `semantic color utility classes exist in @theme inline` in `desktop/src/themeContrast.test.ts` covering all non-test `.ts`/`.tsx` files under `desktop/src/`

- [ ] **Step 1: Write the failing static gate test in `desktop/src/themeContrast.test.ts`**

Append the following `describe` block to the end of `desktop/src/themeContrast.test.ts` (after line 386):

```ts
/**
 * 组件里引用的语义色工具类必须真实声明在 `index.css` 的 `@theme inline` 中。
 *
 * 曾经组件误写了 `bg-accent`、`text-accent`、`bg-base`——Tailwind v4 对未声明的
 * 自定义色类静默跳过，不生成任何 CSS 规则，导致「保存」按钮变成透明底 + `text-white`
 *（浅色主题下文字完全看不见）。这里直接扫描源码并比对 `@theme inline`，
 * 把未定义的语义色类拦在单测阶段。
 */
describe("semantic color utility classes exist in @theme inline", () => {
  const SEMANTIC_PREFIXES = [
    "surface",
    "panel",
    "raised",
    "accent",
    "line",
    "fg",
    "trace",
    "inference",
    "yolo",
    "stop",
    "attach",
    "incoming",
    "quote",
    "base",
  ];

  // Tailwind 内置的非颜色工具类，恰好与 `base` 前缀同名。
  const BUILTIN_NON_COLOR = new Set(["text-base"]);

  it("defines every semantic-prefix color utility used in desktop/src", () => {
    const themeBlock = blockAfter(css, "@theme inline");
    const defined = new Set(
      [...themeBlock.matchAll(/--color-([a-z0-9-]+)\s*:/g)].map((m) => m[1]),
    );
    expect(defined.size, "failed to parse --color-* tokens from @theme inline").toBeGreaterThan(0);

    const utilityRe = new RegExp(
      `(?<![a-zA-Z0-9_-])(?:bg|text|border|ring|outline|fill|stroke|divide|from|to|via)-((?:${SEMANTIC_PREFIXES.join("|")})(?:-[a-z0-9-]+)?)(?![a-zA-Z0-9_-])`,
      "g",
    );

    const files = readdirSync(dir, { recursive: true })
      .map(String)
      .filter((file) => /\.(?:ts|tsx)$/.test(file) && !/\.test\.(?:ts|tsx)$/.test(file));

    const unknown: string[] = [];
    for (const file of files) {
      const lines = readFileSync(`${dir}/${file}`, "utf8").split("\n");
      lines.forEach((line, index) => {
        for (const match of line.matchAll(utilityRe)) {
          const full = match[0];
          const token = match[1];
          if (BUILTIN_NON_COLOR.has(full)) continue;
          if (!defined.has(token)) {
            unknown.push(`${file}:${index + 1}: ${full}`);
          }
        }
      });
    }

    expect(
      unknown,
      `Found undefined semantic color utility classes (not in @theme inline):\n${unknown.join("\n")}`,
    ).toEqual([]);
  });
});
```

- [ ] **Step 2: Run `themeContrast.test.ts` to verify it fails on the 8 existing violations**

Run: `cd desktop && npm test -- --run src/themeContrast.test.ts`
Expected: FAIL listing the 8 violations:
- `components/SettingsFlagsTab.tsx:168: bg-base`
- `components/SettingsWebSearchTab.tsx:168: bg-base`
- `components/SettingsWebSearchTab.tsx:179: bg-base`
- `components/SettingsWebSearchTab.tsx:193: bg-base`
- `components/SettingsWebSearchTab.tsx:204: bg-base`
- `components/SettingsWebSearchTab.tsx:225: bg-accent`
- `components/SettingsWebSearchTab.tsx:242: text-accent`
- `components/WorkspaceBubble.tsx:128: text-accent`

- [ ] **Step 3: Fix `SettingsFlagsTab.tsx:168` and `WorkspaceBubble.tsx:128`**

In `desktop/src/components/SettingsFlagsTab.tsx`, line 168:
```tsx
// Old:
className="mt-1 w-24 rounded border border-line bg-base px-2 py-1 text-sm text-fg"
// New:
className="mt-1 w-24 rounded border border-line bg-surface px-2 py-1 text-sm text-fg"
```

In `desktop/src/components/WorkspaceBubble.tsx`, line 128:
```tsx
// Old:
className="h-3 w-3 shrink-0 text-accent"
// New:
className="h-3 w-3 shrink-0 text-accent-fg"
```

- [ ] **Step 4: Re-run `themeContrast.test.ts` and `SettingsFlagsTab.test.tsx`**

Run: `cd desktop && npm test -- --run src/themeContrast.test.ts src/components/SettingsFlagsTab.test.tsx`
Expected: `SettingsFlagsTab.test.tsx` PASS; `themeContrast.test.ts` now fails ONLY on the 6 remaining violations inside `SettingsWebSearchTab.tsx`.

- [ ] **Step 5: Commit Task 1**

```bash
git add desktop/src/themeContrast.test.ts desktop/src/components/SettingsFlagsTab.tsx desktop/src/components/WorkspaceBubble.tsx
git commit -m "test(desktop): guard semantic color utility classes and fix stale tokens"
```

---

### Task 2: Fix `SettingsWebSearchTab.tsx` Save button, form inputs, and status notices

**Files:**
- Modify: `desktop/src/components/SettingsWebSearchTab.test.tsx:80-93`
- Modify: `desktop/src/components/SettingsWebSearchTab.tsx:160-248`

**Interfaces:**
- Consumes: `@theme inline` semantic tokens (`bg-fg`, `text-surface`, `bg-surface`, `text-fg`, `placeholder:text-fg-faint`, `border-line-strong`, `hover:bg-raised`, `text-accent-fg`, `text-trace-warning`)
- Produces: Contrast-compliant `SettingsWebSearchTab` component and regression tests in `SettingsWebSearchTab.test.tsx`

- [ ] **Step 1: Add failing regression tests in `desktop/src/components/SettingsWebSearchTab.test.tsx`**

Append this test inside `describe("SettingsWebSearchTab", ...)` after line 92:

```tsx
  it("uses defined high-contrast semantic tokens for Save button, inputs, and status notice", async () => {
    const call = vi.fn(async (m: string) =>
      m === "websearch/get" ? baseView : { ok: true },
    );
    render(<SettingsWebSearchTab call={call} />);

    const keyInput = await screen.findByLabelText("API Key");
    const baseUrlInput = screen.getByLabelText("Base URL");
    const countInput = screen.getByLabelText("结果条数");
    const freshnessSelect = screen.getByLabelText("时效范围");
    for (const control of [keyInput, baseUrlInput, countInput, freshnessSelect]) {
      expect(control.className).toContain("bg-surface");
      expect(control.className).not.toContain("bg-base");
    }

    const saveBtn = screen.getByRole("button", { name: "保存" });
    expect(saveBtn.className).toContain("bg-fg");
    expect(saveBtn.className).toContain("text-surface");
    expect(saveBtn.className).not.toContain("bg-accent");
    expect(saveBtn.className).not.toContain("text-white");

    // 触发一次无改动保存以渲染 ok=true 的状态提示，验证不依赖未定义的 text-accent。
    fireEvent.click(saveBtn);
    const status = await screen.findByRole("status");
    expect(status.className).toContain("text-accent-fg");
    expect(status.className).not.toMatch(/(?<![a-z-])text-accent(?![a-z-])/);
  });
```

- [ ] **Step 2: Run `SettingsWebSearchTab.test.tsx` to verify the new test fails**

Run: `cd desktop && npm test -- --run src/components/SettingsWebSearchTab.test.tsx`
Expected: FAIL on `expect(control.className).toContain("bg-surface")` (currently `bg-base`) and `bg-fg` / `text-surface` (currently `bg-accent` / `text-white`).

- [ ] **Step 3: Update `desktop/src/components/SettingsWebSearchTab.tsx`**

Update the 4 form controls (lines 168, 179, 193, 204), the missing-key alert (line 214), the Save and Test buttons (lines 225, 233), and the notice banner (line 242):

- Line 168 (API Key input):
  ```tsx
  className="mt-1 w-full rounded border border-line bg-surface px-3 py-1.5 text-sm text-fg placeholder:text-fg-faint"
  ```
- Line 179 (Base URL input):
  ```tsx
  className="mt-1 w-full rounded border border-line bg-surface px-3 py-1.5 text-sm text-fg placeholder:text-fg-faint"
  ```
- Line 193 (Count input):
  ```tsx
  className="mt-1 w-32 rounded border border-line bg-surface px-3 py-1.5 text-sm text-fg"
  ```
- Line 204 (Freshness select):
  ```tsx
  className="mt-1 w-48 rounded border border-line bg-surface px-3 py-1.5 text-sm text-fg"
  ```
- Line 214 (Missing key warning):
  ```tsx
  <p role="alert" className="mt-4 text-xs text-trace-warning">
  ```
- Line 225 (Save button):
  ```tsx
  className="rounded-md bg-fg px-4 py-1.5 text-sm font-medium text-surface transition-opacity hover:opacity-90 disabled:opacity-50"
  ```
- Line 233 (Test button):
  ```tsx
  className="rounded-md border border-line-strong px-4 py-1.5 text-sm text-fg hover:bg-raised disabled:opacity-50"
  ```
- Line 242 (Notice):
  ```tsx
  className={`mt-3 text-xs ${notice.ok ? "text-accent-fg" : "text-trace-warning"}`}
  ```

- [ ] **Step 4: Run tests, typecheck, and desktop build to verify everything passes**

Run:
```bash
cd desktop && npm test -- --run src/themeContrast.test.ts src/components/SettingsWebSearchTab.test.tsx src/components/SettingsFlagsTab.test.tsx && npm run typecheck && npm run build
```
Expected: All tests PASS (including the new static gate in `themeContrast.test.ts` with zero undefined tokens), `typecheck` passes with 0 errors, `build` succeeds.

- [ ] **Step 5: Commit Task 2**

```bash
git add desktop/src/components/SettingsWebSearchTab.tsx desktop/src/components/SettingsWebSearchTab.test.tsx
git commit -m "fix(desktop): use semantic contrast tokens on WebSearch settings Save button"
```

- [ ] **Step 6: Run repository verification gate**

Run: `cd yi-agent-rs && just ci-fast`
Expected: PASS.
