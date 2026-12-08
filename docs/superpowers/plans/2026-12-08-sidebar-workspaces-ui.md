# Sidebar Workspaces Header, Folder Icons & Collapsible Search Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Refine the left sidebar's Workspaces section to match the reference CSS layout: add a `Workspaces` header row with icon buttons (collapsible search toggle + add workspace), inline folder icons on workspace group headers, and tightened typography/spacing without adding or removing any features.

**Architecture:** All changes live in `desktop/src/components/ThreadSidebar.tsx` and the shell i18n dictionaries (`zh/shell.ts`, `en/shell.ts`). Desktop search collapses behind a magnifying-glass icon in the Workspaces header row and expands on click (auto-focusing the input), while mobile keeps the search box expanded inside the scroller to preserve `mobileLayout.test.ts` invariants.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest + Testing Library (`jsdom`).

## Global Constraints

- **No feature additions or removals:** Search icon toggles the existing search filter; add-workspace icon calls existing `onBrowse`; workspace rows keep collapse, context menu, keyboard Enter/Space menu, linked-child nesting, and kanban actions unchanged.
- **Semantic tokens only:** Never use literal `*-neutral-*` Tailwind classes (`themeTokens.test.ts`).
- **Mobile & CSS gates:** Preserve `mobileLayout.test.ts` (mobile search input inside scroller, `type="search"`, `.thread-search-input`) and `sidebarSearchCss.test.ts`.
- **No emoji** in UI copy, comments, or commit messages.
- **Worktree isolation:** Run inside the current worktree/branch; never modify `main` directly.

---

### Task 1: Add Workspaces i18n keys

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`

**Interfaces:**
- Produces: i18n keys `"sidebar.workspaces"`, `"sidebar.toggleSearch"`, `"sidebar.addWorkspace"` in both `zhShell` and `enShell`.

- [ ] **Step 1: Add the three keys to `zh/shell.ts` and `en/shell.ts`**

In `desktop/src/lib/i18n/messages/zh/shell.ts` (near `"sidebar.searchPlaceholder"`):
```ts
  "sidebar.workspaces": "工作区",
  "sidebar.toggleSearch": "搜索开关",
  "sidebar.addWorkspace": "添加工作区",
```

In `desktop/src/lib/i18n/messages/en/shell.ts` (in matching position):
```ts
  "sidebar.workspaces": "Workspaces",
  "sidebar.toggleSearch": "Toggle search",
  "sidebar.addWorkspace": "Add workspace",
```

- [ ] **Step 2: Run i18n coverage test**

Run: `cd desktop && npx vitest run src/lib/i18n/i18nCoverage.test.ts`
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): add sidebar workspaces header and action i18n keys"
```

---

### Task 2: Add Workspaces header row, collapsible desktop search, and workspace folder icons in `ThreadSidebar`

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Modify: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: `sidebar.workspaces`, `sidebar.toggleSearch`, `sidebar.addWorkspace` from Task 1.
- Produces:
  - `[data-workspaces-header]` section header showing `t("sidebar.workspaces")`, desktop search toggle button (`[data-sidebar-search-toggle]`, `aria-label={t("sidebar.toggleSearch")}`, `aria-expanded={searchVisible}`), and add-workspace button (`[data-sidebar-add-workspace]`, `aria-label={t("sidebar.addWorkspace")}`, triggers `onBrowse`).
  - Desktop search input is hidden by default (`searchOpen === false && query === ""`), opens and focuses when clicking `[data-sidebar-search-toggle]`, clears on first `Escape`, and closes on second `Escape` (when empty) or clicking the toggle button again. Mobile (`isMobile === true`) keeps the search box expanded inside the scroller.
  - Each workspace header (`[data-ws-header]` and `[data-linked-child]`) renders a linear folder SVG icon (`[data-workspace-folder-icon]`) before the workspace basename and uses `text-[13px] font-medium` with `rounded-lg` row chrome.

- [ ] **Step 1: Add failing tests and update desktop search helper in `ThreadSidebar.test.tsx`**

In `desktop/src/components/ThreadSidebar.test.tsx`:
1. In `describe("ThreadSidebar 搜索", ...)`, update desktop tests that interact with `searchBox()` to open the desktop search input first via a small helper:
```ts
  const openDesktopSearch = () => {
    const existing = screen.queryByLabelText("搜索会话") as HTMLInputElement | null;
    if (existing) return existing;
    fireEvent.click(screen.getByLabelText("搜索开关"));
    return screen.getByLabelText("搜索会话") as HTMLInputElement;
  };
```
Keep mobile tests (`isMobile: true`) reading `searchBox()` directly without clicking a toggle (verifying mobile remains expanded by default).
Also update any other test in `ThreadSidebar.test.tsx` that queries `input[type="search"]` on desktop (such as the revealRequest test near line 2631) to click `[data-sidebar-search-toggle]` first.

2. Add new tests in `ThreadSidebar.test.tsx`:
```tsx
describe("ThreadSidebar Workspaces 区域与图标", () => {
  it("渲染 Workspaces 标题行，默认收起桌面搜索框，点击放大镜展开并聚焦", () => {
    const { container } = renderSidebar();
    const header = container.querySelector<HTMLElement>("[data-workspaces-header]");
    expect(header).not.toBeNull();
    expect(header!.textContent).toContain("工作区");
    expect(screen.queryByLabelText("搜索会话")).toBeNull();

    const toggle = screen.getByLabelText("搜索开关");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");

    fireEvent.click(toggle);
    const input = screen.getByLabelText("搜索会话") as HTMLInputElement;
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(document.activeElement).toBe(input);

    // 输入内容后按一次 Escape 只清空，再按一次 Escape 收起。
    fireEvent.change(input, { target: { value: "alpha" } });
    fireEvent.keyDown(input, { key: "Escape" });
    expect(input.value).toBe("");
    expect(screen.queryByLabelText("搜索会话")).not.toBeNull();

    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByLabelText("搜索会话")).toBeNull();
  });

  it("点击 Workspaces 标题行的添加工作区图标调用 onBrowse", () => {
    const props = sidebarProps();
    render(<ThreadSidebar {...props} />);
    fireEvent.click(screen.getByLabelText("添加工作区"));
    expect(props.onBrowse).toHaveBeenCalledTimes(1);
  });

  it("为每个工作区组头渲染文件夹图标", () => {
    const { container } = renderSidebar();
    const headers = Array.from(container.querySelectorAll<HTMLElement>("[data-ws-header]"));
    expect(headers.length).toBeGreaterThan(0);
    for (const h of headers) {
      expect(h.querySelector("[data-workspace-folder-icon]")).not.toBeNull();
    }
  });
});
```

- [ ] **Step 2: Run `ThreadSidebar.test.tsx` to verify the new tests fail**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx`
Expected: FAIL — `[data-workspaces-header]`, `[data-workspace-folder-icon]`, and collapsible search not yet implemented.

- [ ] **Step 3: Implement Workspaces header, collapsible search, and folder icons in `ThreadSidebar.tsx`**

In `desktop/src/components/ThreadSidebar.tsx`:

1. Add `searchOpen` state and `searchInputRef`:
```tsx
  const [searchOpen, setSearchOpen] = useState(false);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const searchVisible = isMobile || searchOpen || query !== "";

  useEffect(() => {
    if (!isMobile && searchOpen) {
      searchInputRef.current?.focus();
    }
  }, [isMobile, searchOpen]);
```

2. In the `revealRequest` effect where `setQuery("")` is called, also call `setSearchOpen(false)`.

3. Update `renderGroupNode` header (`[data-ws-header]` / `[data-linked-child]`):
   - Tighten header class to:
     ```tsx
     isChild
       ? "mx-1 flex items-center gap-1.5 rounded-lg px-2 py-1 text-[13px] font-medium text-fg-subtle hover:bg-raised/60 focus:bg-raised/60 focus:outline-none"
       : "mx-1 flex items-center gap-1.5 rounded-lg px-2 py-1.5 text-[13px] font-medium text-fg-subtle hover:bg-raised/60 focus:bg-raised/60 focus:outline-none"
     ```
   - Right after the collapse button (`▸` / `▾`), add the linear folder SVG icon:
     ```tsx
     <svg
       viewBox="0 0 16 16"
       fill="none"
       stroke="currentColor"
       strokeWidth="1.4"
       strokeLinecap="round"
       strokeLinejoin="round"
       aria-hidden="true"
       data-workspace-folder-icon=""
       className={`size-3.5 shrink-0 ${
         isChild || !g.exists ? "text-fg-faint" : "text-fg-subtle"
       }`}
     >
       <path d="M2 4.25A1.25 1.25 0 0 1 3.25 3h2.8a1.25 1.25 0 0 1 .94.43l.76.87c.19.22.46.35.75.35h4.25A1.25 1.25 0 0 1 14 5.9v5.85A1.25 1.25 0 0 1 12.75 13h-9.5A1.25 1.25 0 0 1 2 11.75v-7.5Z" />
     </svg>
     ```

4. Add `workspacesHeader` block and update `searchBar`:
```tsx
  const toggleDesktopSearch = () => {
    if (searchVisible) {
      setQuery("");
      setSearchOpen(false);
    } else {
      setSearchOpen(true);
    }
  };

  const workspacesHeader = (
    <div
      data-workspaces-header=""
      className="flex items-center justify-between px-3 pt-2.5 pb-1"
    >
      <span className="text-xs font-medium text-fg-subtle select-none">
        {t("sidebar.workspaces")}
      </span>
      <div className="flex items-center gap-0.5">
        {!isMobile && (
          <button
            type="button"
            data-sidebar-search-toggle=""
            aria-label={t("sidebar.toggleSearch")}
            aria-expanded={searchVisible}
            title={t("sidebar.search")}
            onClick={toggleDesktopSearch}
            className={`flex size-7 items-center justify-center rounded-md transition-colors ${
              searchVisible
                ? "bg-raised text-fg"
                : "text-fg-subtle hover:bg-raised/70 hover:text-fg"
            }`}
          >
            <svg
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.5"
              strokeLinecap="round"
              strokeLinejoin="round"
              className="size-3.5"
              aria-hidden="true"
            >
              <circle cx="7.25" cy="7.25" r="4.5" />
              <path d="m10.75 10.75 3 3" />
            </svg>
          </button>
        )}
        <button
          type="button"
          data-sidebar-add-workspace=""
          aria-label={t("sidebar.addWorkspace")}
          title={t("sidebar.addWorkspace")}
          onClick={onBrowse}
          className="flex size-7 items-center justify-center rounded-md text-fg-subtle transition-colors hover:bg-raised/70 hover:text-fg"
        >
          <svg
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.4"
            strokeLinecap="round"
            strokeLinejoin="round"
            className="size-3.5"
            aria-hidden="true"
          >
            <path d="M2 4.25A1.25 1.25 0 0 1 3.25 3h2.8a1.25 1.25 0 0 1 .94.43l.76.87c.19.22.46.35.75.35h4.25A1.25 1.25 0 0 1 14 5.9v5.85A1.25 1.25 0 0 1 12.75 13h-9.5A1.25 1.25 0 0 1 2 11.75v-7.5Z" />
            <path d="M8 6.8v3.6M6.2 8.6h3.6" />
          </svg>
        </button>
      </div>
    </div>
  );

  const searchBar = (
    <div className="px-2.5 pb-2">
      <div className="relative">
        <svg
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.5"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-fg-faint"
        >
          <circle cx="7.25" cy="7.25" r="4.5" />
          <path d="m10.75 10.75 3 3" />
        </svg>
        <input
          ref={searchInputRef}
          type="search"
          aria-label={t("sidebar.search")}
          placeholder={t("sidebar.searchPlaceholder")}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              if (query !== "") {
                clearQuery();
              } else if (!isMobile) {
                setSearchOpen(false);
              }
            }
          }}
          className="thread-search-input w-full rounded-lg border border-line bg-surface py-1.5 pr-8 pl-7 text-sm text-fg placeholder:text-fg-faint focus:border-fg-subtle focus:outline-none"
        />
        {query !== "" && (
          <button
            type="button"
            aria-label={t("sidebar.clearSearch")}
            title={t("sidebar.clearSearch")}
            onClick={clearQuery}
            className="absolute top-1/2 right-2.5 -translate-y-1/2 rounded px-1 text-fg-subtle hover:text-fg"
          >
            ×
          </button>
        )}
      </div>
    </div>
  );
```

5. In the JSX return:
```tsx
      {!isMobile && (
        <>
          {workspacesHeader}
          {searchVisible && searchBar}
        </>
      )}
      <div ref={scrollRef} className="flex-1 overflow-y-auto">
        {isMobile && (
          <>
            {workspacesHeader}
            {searchBar}
          </>
        )}
```

- [ ] **Step 4: Run full desktop test suite and build**

Run: `cd desktop && npm test && npm run build`
Expected: All tests PASS (including `ThreadSidebar.test.tsx`, `mobileLayout.test.ts`, `sidebarSearchCss.test.ts`, `themeTokens.test.ts`, `themeContrast.test.ts`, `i18nCoverage.test.ts`) and `npm run build` exits 0.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): add Workspaces header, folder icons, and collapsible search in sidebar"
```
