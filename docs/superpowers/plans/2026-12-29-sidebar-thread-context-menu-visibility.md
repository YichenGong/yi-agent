# Sidebar Thread Context Menu Visibility Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Restore visibility and outside-click dismissal of sidebar thread context menus and lead avatar popovers that were clipped by `[data-thread-row] { content-visibility: auto }`, while preserving the off-screen rendering optimization for all closed rows.

**Architecture:** Track whether a thread row currently hosts an open `Popover` (`isThreadMenuOpen || isAvatarMenuOpen`) and expose it as `data-row-popover-open=""` on `[data-thread-row]`. Override `content-visibility: visible; contain-intrinsic-size: auto none;` for `[data-thread-row][data-row-popover-open]` in `desktop/src/index.css` so `paint`/`layout` containment is lifted only for the active row, keeping off-screen rows optimized and keeping `z-10`/`z-20` popovers above sibling rows.

**Tech Stack:** TypeScript, React, Tailwind CSS, Vitest, Testing Library (`desktop/`).

## Global Constraints

- Scope limited to `desktop/src/components/ThreadSidebar.tsx`, `desktop/src/index.css`, and `desktop/src/components/ThreadSidebar.test.tsx`.
- Do NOT rewrite `Popover` to use `createPortal` or change context menu items / multi-select semantics.
- Do NOT remove `content-visibility: auto` from closed `[data-thread-row]` elements.
- Do NOT add a `z-index` to `[data-thread-row][data-row-popover-open]` (keep `z-index: auto` so inner `z-10` backdrop and `z-20` menu participate in the parent stacking context above sibling rows).
- Follow conventional commits (first line <= 72 chars, no `Co-Authored-By`).

---

### Task 1: Expose `data-row-popover-open` on active `[data-thread-row]` in `ThreadSidebar`

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:1510-1535`
- Test: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: existing `isThreadMenuOpen`, `isLead`, `onSetLeadAvatar`, `avatarMenuId`, `thread.thread_id` inside `renderThread` in `desktop/src/components/ThreadSidebar.tsx`.
- Produces: DOM attribute `data-row-popover-open=""` on `<div data-thread-row={thread.thread_id}>` whenever `isThreadMenuOpen || (isLead && Boolean(onSetLeadAvatar) && avatarMenuId === thread.thread_id)` is true, and omitted otherwise.

- [ ] **Step 1: Write the failing unit tests in `desktop/src/components/ThreadSidebar.test.tsx`**

Locate the end of the `describe("ThreadSidebar 多选右键菜单", ...)` block in `desktop/src/components/ThreadSidebar.test.tsx` (around line 3090, right after the test `"置顶且在组框里的会话，右键其中一行只弹出一个菜单"`). Add the following tests inside that `describe` block (or a dedicated `describe("ThreadSidebar 行内浮层 containment 豁免标记", ...)` right after it):

```tsx
describe("ThreadSidebar 行内浮层 containment 豁免标记", () => {
  it("打开会话右键菜单或键盘触发菜单时仅目标行带 data-row-popover-open，关闭后移除", () => {
    const groups: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        groups: [],
        threads: [
          { thread_id: "a", title: "A", updated_at: 300, pinned: true },
          { thread_id: "b", title: "B", updated_at: 200 },
        ],
      },
    ];
    const pinned: ThreadSummary[] = [{ thread_id: "a", title: "A", updated_at: 300, pinned: true }];

    const { container } = renderSidebar({ groups, pinned });
    const pinnedRowA = container.querySelector<HTMLElement>('[data-pinned-row][data-thread-row="a"]')!;
    const groupRowA = container.querySelector<HTMLElement>('[data-group-row][data-thread-row="a"]')!;
    const rowB = container.querySelector<HTMLElement>('[data-group-row][data-thread-row="b"]')!;

    // 初始状态均不带标记
    expect(pinnedRowA.hasAttribute("data-row-popover-open")).toBe(false);
    expect(groupRowA.hasAttribute("data-row-popover-open")).toBe(false);
    expect(rowB.hasAttribute("data-row-popover-open")).toBe(false);

    // 右键置顶区 A：仅置顶区 A 带标记，分组区 A 与 B 均不带
    fireEvent.contextMenu(pinnedRowA);
    expect(pinnedRowA.hasAttribute("data-row-popover-open")).toBe(true);
    expect(groupRowA.hasAttribute("data-row-popover-open")).toBe(false);
    expect(rowB.hasAttribute("data-row-popover-open")).toBe(false);

    // 点击遮罩关闭菜单：标记移除
    fireEvent.click(container.querySelector<HTMLElement>("[data-thread-menu-overlay]")!);
    expect(pinnedRowA.hasAttribute("data-row-popover-open")).toBe(false);

    // 键盘 Enter 打开行 B 的菜单：仅 B 带标记；按 Escape 关闭后移除
    fireEvent.keyDown(rowB, { key: "Enter" });
    expect(rowB.hasAttribute("data-row-popover-open")).toBe(true);
    expect(pinnedRowA.hasAttribute("data-row-popover-open")).toBe(false);

    fireEvent.keyDown(window, { key: "Escape" });
    expect(rowB.hasAttribute("data-row-popover-open")).toBe(false);
  });

  it("组长行打开头像选择器时带 data-row-popover-open，关闭后移除", () => {
    const groups: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        groups: [],
        threads: [
          { thread_id: "lead-1", title: "组长", updated_at: 300, kind: "lead" },
          { thread_id: "t-1", title: "普通会话", updated_at: 200 },
        ],
      },
    ];
    const onSetLeadAvatar = vi.fn();

    const { container } = renderSidebar({
      groups,
      leadAgentEnabled: true,
      onSetLeadAvatar,
    });
    const leadRow = container.querySelector<HTMLElement>('[data-thread-row="lead-1"]')!;
    const normalRow = container.querySelector<HTMLElement>('[data-thread-row="t-1"]')!;

    expect(leadRow.hasAttribute("data-row-popover-open")).toBe(false);
    expect(normalRow.hasAttribute("data-row-popover-open")).toBe(false);

    const avatarBtn = leadRow.querySelector<HTMLButtonElement>('button[aria-haspopup="dialog"]')!;
    fireEvent.click(avatarBtn);
    expect(leadRow.hasAttribute("data-row-popover-open")).toBe(true);
    expect(normalRow.hasAttribute("data-row-popover-open")).toBe(false);

    fireEvent.keyDown(window, { key: "Escape" });
    expect(leadRow.hasAttribute("data-row-popover-open")).toBe(false);
  });
});
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "行内浮层 containment 豁免标记"
```
Expected: FAIL because `data-row-popover-open` is not yet rendered on `[data-thread-row]`.

- [ ] **Step 3: Implement `data-row-popover-open` in `desktop/src/components/ThreadSidebar.tsx`**

In `desktop/src/components/ThreadSidebar.tsx` inside `renderThread` (around lines 1511-1531), compute `isAvatarMenuOpen` and `hasOpenRowPopover` and spread the attribute onto `<div data-thread-row={thread.thread_id}>`:

```tsx
    const isLead = opts.isLead === true;
    const rowKind: "group" | "pinned" = opts.rowAttr === "pinned" ? "pinned" : "group";
    const isThreadMenuOpen =
      menu?.kind === "thread" &&
      menu.anchorId === thread.thread_id &&
      menu.anchorRowKind === rowKind &&
      threadMenuState !== null &&
      threadMenuState.count > 0;
    const isAvatarMenuOpen =
      isLead && Boolean(onSetLeadAvatar) && avatarMenuId === thread.thread_id;
    const hasOpenRowPopover = isThreadMenuOpen || isAvatarMenuOpen;
    const dataAttr =
      rowKind === "pinned" ? { "data-pinned-row": "" } : { "data-group-row": "" };
    // 「移出分组」的落点只认会话行：拖动一批组内成员时，悬停到框外任意一行都能
    // 松手移出。置顶行不做落点——它自己的拖拽是重排，两套语义别混。
    const canAcceptGroupDrop = dragPayload !== null && !dragging;
    return (
      <div
        key={thread.thread_id}
        {...dataAttr}
        {...(isLead ? { "data-lead-row": "" } : {})}
        {...(hasOpenRowPopover ? { "data-row-popover-open": "" } : {})}
        data-thread-row={thread.thread_id}
```

- [ ] **Step 4: Run tests to verify they pass**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "行内浮层 containment 豁免标记"
```
Expected: PASS (2 tests passed).

- [ ] **Step 5: Commit Task 1**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "fix(desktop): mark thread row when inner popover is open"
```

---

### Task 2: Lift `content-visibility: auto` on `[data-thread-row][data-row-popover-open]` and add CSS contract test

**Files:**
- Modify: `desktop/src/index.css:574-585`
- Test: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: `data-row-popover-open` attribute produced by Task 1 on `[data-thread-row]`.
- Produces: CSS rule `[data-thread-row][data-row-popover-open]` setting `content-visibility: visible; contain-intrinsic-size: auto none;` immediately after `[data-thread-row]` in `desktop/src/index.css`.

- [ ] **Step 1: Write the failing CSS contract test in `desktop/src/components/ThreadSidebar.test.tsx`**

At the top of `desktop/src/components/ThreadSidebar.test.tsx`, import `readFileSync` from `"node:fs"` and `resolve` from `"node:path"` (if not already imported). Inside `describe("ThreadSidebar 行内浮层 containment 豁免标记", ...)`, add:

```tsx
  it("index.css 对开启 content-visibility: auto 的会话行提供 data-row-popover-open 豁免", () => {
    const css = readFileSync(resolve(__dirname, "../index.css"), "utf8");
    expect(css).toMatch(
      /\[data-thread-row\]\s*\{[^}]*content-visibility:\s*auto\s*;/,
    );
    expect(css).toMatch(
      /\[data-thread-row\]\[data-row-popover-open\]\s*\{[^}]*content-visibility:\s*visible\s*;/,
    );
  });
```

- [ ] **Step 2: Run the CSS contract test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "index.css 对开启 content-visibility"
```
Expected: FAIL because `[data-thread-row][data-row-popover-open]` is not yet in `desktop/src/index.css`.

- [ ] **Step 3: Add the CSS override rule in `desktop/src/index.css`**

In `desktop/src/index.css` immediately after lines 580-583 (`[data-thread-row] { ... }`), add:

```css
/*
 * 会话行内渲染了两个锚定 Popover（右键菜单 `data-thread-menu` 与组长头像选择器），
 * 它们用 `absolute top-full` 展开在行盒外、用 `fixed inset-0` 遮罩覆盖视口。
 * `content-visibility: auto` 即使在视口内也会施加 `layout style paint` containment，
 * 会直接裁剪溢出内容并将 `fixed` 包含块锁在单行内。打开任一行内浮层时切回
 * `visible` 解除 containment，其余未展开的屏外行仍保留跳过布局/绘制的收益。
 */
[data-thread-row][data-row-popover-open] {
  content-visibility: visible;
  contain-intrinsic-size: auto none;
}
```

- [ ] **Step 4: Run full `ThreadSidebar` test suite, typecheck, and build**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx && npm run typecheck && npm run build
```
Expected: All tests in `ThreadSidebar.test.tsx` PASS, `typecheck` exits 0, and `build` exits 0.

- [ ] **Step 5: Commit Task 2**

```bash
git add desktop/src/index.css desktop/src/components/ThreadSidebar.test.tsx
git commit -m "fix(desktop): lift content-visibility containment when thread row popover opens"
```

---

### Verification Checklist

Before declaring the card complete (`awaiting_merge`):
1. Run `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx` — all tests pass.
2. Run `cd desktop && npm run typecheck && npm run build` — zero errors.
3. Confirm `desktop/src/index.css` still keeps `content-visibility: auto` on `[data-thread-row]` and overrides it to `content-visibility: visible` on `[data-thread-row][data-row-popover-open]` without adding `z-index`.
4. Run repository CI gate (`cd yi-agent-rs && just ci-fast` or `just ci` as required before merge).
