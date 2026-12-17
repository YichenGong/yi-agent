# Sidebar Search Bar Surface Alignment Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Align the sidebar session search bar's background color and border color with the `+ New Thread` button (`bg-accent-soft` and `border-accent-soft-border`) across desktop and mobile, in both light and dark themes.

**Architecture:** Update the Tailwind utility classes on the shared `<input type="search">` inside `searchBar` in `desktop/src/components/ThreadSidebar.tsx`, replacing `border-line bg-surface` with `border-accent-soft-border bg-accent-soft`, and lock the invariant with a unit test in `desktop/src/components/ThreadSidebar.test.tsx`.

**Tech Stack:** React, TypeScript, Tailwind CSS v4 (CSS custom properties in `desktop/src/index.css`), Vitest + Testing Library.

## Global Constraints

- Only modify the sidebar session search input in `desktop/src/components/ThreadSidebar.tsx` and its unit test in `desktop/src/components/ThreadSidebar.test.tsx`.
- Do not modify `desktop/src/components/SearchBar.tsx`, `desktop/src/components/KanbanHeader.tsx`, or any CSS token values in `desktop/src/index.css`.
- Preserve existing input classes: `thread-search-input`, `rounded-lg`, `py-1.5 pr-8 pl-7`, `text-sm text-fg placeholder:text-fg-faint`, and `focus:border-fg-subtle focus:outline-none`.
- Both desktop (`isMobile: false`) and mobile (`isMobile: true`) must pass.

---

### Task 1: Align sidebar search input background and border with New Thread button

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:2158-2177`
- Test: `desktop/src/components/ThreadSidebar.test.tsx:1458-1468`

**Interfaces:**
- Consumes: Existing `ThreadSidebar` component, `searchBox()` helper, and `renderSidebar()` helper in `desktop/src/components/ThreadSidebar.test.tsx`.
- Produces: Sidebar search `<input type="search">` with classes `border`, `border-accent-soft-border`, and `bg-accent-soft` matching the `+ New Thread` button (`sidebar.newThreadButton`).

- [ ] **Step 1: Write the failing test**

In `desktop/src/components/ThreadSidebar.test.tsx`, right after the `"$name 搜索框保留 search 语义及独立清除控件样式"` test block (around line 1467), add a test asserting that the sidebar search input shares the `+ New Thread` button's background (`bg-accent-soft`) and border (`border-accent-soft-border`) classes on both desktop and mobile:

```tsx
  it.each([
    { name: "桌面", isMobile: false },
    { name: "手机", isMobile: true },
  ])("$name 搜索框底色和边框对齐 New Thread 按钮", ({ isMobile }) => {
    renderSidebar({ isMobile });
    const newThreadButton = screen.getByRole("button", { name: /new thread|新建会话/i });
    const box = searchBox();

    for (const cls of ["border", "border-accent-soft-border", "bg-accent-soft"]) {
      expect(newThreadButton.classList.contains(cls)).toBe(true);
      expect(box.classList.contains(cls)).toBe(true);
    }
    expect(box.classList.contains("bg-surface")).toBe(false);
    expect(box.classList.contains("border-line")).toBe(false);
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "搜索框底色和边框对齐 New Thread 按钮"
```
Expected: FAIL — `box.classList.contains("border-accent-soft-border")` is `false` (and `bg-accent-soft` is `false`).

- [ ] **Step 3: Update the search input classes**

In `desktop/src/components/ThreadSidebar.tsx` at line 2176, change:

```tsx
          className="thread-search-input w-full rounded-lg border border-line bg-surface py-1.5 pr-8 pl-7 text-sm text-fg placeholder:text-fg-faint focus:border-fg-subtle focus:outline-none"
```

to:

```tsx
          className="thread-search-input w-full rounded-lg border border-accent-soft-border bg-accent-soft py-1.5 pr-8 pl-7 text-sm text-fg placeholder:text-fg-faint focus:border-fg-subtle focus:outline-none"
```

- [ ] **Step 4: Run tests and frontend build to verify**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx src/themeContrast.test.ts && npm run build
```
Expected: All tests in `ThreadSidebar.test.tsx` and `themeContrast.test.ts` PASS, and `npm run build` exits 0.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "style(desktop): align sidebar search bar surface and border with new thread button"
```
