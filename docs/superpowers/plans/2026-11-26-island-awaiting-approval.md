# 灵动岛「等审批」显示实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让会话进入等审批时出现在灵动岛上（`⏸ … 待审批`），与已完成项同列表、共用 3 条配额、优先占位，卡得最久的排最上面。

**Architecture:** 判据全部在前端算：`ThreadStore` 记录「何时开始等」，`islandBridge` 折算成 `awaitingSince`，`buildIslandModel` 用三条互斥判据产出 `awaiting`/`running`/`finished` 三段，`DynamicIsland` 渲染。Rust 侧只加一个透传字段（`awaiting`）让 `is_empty` 认识它，其余不认识「等审批」这个概念——保持既有的「浮窗是哑终端」分工。

**Tech Stack:** React 19 + TypeScript + Vitest（前端）、Rust + Tauri 2（外壳）。

**Spec:** `docs/superpowers/specs/2026-11-26-island-awaiting-approval-design.md`

## Global Constraints

- 判据来源：以**收到的审批请求**为准（`approval !== null`），不看 `status === "awaiting_approval"`。状态帧可能先到，那一刻点进去还没有审批框。
- 等审批**不排除**当前选中的会话；已完成那条规则（排除当前会话）保持不变。
- 同一会话只出现在等审批里，不得同时进入 `finished`。
- 等审批期间该会话不得进入 `running`。
- 配额：`ISLAND_MAX_FINISHED = 3`，等审批先占位，剩余额度给已完成，超出合计进 `finishedOverflow`。
- 排序：等审批按 `awaitingSince` 升序、同值按 `threadId`；已完成按 `completedAt` 降序（不变）；运行中按 `threadId`（不变）。
- 视觉：图标 `⏸`，颜色 `text-fg-muted`（与已完成相同，**不得**用 `text-trace-warning` 或任何琥珀色）；右侧固定「待审批」两个字；不显示等待时长、不显示工具名。
- 阻断类断言只能用 vitest 内置的 `toBeTruthy` / `toBeNull` / `toEqual`——本仓库没装 `@testing-library/jest-dom`，`toBeInTheDocument` 会抛 TypeError。
- 前端交互测试用 `fireEvent`，不要 `user-event`（未安装）。
- 每个 `.test.tsx` 首行必须是 `/** @vitest-environment jsdom */`。
- 提交前：`cd desktop && npx tsc --noEmit`；Rust 改动要 `cargo clippy --all-targets` 零告警。

---

### Task 1: `ThreadStore` 记录并清除「何时开始等」

**Files:**
- Modify: `desktop/src/lib/threadStore.ts`（`ThreadView` 接口约 :8-30、`create()` 约 :98-112、`status/updated` 分支约 :251、`setApproval` 约 :348、`clearApproval` 约 :365）
- Test: `desktop/src/lib/threadStore.test.ts`

**Interfaces:**
- Produces: `ThreadView.awaitingSince: number | null`——有审批请求在等时为本地毫秒时间戳，否则 `null`。`setApproval` 写入，三条退出路径清成 `null`。

- [ ] **Step 1: 写失败测试**

在 `desktop/src/lib/threadStore.test.ts` 末尾追加。该文件顶部已有辅助工厂 `const approval = (id: string, threadId: string): ApprovalRequest => ...`（`threadStore.test.ts:15`），直接用它，不要手写对象（`kind` 的合法值是 `"Normal"` 等，手写容易写错）。

```ts
describe("awaitingSince", () => {
  it("records when an approval request arrives", () => {
    const s = new ThreadStore();
    const before = Date.now();
    s.setApproval(approval("perm-1", "a"));
    const since = s.peek("a")?.awaitingSince;
    expect(since).not.toBeNull();
    expect(since as number).toBeGreaterThanOrEqual(before);
  });

  it("clears awaitingSince when the status frame leaves awaiting_approval", () => {
    const s = new ThreadStore();
    s.setApproval(approval("perm-1", "a"));
    s.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "a", status: "idle" },
    });
    expect(s.peek("a")?.awaitingSince).toBeNull();
  });

  it("clears awaitingSince when the approval is explicitly cleared", () => {
    const s = new ThreadStore();
    s.setApproval(approval("perm-1", "a"));
    s.clearApproval("a");
    expect(s.peek("a")?.awaitingSince).toBeNull();
  });
});
```

- [ ] **Step 2: 跑测试确认变红**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts -t awaitingSince`
Expected: FAIL — `awaitingSince` 为 `undefined`，第一条断言 `expect(undefined).not.toBeNull()` 失败。若 TS 报「属性不存在」，先做 Step 3 的接口声明让测试能编译，但**不要**写实现，然后再跑一次确认逻辑仍红。

- [ ] **Step 3: 最小实现**

三处改动，缺一不可（漏掉第二处会让超时/中断后岛上永久留一条幽灵条目）：

1. `ThreadView` 接口里，`approval: ApprovalRequest | null;` 之后加：

```ts
  /**
   * 审批请求到达的本地时刻；`null` = 没有审批在等。
   *
   * 为什么记本地时间：协议里的审批请求不带创建时刻，而排序需要「卡了多久」。
   * 后果是重启后计时归零、排序可能重排一次——不影响显示与否（spec §4.4）。
   *
   * 必须与 `approval` 同生共死：只在 `clearApproval` 里清会漏掉「状态帧离开
   * awaiting_approval」（审批超时、用户决定、本轮中断都走那条），于是岛会留下
   * 一条点进去什么都没有的「待审批」。
   */
  awaitingSince: number | null;
```

2. `create()` 的返回对象里，`approval: null,` 之后加：

```ts
      awaitingSince: null,
```

3. 三条路径同时维护：

```ts
// status/updated 分支（原 :251）
if (n.params.status !== "awaiting_approval") {
  v.approval = null;
  v.awaitingSince = null;
}
```

```ts
// setApproval（原 :348）
setApproval(r: ApprovalRequest): void {
  const v = this.view(r.params.thread_id);
  v.approval = r;
  // 同一请求重复推送不重置计时：否则岛上的排序会在每次重推时跳动。
  if (v.awaitingSince === null) v.awaitingSince = Date.now();
}
```

```ts
// clearApproval（原 :365）
clearApproval(threadId: string): void {
  const v = this.views.get(threadId);
  if (v) {
    v.approval = null;
    v.awaitingSince = null;
  }
}
```

- [ ] **Step 4: 跑测试确认全绿**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts`
Expected: PASS，且原有用例全部仍通过。

- [ ] **Step 5: 类型检查**

Run: `cd desktop && npx tsc --noEmit`
Expected: 无输出。若别处构造 `ThreadView` 字面量（例如测试里的工厂），一并补 `awaitingSince: null`。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/lib/threadStore.ts desktop/src/lib/threadStore.test.ts
git commit -m "feat(island): 记录会话进入等审批的时刻并随审批一同清除"
```

---

### Task 2: 显示模型的判据、排序与截断

**Files:**
- Modify: `desktop/src/lib/island/model.ts`（`IslandModel` 约 :22-27、`IslandInput` 约 :30-38、`buildIslandModel` 约 :61-99、`islandModelIsEmpty` 约 :100-103）
- Test: `desktop/src/lib/island/model.test.ts`

**Interfaces:**
- Consumes: 无（纯函数，输入自带 `awaitingSince`）。
- Produces:
  - `IslandAwaiting { threadId: string; title: string; awaitingSince: number }`
  - `IslandModel.awaiting: IslandAwaiting[]`
  - `IslandInput.awaitingSince: number | null`
  - `buildIslandModel(inputs, currentId): IslandModel`——三段互斥，配额等审批优先。

- [ ] **Step 1: 写失败测试**

在 `desktop/src/lib/island/model.test.ts` 的 `describe("buildIslandModel")` 内追加。先把两个既有工厂补上新字段（否则 TS 报缺属性）：

```ts
const running = (id: string): IslandInput => ({
  threadId: id,
  title: `title-${id}`,
  status: "running",
  unread: false,
  outcome: null,
  completedAt: 0,
  awaitingSince: null,
});

const finished = (id: string, completedAt: number, outcome: IslandInput["outcome"] = "completed"): IslandInput => ({
  threadId: id,
  title: `title-${id}`,
  status: "idle",
  unread: true,
  outcome,
  completedAt,
  awaitingSince: null,
});
```

再新增工厂与用例：

```ts
/** 一条「在等审批」的输入：状态是 awaiting_approval，且带审批到达时刻。 */
const awaiting = (id: string, awaitingSince: number): IslandInput => ({
  threadId: id,
  title: `title-${id}`,
  status: "awaiting_approval",
  unread: false,
  outcome: null,
  completedAt: 0,
  awaitingSince,
});

it("reports awaiting threads in their own bucket", () => {
  const m = buildIslandModel([awaiting("a", 1000)], null);
  expect(m.awaiting.map((x) => x.threadId)).toEqual(["a"]);
  expect(m.running).toEqual([]);
  expect(m.finished).toEqual([]);
  expect(islandModelIsEmpty(m)).toBe(false);
});

it("does not also report an awaiting thread as finished", () => {
  // 上一轮跑完没读 + 新一轮卡在审批：只能出现在等审批里（决策 8）。
  const m = buildIslandModel(
    [{ ...awaiting("a", 1000), unread: true, completedAt: 500 }],
    null,
  );
  expect(m.awaiting.map((x) => x.threadId)).toEqual(["a"]);
  expect(m.finished).toEqual([]);
});

it("does not also report an awaiting thread as running", () => {
  const m = buildIslandModel([{ ...awaiting("a", 1000), status: "running" }], null);
  expect(m.awaiting).toHaveLength(1);
  expect(m.running).toEqual([]);
});

it("still shows the current thread while it awaits approval", () => {
  // 决策 7：选中不等于正在看，任务此刻确实停着等你。
  const m = buildIslandModel([awaiting("a", 1000)], "a");
  expect(m.awaiting.map((x) => x.threadId)).toEqual(["a"]);
});

it("ignores the awaiting_approval status when no approval request arrived", () => {
  // 决策 9：以收到的审批请求为准，否则点进去会没有审批框。
  const m = buildIslandModel(
    [{ ...awaiting("a", 1000), awaitingSince: null }],
    null,
  );
  expect(m.awaiting).toEqual([]);
  expect(islandModelIsEmpty(m)).toBe(true);
});

it("sorts awaiting longest-waiting first", () => {
  const m = buildIslandModel([awaiting("b", 2000), awaiting("a", 1000)], null);
  expect(m.awaiting.map((x) => x.threadId)).toEqual(["a", "b"]);
});

it("sorts awaiting by id when the timestamps tie", () => {
  const m = buildIslandModel([awaiting("b", 1000), awaiting("a", 1000)], null);
  expect(m.awaiting.map((x) => x.threadId)).toEqual(["a", "b"]);
});

it("gives awaiting priority within the shared three-row quota", () => {
  const m = buildIslandModel(
    [
      awaiting("a1", 1000),
      awaiting("a2", 2000),
      awaiting("a3", 3000),
      finished("f1", 500),
    ],
    null,
  );
  expect(m.awaiting).toHaveLength(3);
  expect(m.finished).toEqual([]);
  expect(m.finishedOverflow).toBe(1);
});

it("counts awaiting and finished together against the quota", () => {
  const m = buildIslandModel(
    [awaiting("a1", 1000), finished("f1", 500), finished("f2", 400), finished("f3", 300)],
    null,
  );
  expect(m.awaiting).toHaveLength(1);
  expect(m.finished).toHaveLength(2);
  expect(m.finishedOverflow).toBe(1);
});

it("does not mutate the input array when awaiting is present", () => {
  const inputs = [awaiting("b", 2000), awaiting("a", 1000)];
  buildIslandModel(inputs, null);
  expect(inputs.map((i) => i.threadId)).toEqual(["b", "a"]);
});
```

- [ ] **Step 2: 跑测试确认变红**

Run: `cd desktop && npx vitest run src/lib/island/model.test.ts`
Expected: FAIL——`m.awaiting` 为 `undefined`（`TypeError: Cannot read properties of undefined`）或断言不符。若 TS 报缺属性，先做 Step 3 的类型声明再跑，确认逻辑仍红。

- [ ] **Step 3: 最小实现**

把 `model.ts` 的四块改成：

```ts
export interface IslandAwaiting {
  threadId: string;
  title: string;
  /** 开始等的时刻（epoch 毫秒），排序用：卡得最久的在最上面。 */
  awaitingSince: number;
}

export interface IslandModel {
  awaiting: IslandAwaiting[];
  running: IslandRunning[];
  finished: IslandFinished[];
  /** 超过 {@link ISLAND_MAX_FINISHED} 的条数，渲染成「还有 N 个」。 */
  finishedOverflow: number;
}
```

```ts
export interface IslandInput {
  threadId: string;
  title: string;
  status: "idle" | "running" | "awaiting_approval";
  unread: boolean;
  /** `null` = 服务端没给状态，按 completed 显示（不谎报失败）。 */
  outcome: IslandOutcome | null;
  completedAt: number;
  /**
   * 有审批请求在等用户决定时，记「何时开始等」的本地毫秒时间；否则 `null`。
   *
   * 判据用它而不是 `status === "awaiting_approval"`：状态帧与审批请求是两个
   * 来源，状态可能先到（那一刻点进去还没有审批框）。以请求为准才能保证
   * 「岛上说有事、点进去就真有事」。
   */
  awaitingSince: number | null;
}
```

```ts
export function buildIslandModel(
  inputs: readonly IslandInput[],
  currentId: string | null,
): IslandModel {
  const awaiting: IslandAwaiting[] = [];
  const running: IslandRunning[] = [];
  const finished: IslandFinished[] = [];

  for (const input of inputs) {
    // 等审批优先吸收这条会话：一条会话同一时刻只有一个真实状态，
    // 三处都显示会让人以为是三个任务（spec §4.2）。
    if (input.awaitingSince !== null) {
      awaiting.push({
        threadId: input.threadId,
        title: input.title,
        awaitingSince: input.awaitingSince,
      });
      continue;
    }
    if (input.status === "running") {
      running.push({ threadId: input.threadId, title: input.title });
    }
    // 当前会话跑完不算「待关注」：用户正看着。等审批不受这条约束（决策 7）。
    if (input.unread && input.threadId !== currentId) {
      finished.push({
        threadId: input.threadId,
        title: input.title,
        outcome: input.outcome ?? "completed",
        completedAt: input.completedAt,
      });
    }
  }

  // 卡得最久的在最上面；同值按 id，保证同一状态永远产出同一顺序。
  awaiting.sort((a, b) =>
    a.awaitingSince !== b.awaitingSince
      ? a.awaitingSince - b.awaitingSince
      : a.threadId < b.threadId
        ? -1
        : a.threadId > b.threadId
          ? 1
          : 0,
  );
  running.sort((a, b) => (a.threadId < b.threadId ? -1 : a.threadId > b.threadId ? 1 : 0));
  finished.sort((a, b) => b.completedAt - a.completedAt);

  // 共用配额，等审批先占位：审批永远不被挤掉，只可能挤掉已完成。
  const awaitingShown = awaiting.slice(0, ISLAND_MAX_FINISHED);
  const remaining = Math.max(0, ISLAND_MAX_FINISHED - awaitingShown.length);
  const overflow =
    awaiting.length - awaitingShown.length + Math.max(0, finished.length - remaining);

  return {
    awaiting: awaitingShown,
    running,
    finished: finished.slice(0, remaining),
    finishedOverflow: overflow,
  };
}
```

```ts
export function islandModelIsEmpty(model: IslandModel): boolean {
  return (
    model.awaiting.length === 0 &&
    model.running.length === 0 &&
    model.finished.length === 0
  );
}
```

- [ ] **Step 4: 跑测试确认全绿**

Run: `cd desktop && npx vitest run src/lib/island/model.test.ts`
Expected: PASS。既有 13 个用例（含 `does not treat awaiting_approval as running`）应全部仍通过——它的输入没有 `awaitingSince`（补成 `null` 后），走 `status === "running"` 判据，结论不变。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/island/model.ts desktop/src/lib/island/model.test.ts
git commit -m "feat(island): 等审批成为独立条目，与已完成共用配额并优先占位"
```

---

### Task 3: 去抖比较认识新字段

**Files:**
- Modify: `desktop/src/lib/island/report.ts`（`islandModelsEqual`）
- Test: `desktop/src/lib/island/report.test.ts`

**Interfaces:**
- Consumes: `IslandModel.awaiting`（Task 2）。
- Produces: `islandModelsEqual(a, b)` 把 `awaiting` 纳入比较，漏掉它会导致「另一条开始等审批了岛却不更新」。

- [ ] **Step 1: 写失败测试**

`report.test.ts` 里所有内联模型字面量要先补 `awaiting: []`（否则 TS 报缺属性）。然后追加：

```ts
it("detects an awaiting item appearing", () => {
  const a: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };
  const b: IslandModel = {
    awaiting: [{ threadId: "p1", title: "重构登录", awaitingSince: 1000 }],
    running: [],
    finished: [],
    finishedOverflow: 0,
  };
  expect(islandModelsEqual(a, b)).toBe(false);
});

it("detects a changed awaiting timestamp", () => {
  const mk = (since: number): IslandModel => ({
    awaiting: [{ threadId: "p1", title: "重构登录", awaitingSince: since }],
    running: [],
    finished: [],
    finishedOverflow: 0,
  });
  expect(islandModelsEqual(mk(1000), mk(2000))).toBe(false);
});

it("does not report a change when awaiting is identical", () => {
  const mk = (): IslandModel => ({
    awaiting: [{ threadId: "p1", title: "重构登录", awaitingSince: 1000 }],
    running: [],
    finished: [],
    finishedOverflow: 0,
  });
  expect(islandModelsEqual(mk(), mk())).toBe(true);
});
```

- [ ] **Step 2: 跑测试确认变红**

Run: `cd desktop && npx vitest run src/lib/island/report.test.ts`
Expected: FAIL——`detects an awaiting item appearing` 会返回 `true`（比较不到 `awaiting`），断言 `toBe(false)` 失败。

- [ ] **Step 3: 最小实现**

在 `islandModelsEqual` 里，`if (a.finished.length !== b.finished.length) return false;` **之前**插入：

```ts
  if (a.awaiting.length !== b.awaiting.length) return false;
  for (let i = 0; i < a.awaiting.length; i += 1) {
    const x = a.awaiting[i];
    const y = b.awaiting[i];
    if (
      x.threadId !== y.threadId ||
      x.title !== y.title ||
      x.awaitingSince !== y.awaitingSince
    ) {
      return false;
    }
  }
```

- [ ] **Step 4: 跑测试确认全绿**

Run: `cd desktop && npx vitest run src/lib/island/report.test.ts`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/island/report.ts desktop/src/lib/island/report.test.ts
git commit -m "feat(island): 去抖比较纳入等审批条目"
```

---

### Task 4: 把审批请求折算进扁平输入

**Files:**
- Modify: `desktop/src/lib/islandBridge.ts`（`collectIslandInputs` 内 push）
- Test: `desktop/src/lib/islandBridge.test.ts`

**Interfaces:**
- Consumes: `ThreadView.awaitingSince`（Task 1）、`IslandInput.awaitingSince`（Task 2）。
- Produces: `collectIslandInputs` 产出的每条 input 带上 `awaitingSince`。

- [ ] **Step 1: 写失败测试**

既有用例 `reads status and unread from the store, title from the list` 的期望对象要补 `awaitingSince: null`。再追加：

```ts
it("carries awaitingSince through from the store", () => {
  const store = new ThreadStore();
  store.setApproval(approval("perm-1", "a"));
  const inputs = collectIslandInputs([group([summary("a", "重构登录")])], [], store);
  expect(inputs[0].awaitingSince).not.toBeNull();
});

it("reports null when no approval is waiting", () => {
  const store = new ThreadStore();
  store.view("a").status = "running";
  const inputs = collectIslandInputs([group([summary("a", "重构登录")])], [], store);
  expect(inputs[0].awaitingSince).toBeNull();
});
```

- [ ] **Step 2: 跑测试确认变红**

Run: `cd desktop && npx vitest run src/lib/islandBridge.test.ts`
Expected: FAIL——`inputs[0].awaitingSince` 为 `undefined`。

- [ ] **Step 3: 最小实现**

`collectIslandInputs` 里 `inputs.push({...})` 加上一个字段：

```ts
    inputs.push({
      threadId,
      title,
      status: view.status,
      unread: view.unread,
      outcome,
      completedAt: view.lastCompletedAt,
      awaitingSince: view.awaitingSince,
    });
```

- [ ] **Step 4: 跑测试确认全绿**

Run: `cd desktop && npx vitest run src/lib/islandBridge.test.ts`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/islandBridge.ts desktop/src/lib/islandBridge.test.ts
git commit -m "feat(island): 扁平输入带上审批到达时刻"
```

---

### Task 5: Rust 认识 `awaiting`（只为不误隐藏窗口）

**Files:**
- Modify: `desktop/src-tauri/src/island.rs`（`IslandModel` 约 :40-53、`is_empty` 约 :48、测试约 :490-580）
- Test: 同文件 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: 前端 `IslandModel.awaiting`（Task 2）的序列化形状。
- Produces: `IslandAwaiting { thread_id, title, awaiting_since }`（`#[serde(rename = "awaitingSince")]`）、`IslandModel.awaiting: Vec<IslandAwaiting>`、`is_empty` 计入它。

- [ ] **Step 1: 写失败测试**

在 `mod tests` 内追加：

```rust
    /// 只有等审批时岛必须可见：这是本次功能的全部意义。
    #[test]
    fn awaiting_alone_is_not_empty() {
        let model = IslandModel {
            awaiting: vec![IslandAwaiting {
                thread_id: "a".into(),
                title: "A".into(),
                awaiting_since: 1000,
            }],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        };
        assert!(!model.is_empty());
    }

    /// 前端推来的 JSON 必须能反序列化：字段名以 `awaitingSince` 上线。
    #[test]
    fn awaiting_deserialises_from_the_frontend_shape() {
        let json = r#"{
            "awaiting":[{"threadId":"a","title":"A","awaitingSince":1000}],
            "running":[],"finished":[],"finishedOverflow":0
        }"#;
        let model: IslandModel = serde_json::from_str(json).expect("must parse");
        assert_eq!(model.awaiting.len(), 1);
        assert_eq!(model.awaiting[0].awaiting_since, 1000);
    }
```

- [ ] **Step 2: 跑测试确认变红**

Run: `cd desktop/src-tauri && cargo test --lib awaiting`
Expected: 编译失败——`IslandAwaiting` 不存在、`IslandModel` 没有 `awaiting` 字段。

- [ ] **Step 3: 最小实现**

```rust
/// 一条等待用户决定的会话。`awaiting_since` 只用于排序，Rust 侧不解释它。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandAwaiting {
    pub thread_id: String,
    pub title: String,
    #[serde(rename = "awaitingSince")]
    pub awaiting_since: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandModel {
    pub awaiting: Vec<IslandAwaiting>,
    pub running: Vec<IslandRunning>,
    pub finished: Vec<IslandFinished>,
    #[serde(rename = "finishedOverflow")]
    pub finished_overflow: u32,
}

impl IslandModel {
    /// 空模型 = 该把窗口藏起来。
    fn is_empty(&self) -> bool {
        self.awaiting.is_empty() && self.running.is_empty() && self.finished.is_empty()
    }
}
```

注意 `awaiting` 要加 `#[serde(default)]` 吗？**不加**：前端总是发送该字段（Task 2 保证），缺字段说明版本错配，让反序列化直接失败比静默当成空更安全。但**其余**六个既有 `IslandModel` 构造点（`island_state` 兜底、`IslandSnapshot::new`、`current()` 兜底、`island_set_enabled` 的清空、以及四个测试字面量）都要补 `awaiting: vec![]`。

- [ ] **Step 4: 跑测试确认全绿**

Run: `cd desktop/src-tauri && cargo test --lib island`
Expected: PASS，14 个既有用例 + 2 个新用例全过。

- [ ] **Step 5: clippy**

Run: `cd desktop/src-tauri && cargo clippy --all-targets`
Expected: 0 warning / 0 error。

- [ ] **Step 6: 提交**

```bash
git add desktop/src-tauri/src/island.rs
git commit -m "feat(island): 壳认识 awaiting 字段，只有等审批时不再误隐藏窗口"
```

---

### Task 6: 渲染等审批行

**Files:**
- Create: `desktop/src/components/IslandRow.tsx`（共用行外壳）
- Modify: `desktop/src/components/FinishedRow.tsx`（改用 `IslandRow`）
- Modify: `desktop/src/components/FinishedList.tsx`（渲染两类条目）
- Modify: `desktop/src/components/DynamicIsland.tsx`（形状判据含 `awaiting`）
- Test: `desktop/src/components/DynamicIsland.test.tsx`

**Interfaces:**
- Consumes: `IslandModel.awaiting`（Task 2）。
- Produces:
  - `IslandRow({ icon, iconClassName, title, meta, testId, onOpen, threadId, ariaMetaHidden })`
  - `FinishedList({ awaiting, items, overflow, now, onOpen })`

- [ ] **Step 1: 写失败测试**

`DynamicIsland.test.tsx` 里所有模型字面量补 `awaiting: []`，并新增常量与用例：

```tsx
const awaitingOnly: IslandModel = {
  awaiting: [{ threadId: "p1", title: "重构登录模块", awaitingSince: NOW - 120_000 }],
  running: [],
  finished: [],
  finishedOverflow: 0,
};

const awaitingAndFinished: IslandModel = {
  awaiting: [{ threadId: "p1", title: "重构登录模块", awaitingSince: NOW - 120_000 }],
  running: [],
  finished: [{ threadId: "f1", title: "迁移数据库", outcome: "completed", completedAt: NOW - 60_000 }],
  finishedOverflow: 0,
};

it("renders an awaiting row with the pause icon and its label", () => {
  render(<DynamicIsland model={awaitingOnly} now={NOW} onOpen={() => {}} />);
  expect(screen.getByText("重构登录模块")).toBeTruthy();
  expect(screen.getByText("待审批")).toBeTruthy();
  expect(screen.getByText("⏸")).toBeTruthy();
});

it("puts awaiting above finished", () => {
  render(<DynamicIsland model={awaitingAndFinished} now={NOW} onOpen={() => {}} />);
  const rows = screen.getAllByTestId("island-confirm-row");
  expect(rows[0].textContent).toContain("重构登录模块");
  expect(rows[1].textContent).toContain("迁移数据库");
});

it("keeps awaiting rows inside the same live region as finished", () => {
  render(<DynamicIsland model={awaitingAndFinished} now={NOW} onOpen={() => {}} />);
  const region = screen.getByRole("status");
  expect(region.textContent).toContain("重构登录模块");
  expect(region.textContent).toContain("迁移数据库");
});

it("reports the clicked awaiting thread id", () => {
  const onOpen = vi.fn();
  render(<DynamicIsland model={awaitingOnly} now={NOW} onOpen={onOpen} />);
  fireEvent.click(screen.getByText("重构登录模块"));
  expect(onOpen).toHaveBeenCalledWith("p1");
});

it("uses the multi-row shape when only awaiting exists", () => {
  const { container } = render(<DynamicIsland model={awaitingOnly} now={NOW} onOpen={() => {}} />);
  expect(container.firstChild?.className).toContain("rounded-2xl");
});
```

- [ ] **Step 2: 跑测试确认变红**

Run: `cd desktop && npx vitest run src/components/DynamicIsland.test.tsx`
Expected: FAIL——`待审批`、`⏸`、`island-confirm-row` 都找不到。

- [ ] **Step 3: 抽共用行外壳并最小实现**

`desktop/src/components/IslandRow.tsx`：

```tsx
/**
 * 「待你确认」类条目共用的行外壳：等审批与已完成的行，热区、截断、无障碍
 * 属性完全一致，只有图标与右侧信息不同。
 *
 * 抽出来而不是让 FinishedRow 兼容两种条目：FinishedRow 按 `IslandOutcome`
 * 查图标表，把「等审批」硬塞进那个联合类型会让「三种结束状态」这个语义变脏。
 */
export function IslandRow({
  icon,
  iconClassName,
  title,
  meta,
  testId,
  threadId,
  onOpen,
}: {
  icon: string;
  iconClassName: string;
  title: string;
  /** 右侧辅助信息。对读屏隐藏：它每分钟会变一次，会让整表被反复重播。 */
  meta: string;
  testId: string;
  threadId: string;
  onOpen: (threadId: string) => void;
}) {
  return (
    <button
      type="button"
      data-testid={testId}
      className="flex w-full items-center gap-2 rounded px-3 py-1 text-left text-xs text-fg hover:bg-raised"
      onClick={() => onOpen(threadId)}
      title={title}
    >
      <span aria-hidden="true" className={`shrink-0 ${iconClassName}`}>
        {icon}
      </span>
      <span className="min-w-0 flex-1 truncate">{title}</span>
      <span className="shrink-0 text-fg-subtle" aria-hidden="true">
        {meta}
      </span>
    </button>
  );
}
```

`FinishedRow.tsx` 改为委托（保留 `OUTCOME_ICON` / `OUTCOME_COLOR` 两张表与 `relativeTime` 调用）：

```tsx
import { IslandRow } from "./IslandRow";
import { relativeTime } from "../lib/island/time";
import type { IslandFinished, IslandOutcome } from "../lib/island/model";

const OUTCOME_ICON: Record<IslandOutcome, string> = {
  completed: "✓",
  failed: "✗",
  interrupted: "⊘",
};

const OUTCOME_COLOR: Record<IslandOutcome, string> = {
  completed: "text-fg-muted",
  // `--trace-danger` 随主题切换（深 #f87171 / 浅 #b91c1c），两套主题都 >= 5.1:1。
  failed: "text-trace-danger",
  interrupted: "text-fg-subtle",
};

export function FinishedRow({
  item,
  now,
  onOpen,
}: {
  item: IslandFinished;
  now: number;
  onOpen: (threadId: string) => void;
}) {
  return (
    <IslandRow
      icon={OUTCOME_ICON[item.outcome]}
      iconClassName={OUTCOME_COLOR[item.outcome]}
      title={item.title}
      meta={relativeTime(item.completedAt, now)}
      testId="island-finished-row"
      threadId={item.threadId}
      onOpen={onOpen}
    />
  );
}
```

新建 `AwaitingRow`（放在 `FinishedList.tsx` 内部即可，或单独文件）：

```tsx
import { IslandRow } from "./IslandRow";
import type { IslandAwaiting } from "../lib/island/model";

/**
 * 等审批行。图标与已完成同色（`text-fg-muted`），靠形状区分——不做颜色强调，
 * 否则就变成设计里被否掉的「琥珀色高亮」方案。
 */
export function AwaitingRow({
  item,
  onOpen,
}: {
  item: IslandAwaiting;
  onOpen: (threadId: string) => void;
}) {
  return (
    <IslandRow
      icon="⏸"
      iconClassName="text-fg-muted"
      title={item.title}
      meta="待审批"
      testId="island-confirm-row"
      threadId={item.threadId}
      onOpen={onOpen}
    />
  );
}
```

`FinishedList.tsx` 改为同时渲染两段（注意 `testId` 要一致，`puts awaiting above finished` 才能取到同一序列）：

```tsx
export function FinishedList({
  awaiting,
  items,
  overflow,
  now,
  onOpen,
}: {
  awaiting: IslandAwaiting[];
  items: IslandFinished[];
  overflow: number;
  now: number;
  onOpen: (threadId: string) => void;
}) {
  const isEmpty = awaiting.length === 0 && items.length === 0;
  const containerClass = isEmpty ? "sr-only" : "flex flex-col gap-0.5 py-1";

  return (
    <div className={containerClass} role="status" aria-live="polite">
      {awaiting.map((item) => (
        <AwaitingRow key={item.threadId} item={item} onOpen={onOpen} />
      ))}
      {items.map((item) => (
        <FinishedRow key={item.threadId} item={item} now={now} onOpen={onOpen} />
      ))}
      {overflow > 0 && (
        <div className="px-3 py-0.5 text-xs text-fg-subtle">{`还有 ${overflow} 个`}</div>
      )}
    </div>
  );
}
```

`DynamicIsland.tsx`：把 `hasFinished` 换成「有没有待确认条目」，并把 `awaiting` 透传下去：

```tsx
  const hasConfirm = model.awaiting.length > 0 || model.finished.length > 0;
  const singleRow = !hasConfirm;
```

```tsx
      <FinishedList
        awaiting={model.awaiting}
        items={model.finished}
        overflow={model.finishedOverflow}
        now={now}
        onOpen={onOpen}
      />
```

- [ ] **Step 4: 跑测试确认全绿**

Run: `cd desktop && npx vitest run src/components/DynamicIsland.test.tsx`
Expected: PASS，含既有「播报区先于第一条完成项存在」等用例。

- [ ] **Step 5: 类型检查 + 全量前端测试**

Run: `cd desktop && npx tsc --noEmit && npx vitest run`
Expected: tsc 无输出；vitest 全绿。这一步会暴露任何漏补 `awaiting: []` 的调用点（`App.test.tsx` 等）。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/components/IslandRow.tsx desktop/src/components/AwaitingRow.tsx \
        desktop/src/components/FinishedRow.tsx desktop/src/components/FinishedList.tsx \
        desktop/src/components/DynamicIsland.tsx desktop/src/components/DynamicIsland.test.tsx
git commit -m "feat(island): 渲染等审批行，⏸ 与「待审批」靠形状与已完成区分"
```

---

### Task 7: 同步父设计的判据，并登记文档

**Files:**
- Modify: `docs/superpowers/specs/2026-11-24-dynamic-island-design.md`（§4.2、§4.3）
- Modify: `docs/project-management/desktop.md`（灵动岛小节新增一条）
- Modify: `docs/project-management/README.md`（desktop 计数 +1）

**Interfaces:**
- Consumes: 前面六个任务的最终行为。
- Produces: 文档与代码一致，不再有「等审批不算在跑、也不显示」的矛盾表述。

- [ ] **Step 1: 改写父设计 §4.2**

把「两类条目的判据」整节替换为三类互斥判据，并显式写明：「`awaiting_approval` 曾经被判为『不算在跑也因此不显示』，2026-11-26 起改为第三类条目，理由与判据见 [等审批设计](./2026-11-26-island-awaiting-approval-design.md)」。§4.3 补上等审批的排序与配额优先级。

- [ ] **Step 2: 登记 project-management**

`docs/project-management/desktop.md` 的灵动岛小节末尾追加一条 `[x]`，写明判据（`cd desktop && npx vitest run src/lib/island src/components/DynamicIsland.test.tsx src/lib/threadStore.test.ts src/lib/islandBridge.test.ts`）与真机验收仍待执行。

`docs/project-management/README.md` 的 desktop 行计数改为新的「完成 / 总计」（当前为 `138 / 161`，加一条后为 `139 / 162`；以改完后的实际统计为准，用 `grep -c '^- \[x\]'` 复核）。

- [ ] **Step 3: 提交**

```bash
git add docs/superpowers/specs/2026-11-24-dynamic-island-design.md \
        docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs(island): 同步父设计判据并把等审批显示登记进模块清单"
```

---

## 自查记录

- **规格覆盖**：spec §4.1（输入字段）= Task 1+2+4；§4.2（三条互斥判据）= Task 2；§4.3（排序与配额）= Task 2；§4.4（本地时间的下限）= Task 1 注释 + §9 明确不做；§5（数据流与去抖）= Task 3；§6（渲染、播报区、无障碍）= Task 6；§7.1（awaitingSince 三条退出路径）= Task 1 Step 3；§8（测试）= 各任务 Step 1；§7 表格里「父设计判据同步」= Task 7。
- **占位符**：无 TBD / TODO；每个实现步骤都给了可直接粘贴的代码。
- **类型一致**：`IslandAwaiting.awaitingSince`（number）与 Rust 侧 `awaiting_since: i64` 的 JSON 名统一为 `awaitingSince`；`IslandRow` 的 `meta` / `testId` / `threadId` 在 Task 6 内定义并被两个消费者使用，命名一致。
- **已知风险**：Task 5 的「不加 `#[serde(default)]`」意味着旧前端（没有 `awaiting` 字段）配新壳会在 `island_report` 反序列化失败。考虑到壳与 sidecar/前端总是同包发布，接受；若实施时发现存在混用，改为 `#[serde(default)]`。
