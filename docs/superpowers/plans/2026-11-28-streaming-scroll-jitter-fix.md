# Streaming Long-Transcript Trackpad Scroll Jitter Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate trackpad scroll jitter in actively streaming long transcripts by making `TranscriptScrollCoordinator` compensate only real content-coordinate displacement (`currTop - baseTop`) instead of overwriting `scrollTop` from stale viewport offsets (`heldTop - oldOffset`).

**Architecture:** Replace the offset-based write formula (`heldTop - held.offset`) and the `userScrolledSinceLayout` flag in `TranscriptScrollCoordinator` with content-coordinate baseline tracking (`readingAnchorBaseTop` + `lastLayout.positions` diffing). Thread the already-measured anchor row `top` coordinate from `ChatView`'s `capture()` through `useTranscriptScroll.holdAnchor(anchor, anchorTop?)` so anchor baselines are immediately exact without waiting an extra layout frame.

**Tech Stack:** TypeScript, React 19, Vitest (`jsdom`), Vite (`desktop/` package).

## Global Constraints

- Do NOT alter transcript window parameters: keep `initialSize=60`, `pageSize=200`, `maxMounted=400`, `buffer=20`.
- Preserve all existing invariants from `2026-11-08-session-completeness-repair-design.md` §4.4:
  - `pendingRestore` still writes `target.top - pendingRestore.offset` once when mounted and accommodatable.
  - Stationary reading compensates upward content growth above the anchor (`scrollTop + delta`).
  - Content growth below the anchor never moves `scrollTop`.
  - `followingIntent === true` pins to bottom; `acknowledgeWrite` and `echoRef` do not mutate user intent or clear `readingAnchor`.
- Keep `holdAnchor(anchor, anchorTop?)` backward-compatible with single-argument callers.
- All code changes must happen in a git worktree on a feature/fix branch, never directly on `main`.
- Before finishing, run `cd desktop && npm test` and `cd desktop && npm run build` (and `npm run test:browser:session-completeness` if headless Chrome is available).

---

### File Structure

| File | Responsibility |
|---|---|
| `desktop/src/lib/transcriptScroll.ts` | Pure state machine for scroll position decisions. Replace offset-based non-following correction and `userScrolledSinceLayout` with content-coordinate delta compensation (`readingAnchorBaseTop` and `lastLayout` row-coordinate diffing). |
| `desktop/src/lib/transcriptScroll.test.ts` | Unit tests covering Path A (`holdAnchor` + scroll before `scroll` event), Path B (`acceptLayout` + scroll before `scroll` event), combined scroll + upward growth delta-only compensation, and non-duplication on subsequent layouts. |
| `desktop/src/hooks/useTranscriptScroll.ts` | DOM adapter hook. Extend `holdAnchor` signature to `(anchor: ViewAnchor, anchorTop?: number | null) => void` and forward `anchorTop` to `TranscriptScrollCoordinator.holdAnchor`. |
| `desktop/src/hooks/useTranscriptScroll.test.tsx` | jsdom hook tests verifying streaming `planLayout()` + `holdAnchor()` + trackpad `scrollTop` movement (before `scroll` event) never pulls `scrollTop` backward. |
| `desktop/src/components/ChatView.tsx` | Pass the already-measured `top` coordinate of the chosen anchor row from `capture()` into `holdAnchorRef.current?.(next, anchorTop)`. |

---

### Task 1: Content-Delta-Only Compensation in `TranscriptScrollCoordinator`

**Files:**
- Modify: `desktop/src/lib/transcriptScroll.ts:78-315`
- Test: `desktop/src/lib/transcriptScroll.test.ts:275-360`

**Interfaces:**
- Consumes: `ViewAnchor` (`desktop/src/lib/viewAnchor.ts`), `ScrollLayout`, `PositionPlan` (`desktop/src/lib/transcriptScroll.ts`)
- Produces:
  - `TranscriptScrollCoordinator.holdAnchor(anchor: ViewAnchor, anchorTop?: number | null): void`
  - `TranscriptScrollCoordinator.planLayout(layout: ScrollLayout): PositionPlan` (non-following branches only write when a reference row's content coordinate actually changed by `>= WRITE_EPSILON_PX`)

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/transcriptScroll.test.ts`**

Append the following tests inside the last `describe(...)` block (or a new `describe("TranscriptScrollCoordinator: 流式滑动纯内容位移补偿", ...)` block) at the end of `desktop/src/lib/transcriptScroll.test.ts`:

```ts
describe("TranscriptScrollCoordinator: 流式滑动纯内容位移补偿", () => {
  it("路径 A：holdAnchor 后用户触控板滑动（未先收到 scroll 事件），锚点自身坐标未变时绝不回拉", () => {
    const c = atRest();
    const L1 = layout({
      generation: 1,
      scrollTop: 5000,
      anchor: { itemId: "i-200", offset: -10 },
      anchorTop: 4990,
      positions: { "i-199": 4890, "i-200": 4990, "i-201": 5090 },
    });
    c.planLayout(L1);
    c.acceptLayout(L1);

    // capture() 在 scrollTop=4950 时调用 holdAnchor，此时 i-200 的内容坐标是 4990。
    c.holdAnchor({ itemId: "i-200", offset: 40 }, 4990);

    // 触控板惯性继续滑动到 4880，scroll 事件尚未派发前流式 delta 触发 planLayout。
    // i-200 自身内容坐标仍是 4990（上方零位移），绝不能把 scrollTop 拽回 4950。
    expect(
      c.planLayout(
        layout({
          generation: 2,
          maxTop: 9040,
          scrollTop: 4880,
          anchor: { itemId: "i-199", offset: 10 },
          anchorTop: 4890,
          readingAnchorTop: 4990,
          positions: { "i-199": 4890, "i-200": 4990, "i-201": 5090 },
        }),
      ),
    ).toEqual({ kind: "none" });
  });

  it("路径 B：流式重绘 acceptLayout 后用户继续滑动（未先收到 scroll 事件），内容未位移时绝不回拉", () => {
    const c = atRest();
    const L1 = layout({
      generation: 1,
      scrollTop: 5000,
      anchor: { itemId: "i-200", offset: -10 },
      anchorTop: 4990,
      positions: { "i-199": 4890, "i-200": 4990 },
    });
    c.planLayout(L1);
    c.acceptLayout(L1);

    // 帧 1：用户滑到 4920，scroll 事件先到，流式 delta 随后触发 planLayout + acceptLayout。
    c.acceptUserScroll(4920, 9000);
    const L2 = layout({
      generation: 2,
      maxTop: 9020,
      scrollTop: 4920,
      anchor: { itemId: "i-199", offset: -30 },
      anchorTop: 4890,
      positions: { "i-198": 4790, "i-199": 4890, "i-200": 4990 },
    });
    expect(c.planLayout(L2)).toEqual({ kind: "none" });
    c.acceptLayout(L2);

    // 帧 2：触控板惯性继续滑到 4840，在 scroll 事件派发前下一个流式 delta 触发 planLayout。
    // 内容坐标未变，绝不能被拽回 4920。
    expect(
      c.planLayout(
        layout({
          generation: 3,
          maxTop: 9060,
          scrollTop: 4840,
          anchor: { itemId: "i-198", offset: -50 },
          anchorTop: 4790,
          positions: { "i-198": 4790, "i-199": 4890, "i-200": 4990 },
        }),
      ),
    ).toEqual({ kind: "none" });
  });

  it("滑动竞态期间若上方真的增高 300px，只补偿 +300 且保留用户刚滑出的位移，且不重复补偿", () => {
    const c = atRest();
    c.holdAnchor({ itemId: "i-200", offset: 40 }, 4990);

    // 用户从 4950 滑到 4880，同时上方翻页使 i-200 从 4990 下移到 5290（真实增高 +300）。
    // 正确落点是 4880 + 300 = 5180，而不是回拉到 4950 + 300 = 5250。
    const L2 = layout({
      generation: 2,
      maxTop: 9300,
      scrollTop: 4880,
      anchor: { itemId: "i-199", offset: 310 },
      anchorTop: 5190,
      readingAnchorTop: 5290,
      positions: { "i-199": 5190, "i-200": 5290 },
    });
    expect(c.planLayout(L2)).toEqual({ kind: "write", top: 5180, following: false });
    c.acceptLayout({ ...L2, scrollTop: 5180 });
    c.acknowledgeWrite(5180, 9300);

    // 紧接着下一次无位移 planLayout 不得再次补偿同一笔 300px。
    expect(
      c.planLayout(
        layout({
          generation: 3,
          maxTop: 9320,
          scrollTop: 5180,
          anchor: { itemId: "i-200", offset: 110 },
          anchorTop: 5290,
          readingAnchorTop: 5290,
          positions: { "i-199": 5190, "i-200": 5290 },
        }),
      ),
    ).toEqual({ kind: "none" });
  });
});
```

- [ ] **Step 2: Run the tests to verify they fail**

Run:
```bash
cd desktop && npx vitest run src/lib/transcriptScroll.test.ts
```
Expected: FAIL on all 3 new tests (`路径 A` returns `{ kind: "write", top: 4950, following: false }`, `路径 B` returns `{ kind: "write", top: 4920, following: false }`, combined test returns `5250` instead of `5180`).

- [ ] **Step 3: Implement content-delta-only compensation in `desktop/src/lib/transcriptScroll.ts`**

In `desktop/src/lib/transcriptScroll.ts`:

1. Replace `private userScrolledSinceLayout = false;` with:
   ```ts
   /**
    * `readingAnchor` 上一次已知的内容坐标（px）。
    *
    * 非贴底保位只补偿**内容坐标系中的真实位移**（`currTop - baseTop`），绝不用
    * `currTop - oldOffset` 反推 `scrollTop`：后者会把用户触控板刚滑出的距离误判成
    * 漂移并拽回旧位置（流式重绘与 WKWebView 滚动事件存在帧级竞态时反复回弹）。
    */
   private readingAnchorBaseTop: number | null = null;
   ```
2. Add a small private helper to look up an item's content coordinate from a `ScrollLayout`:
   ```ts
   private topOf(layout: ScrollLayout | null, itemId: string, useReadingFallback = false): number | null {
     if (layout === null) return null;
     const fromMap = layout.positions?.[itemId];
     if (fromMap !== undefined) return fromMap;
     if (useReadingFallback && layout.readingAnchorTop !== undefined && layout.readingAnchorTop !== null) {
       return layout.readingAnchorTop;
     }
     if (layout.anchor?.itemId === itemId && layout.anchorTop !== null) {
       return layout.anchorTop;
     }
     return null;
   }
   ```
3. Update `acceptUserScroll(top, maxTop, anchor?)`:
   ```ts
   acceptUserScroll(top: number, maxTop: number, anchor?: ViewAnchor | null): void {
     this.pendingRestore = null;
     const atBottom = maxTop - top <= 1;
     if (atBottom) {
       this.followingIntent = true;
       this.readingAnchor = null;
       this.readingAnchorBaseTop = null;
       this.lastLayout = null;
     } else {
       this.followingIntent = false;
       this.readingAnchor = anchor ?? null;
       this.readingAnchorBaseTop = anchor ? this.topOf(this.lastLayout, anchor.itemId) : null;
     }
   }
   ```
4. Update `requestLatest()`:
   ```ts
   requestLatest(): void {
     this.followingIntent = true;
     this.pendingRestore = null;
     this.readingAnchor = null;
     this.readingAnchorBaseTop = null;
   }
   ```
5. Update `acceptLayout(layout)`:
   ```ts
   acceptLayout(layout: ScrollLayout): void {
     if (layout.owner !== this.owner) return;
     this.lastLayout = layout;
   }
   ```
6. Update `holdAnchor(anchor: ViewAnchor, anchorTop?: number | null)`:
   ```ts
   holdAnchor(anchor: ViewAnchor, anchorTop?: number | null): void {
     this.readingAnchor = anchor;
     this.readingAnchorBaseTop =
       anchorTop ?? this.topOf(this.lastLayout, anchor.itemId) ?? null;
   }
   ```
7. In `planLayout(layout)`:
   - In `pendingRestore` branch, when target lands:
     ```ts
     this.readingAnchor = this.pendingRestore;
     this.readingAnchorBaseTop = target.top;
     this.pendingRestore = null;
     return this.write(clamp(desired, 0, maxTop), false);
     ```
   - Replace the entire `if (!this.followingIntent) { ... }` block with:
     ```ts
     if (!this.followingIntent) {
       if (this.readingAnchor !== null) {
         const heldId = this.readingAnchor.itemId;
         const currTop = this.topOf(layout, heldId, true);
         const baseTop = this.readingAnchorBaseTop ?? this.topOf(this.lastLayout, heldId);
         if (currTop !== null) {
           this.readingAnchorBaseTop = currTop;
           if (baseTop !== null && Math.abs(currTop - baseTop) >= WRITE_EPSILON_PX) {
             const delta = currTop - baseTop;
             const desired = layout.scrollTop + delta;
             if (desired >= 0 && desired <= maxTop) {
               return this.write(clamp(desired, 0, maxTop), false);
             }
           }
           return { kind: "none" };
         }
       }

       if (this.lastLayout !== null && this.lastLayout.maxTop > 0) {
         const candidates = [this.lastLayout.anchor?.itemId ?? null, layout.anchor?.itemId ?? null];
         for (const refId of candidates) {
           if (refId === null) continue;
           const prevTop = this.topOf(this.lastLayout, refId);
           const currTop = this.topOf(layout, refId);
           if (prevTop === null || currTop === null) continue;
           const delta = currTop - prevTop;
           if (Math.abs(delta) >= WRITE_EPSILON_PX) {
             const desired = layout.scrollTop + delta;
             if (desired >= 0 && desired <= maxTop) {
               return this.write(clamp(desired, 0, maxTop), false);
             }
           }
           break;
         }
       }
     }
     ```

- [ ] **Step 4: Run `transcriptScroll.test.ts` to verify all tests pass**

Run:
```bash
cd desktop && npx vitest run src/lib/transcriptScroll.test.ts
```
Expected: PASS (21 passed, 0 failed).

- [ ] **Step 5: Commit Task 1**

```bash
git add desktop/src/lib/transcriptScroll.ts desktop/src/lib/transcriptScroll.test.ts
git commit -m "fix(desktop): compensate only content-coordinate deltas in TranscriptScrollCoordinator"
```

---

### Task 2: Wire Anchor Content Coordinate Through `useTranscriptScroll` and `ChatView`

**Files:**
- Modify: `desktop/src/hooks/useTranscriptScroll.ts:39-41,174-178`
- Modify: `desktop/src/components/ChatView.tsx:990-996`
- Test: `desktop/src/hooks/useTranscriptScroll.test.tsx:147-293`

**Interfaces:**
- Consumes: `TranscriptScrollCoordinator.holdAnchor(anchor: ViewAnchor, anchorTop?: number | null): void` (from Task 1)
- Produces:
  - `TranscriptScrollApi.holdAnchor: (anchor: ViewAnchor, anchorTop?: number | null) => void`
  - `ChatView` passes the measured `top` of `next.itemId` when calling `holdAnchorRef.current?.(next, anchorTop)`.

- [ ] **Step 1: Write failing jsdom hook test in `desktop/src/hooks/useTranscriptScroll.test.tsx`**

Append a test inside `describe("useTranscriptScroll: 上滑防颤抖与 ResizeObserver 增量观察", ...)` in `desktop/src/hooks/useTranscriptScroll.test.tsx`:

```tsx
  it("流式重绘与触控板滑动竞态（holdAnchor 后 scrollTop 移动且未先派发 scroll）绝不回拉", () => {
    const { result } = renderHook(() => useTranscriptScroll({ ownerKey: "t1" }));
    const { el, state } = mount(result.current, {
      scrollHeight: 6000,
      clientHeight: 400,
      scrollTop: 5000,
    });
    el.getBoundingClientRect = () =>
      ({ top: 0, bottom: 400, left: 0, right: 600, width: 600, height: 400 }) as DOMRect;
    let rowContentTop = 4990;
    const row = document.createElement("div");
    row.dataset.itemId = "m-100";
    row.getBoundingClientRect = () =>
      ({
        top: rowContentTop - state.scrollTop,
        bottom: rowContentTop + 100 - state.scrollTop,
        left: 0,
        right: 600,
        width: 600,
        height: 100,
      }) as DOMRect;
    el.appendChild(row);

    // 1) 建立非贴底状态与阅读锚点（模拟 ChatView capture() 传入锚点坐标）。
    act(() => {
      result.current.releaseFollow();
      result.current.holdAnchor({ itemId: "m-100", offset: -10 }, rowContentTop);
      result.current.planLayout();
    });
    expect(state.scrollTop).toBe(5000);

    // 2) 触控板继续上滑到 4910，但 scroll 事件尚未派发前，流式回复在下方追加内容并触发 planLayout。
    let written: number | null = null;
    act(() => {
      state.scrollHeight = 6120;
      state.scrollTop = 4910;
      written = result.current.planLayout();
    });
    expect(written).toBeNull();
    expect(state.scrollTop).toBe(4910);

    // 3) 随后上方真实增高 200px（rowContentTop 从 4990 变成 5190）：应从 4910 补偿到 5110。
    act(() => {
      rowContentTop = 5190;
      state.scrollHeight = 6320;
      written = result.current.planLayout();
    });
    expect(written).toBe(5110);
    expect(state.scrollTop).toBe(5110);
  });
```

- [ ] **Step 2: Run the hook test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/hooks/useTranscriptScroll.test.tsx
```
Expected: FAIL (type/argument mismatch on `holdAnchor` 2nd arg or assertion failure).

- [ ] **Step 3: Update `desktop/src/hooks/useTranscriptScroll.ts` and `desktop/src/components/ChatView.tsx`**

In `desktop/src/hooks/useTranscriptScroll.ts`:
- Line 40: change `holdAnchor: (anchor: ViewAnchor) => void;` to:
  ```ts
  holdAnchor: (anchor: ViewAnchor, anchorTop?: number | null) => void;
  ```
- Lines 175-177: change to:
  ```ts
  const holdAnchor = useCallback((anchor: ViewAnchor, anchorTop?: number | null) => {
    coordRef.current?.holdAnchor(anchor, anchorTop);
  }, []);
  ```

In `desktop/src/components/ChatView.tsx` (lines 990-996):
```ts
      const next = findAnchor(boxes, node.scrollTop);
      report(owner, next);
      // 用户自己滚到的新位置就是新的阅读锚点：此后锚点**上方**内容长高
      // （图片迟到、工具卡展开）必须把它纠正回来，否则视口会整体位移。
      // 贴底时不持锚点——那是「跟随」而不是「阅读中某一屏」。
      if (next !== null) {
        const anchorTop = boxes.find((b) => b.id === next.itemId)?.top ?? null;
        holdAnchorRef.current?.(next, anchorTop);
      }
```

- [ ] **Step 4: Run hook tests, full desktop unit tests, and build**

Run:
```bash
cd desktop && npx vitest run src/lib/transcriptScroll.test.ts src/hooks/useTranscriptScroll.test.tsx src/components/ChatView.test.tsx && npm test && npm run build
```
Expected: All Vitest suites pass and `tsc && vite build` exits 0 with zero errors.

- [ ] **Step 5: Run browser convergence check if Chrome is available**

Run:
```bash
cd desktop && npm run test:browser:session-completeness
```
Expected: PASS (exit 0). If Chrome is unavailable in the execution environment, note that explicitly in verification output.

- [ ] **Step 6: Commit Task 2**

```bash
git add desktop/src/hooks/useTranscriptScroll.ts desktop/src/hooks/useTranscriptScroll.test.tsx desktop/src/components/ChatView.tsx
git commit -m "fix(desktop): forward measured anchor top to prevent streaming trackpad scroll jitter"
```
