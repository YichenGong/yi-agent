# StatusBar「已连接」单行防折行 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prevent the connection status label ("已连接") and adjacent non-truncatable items in `StatusBar` from wrapping onto two lines or shrinking when a long `cwd` path (such as a kanban worktree path) overflows the bar's natural width on desktop.

**Architecture:** Keep `StatusBar` a single-row flex bar where only the `cwd` slot is allowed to shrink and ellipsize (`min-w-0 truncate`). Mark the connection dot (`shrink-0`), connection/conversation status text (`shrink-0 whitespace-nowrap`), SSH badge (`shrink-0 whitespace-nowrap`), and right-side usage/action cluster (`shrink-0 whitespace-nowrap`) as non-shrinking and non-wrapping.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest + `@testing-library/react`, Vite, Headless Chrome (for layout geometry verification).

## Global Constraints

- Do NOT modify the root `.app-statusbar` height or border classes (`border-b` / `border-t` / `py-2` / `h-[var(--app-footer-height)]`) so this change remains orthogonal to footer divider alignment work.
- Do NOT remove or weaken `[data-mobile="true"] .app-statusbar { white-space: nowrap; }` in `desktop/src/index.css` (`desktop/src/mobileLayout.test.ts` asserts this rule).
- Do NOT modify `shortenPath` or i18n copy.
- Keep all tests in `desktop` passing (`cd desktop && npm test`) and production build green (`cd desktop && npm run build`).

---

### Task 1: Guard StatusBar Flex Children Against Shrinking and Wrapping

**Files:**
- Modify: `desktop/src/components/StatusBar.tsx:207-244`
- Test: `desktop/src/components/StatusBar.test.tsx`

**Interfaces:**
- Consumes: Existing `StatusBar` props (`cwd`, `status`, `totals`, `subagentTotals`, `subagentCount`, `fallbackUsage`, `conversationLabel`, `remoteEnvironment`, `inferenceBadge`, `onRepair`, `actions`).
- Produces: Unchanged `StatusBar` public signature; DOM layout guarantees that only the `cwd` span shrinks/truncates while status dot, status text, remote badge, and right-side cluster stay single-line and unshrunk.

- [ ] **Step 1: Write the failing unit tests in `desktop/src/components/StatusBar.test.tsx`**

Read the end of `desktop/src/components/StatusBar.test.tsx` first to locate the closing `});` of `describe("StatusBar", ...)`, then add the following test inside `describe("StatusBar", ...)`:

```tsx
  it("prevents status text, dot, and right cluster from shrinking or wrapping when cwd is long", () => {
    const longWorktreeCwd =
      "/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/kanban/2026-12-24-footer-divider-alignment-design-2026-12-24-footer-divider-alignment";
    const { container } = render(
      bar({
        cwd: longWorktreeCwd,
        status: "connected",
        totals: { input: 1_234_567, output: 8_900, cacheRead: 2_000_000, cacheWrite: 0 },
        fallbackUsage: null,
        usageId: "thread-long-cwd",
        remoteEnvironment: { label: "build-box", host: "dev@build-box.internal" },
        inferenceBadge: { tokPerSec: 42.3, active: true, onClick: () => {} },
      }),
    );

    const root = container.firstElementChild as HTMLElement;
    const dot = root.querySelector('span.rounded-full[title="connected"]') as HTMLElement;
    const statusText = screen.getByText("已连接");
    const cwdEl = root.querySelector(`span[title="${longWorktreeCwd}"]`) as HTMLElement;
    const remoteBadge = root.querySelector("[data-remote-badge]") as HTMLElement;
    const rightCluster = root.querySelector("div.ml-auto") as HTMLElement;

    expect(dot.className).toContain("shrink-0");

    expect(statusText.className).toContain("shrink-0");
    expect(statusText.className).toContain("whitespace-nowrap");

    expect(remoteBadge.className).toContain("shrink-0");
    expect(remoteBadge.className).toContain("whitespace-nowrap");

    expect(cwdEl.className).toContain("min-w-0");
    expect(cwdEl.className).toContain("truncate");

    expect(rightCluster.className).toContain("shrink-0");
    expect(rightCluster.className).toContain("whitespace-nowrap");
  });
```

- [ ] **Step 2: Run the new test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/components/StatusBar.test.tsx -t "prevents status text, dot, and right cluster from shrinking or wrapping"
```
Expected: FAIL because `dot`, `statusText`, `cwdEl`, `remoteBadge`, and `rightCluster` do not yet carry the required `shrink-0` / `whitespace-nowrap` / `min-w-0` classes.

- [ ] **Step 3: Apply the minimal layout fix in `desktop/src/components/StatusBar.tsx`**

Update lines 208-243 in `desktop/src/components/StatusBar.tsx`:

```tsx
      <span
        className={`inline-block h-2 w-2 shrink-0 rounded-full ${connected ? "bg-emerald-500" : "bg-red-500"}`}
        title={status}
      />
      {/*
        `title` 留着原始状态：底栏用的是中文说法（`connecting` / `exited` /
        `error: …` 对用户没有意义），排查连接问题时把鼠标放上去仍能看到传输层
        原值，两边各取所需。
      */}
      <span className="shrink-0 whitespace-nowrap text-fg-muted" title={status}>
        {conversationLabel !== undefined && conversationLabel !== null && connected
          ? conversationLabel
          : connectionStatusLabel(status)}
      </span>
      {remoteEnvironment !== null && (
        // 醒目但不用告警色：这不是故障，只是「你现在在另一台机器上」。
        // 用强调边框 + 等宽宿主名，扫一眼就能与本地路径区分。
        <span
          className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded border border-line-strong bg-raised px-1.5 py-0.5 font-mono text-fg"
          title={`SSH: ${remoteEnvironment.host}`}
          data-remote-badge={remoteEnvironment.label}
        >
          <span aria-hidden="true">SSH:</span>
          <span className="max-w-40 truncate">{remoteEnvironment.label}</span>
          <span className="max-w-56 truncate text-fg-muted">
            ({remoteEnvironment.host})
          </span>
        </span>
      )}
      {cwd && (
        <span className="min-w-0 truncate font-mono" title={cwd}>
          {shortenPath(cwd)}
        </span>
      )}
      <div className="ml-auto flex shrink-0 items-center gap-3 whitespace-nowrap">
```

- [ ] **Step 4: Run `StatusBar.test.tsx`, `mobileLayout.test.ts`, full Vitest suite, and production build**

Run:
```bash
cd desktop && npx vitest run src/components/StatusBar.test.tsx src/mobileLayout.test.ts && npm test && npm run build
```
Expected: All Vitest tests PASS and `tsc && vite build` succeeds with exit code 0.

- [ ] **Step 5: Verify real browser single-line geometry in headless Chrome**

Run a one-off browser verification against the built Tailwind CSS and `StatusBar` layout (or a temporary Vite preview fixture if needed, cleaned up immediately after) at desktop widths `480px`, `600px`, and `800px` (without `data-mobile="true"`), rendering `StatusBar` with:
- `status="connected"` ("已连接")
- `cwd="/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/kanban/2026-12-24-footer-divider-alignment-design-2026-12-24-footer-divider-alignment"`
- `totals={{ input: 1_234_567, output: 8_900, cacheRead: 2_000_000, cacheWrite: 0 }}`
- `inferenceBadge={{ tokPerSec: 42.3, active: true, onClick: () => {} }}`

Assert in browser evaluation for all three widths (`480`, `600`, `800`):
1. `Range.getClientRects().length === 1` on the text node `"已连接"` (zero line wrapping).
2. Connection dot bounding box is `8px × 8px` (`Math.round(rect.width) === 8 && Math.round(rect.height) === 8`).
3. `cwd` span satisfies `el.scrollWidth > el.clientWidth` (overflow absorbed by ellipsis truncation on `cwd`).
4. Right cluster (`div.ml-auto`) renders on a single line (no wrapped usage tokens).

Remove any temporary verification files before committing.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/StatusBar.tsx desktop/src/components/StatusBar.test.tsx
git commit -m "fix(desktop): prevent status bar connection label from wrapping on long cwd"
```
