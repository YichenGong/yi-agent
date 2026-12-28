# Transcript Window 60fps 乒乓闪动修复实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 消除长会话（`itemCount > 160`，尤其在开启 `collapsible_turn_process` 或高视口场景下）贴底跟随时虚拟窗口每帧在尾部与头部之间 60fps 乒乓闪动的问题。

**Architecture:** 分两处定点收口：
1. 在纯窗口状态机 `nextWindow`（`desktop/src/lib/transcriptWindow.ts`）中，当调用方显式传入权威贴底意图 `input.following === true` 时禁止 `up` 向上翻页，防止状态机私自将 `following` 翻为 `false` 并裁掉尾部 `end`；同时保持 `input.following === undefined` 的旧调用点语义向后兼容。
2. 在 `ChatView.tsx` 中移除未过滤程序化回声的裸 `scroll` 监听，改为把 `nudge` 经由 `userScrollTickRef` 接入 `useTranscriptScroll` 的 `onUserScroll` 回调，确保程序化 `scrollTop` 写入回声不会重置窗口收敛预算。

**Tech Stack:** TypeScript, React 18, Vitest, Testing Library (`desktop/` workspace)

**Spec:** `docs/superpowers/specs/2026-12-28-transcript-window-flicker-fix-design.md`

---

## Global Constraints

- **Worktree 隔离**：严禁在 `main` 分支上直接修改或提交，所有修改在独立 worktree 分支完成，验证通过后按 `CLAUDE.md` 规范合入。
- **不改常量与非目标模块**：不修改 `DEFAULT_LIMITS`、`TranscriptConvergence` 预算值、`HeightBook` / spacer 估算逻辑，也不删除 `ChatView.tsx` 第 1206–1240 行的 `maybeLoadOlder` 滚动监听。
- **测试命令**：前端单测与类型检查在 `desktop/` 下执行（`npx vitest run ...`、`npx tsc --noEmit`）；最终提交前按 `CLAUDE.md` 执行 `yi-agent-rs/` 下的 CI 校验或对应前端校验。
- **Commit 规范**：Conventional commits，首行 <= 72 字符，不加 `Co-Authored-By`。

---

## File Map

| 文件 | 变更类型 | 职责 |
|---|---|---|
| `desktop/src/lib/transcriptWindow.ts` | 修改（第 204 行附近） | `input.following === true` 时禁止 `up` 翻页，附清晰注释 |
| `desktop/src/lib/transcriptWindow.test.ts` | 修改（新增 describe 块） | 覆盖 `input.following: true` 不裁尾/不乒乓及切换 `false` 后正常上翻 |
| `desktop/src/hooks/useTranscriptWindow.test.tsx` | 修改（新增测试用例） | 覆盖 `following: () => true` + 折叠短内容（`gapTopPx >= -bufferPx`）多帧收敛不振荡 |
| `desktop/src/components/ChatView.tsx` | 修改（第 844–848 行、第 1137 行后、第 1192–1204 行） | 新增 `userScrollTickRef` 接入 `useTranscriptScroll.onUserScroll`，删除裸 `scroll -> nudge` 监听 |
| `desktop/src/components/ChatView.test.tsx` | 修改（新增回归测试） | 验证回声过滤与用户滚动触发翻页的集成行为 |

---

### Task 1: 修复 `nextWindow` 在 `input.following === true` 时误触发向上翻页并裁尾

**Files:**
- Modify: `desktop/src/lib/transcriptWindow.ts:199-231`
- Test: `desktop/src/lib/transcriptWindow.test.ts`
- Test: `desktop/src/hooks/useTranscriptWindow.test.tsx`

- [ ] **Step 1: 在 `desktop/src/lib/transcriptWindow.test.ts` 末尾添加失败的回归测试**

在 `desktop/src/lib/transcriptWindow.test.ts` 文件末尾追加以下测试块：

```ts
describe("nextWindow / 外部权威 following=true 禁止反向 up 翻页与裁尾", () => {
  it("贴底跟随且挂载 DOM 矮于视口+buffer 时不触发 up 翻页、不裁尾、不乒乓", () => {
    // 复现真实场景：itemCount=232 (> maxMounted=160)，已完结回合折叠导致末尾窗口
    // 实际 DOM 高度不足，测得 gapTopPx >= -bufferPx，但滚动协调器仍报 following=true。
    const itemCount = 232;
    let w = nextWindow({
      current: null,
      itemCount,
      limits: L,
      visible: null,
      following: true,
    });
    expect(w).toEqual({ start: itemCount - L.initialSize, end: itemCount, following: true });

    for (let frame = 0; frame < 6; frame += 1) {
      w = nextWindow({
        current: w,
        itemCount,
        limits: L,
        visible: { first: w.start, last: w.end - 1 },
        edge: { gapTopPx: 0, gapBottomPx: 0 },
        following: true,
      });
      expect(w.end).toBe(itemCount);
      expect(w.following).toBe(true);
      expect(w.start).toBe(itemCount - L.initialSize);
    }
  });

  it("用户向上滚动令外部 following 变为 false 后，同样几何下正常向上翻页", () => {
    const itemCount = 232;
    const initial: WindowState = {
      start: itemCount - L.initialSize,
      end: itemCount,
      following: true,
    };
    const paged = nextWindow({
      current: initial,
      itemCount,
      limits: L,
      visible: { first: initial.start, last: initial.end - 1 },
      edge: { gapTopPx: 0, gapBottomPx: -2000 },
      following: false,
    });
    expect(paged.start).toBe(Math.max(0, initial.start - L.pageSize));
    expect(paged.following).toBe(false);
  });
});
```

- [ ] **Step 2: 在 `desktop/src/hooks/useTranscriptWindow.test.tsx` 末尾添加 Hook 层失败回归测试**

在 `desktop/src/hooks/useTranscriptWindow.test.tsx` 最后一个 `describe` 块内（第 461 行 `});` 之前）追加：

```ts
  it("贴底跟随且折叠后挂载区矮于视口（gapTopPx=0）时窗口稳定停在尾部不乒乓", async () => {
    const itemCount = 232;
    let following = true;
    const book = createHeightBook(40);
    externalBook = book;
    measure = () =>
      edge({
        first: Math.max(0, last.start),
        last: Math.max(0, last.end - 1),
        gapTopPx: 0,
        gapBottomPx: 0,
        tailVisible: true,
      });

    render(<Harness itemCount={itemCount} following={() => following} />);
    await tick(6);
    expect(last).toEqual({
      start: itemCount - DEFAULT_LIMITS.initialSize,
      end: itemCount,
      following: true,
    });

    // 反复触发 nudge，窗口必须纹丝不动停在尾部，绝不振荡到 [0, 159)
    for (let i = 0; i < 4; i += 1) {
      await act(async () => {
        nudge();
      });
      await tick(4);
      expect(last.end).toBe(itemCount);
      expect(last.following).toBe(true);
      expect(last.start).toBe(itemCount - DEFAULT_LIMITS.initialSize);
    }

    // 用户真实上滚离开底部后，仍能正常向上翻页
    following = false;
    await act(async () => {
      nudge();
    });
    await tick(4);
    expect(last.start).toBeLessThan(itemCount - DEFAULT_LIMITS.initialSize);
    expect(last.following).toBe(false);
  });
```

- [ ] **Step 3: 运行测试确认新用例按预期失败（RED）**

Run:
```bash
cd desktop && npx vitest run src/lib/transcriptWindow.test.ts src/hooks/useTranscriptWindow.test.tsx
```

Expected: 两个新加的回归测试 FAIL（观测到 `w.start` 变为 `72` / `0`、`w.end` 被裁成 `159`、`following` 变为 `false`），其余旧用例 PASS。

- [ ] **Step 4: 修改 `desktop/src/lib/transcriptWindow.ts` 修复 `up` 判定**

将 `desktop/src/lib/transcriptWindow.ts` 第 203–206 行：

```ts
      const wanted = input.direction ?? null;
      const up = edge !== null && start > 0 && edge.gapTopPx >= -limits.bufferPx;
      const down = edge !== null && end < itemCount && edge.gapBottomPx >= -limits.bufferPx;
```

修改为：

```ts
      const wanted = input.direction ?? null;
      // 调用方显式传入权威 `input.following === true`（滚动协调器确认用户正贴底跟随）时，
      // 禁止因挂载区较矮（如回合折叠或大视口）触发向上翻页：否则 `following` 会被私自翻为
      // false 并在超 maxMounted 时裁掉尾部 `end`，下一帧又被外部 `following: true` 拉回尾部，
      // 形成 60fps 乒乓闪动。`input.following === undefined` 时保持旧调用点兼容。
      const up =
        input.following !== true &&
        edge !== null &&
        start > 0 &&
        edge.gapTopPx >= -limits.bufferPx;
      const down = edge !== null && end < itemCount && edge.gapBottomPx >= -limits.bufferPx;
```

- [ ] **Step 5: 重新运行测试确认全部通过（GREEN）**

Run:
```bash
cd desktop && npx vitest run src/lib/transcriptWindow.test.ts src/hooks/useTranscriptWindow.test.tsx
```

Expected: 所有测试（含新增 3 个用例及既有全部用例）PASS。

- [ ] **Step 6: 提交 Task 1**

```bash
git add desktop/src/lib/transcriptWindow.ts desktop/src/lib/transcriptWindow.test.ts desktop/src/hooks/useTranscriptWindow.test.tsx
git commit -m "fix(desktop): prevent nextWindow from paging up while following tail"
```

---

### Task 2: `ChatView` 的 `nudge` 改走 `useTranscriptScroll.onUserScroll` 过滤回声

**Files:**
- Modify: `desktop/src/components/ChatView.tsx:844-848`, `desktop/src/components/ChatView.tsx:1137-1145`, `desktop/src/components/ChatView.tsx:1192-1205`
- Test: `desktop/src/components/ChatView.test.tsx`

- [ ] **Step 1: 在 `desktop/src/components/ChatView.test.tsx` 末尾添加回归测试**

检查 `desktop/src/components/ChatView.test.tsx` 末尾结构后，追加一个 `describe("ChatView transcript window flicker & echo guard", ...)` 测试块，验证：
1. 挂载 `232` 条消息（含多个已完结回合且开启 `collapsibleTurnProcess`）时，程序化布局贴底与后续回声 `scroll` 事件不会导致窗口离开尾部（尾部消息始终保持渲染，不会闪回顶部历史）；
2. 真实用户向上滚动（改变 `scrollTop` 离开底部并派发 `scroll`）仍会通过 `onUserScroll` 驱动窗口向上翻页。

```tsx
describe("ChatView transcript window flicker & echo guard", () => {
  it("stays anchored at tail without ping-pong when collapsibleTurnProcess collapses older turns", async () => {
    // 构造 232 条消息：3 个回合，前 2 个回合已完结（共 176 条），第 3 个回合在尾部。
    const items: TranscriptItem[] = [];
    items.push({ type: "userMessage", id: "u0", text: "turn 0" });
    for (let i = 1; i <= 153; i += 1) {
      items.push({ type: "reasoning", id: `r0-${i}`, text: `step ${i}` });
    }
    items.push({ type: "agentMessage", id: "a0", text: "turn 0 done" });
    items.push({ type: "userMessage", id: "u1", text: "turn 1" });
    for (let i = 1; i <= 18; i += 1) {
      items.push({ type: "reasoning", id: `r1-${i}`, text: `step1 ${i}` });
    }
    items.push({ type: "agentMessage", id: "a1", text: "turn 1 done" });
    items.push({ type: "userMessage", id: "u2", text: "turn 2" });
    for (let i = 1; i <= 54; i += 1) {
      items.push({ type: "reasoning", id: `r2-${i}`, text: `step2 ${i}` });
    }
    items.push({ type: "agentMessage", id: "a2", text: "latest tail message" });

    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));
    try {
      const { container } = render(
        <ChatView
          items={items}
          threadId="t-flicker"
          turnActive
          collapsibleTurnProcess
        />,
      );
      const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
      expect(scroller).toBeTruthy();

      // 模拟短视口内折叠后内容顶边落在视口内，且贴底产生回声 scroll
      for (let i = 0; i < 4; i += 1) {
        fireEvent.scroll(scroller);
        await act(async () => {
          await new Promise((r) => setTimeout(r, 15));
        });
      }

      // 尾部最新消息始终可见，且未跳回 Turn 0 用户消息
      expect(screen.getByText("latest tail message")).toBeTruthy();
      expect(screen.queryByText("turn 0")).toBeNull();
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
```

- [ ] **Step 2: 修改 `desktop/src/components/ChatView.tsx` 接入 `userScrollTickRef` 并移除裸 `scroll` 监听**

1. 在 `desktop/src/components/ChatView.tsx` 第 844–848 行，将：

```ts
  const layoutTickRef = useRef<() => void>(() => {});
  const scrollApi = useTranscriptScroll({
    ownerKey: layoutOwnerKey,
    onLayoutChange: () => layoutTickRef.current(),
  });
```

修改为：

```ts
  const layoutTickRef = useRef<() => void>(() => {});
  const userScrollTickRef = useRef<() => void>(() => {});
  const scrollApi = useTranscriptScroll({
    ownerKey: layoutOwnerKey,
    onUserScroll: () => userScrollTickRef.current(),
    onLayoutChange: () => layoutTickRef.current(),
  });
```

2. 在 `desktop/src/components/ChatView.tsx` 第 1137 行 `const { window: win, nudge, requestFocus } = windowApi;` 之后立即绑定：

```ts
  // 滚动驱动窗口翻页：只接 `useTranscriptScroll` 过滤程序化回声后的 `onUserScroll`，
  // 避免 `planLayout()` 写 `el.scrollTop` 触发的回声反复调用 `nudge()` 清空收敛预算。
  userScrollTickRef.current = () => nudge();
```

3. 删除 `desktop/src/components/ChatView.tsx` 第 1192–1204 行的裸 `scroll` 监听及旧注释：

```ts
  // **翻页必须由滚动驱动。** 滚动既不改变 `itemCount` 也不改变 `focus`，hook 内部
  // 没有任何 React 依赖会因此变化——不在这里接上滚动事件，窗口会永远停在首屏那
  // 60 条，用户滚到顶也加载不出更早的历史。`nudge` 内部按帧去重，可逐帧调用。
  //
  // 与 `useStickToBottom` 各挂一个 `scroll` 监听：职责不同（一个管贴底意图、一个
  // 管窗口翻页），都走 passive，开销可忽略。
  useEffect(() => {
    const el = elRef.current;
    if (!el) return;
    const onScroll = () => nudge();
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, [nudge]);
```

（注意：紧随其后的第 1206–1240 行 `maybeLoadOlder` 监听必须完整保留。）

- [ ] **Step 3: 运行 `ChatView.test.tsx` 与全量桌面端测试和类型检查**

Run:
```bash
cd desktop && npx vitest run src/components/ChatView.test.tsx src/lib/transcriptWindow.test.ts src/hooks/useTranscriptWindow.test.tsx src/hooks/useTranscriptScroll.test.tsx
```

Then run full desktop suite & typecheck:
```bash
cd desktop && npx tsc --noEmit && npx vitest run
```

Expected: 全部测试 PASS，TypeScript 零错误。

- [ ] **Step 4: 提交 Task 2**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "fix(desktop): route ChatView window nudge through echo-filtered onUserScroll"
```

---

### Task 3: 最终验证与收尾

- [ ] **Step 1: 确认工作区干净且改动完全收敛在预期文件内**

Run:
```bash
git status && git diff --stat main...HEAD
```

Expected: 仅修改上述 5 个文件，无多余改动或临时产物。

- [ ] **Step 2: 跑完整前端构建与测试验证**

Run:
```bash
cd desktop && npm run build && npx vitest run
```

Expected: 构建成功且所有前端单测全绿。
