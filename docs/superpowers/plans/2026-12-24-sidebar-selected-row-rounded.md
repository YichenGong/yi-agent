# Sidebar Selected Row Rounded Rectangle Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make selected (and hovered/multi-selected) session rows and the project kanban entry row in `ThreadSidebar` render as rounded rectangles with `rounded-lg` (`8px`) matching workspace headers and other desktop UI modules.

**Architecture:** Update only the Tailwind utility classes on `renderThread`, `renderGroupBox`'s member wrapper, and the `data-kanban-row` button inside `desktop/src/components/ThreadSidebar.tsx`. Add focused unit tests in `desktop/src/components/ThreadSidebar.test.tsx` verifying rounded geometry and spacing across all row variants without altering existing indentation or interaction contracts.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest, Testing Library.

## Global Constraints

- Border radius MUST be `rounded-lg` (`0.5rem` / `8px`), matching `[data-ws-header]`, `.thread-search-input`, `ToolCallCard`, and composer dropdown items.
- Preserve all existing indentation classes (`pl-3`, `pl-5`, `pl-7`, `pl-10`, `pl-12`) on `[data-thread-row]` and existing margins (`ml-7 mr-2 my-1`, `ml-12 mr-2 my-1`) on `[data-group-box]`.
- Do NOT combine `mx-1` with `w-full` on `<button data-kanban-row>` (would overflow horizontally by `8px`); use `mx-1 w-[calc(100%-0.5rem)]`.
- Do NOT modify any CSS theme tokens, backend code, or interaction/selection/drag logic.
- Run `cd desktop && npm test -- ThreadSidebar.test.tsx` and `cd desktop && npm run build` to verify.

---

## File Structure

- Modify: `desktop/src/components/ThreadSidebar.tsx`
  - `renderGroupBox` (~lines 1360-1365): wrap expanded member rows in `<div className="py-1">` so rounded member rows do not touch the group box border.
  - `renderThread` (~lines 1537-1543): add `mx-1 rounded-lg` to the `[data-thread-row]` `<div>`.
  - `renderGroupNode` (`data-kanban-row`, ~lines 2428-2432): replace `w-full` with `mx-1 w-[calc(100%-0.5rem)]` and add `rounded-lg`.
- Test: `desktop/src/components/ThreadSidebar.test.tsx`
  - Add a `describe` block asserting `rounded-lg` and `mx-1` across active, multi-selected, pinned, group-box member, and active kanban rows, plus curvature parity with `[data-ws-header]`.

---

### Task 1: Round sidebar session rows, group-box member spacing, and kanban entry row

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:1360-1365`
- Modify: `desktop/src/components/ThreadSidebar.tsx:1537-1543`
- Modify: `desktop/src/components/ThreadSidebar.tsx:2428-2432`
- Test: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: Existing `ThreadSidebar` props (`groups`, `pinned`, `currentId`, `kanbanAdded`, `activeKanbanProject`) and `renderSidebar` test helper in `desktop/src/components/ThreadSidebar.test.tsx`.
- Produces: Styled `[data-thread-row]` and `[data-kanban-row]` elements with `rounded-lg` and `mx-1` horizontal inset.

- [ ] **Step 1: Write the failing unit tests in `desktop/src/components/ThreadSidebar.test.tsx`**

Append a new `describe("sidebar row rounded-lg geometry", ...)` block at the end of `desktop/src/components/ThreadSidebar.test.tsx`:

```tsx
describe("sidebar row rounded-lg geometry", () => {
  it("renders selected, multi-selected, pinned, and group-box thread rows with rounded-lg matching workspace headers", () => {
    const groupsWithBox: WorkspaceGroup[] = [
      {
        workspace: "/work/proj",
        exists: true,
        threads: [
          thread("t1", "Alpha", "/work/proj"),
          thread("t2", "Beta", "/work/proj"),
          thread("t3", "Grouped", "/work/proj"),
        ],
        groups: [{ id: "g1", name: "Core", description: "", threadIds: ["t3"] }],
      },
    ];
    const { container, getByLabelText } = renderSidebar({
      groups: groupsWithBox,
      pinned: [pinnedThread("p1", "Pinned")],
      currentId: "t1",
    });

    const wsHeader = container.querySelector<HTMLElement>('[data-ws-header="/work/proj"]')!;
    expect(wsHeader.className).toContain("rounded-lg");

    // Current active row
    const activeRow = container.querySelector<HTMLElement>('[data-thread-row="t1"]')!;
    expect(activeRow.getAttribute("aria-current")).toBe("true");
    expect(activeRow.className).toContain("rounded-lg");
    expect(activeRow.className).toContain("mx-1");
    expect(activeRow.className).toContain("bg-raised");

    // Multi-selected row via Ctrl+click
    const secondRow = container.querySelector<HTMLElement>('[data-thread-row="t2"]')!;
    fireEvent.click(secondRow, { ctrlKey: true });
    expect(secondRow.className).toContain("rounded-lg");
    expect(secondRow.className).toContain("mx-1");
    expect(secondRow.className).toContain("ring-1");

    // Pinned row
    const pinnedRow = container.querySelector<HTMLElement>('[data-pinned-row][data-thread-row="p1"]')!;
    expect(pinnedRow.className).toContain("rounded-lg");
    expect(pinnedRow.className).toContain("mx-1");

    // Group-box member row
    fireEvent.click(getByLabelText("展开分组 Core"));
    const memberRow = container.querySelector<HTMLElement>('[data-thread-row="t3"]')!;
    expect(memberRow.className).toContain("rounded-lg");
    expect(memberRow.className).toContain("mx-1");
    expect(memberRow.parentElement?.className).toContain("py-1");
  });

  it("renders the project kanban entry row with rounded-lg and inset width without overflowing", () => {
    const { container } = renderSidebar({
      groups: [
        {
          workspace: "/work/a",
          exists: true,
          threads: [thread("t1", "Alpha", "/work/a")],
        },
      ],
      kanbanAdded: ["/work/a"],
      activeKanbanProject: "/work/a",
    });

    const kanbanRow = container.querySelector<HTMLElement>('[data-kanban-row="/work/a"]')!;
    expect(kanbanRow.getAttribute("aria-current")).toBe("page");
    expect(kanbanRow.className).toContain("rounded-lg");
    expect(kanbanRow.className).toContain("mx-1");
    expect(kanbanRow.className).toContain("w-[calc(100%-0.5rem)]");
    expect(kanbanRow.className.split(/\s+/)).not.toContain("w-full");
  });
});
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npm test -- ThreadSidebar.test.tsx -t "sidebar row rounded-lg geometry"`
Expected: FAIL (`expected ... to contain "rounded-lg"`).

- [ ] **Step 3: Implement the minimal style updates in `desktop/src/components/ThreadSidebar.tsx`**

1. In `renderGroupBox` (~lines 1361-1364), wrap expanded members in `<div className="py-1">`:

```tsx
        {boxExpanded && (
          <div className="py-1">
            {members.map((t) =>
              renderThread(t, { rowAttr: "group", indentLevel, inGroupBox: true }),
            )}
          </div>
        )}
```

2. In `renderThread` (~lines 1537-1543), add `mx-1 rounded-lg` to the row `className`:

```tsx
        className={`group relative mx-1 flex items-center justify-between gap-1 rounded-lg ${indent} pr-2 py-2 text-[13px] ${
          dragId === thread.thread_id ? "opacity-50" : ""
        } ${isSelected(thread.thread_id) ? "bg-raised ring-1 ring-line-strong ring-inset" : ""} ${
          dropOverThread === thread.thread_id ? "ring-1 ring-amber-400 ring-inset" : ""
        } ${
          active ? "bg-raised text-fg" : "text-fg-muted hover:bg-raised/50"
        } cursor-pointer`}
```

3. In `renderGroupNode` (`data-kanban-row`, ~lines 2428-2432), add `mx-1 rounded-lg` and replace `w-full` with `w-[calc(100%-0.5rem)]`:

```tsx
            className={`mx-1 flex w-[calc(100%-0.5rem)] items-center gap-1 rounded-lg py-1 pl-7 pr-2 text-left text-xs hover:bg-raised/50 focus:bg-raised/50 focus:outline-none ${
              activeKanbanProject === g.workspace
                ? "bg-raised/40 text-fg"
                : "text-fg-subtle"
            }`}
```

- [ ] **Step 4: Run tests and build to verify everything passes**

Run: `cd desktop && npm test -- ThreadSidebar.test.tsx && npm run build`
Expected: All tests in `ThreadSidebar.test.tsx` PASS (including all existing indentation and group-box alignment tests) and `npm run build` exits 0 with no TypeScript or Vite errors.

- [ ] **Step 5: Visual inspection via `ui-screenshot` (optional if fixture covers sidebar, otherwise skip with note)**

Check available screenshot fixtures (`cd desktop && npm run shot -- --help` or list fixtures). If a sidebar fixture exists, capture and inspect dark & light themes to confirm selected rows show crisp `rounded-lg` corners matching workspace headers without clipping or horizontal scrollbar.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "style(desktop): round selected sidebar thread and kanban rows"
```
