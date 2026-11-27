# 灵动岛点击后展开所在目录并在侧栏展示该会话 — 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 从侧栏外部（灵动岛、看板卡片、审批横幅、fork）选中一条会话时，侧栏自动清空搜索、展开该会话所在的全部折叠层、滚动到该行并标记为当前会话。

**Architecture:** `App.selectThread` 增加显式 `reveal?: boolean` 选项，命中时递增 `nonce` 并写入 `revealRequest` state，经 prop 传给 `ThreadSidebar`。侧栏用两阶段状态机处理：阶段 1（`useEffect`）清干扰态 + 按渲染规则展开折叠层 + 登记 `pendingScroll`；阶段 2（`useLayoutEffect`）在 commit 后的 DOM 里量位置并写 `container.scrollTop`。全程不写 `localStorage`、不引入 Context、不用 `scrollIntoView()`。

**Tech Stack:** React 18 函数组件 + hooks、TypeScript、Vitest + jsdom + @testing-library/react、Tauri 2（`@tauri-apps/api/event`）。

**设计文档:** `docs/superpowers/specs/2026-11-27-island-reveal-thread-design.md`

## Global Constraints

- 触发入口**只有四处**，全部显式传 `reveal: true`：`island://open-thread` 监听、`ProjectKanban onOpenThread`、`ApprovalBanner onJump`、`forkThread`。
- **绝不**用「`currentId` 变了就展开」推断来源；冷启动缓存预填、握手重连重选、删除兜底、各类重试路径一律不传 `reveal`。
- 展开**只增不减**：只 `delete` 收起集合、只 `add` 展开集合、只 `set(false)`；绝不朝"收起"方向写。
- 四个折叠开关名称与极性不可混淆：`collapsed`（workspace，含 = 收起）、`boardCollapsed`（workspace，**含 = 展开**）、`expandedGroups`（group id，含 = 展开）、`pinnedCollapsed`（boolean，`true` = 收起）。
- 滚动**只写侧栏滚动容器**的 `scrollTop`，禁止 `scrollIntoView()`（`hooks/useTraceScroll.ts:247` 有先例说明它会卷走外层主对话）。
- 行定位用 `getAttribute("data-thread-row") === threadId` 逐个比对，不用模板字符串拼 CSS 选择器。
- 当前行标记用 `aria-current={active ? "true" : undefined}`，与 `ProcessRail.tsx:100` / `SubagentRail.tsx:158` 一致；看板行保持 `"page"` 不变。
- 不改 Rust 侧（`desktop/src-tauri/`）、不动侧栏折叠状态的持久化、不加键盘上下行导航。
- 前端命令：`cd desktop && npx vitest run <file>`、`npx tsc --noEmit`、`npm test`。

---

## 文件结构

| 文件 | 责任 | 动作 |
|---|---|---|
| `desktop/src/components/ThreadSidebar.tsx` | 新增 `revealRequest` prop、两阶段揭示状态机、`scrollRef`、`aria-current` | 修改 |
| `desktop/src/components/ThreadSidebar.test.tsx` | 覆盖展开分支、滚动、nonce 去重、多选清理、`aria-current` | 修改 |
| `desktop/src/App.tsx` | `selectThread` 的 `reveal` 选项、`revealRequest` state、四处调用点、prop 透传 | 修改 |
| `desktop/src/App.test.tsx` | 新增 `@tauri-apps/api/event` mock；覆盖灵动岛触发与断线重连不触发 | 修改 |
| `docs/project-management/desktop.md` | 灵动岛点击契约补「展开 + 滚动 + 高亮」；新增 feature 行 | 修改 |
| `docs/project-management/README.md` | 按 `desktop.md` 实测校准 desktop 计数（`155 / 183` → `156 / 184`），追加 spec/plan 链接 | 修改 |
| `docs/bug-list.md` | 新增已修复条目 | 修改 |

---

### Task 1: ThreadSidebar — `revealRequest` prop 与阶段 1 展开

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:1`（import）、`:182-183`（解构默认值）、`:272-273`（prop 类型）、`:329` 之后（新增 state/ref）、`:1494` 之后（新增阶段 1 effect）
- Test: `desktop/src/components/ThreadSidebar.test.tsx`（文件末尾新增 describe）

**Interfaces:**
- Consumes: 既有 `groups`、`pinned`、`workspaceOfThread`（`:798`）、`groupsForThread`（`:809`）、`leadId`（`:1417`）、`setQuery`、`setSelected`、`setSelectionAnchor`、`setMenu`、`setNewMenuOpen`、`setEditingId`。
- Produces:
  - prop `revealRequest?: { threadId: string; nonce: number } | null`（默认 `null`）
  - state `pendingScroll: { threadId: string; nonce: number } | null`（Task 2 消费）
  - ref `lastRevealNonceRef: MutableRefObject<number | null>`
  - ref `scrollRef: MutableRefObject<HTMLDivElement | null>`（Task 2 消费）

- [ ] **Step 1: 写失败测试**

追加到 `desktop/src/components/ThreadSidebar.test.tsx` 末尾（`describe("ThreadSidebar")` 之外新建一个 describe，避免影响既有用例）：

```tsx
describe("ThreadSidebar reveal（侧栏外部导航）", () => {
  const reveal = (threadId: string, nonce = 1) => ({ threadId, nonce });

  it("展开被收起目录并让目标行出现", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    // 先收起 projA（其下是 alpha-thread / id=1）。
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1") })} />);

    expect(container.querySelector('[data-thread-row="1"]')).not.toBeNull();
  });

  it("展开默认收起的「驱动会话」小节（该 Set 是反极性）", () => {
    const driverGroups: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [{ ...thread("d1", "driver-thread", "/work/projA"), driver_ref: "kanban" }],
      },
    ];
    const { container, rerender } = renderSidebar({ groups: driverGroups, currentId: null });
    // 默认收起：行不在 DOM 里。
    expect(container.querySelector('[data-thread-row="d1"]')).toBeNull();

    rerender(
      <ThreadSidebar
        {...sidebarProps({ groups: driverGroups, currentId: "d1", revealRequest: reveal("d1") })}
      />,
    );

    expect(container.querySelector('[data-thread-row="d1"]')).not.toBeNull();
  });

  it("展开折叠的组框让成员行出现", () => {
    const grouped: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [thread("1", "alpha-thread", "/work/projA")],
        groups: [{ id: "grp-1", name: "登录模块", description: "", threadIds: ["1"] }],
      },
    ];
    const { container, rerender } = renderSidebar({ groups: grouped, currentId: null });
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    rerender(
      <ThreadSidebar
        {...sidebarProps({ groups: grouped, currentId: "1", revealRequest: reveal("1") })}
      />,
    );

    expect(container.querySelector('[data-thread-row="1"]')).not.toBeNull();
  });

  it("置顶分区被收起时展开它", () => {
    const p = pinnedThread("9", "pinned-nine");
    const { container, rerender } = renderSidebar({ pinned: [p], currentId: null });
    fireEvent.click(container.querySelector('[aria-label="Collapse pinned"]')!);
    expect(container.querySelector('[data-pinned-row]')).toBeNull();

    rerender(
      <ThreadSidebar {...sidebarProps({ pinned: [p], currentId: "9", revealRequest: reveal("9") })} />,
    );

    expect(container.querySelector('[data-pinned-row]')).not.toBeNull();
  });

  it("清空搜索让被过滤掉的目标行重新出现", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    fireEvent.change(container.querySelector('input[type="search"]')!, {
      target: { value: "no-such-thing" },
    });
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1") })} />);

    expect(container.querySelector('[data-thread-row="1"]')).not.toBeNull();
  });

  it("同一个 nonce 不重复展开（去重），新 nonce 才重跑", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 1) })} />);
    // 用户手动收起，同 nonce 不应把它重新展开。
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 1) })} />);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 2) })} />);
    expect(container.querySelector('[data-thread-row="1"]')).not.toBeNull();
  });

  it("revealRequest 为 null 时不改变折叠状态", () => {
    const { container } = renderSidebar({ currentId: "1", revealRequest: null });
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();
  });

  it("多选态被清空，目标行不会被旧多选的 ring 盖过", () => {
    const { container, rerender } = renderSidebar({ currentId: "1" });
    // Cmd+点 beta-thread（id=2）进入多选：选择条出现。
    fireEvent.click(container.querySelector('[data-thread-row="2"]')!, { metaKey: true });
    expect(container.querySelector("[data-selection-bar]")).not.toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "2", revealRequest: reveal("2") })} />);

    expect(container.querySelector("[data-selection-bar]")).toBeNull();
  });

  it("行内重命名进行中收到 revealRequest 时退出重命名态", () => {
    const { container, rerender } = renderSidebar({ currentId: "1" });
    fireEvent.doubleClick(screen.getByText("alpha-thread"));
    expect(container.querySelector("[data-rename-input]")).not.toBeNull();

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "2", revealRequest: reveal("2") })} />);

    expect(container.querySelector("[data-rename-input]")).toBeNull();
  });

  it("组长行与未知 threadId 收到 revealRequest 时不报错、不误展开无关折叠目录", () => {
    const leadGroups: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [
          { ...thread("lead-1", "lead-thread", "/work/projA"), role: "lead" },
          thread("1", "alpha-thread", "/work/projA"),
        ],
      },
    ];
    const { container, rerender } = renderSidebar({ groups: leadGroups, currentId: null });
    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    // 组长行常显在顶部，不应展开被收起的 projA 目录。
    rerender(
      <ThreadSidebar
        {...sidebarProps({
          groups: leadGroups,
          currentId: "lead-1",
          revealRequest: reveal("lead-1", 1),
        })}
      />,
    );
    expect(container.querySelector('[data-lead-row]')).not.toBeNull();
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();

    // 未知 threadId 静默跳过，同样不展开无关目录。
    rerender(
      <ThreadSidebar
        {...sidebarProps({
          groups: leadGroups,
          currentId: "lead-1",
          revealRequest: reveal("missing-id", 2),
        })}
      />,
    );
    expect(container.querySelector('[data-thread-row="1"]')).toBeNull();
  });
});
```

> 搜索框的真实标记是 `input[type="search"][aria-label="搜索会话"]`（`ThreadSidebar.tsx:1868-1869`）；多选条是 `[data-selection-bar]`（`:1792`）；组框折叠按钮的 `aria-label` 是 `${expanded ? "折叠" : "展开"}分组 ${group.name}`（`:886`）。

- [ ] **Step 2: 运行测试确认失败**

```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "ThreadSidebar reveal"
```

Expected: FAIL，`revealRequest` 未被组件接受（TypeScript 报错 / 折叠状态未变），至少 5 条用例红。

- [ ] **Step 3: 加 prop 与状态**

`desktop/src/components/ThreadSidebar.tsx:1` 增加 `useLayoutEffect`：

```tsx
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
```

解构默认值（`:182` 之后，紧跟 `leadAgentEnabled = true,`）：

```tsx
  leadAgentEnabled = true,
  revealRequest = null,
```

prop 类型（`:272` 的注释块之后、`}) {` 之前）：

```tsx
  /**
   * 侧栏外部导航（灵动岛点击 / 看板卡片 / 审批横幅 / fork）的一次性请求：
   * 把该会话所在的折叠层全部展开、清掉搜索与多选、滚到该行。
   *
   * `nonce` 必需：再次点开同一条会话时 `threadId` 不变，没有它就不会重跑。
   * 缺省 `null`：既有用法（含全部既有测试）行为逐字节不变。
   */
  revealRequest?: { threadId: string; nonce: number } | null;
```

状态与 ref（`:329` 的 `expandedGroups` 之后）：

```tsx
  // 外部导航的两阶段揭示：阶段 1 展开折叠层并登记本状态，阶段 2 在 DOM
  // 提交后量位置并滚动。`pendingScroll` 自身是 state，所以即使一个折叠
  // 开关都没变（目录本来就展开），也保证有一次 commit 后的测量机会。
  const [pendingScroll, setPendingScroll] = useState<{
    threadId: string;
    nonce: number;
  } | null>(null);
  const lastRevealNonceRef = useRef<number | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
```

- [ ] **Step 4: 加阶段 1 effect**

放在 `:1494`（`pinnedCollapsedNow`）之后。此位置在 `leadId`、`workspaceOfThread`、`groupsForThread` 全部定义之后，不踩 TDZ：

```tsx
  // 阶段 1：只在这里写折叠与干扰态。展开**只增不减**——只从收起集合里摘、
  // 只往展开集合里加、只置 false，绝不把用户刚展开的东西关掉。
  useEffect(() => {
    if (revealRequest === null) return;
    if (lastRevealNonceRef.current === revealRequest.nonce) return;
    lastRevealNonceRef.current = revealRequest.nonce;
    const threadId = revealRequest.threadId;

    // 清干扰态：搜索会把目标行过滤掉，多选会让旧行的 ring 盖过当前行，
    // 打开的菜单会挡住行本身，未退出的行内重命名会拦截后续点击。
    setQuery("");
    setSelected(new Set());
    setSelectionAnchor(null);
    setMenu(null);
    setNewMenuOpen(false);
    setEditingId(null);

    const isLead = leadId !== null && threadId === leadId;
    // 组长行常显在列表最顶部：没有折叠层可展开。
    if (isLead) {
      setPendingScroll({ threadId, nonce: revealRequest.nonce });
      return;
    }

    const inPinned = pinned.some((t) => t.thread_id === threadId);
    const owner = workspaceOfThread(threadId);
    const boxes = groupsForThread(threadId);
    const summary =
      pinned.find((t) => t.thread_id === threadId) ??
      groups.flatMap((g) => g.threads).find((t) => t.thread_id === threadId) ??
      null;

    // ① 置顶分区
    if (inPinned) setPinnedCollapsed(false);

    // ② 组框：目录与框本身是两个键，都要展开。与渲染同构——置顶但在框里的
    //    会话在 Pinned 区与框内各出现一次，必须两处都可见。
    for (const { workspace, group } of boxes) {
      setCollapsed((prev) => {
        if (!prev.has(workspace)) return prev;
        const next = new Set(prev);
        next.delete(workspace);
        return next;
      });
      setExpandedGroups((prev) => {
        if (prev.has(group.id)) return prev;
        const next = new Set(prev);
        next.add(group.id);
        return next;
      });
    }

    // ③ 驱动会话：只有未置顶的才由「驱动会话」小节渲染（那里过滤 !t.pinned），
    //    置顶的只在 Pinned 区出现，故不展开该小节。
    if (!inPinned && summary?.driver_ref) {
      if (owner !== null) {
        setCollapsed((prev) => {
          if (!prev.has(owner)) return prev;
          const next = new Set(prev);
          next.delete(owner);
          return next;
        });
        setBoardCollapsed((prev) => {
          if (prev.has(owner)) return prev;
          const next = new Set(prev);
          next.add(owner);
          return next;
        });
      }
    }

    // ④ 普通会话（未置顶、非驱动、不在任何组框里）：只展开所在目录。
    if (!inPinned && !summary?.driver_ref && boxes.length === 0 && owner !== null) {
      setCollapsed((prev) => {
        if (!prev.has(owner)) return prev;
        const next = new Set(prev);
        next.delete(owner);
        return next;
      });
    }

    setPendingScroll({ threadId, nonce: revealRequest.nonce });
  }, [revealRequest, pinned, groups, leadId, workspaceOfThread, groupsForThread]);
```

- [ ] **Step 5: 运行测试确认通过**

```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "ThreadSidebar reveal"
```

Expected: PASS（10 条，均为展开/清干扰态/边界断言，不含滚动）。

- [ ] **Step 6: 确认既有用例未回归**

```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx
```

Expected: 全部 PASS（既有折叠/搜索/拖拽用例一条不红）。

- [ ] **Step 7: 提交**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): 侧栏接受 revealRequest 并展开目标会话的折叠层"
```

---

### Task 2: ThreadSidebar — 阶段 2 滚动

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:1494` 之后（新增 `useLayoutEffect`）、`:1962`（滚动容器挂 `ref`）
- Test: `desktop/src/components/ThreadSidebar.test.tsx`（Task 1 的 describe 内追加）

**Interfaces:**
- Consumes: Task 1 的 `pendingScroll`、`scrollRef`、`revealRequest`。
- Produces: 无新增导出；行为契约是「commit 后滚动侧栏容器，不碰任何其他滚动容器」。

- [ ] **Step 1: 写失败测试**

在 Task 1 的 `describe("ThreadSidebar reveal（侧栏外部导航）")` 内追加（jsdom 矩形全 0，故需打桩）：

```tsx
  /** jsdom 的 rect 恒为 0；给滚动容器与目标行各打一份真矩形。 */
  function stubScrollGeometry(
    container: HTMLElement,
    row: HTMLElement,
    box: { top: number; height: number },
    rowTop: number,
    rowHeight = 32,
  ) {
    const scroller = container.querySelector<HTMLElement>(".overflow-y-auto")!;
    scroller.getBoundingClientRect = () =>
      ({
        top: box.top,
        bottom: box.top + box.height,
        height: box.height,
        left: 0,
        right: 200,
        width: 200,
        x: 0,
        y: box.top,
        toJSON: () => ({}),
      }) as DOMRect;
    row.getBoundingClientRect = () =>
      ({
        top: rowTop,
        bottom: rowTop + rowHeight,
        height: rowHeight,
        left: 0,
        right: 200,
        width: 200,
        x: 0,
        y: rowTop,
        toJSON: () => ({}),
      }) as DOMRect;
    return scroller;
  }

  it("目标行在视口下方时把侧栏滚下去", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1") })} />);

    const row = container.querySelector<HTMLElement>('[data-thread-row="1"]')!;
    const scroller = stubScrollGeometry(container, row, { top: 0, height: 400 }, 500);
    (scroller as HTMLElement).scrollTop = 100;

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 2) })} />);

    // 行底 532 超出容器底 400 → 向下滚 132。
    expect((container.querySelector(".overflow-y-auto") as HTMLElement).scrollTop).toBe(232);
  });

  it("目标行已完整可见时不改变滚动位置", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1") })} />);

    const row = container.querySelector<HTMLElement>('[data-thread-row="1"]')!;
    const scroller = stubScrollGeometry(container, row, { top: 0, height: 400 }, 100);
    scroller.scrollTop = 100;

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 2) })} />);

    expect((container.querySelector(".overflow-y-auto") as HTMLElement).scrollTop).toBe(100);
  });

  it("目录本来就没折叠时仍然会滚动（不依赖折叠态变化触发重渲染）", () => {
    // 不做任何折叠操作，直接 reveal：四个折叠态一个都没变。
    const { container, rerender } = renderSidebar({
      currentId: "1",
      revealRequest: reveal("1"),
    });
    const row = container.querySelector<HTMLElement>('[data-thread-row="1"]')!;
    // 容器顶 100、行顶 20：行在视口上方 80。初始 scrollTop 200。
    const scroller = stubScrollGeometry(container, row, { top: 100, height: 400 }, 20);
    scroller.scrollTop = 200;

    // 只换 nonce，折叠态依旧一个都不变。
    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 2) })} />);

    expect((container.querySelector(".overflow-y-auto") as HTMLElement).scrollTop).toBe(120);
  });

  it("行比容器还高时对齐顶部", () => {
    const { container, rerender } = renderSidebar({ currentId: null });
    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1") })} />);

    const row = container.querySelector<HTMLElement>('[data-thread-row="1"]')!;
    const scroller = stubScrollGeometry(container, row, { top: 0, height: 100 }, 300, 400);
    scroller.scrollTop = 0;

    rerender(<ThreadSidebar {...sidebarProps({ currentId: "1", revealRequest: reveal("1", 2) })} />);

    expect((container.querySelector(".overflow-y-auto") as HTMLElement).scrollTop).toBe(300);
  });
```

- [ ] **Step 2: 运行测试确认失败**

```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "侧栏滚"
```

Expected: FAIL，`scrollTop` 保持原值（阶段 2 尚未实现）。

- [ ] **Step 3: 实现阶段 2**

紧跟 Task 1 的阶段 1 effect 之后：

```tsx
  // 阶段 2：折叠状态已提交进 DOM 之后才量位置。依赖里带上四个折叠开关与
  // `query`/`groups`，是为了「展开改变了布局、行被推到别处」时也能重新对齐；
  // 而 `pendingScroll` 自身的 state 变化保证即使它们都没变也会跑一次。
  useLayoutEffect(() => {
    if (pendingScroll === null) return;
    const container = scrollRef.current;
    if (container === null) {
      setPendingScroll(null);
      return;
    }
    // 按属性值逐个比对，不用模板字符串拼选择器：thread_id 含引号/反斜杠时
    // `[data-thread-row="..."]` 会抛 DOMException，jsdom 也没有 CSS.escape。
    // 该属性在「置顶且属于某组」时不唯一，取 DOM 顺序第一个（顶部 Pinned 区）。
    const row = Array.from(
      container.querySelectorAll<HTMLElement>("[data-thread-row]"),
    ).find((el) => el.getAttribute("data-thread-row") === pendingScroll.threadId);
    if (row !== undefined) {
      const boxRect = container.getBoundingClientRect();
      if (boxRect.height > 0) {
        const rowRect = row.getBoundingClientRect();
        if (rowRect.top < boxRect.top || rowRect.height >= boxRect.height) {
          // 行顶在视口之上，或行本身比视口还高：对齐顶部。
          container.scrollTop += rowRect.top - boxRect.top;
        } else if (rowRect.bottom > boxRect.bottom) {
          // 行底在视口之下：对齐底部。
          container.scrollTop += rowRect.bottom - boxRect.bottom;
        }
        // 否则已完整可见：不动，避免无意义跳动。
      }
    }
    setPendingScroll(null);
  }, [pendingScroll, collapsed, boardCollapsed, expandedGroups, pinnedCollapsed, query, groups]);
```

- [ ] **Step 4: 给滚动容器挂 ref**

`desktop/src/components/ThreadSidebar.tsx:1962`：

```tsx
      <div ref={scrollRef} className="flex-1 overflow-y-auto">
```

- [ ] **Step 5: 运行测试确认通过**

```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "ThreadSidebar reveal"
```

Expected: PASS（14 条：Task 1 的 10 条 + 滚动 4 条）。

- [ ] **Step 6: 全文件回归**

```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx
```

Expected: 全部 PASS。

- [ ] **Step 7: 提交**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): 侧栏在展开提交后滚动到目标会话行"
```

---

### Task 3: ThreadSidebar — `aria-current` 当前会话标记

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:1028-1032`（`renderThread`）、`:1428-1432`（`renderLeadRow`）
- Test: `desktop/src/components/ThreadSidebar.test.tsx`（Task 1 的 describe 内追加）

**Interfaces:**
- Consumes: 两个渲染函数里已有的 `active` 变量（`:1009`、`:1425`）。
- Produces: 当前会话行的 `aria-current="true"`；看板行仍是 `"page"`，互不影响。

- [ ] **Step 1: 写失败测试**

```tsx
  it("当前会话行带 aria-current，其它行为 null", () => {
    const { container } = renderSidebar({ currentId: "1" });
    const active = container.querySelector('[data-thread-row="1"]')!;
    const other = container.querySelector('[data-thread-row="2"]')!;
    expect(active.getAttribute("aria-current")).toBe("true");
    expect(other.getAttribute("aria-current")).toBeNull();
  });

  it("组长行也带 aria-current", () => {
    const leadGroups: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [{ ...thread("L", "lead-thread", "/work/projA"), role: "lead" }],
      },
    ];
    const { container } = renderSidebar({
      groups: leadGroups,
      currentId: "L",
      leadAgentEnabled: true,
    });
    const leadRow = container.querySelector("[data-lead-row]")!;
    expect(leadRow.getAttribute("aria-current")).toBe("true");
  });

  it("置顶且在组框里的会话两行都带 aria-current", () => {
    const p = pinnedThread("b", "pinned-in-box");
    const grouped: WorkspaceGroup[] = [
      {
        workspace: "/work/projA",
        exists: true,
        threads: [p],
        groups: [{ id: "grp-b", name: "G", description: "", threadIds: ["b"] }],
      },
    ];
    const { container } = renderSidebar({ groups: grouped, pinned: [p], currentId: "b" });
    // 先展开组框才能看到框内那一行。
    fireEvent.click(container.querySelector('[aria-label="展开分组 G"]')!);
    const rows = container.querySelectorAll('[data-thread-row="b"]');
    expect(rows.length).toBe(2);
    for (const r of Array.from(rows)) expect(r.getAttribute("aria-current")).toBe("true");
  });
```

- [ ] **Step 2: 运行测试确认失败**

```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "aria-current"
```

Expected: FAIL，属性为 `null`。

- [ ] **Step 3: 两处渲染都加属性**

`renderThread` 的行元素（`:1029-1033`）：

```tsx
      <div
        key={t.thread_id}
        {...dataAttr}
        data-thread-row={t.thread_id}
        aria-current={active ? "true" : undefined}
```

`renderLeadRow` 的行元素（`:1429-1433`）：

```tsx
      <div
        key={t.thread_id}
        data-lead-row=""
        data-thread-row={t.thread_id}
        aria-current={active ? "true" : undefined}
```

- [ ] **Step 4: 运行测试确认通过**

```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "aria-current"
```

Expected: PASS。

- [ ] **Step 5: 全文件回归 + 类型检查**

```bash
cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx && npx tsc --noEmit
```

Expected: 全部 PASS，`tsc` 无错。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): 侧栏当前会话行标记 aria-current"
```

---

### Task 4: App — `selectThread` 的 `reveal` 选项与四处调用点

**Files:**
- Modify: `desktop/src/App.tsx:1497-1500`（签名）、`:1528` 之后（写入 `revealRequest`）、`:1496` 之前（新增 state/ref）、`:3412`、`:4063`、`:4462`、`:2757`（四处调用点）、`:3961-4009`（透传 prop）
- Test: `desktop/src/App.test.tsx`（`:137-139` hoisted 增加事件槽位、`:600` 附近新增 event mock、末尾新增 describe）

**Interfaces:**
- Consumes: Task 1 的 `ThreadSidebar` `revealRequest` prop。
- Produces:
  - `selectThread(id: string, opts?: { forceResume?: boolean; recovery?: boolean; reveal?: boolean })`
  - App 内部 state `revealRequest: { threadId: string; nonce: number } | null`

- [ ] **Step 1: 写失败测试**

先在 `App.test.tsx` 的 hoisted 状态里加事件槽位（`:18` 的解构与 `:137-139` 的 `dragDrop` 并列处）：

```ts
const { clients, state, dragDrop, runtimeNative, tauriEvents } = vi.hoisted(() => ({
  // ...既有字段不动...

  // 捕获 `@tauri-apps/api/event` 注册的监听器，供用例手动触发灵动岛事件。
  tauriEvents: { handlers: new Map<string, (e: { payload: unknown }) => void>() },
}));
```

> 实际改动是两处：`:18` 的解构列表末尾加 `tauriEvents`；hoisted 对象里 `dragDrop` 之后加 `tauriEvents: { handlers: new Map() }`。

在 `vi.mock("@tauri-apps/api/event", ...)`（紧跟 webview mock 之后，`:607` 附近）：

```ts
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (event: string, handler: (e: { payload: unknown }) => void) => {
    tauriEvents.handlers.set(event, handler);
    return () => tauriEvents.handlers.delete(event);
  },
}));
```

`beforeEach` 清槽位（`:685` 的 `dragDrop.fn = null;` 之后）：

```ts
  tauriEvents.handlers.clear();
```

新增 describe（放在文件末尾）：

```tsx
describe("App 侧栏揭示接线", () => {
  /** 手动触发灵动岛发来的跳转事件。 */
  async function fireIslandOpen(threadId: string) {
    await waitFor(() => expect(tauriEvents.handlers.has("island://open-thread")).toBe(true));
    act(() => {
      tauriEvents.handlers.get("island://open-thread")!({ payload: threadId });
    });
  }

  it("灵动岛点击后展开所在目录并标出该行", async () => {
    state.islandEnabledPreference = true;
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 收起第一个目录，让目标行从 DOM 消失。
    fireEvent.click(document.querySelector('[aria-label="Collapse"]')!);
    expect(document.querySelector('[data-thread-row="t2"]')).toBeNull();

    await fireIslandOpen("t2");

    await waitFor(() =>
      expect(document.querySelector('[data-thread-row="t2"]')?.getAttribute("aria-current")).toBe(
        "true",
      ),
    );
    expect(document.querySelector('[data-thread-row="t1"]')!.getAttribute("aria-current")).toBeNull();
  });

  it("断线重连重选同一会话不触发展开（折叠布局保留）", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 用户手动收起一个目录。
    fireEvent.click(document.querySelector('[aria-label="Collapse"]')!);
    expect(document.querySelector('[aria-label="Expand"]')).not.toBeNull();

    // 连接断开 → 新客户端建连 → 完成握手重放（含 thread/listAll 与重选同一会话，不带 reveal）。
    await waitFor(() => expect(state.statusHandlers.length).toBeGreaterThan(0));
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });
    await waitFor(() => expect(clients.length).toBe(2));
    await waitFor(() =>
      expect(clients[1].requests.some((r) => r.method === "thread/listAll")).toBe(true),
    );

    // 折叠状态必须原样保留：系统行为不该打散用户的布局。
    expect(document.querySelector('[aria-label="Expand"]')).not.toBeNull();
  });
});
```

> 夹具名以 `App.test.tsx` 既有写法为准：`state.threads`（`:48`，`ThreadSeed` 结构见 `:10-16`）、`state.statusHandlers`（`:53`，重连用 `cb({ state: "exited" })`，见 `:1169`）、`tauriEvents` 需在 Step 1 的 hoisted 块里声明（与 `dragDrop` 并列，`:138`）。


- [ ] **Step 2: 运行测试确认失败**

```bash
cd desktop && npx vitest run src/App.test.tsx -t "App 侧栏揭示接线"
```

Expected: FAIL，点击收起后再触发事件，行仍未出现。

- [ ] **Step 3: 加 state、ref 与签名**

`desktop/src/App.tsx:1496` 之前（`selectThread` 定义上方）：

```tsx
  // 侧栏外部导航的一次性揭示请求（灵动岛 / 看板卡片 / 审批横幅 / fork）。
  // 用显式 opt-in 而不是监听 `currentId`：重连重选、删除兜底同样会改它，
  // 组件侧分不出来源，那些系统行为不该打散用户收拾好的折叠布局。
  const [revealRequest, setRevealRequest] = useState<{
    threadId: string;
    nonce: number;
  } | null>(null);
  const revealNonce = useRef(0);
```

签名（`:1497-1500`）：

```tsx
  const selectThread = async (
    id: string,
    opts?: { forceResume?: boolean; recovery?: boolean; reveal?: boolean },
  ) => {
```

`sess.setCurrentId(id);`（`:1528`）之后：

```tsx
    // 只有调用点声明「这次是用户从侧栏外部导航过来」时才揭示：见函数上方注释。
    if (opts?.reveal === true) {
      revealNonce.current += 1;
      setRevealRequest({ threadId: id, nonce: revealNonce.current });
    }
```

- [ ] **Step 4: 四处调用点传 `reveal: true`**

`:3412`（灵动岛）：

```tsx
          void selectThreadRef.current(event.payload, { reveal: true });
```

`:4063`（看板卡片）：

```tsx
                    void selectThread(threadId, { reveal: true });
```

`:4462`（审批横幅）：

```tsx
              onJump={(id) => void selectThread(id, { reveal: true })}
```

`:2757`（fork）：

```tsx
        await selectThread(newId, { reveal: true });
```

- [ ] **Step 5: 透传 prop 给侧栏**

`:3964` 的 `currentId={sess.currentId}` 之后：

```tsx
              currentId={sess.currentId}
              revealRequest={revealRequest}
```

- [ ] **Step 6: 运行测试确认通过**

```bash
cd desktop && npx vitest run src/App.test.tsx -t "App 侧栏揭示接线"
```

Expected: PASS（2 条）。

- [ ] **Step 7: 验收判据 + 回归**

```bash
cd desktop && grep -c "reveal: true" src/App.tsx
```

Expected: `4`。

```bash
cd desktop && grep -c "reveal: true" src/hooks/useHandshakeRecovery.ts; npx vitest run src/App.test.tsx && npx tsc --noEmit
```

Expected: grep 输出 `0`（含 exit 1，属正常）；App 全部用例 PASS；`tsc` 无错。

- [ ] **Step 8: 提交**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): 灵动岛/看板/审批横幅/fork 跳会话时请求侧栏揭示"
```

---

### Task 5: 文档同步

**Files:**
- Modify: `docs/project-management/desktop.md:335`、`:343` 之后（新增 feature 行）
- Modify: `docs/project-management/README.md:30`
- Modify: `docs/bug-list.md`（顶部新增条目）

- [ ] **Step 1: 更新灵动岛点击契约**

在 `desktop.md:335` 那句「主窗口复用 `selectThread`（而非自拼：…清旁支视图）」之后补：

```markdown
跳转是**显式 opt-in**：上述四处侧栏外部入口（本条的灵动岛、看板卡片、审批横幅、fork）都传 `selectThread(id, { reveal: true })`，其余系统路径（冷启动回落、断线重连重选、删除兜底、各类重试）一律不传——否则每次重连都会把用户收拾好的折叠布局打散。侧栏收到 `revealRequest={threadId, nonce}` 后分两阶段：先清搜索/多选/菜单并按渲染规则展开全部折叠层（`collapsed` / `boardCollapsed` / `expandedGroups` / `pinnedCollapsed` 四种键与极性各不相同），commit 后再量矩形写 `scrollTop`（不用 `scrollIntoView`，它会卷走主对话）；当前行以 `aria-current="true"` 标出。
```

- [ ] **Step 2: 新增 feature 行**

在 `desktop.md` 灵动岛小节最后一条（`:343`）之后插入：

```markdown
- [x] **侧栏外部导航自动展开并滚动到目标会话** — 从灵动岛、看板卡片、审批横幅或 fork 跳进一条会话时，侧栏此前完全不参与导航：所在目录收起就看不到行、滚动在别处就不在视口、搜索激活就被过滤。现在 `selectThread` 增加 `reveal?: boolean`，四处入口显式传入；`ThreadSidebar` 新增 `revealRequest?: { threadId; nonce }`（`nonce` 保证重复点同一条仍会重跑），用两阶段状态机处理：阶段 1（`useEffect`）清空 `query`/`selected`/`selectionAnchor`/菜单/`editingId`，并按渲染规则**只增不减**地展开折叠层（置顶 → `pinnedCollapsed=false`；组框 → 目录 + `expandedGroups`；未置顶的驱动会话 → 目录 + `boardCollapsed`（该集合反极性，含即展开）；普通会话 → 目录）；阶段 2（`useLayoutEffect`）在 commit 后按 `getAttribute("data-thread-row")` 定位（不用模板串拼选择器），容器高度为 0 时直接跳过，否则用 `getBoundingClientRect` 差值写侧栏容器的 `scrollTop`，已完整可见时跳过。`pendingScroll` 自身是 state，保证「目录本来就没折叠」时仍有一次 commit 后测量（否则永远滚不动）。当前行补 `aria-current="true"`（`renderThread` 与 `renderLeadRow` 两处），测试不依赖 class。
  **判据**：`cd desktop && grep -c "reveal: true" src/App.tsx` 得 4；`grep -c "reveal: true" src/hooks/useHandshakeRecovery.ts` 得 0；`npx vitest run src/components/ThreadSidebar.test.tsx`（新增 17 例：目录/驱动小节/组框/置顶分区展开、搜索清空、nonce 去重、多选清理、重命名退出、组长行与未知 id 防御、向下/向上/已可见/超高行滚动、三处 `aria-current`）；`npx vitest run src/App.test.tsx -t "App 侧栏揭示接线"`（灵动岛触发、重连不触发）；`npm test` 与 `npx tsc --noEmit` 全绿。设计见 [spec](../superpowers/specs/2026-11-27-island-reveal-thread-design.md)、[plan](../superpowers/plans/2026-11-27-island-reveal-thread.md)。
```

- [ ] **Step 3: 更新 README 索引**

`docs/project-management/README.md:30`：按 `desktop.md` 实测勾选数校准（当前实际为 `155 / 183`，新增本条后为 `156 / 184`），`| desktop | 148 / 172 |` → `| desktop | 156 / 184 |`，并在该行的链接列表末尾追加：

```markdown
 · [侧栏揭示 spec](../superpowers/specs/2026-11-27-island-reveal-thread-design.md) · [plan](../superpowers/plans/2026-11-27-island-reveal-thread.md)
```

- [ ] **Step 4: bug-list 新增条目**

`docs/bug-list.md` 第 2 行（`# Bug 列表` 之后）插入：

```markdown
- [x] 灵动岛点开会话后，侧栏里找不到该会话（用户报告：「通过灵动岛点开一个会话的时候，这个会话的文件夹如果是被收起的状态需要被展开，然后对应的会话应该被展示出来」）（2026-11-27）— 根因是**导航没传到侧栏**：`selectThread` 只切对话、上报已读、清旁支/轨迹/看板，从不触碰 `ThreadSidebar` 的四个折叠集合（`collapsed` / `boardCollapsed` / `expandedGroups` / `pinnedCollapsed`）、搜索 `query` 与滚动位置；而侧栏是常驻组件，折叠与滚动全在它自己的内存态里，因此「切了会话但侧栏一片陌生」。修复：`selectThread` 增加显式 `reveal?: boolean`（不用 `currentId` 变化推断——重连重选与删除兜底同样会改它，那些系统行为不该打散折叠布局），灵动岛/看板卡片/审批横幅/fork 四处入口传入；侧栏新增 `revealRequest` prop，两阶段处理（阶段 1 清搜索/多选/菜单并只增不减地展开折叠层，阶段 2 commit 后按 `getBoundingClientRect` 写 `scrollTop`，不 `scrollIntoView`），当前行补 `aria-current="true"`。判据：`cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx src/App.test.tsx` 与 `npx tsc --noEmit`。设计见 [spec](superpowers/specs/2026-11-27-island-reveal-thread-design.md)、[plan](superpowers/plans/2026-11-27-island-reveal-thread.md)。
```

- [ ] **Step 5: 提交**

```bash
git add docs/project-management/desktop.md docs/project-management/README.md docs/bug-list.md
git commit -m "docs(project-management): 记录侧栏外部导航的揭示行为与修复"
```

---

### Task 6: 全量验证

- [ ] **Step 1: 前端全量**

```bash
cd desktop && npm test && npx tsc --noEmit
```

Expected: 全部通过，无类型错误。

- [ ] **Step 2: 逐条核对设计文档 §9 完成判据**

```bash
cd desktop && grep -n "reveal: true" src/App.tsx
```

Expected: 4 行，分别对应 `:3412`、`:2757`、`:4063`、`:4462` 附近。

```bash
cd desktop && grep -c "reveal: true" src/hooks/useHandshakeRecovery.ts || true
```

Expected: 输出 `0`。

- [ ] **Step 3: 手工验收（真机）**

- 桌面端收起某目录 → 灵动岛点该目录下的会话 → 目录展开、行滚到可见并高亮、主窗口前置。
- 目录已展开且行在视口外 → 只滚动与高亮，不额外改折叠状态。
- 搜索框输入关键词过滤掉目标 → 灵动岛点它 → 搜索被清空、行出现。
- 先 Cmd+点多选两条 → 灵动岛点第三条 → 多选清空、目标行高亮。
- 断线重连一次（或杀 sidecar 让它重连），确认折叠布局保持原样。

---

## 自检记录（writing-plans 要求）

**1. 设计覆盖**

| spec 章节 | 对应任务 |
|---|---|
| §4.1 `selectThread` 的 `reveal` 选项 | Task 4 Step 3 |
| §4.2 `revealRequest` prop + nonce | Task 1 Step 3、Task 4 Step 3 |
| §4.3 阶段 1 展开四分支 + 清干扰态 | Task 1 Step 4 |
| §4.3 阶段 2 滚动（含超高行、选择性器） | Task 2 Step 3 |
| §4.4 `aria-current` 两处 | Task 3 Step 3 |
| §4.5 首次挂载 / null / 同 nonce 不触发 | Task 1 Step 4（`lastRevealNonceRef` 守卫）、Task 1 测试 |
| §4.6 持久展开、清空搜索 | Task 1 Step 4（只增不减） |
| §6.1 组件测试 10 类 | Task 1 / 2 / 3 测试（共 17 例） |
| §6.2 应用测试 | Task 4 Step 1 |
| §6.3 手工验收 | Task 6 Step 3 |
| §8 文档义务 | Task 5 |
| §9 完成判据 | Task 4 Step 7、Task 6 Step 2 |

**2. 占位符扫描**：无 TBD/TODO；每个代码步骤都给出可直接粘贴的完整实现。

**3. 类型一致性**：`revealRequest?: { threadId: string; nonce: number } | null` 在 App 与 ThreadSidebar 两侧逐字一致；`pendingScroll` 同型；`selectThread` 的 `opts` 在四处调用点均为 `{ reveal: true }`。
