# 侧栏会话分组框缩进对齐 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Align merged session group boxes (`data-group-box`) in `ThreadSidebar` with sibling session rows in both top-level workspaces (`ml-7`) and linked child workspaces (`ml-12`), and give member rows inside a group box a compact relative indent (`pl-5`) so margins do not double-stack.

**Architecture:** `renderGroupBox` chooses its left margin (`ml-7` for `indentLevel === 0`, `ml-12` for `indentLevel === 2`) to match sibling `renderThread` rows (`pl-7` / `pl-12`). `renderThread` accepts an optional `inGroupBox?: boolean` flag that applies `pl-5` instead of full-width sidebar indentation (`pl-10` / `pl-12`) when rendering rows inside a group box.

**Tech Stack:** React, TypeScript, Tailwind CSS, Vitest, React Testing Library (`desktop/`).

## Global Constraints

- Only touch `desktop/src/components/ThreadSidebar.tsx`, `desktop/src/components/ThreadSidebar.test.tsx`, and `docs/project-management/desktop.md`.
- Preserve existing indentation for pinned rows (`pl-3`), direct top-level rows (`pl-7`), kanban entry & kanban session toggle (`pl-7`), kanban session rows (`pl-10`), and linked-child direct rows (`pl-12`).
- Preserve all group box behaviors: expand/collapse, inline rename/description edit, drag-and-drop into/out of groups, context menu delete, and forced expansion during search.
- Follow TDD: add failing tests first, verify failure, implement minimal fix, verify tests and typecheck pass.

---

### Task 1: Align group box margin and inner member row indentation

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:1165-1365`
- Test: `desktop/src/components/ThreadSidebar.test.tsx:1751-1800`
- Modify: `docs/project-management/desktop.md`

**Interfaces:**
- Consumes: existing `renderGroupBox(workspace, group, members, indentLevel: 0 | 2)` and `renderThread(thread, opts)` inside `ThreadSidebar.tsx`.
- Produces: `renderThread` option `inGroupBox?: boolean` (default `false`); group box container uses `ml-7 mr-2` (top-level) or `ml-12 mr-2` (linked child); member rows inside a group box use `pl-5`.

- [ ] **Step 1: Write the failing tests in `desktop/src/components/ThreadSidebar.test.tsx`**

In `desktop/src/components/ThreadSidebar.test.tsx`, inside `describe("会话分组框", () => { ... })` right after the test `"归组会话在目录里只出现一次（不再单列），未归组的仍单列"` (around line 1793), add two tests:

```tsx
  it("主项目分组框左外边距与直属会话行对齐，框内成员使用框内相对缩进", () => {
    const { container, getByLabelText } = renderSidebar({ groups: boxGroups });
    const box = container.querySelector<HTMLElement>('[data-group-box="grp-1"]')!;
    const directRow = container.querySelector<HTMLElement>('[data-thread-row="a"]')!;
    expect(directRow.className).toContain("pl-7");
    expect(box.className).toContain("ml-7");
    expect(box.className).toContain("mr-2");
    expect(box.className).not.toContain("mx-2");

    fireEvent.click(getByLabelText("展开分组 登录模块"));
    const memberRow = container.querySelector<HTMLElement>('[data-thread-row="b"]')!;
    expect(memberRow.className).toContain("pl-5");
    expect(memberRow.className).not.toContain("pl-10");
    expect(memberRow.className).not.toContain("pl-12");
  });

  it("附属目录分组框左外边距与附属目录会话行对齐，框内成员不重复叠加缩进", () => {
    const linkedGroups: WorkspaceGroup[] = [
      {
        workspace: "/work/parent",
        exists: true,
        threads: [thread("p1", "P1", "/work/parent")],
      },
      {
        workspace: "/work/child",
        exists: true,
        threads: [
          { ...thread("c1", "C1", "/work/child"), updated_at: 30 },
          { ...thread("c2", "C2", "/work/child"), updated_at: 20 },
          { ...thread("c3", "C3", "/work/child"), updated_at: 10 },
        ],
        groups: [{ id: "grp-child", name: "子目录组", description: "", threadIds: ["c2", "c3"] }],
      },
    ];
    const linkedWorkspaces: WorkspaceInfo[] = [
      { path: "/work/parent", exists: true },
      { path: "/work/child", exists: true, linked_to: "/work/parent" },
    ];
    const { container, getByLabelText } = renderSidebar({
      groups: linkedGroups,
      workspaces: linkedWorkspaces,
    });
    const childDirect = container.querySelector<HTMLElement>('[data-thread-row="c1"]')!;
    const childBox = container.querySelector<HTMLElement>('[data-group-box="grp-child"]')!;
    expect(childDirect.className).toContain("pl-12");
    expect(childBox.className).toContain("ml-12");
    expect(childBox.className).toContain("mr-2");
    expect(childBox.className).not.toContain("mx-2");

    fireEvent.click(getByLabelText("展开分组 子目录组"));
    const memberRow = container.querySelector<HTMLElement>('[data-thread-row="c2"]')!;
    expect(memberRow.className).toContain("pl-5");
    expect(memberRow.className).not.toContain("pl-12");
  });
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "分组框左外边距"
```
Expected: FAIL — `box.className` contains `"mx-2"` instead of `"ml-7"` / `"ml-12"`, and `memberRow.className` contains `"pl-10"` / `"pl-12"` instead of `"pl-5"`.

- [ ] **Step 3: Implement the alignment fix in `desktop/src/components/ThreadSidebar.tsx`**

1. In `renderGroupBox` (around line 1186), compute the left/right margin from `indentLevel` and replace `mx-2 my-1`:
```tsx
    // 与同级普通会话左起点对齐：主项目直属行 pl-7 → 框 ml-7；附属目录行 pl-12 → 框 ml-12。
    const boxMargin = indentLevel === 2 ? "ml-12 mr-2 my-1" : "ml-7 mr-2 my-1";
```
And on the root `<div>` of `renderGroupBox`:
```tsx
        className={`${boxMargin} rounded-md border ${
          groupDropTarget === group.id
            ? "border-fg-subtle bg-raised/40 ring-1 ring-fg-subtle"
            : "border-line-strong"
        }`}
```
2. In `renderGroupBox` where members are rendered (around line 1296), pass `inGroupBox: true`:
```tsx
        {boxExpanded &&
          members.map((t) =>
            renderThread(t, { rowAttr: "group", indentLevel, inGroupBox: true }),
          )}
```
3. In `renderThread` (around line 1323), add `inGroupBox?: boolean` to `opts` and update `indent`:
```tsx
      /** 位于分组框内部：框本身已用 ml-7 / ml-12 对齐同级会话，成员只需相对框内左缘缩进一档（pl-5）。 */
      inGroupBox?: boolean;
```
```tsx
    // 缩进逐档递增，与工作区组头（mx-1 + px-2 + caret + folder icon ≈ 28px）对齐：
    // 0→pl-7（直属会话，落在文件夹图标起点）、1→pl-10（看板会话）、
    // 2→pl-12（附属根内会话）；分组框内成员用相对框内的 pl-5（框已用 ml-7 / ml-12 对齐）；
    // 置顶区没有工作区头，保持 pl-3。
    const indent =
      opts.rowAttr === "pinned"
        ? "pl-3"
        : opts.inGroupBox
          ? "pl-5"
          : opts.indentLevel === 2
            ? "pl-12"
            : opts.indentLevel === 1
              ? "pl-10"
              : "pl-7";
```

- [ ] **Step 4: Run tests and typecheck to verify everything passes**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run src/components/ThreadSidebar.test.tsx
```
Expected: `tsc` exits 0 with no errors; all tests in `ThreadSidebar.test.tsx` (including both new tests) PASS.

- [ ] **Step 5: Update project progress doc**

In `docs/project-management/desktop.md`, find the entry for `侧栏会话分组框` (around line 429) and append a brief note recording the alignment rule (`ml-7` / `ml-12` for group boxes, `pl-5` for inner member rows) and the new regression tests (`主项目分组框左外边距与直属会话行对齐` / `附属目录分组框左外边距与附属目录会话行对齐`).

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx docs/project-management/desktop.md
git commit -m "fix(desktop): align session group box indentation with sibling threads"
```
