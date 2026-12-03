# 灵动岛空状态同步与跨槽位键修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复打开最后一条已完成任务后灵动岛仍残留显示（且二次点击无反应）的根因，并补齐跨槽位键一致性与回归测试。

**Architecture:** Rust 侧在 `apply_model` 空模型分支先推送 `island://model` 再隐藏窗口，并在 `island_resize` 中用 `IslandSnapshot::is_empty()` 阻止迟到尺寸回调复活已清空的窗口；前端侧把 `buildIslandModel` 的当前会话豁免条件与 `detectPeekTrigger` 的新增检测键统一升级为 `(slot, threadId)` 复合键。

**Tech Stack:** Rust / Tauri (`desktop/src-tauri`), TypeScript / React / Vitest (`desktop/src`).

## Global Constraints

- 所有改动在独立 worktree 分支完成，严禁在 `main` 上直接修改或提交。
- `buildIslandModel` 第三参数 `currentSlot` 必须带默认值 `"local"`，不破坏既有两参调用点与单测。
- `island_resize` 的空快照守卫不得破坏「非空模型下首次 0x0 隐藏后由正尺寸 `show()` 自愈」的行为。
- 提交前必须执行 `cargo fmt --all`（在 `yi-agent-rs/` 与 `desktop/src-tauri/`）、`desktop/` 下 `npm test`、以及 `yi-agent-rs/` 下 `just ci`。
- 完成后按项目规范检查并同步 `docs/project-management/desktop.md`（及 `docs/project-management/README.md` 计数，如有新增条目）。

---

### Task 1: Rust 侧空模型推送与 `island_resize` 空快照守卫

**Files:**
- Modify: `desktop/src-tauri/src/island.rs:193-256`, `desktop/src-tauri/src/island.rs:405-451`, `desktop/src-tauri/src/island.rs:525-581`
- Test: `desktop/src-tauri/src/island.rs` (`mod tests`)

**Interfaces:**
- Produces:
  - `IslandSnapshot::is_empty(&self) -> bool`
  - `apply_model` 在窗口存在且 `model.is_empty()` 时先 `emit_to(ISLAND_WINDOW, "island://model", model)` 再 `window.hide()`
  - `island_resize` 在 `IslandSnapshot::is_empty()` 为真时调用 `window.hide()` 并直接返回 `Ok(())`，不调用 `window.show()`

- [ ] **Step 1: 在 `desktop/src-tauri/src/island.rs` 的 `mod tests` 末尾新增失败测试**

在 `desktop/src-tauri/src/island.rs` 的 `mod tests` 中新增三个测试，覆盖：
1. `IslandSnapshot::is_empty()` 状态转移；
2. `apply_model` 在窗口存在且收到空模型时，发出 `island://model` 空事件并隐藏窗口；
3. `island_resize` 在快照为空时收到正尺寸不会重新 `show()`（快照非空时仍会 `show()`）。

```rust
    #[test]
    fn snapshot_is_empty_tracks_latest_model() {
        let snapshot = IslandSnapshot::new();
        assert!(snapshot.is_empty());

        snapshot.record(&IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![IslandFinished {
                thread_id: "t1".into(),
                slot: "local".into(),
                title: "Done".into(),
                outcome: "completed".into(),
                completed_at: 100,
            }],
            finished_overflow: 0,
        });
        assert!(!snapshot.is_empty());

        snapshot.record(&IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        });
        assert!(snapshot.is_empty());
    }

    #[test]
    fn apply_model_emits_empty_model_before_hiding_existing_window() {
        use std::sync::{Arc, Mutex};
        use tauri::Listener;

        let app = tauri::test::mock_app();
        let island = tauri::WebviewWindowBuilder::new(&app, ISLAND_WINDOW, Default::default())
            .visible(true)
            .build()
            .expect("mock island window");

        let received: Arc<Mutex<Vec<IslandModel>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        island.listen("island://model", move |event| {
            if let Ok(model) = serde_json::from_str::<IslandModel>(event.payload()) {
                sink.lock().unwrap().push(model);
            }
        });

        let empty = IslandModel {
            awaiting: vec![],
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        };
        apply_model(app.handle(), empty.clone()).expect("apply_model must succeed");

        let payloads = received.lock().unwrap();
        assert_eq!(
            payloads.as_slice(),
            &[empty],
            "empty model must be emitted to the island view so it clears stale state and timers"
        );
        assert!(
            !island.is_visible().unwrap_or(true),
            "empty model must hide the island window"
        );
    }

    #[test]
    fn island_resize_does_not_reshow_when_snapshot_is_empty() {
        use tauri::Manager;

        let app = tauri::test::mock_app();
        app.manage(IslandSnapshot::new());
        let island = tauri::WebviewWindowBuilder::new(&app, ISLAND_WINDOW, Default::default())
            .visible(false)
            .build()
            .expect("mock island window");

        // 快照为空时，迟到的收起尺寸上报不得把窗口重新显示出来。
        island_resize(island.clone(), 220.0, 32.0).expect("resize must succeed");
        assert!(
            !island.is_visible().unwrap_or(true),
            "late positive resize must not resurrect a hidden window while snapshot is empty"
        );

        // 快照非空时，正尺寸上报仍必须能把窗口拉回可见（首次 0x0 隐藏后的自愈路径）。
        app.state::<IslandSnapshot>().record(&IslandModel {
            awaiting: vec![],
            running: vec![IslandRunning {
                thread_id: "r1".into(),
                slot: "local".into(),
                title: "Running".into(),
            }],
            finished: vec![],
            finished_overflow: 0,
        });
        island_resize(island.clone(), 220.0, 32.0).expect("resize must succeed");
        assert!(
            island.is_visible().unwrap_or(false),
            "positive resize must still show the window when snapshot is non-empty"
        );
    }
```

- [ ] **Step 2: 运行 Rust 单元测试验证失败**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml island::tests`
Expected: 编译失败（缺 `IslandSnapshot::is_empty`）或新增测试 FAIL。

- [ ] **Step 3: 实现 `IslandSnapshot::is_empty`、`apply_model` 空模型推送与 `island_resize` 空快照守卫**

在 `desktop/src-tauri/src/island.rs` 中：

1. 在 `IslandSnapshot` 中新增 `is_empty` 方法：
```rust
    /// 当前快照是否为空模型。锁中毒时按空处理，避免把窗口凭空拉回可见。
    pub fn is_empty(&self) -> bool {
        self.0.lock().map(|guard| guard.is_empty()).unwrap_or(true)
    }
```

2. 抽出 `emit_model` 辅助函数并在 `apply_model` 空分支与 `show_model` 中调用：
```rust
/// 定向把一帧模型推给浮窗（无论空或非空）。
fn emit_model<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    model: IslandModel,
) -> tauri::Result<()> {
    use tauri::{Emitter, EventTarget};

    app.emit_to(
        EventTarget::AnyLabel {
            label: ISLAND_WINDOW.to_string(),
        },
        "island://model",
        model,
    )
}
```

`apply_model` 的空模型分支改为：
```rust
    if model.is_empty() {
        // 必须先把空模型推给浮窗再隐藏：否则浮窗内部状态仍保留上一帧条目，
        // 正在跑的收起动画结束后会上报正尺寸，且与 `island_state` 拉取结果不一致。
        emit_model(app, model)?;
        window.hide()?;
        return Ok(());
    }
```

`show_model` 中复用 `emit_model(app, model)?;` 替代重复的 `app.emit_to(...)`。

3. 在 `island_resize` 处理正尺寸分支前加入快照空检查：
```rust
    // 快照已空说明主窗口已宣告空闲：拒绝任何迟到的正尺寸回调（例如收起动画的
    // 260ms 兜底定时器），防止把刚隐藏的窗口重新拉回屏幕。
    if app
        .try_state::<IslandSnapshot>()
        .is_some_and(|snapshot| snapshot.is_empty())
    {
        let _ = window.hide();
        return Ok(());
    }
```

- [ ] **Step 4: 运行 Rust 单元测试验证通过**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml island::tests`
Expected: PASS（全部通过，含新增 3 条测试）。

- [ ] **Step 5: 提交 Task 1**

```bash
cargo fmt --manifest-path desktop/src-tauri/Cargo.toml
git add desktop/src-tauri/src/island.rs
git commit -m "fix(island): emit empty model before hiding and guard resize against empty snapshot"
```

---

### Task 2: 前端跨槽位键修复（`buildIslandModel` 与 `detectPeekTrigger`）

**Files:**
- Modify: `desktop/src/lib/island/model.ts:102-135`
- Modify: `desktop/src/lib/island/stateMachine.ts:9-25`
- Modify: `desktop/src/App.tsx:4664-4669`
- Test: `desktop/src/lib/island/model.test.ts`
- Test: `desktop/src/lib/island/stateMachine.test.ts`

**Interfaces:**
- Produces:
  - `buildIslandModel(inputs: readonly IslandInput[], currentId: string | null, currentSlot: string = "local"): IslandModel`
  - `detectPeekTrigger(prev: IslandModel, next: IslandModel): boolean` 使用 `(slot, threadId)` 复合键

- [ ] **Step 1: 在 `model.test.ts` 与 `stateMachine.test.ts` 补齐跨槽位失败测试**

在 `desktop/src/lib/island/model.test.ts` 的 `describe("buildIslandModel", ...)` 末尾新增：

```ts
  it("only excludes the current thread when both slot and threadId match", () => {
    const remoteFinished: IslandInput = {
      ...finished("a", 100),
      slot: "gpu-1",
    };
    const localFinished = finished("a", 100);

    // 当前打开 local:a 时，应排除 local:a，但不应误排除 gpu-1:a。
    const m = buildIslandModel([localFinished, remoteFinished], "a", "local");
    expect(m.finished).toHaveLength(1);
    expect(m.finished[0].slot).toBe("gpu-1");
    expect(m.finished[0].threadId).toBe("a");
  });
```

在 `desktop/src/lib/island/stateMachine.test.ts` 的 `describe("detectPeekTrigger", ...)` 末尾新增：

```ts
  it("treats the same threadId in a different slot as a new item", () => {
    const prevFinished: IslandModel = {
      ...EMPTY,
      finished: [
        { slot: "local", threadId: "t1", title: "Local", outcome: "completed", completedAt: 1000 },
      ],
    };
    const nextFinished: IslandModel = {
      ...EMPTY,
      finished: [
        { slot: "gpu-1", threadId: "t1", title: "Remote", outcome: "completed", completedAt: 2000 },
        { slot: "local", threadId: "t1", title: "Local", outcome: "completed", completedAt: 1000 },
      ],
    };
    expect(detectPeekTrigger(prevFinished, nextFinished)).toBe(true);

    const prevAwaiting: IslandModel = {
      ...EMPTY,
      awaiting: [{ slot: "local", threadId: "t1", title: "Local", awaitingSince: 1000 }],
    };
    const nextAwaiting: IslandModel = {
      ...EMPTY,
      awaiting: [
        { slot: "local", threadId: "t1", title: "Local", awaitingSince: 1000 },
        { slot: "gpu-1", threadId: "t1", title: "Remote", awaitingSince: 2000 },
      ],
    };
    expect(detectPeekTrigger(prevAwaiting, nextAwaiting)).toBe(true);
  });
```

- [ ] **Step 2: 运行前端单测验证新增测试失败**

Run: `cd desktop && npx vitest run src/lib/island/model.test.ts src/lib/island/stateMachine.test.ts`
Expected: 两条新增跨槽位测试 FAIL。

- [ ] **Step 3: 实现 `buildIslandModel`、`detectPeekTrigger` 与 `App.tsx` 传参**

1. 修改 `desktop/src/lib/island/model.ts:102-135`：
```ts
export function buildIslandModel(
  inputs: readonly IslandInput[],
  currentId: string | null,
  currentSlot: string = "local",
): IslandModel {
  const awaiting: IslandAwaiting[] = [];
  const running: IslandRunning[] = [];
  const finished: IslandFinished[] = [];

  for (const input of inputs) {
    // 等审批优先吸收这条会话：一条会话同一时刻只有一个真实状态，
    // 三处都显示会让人以为是三个任务（spec §4.2）。
    if (input.awaitingSince !== null) {
      awaiting.push({
        slot: input.slot,
        threadId: input.threadId,
        title: input.title,
        awaitingSince: input.awaitingSince,
      });
      continue;
    }
    if (input.status === "running") {
      running.push({ slot: input.slot, threadId: input.threadId, title: input.title });
    }
    // 当前会话跑完不算「待关注」：用户正看着。必须同时匹配槽位与会话 id，
    // 否则打开 local:t1 会误把另一台机器上的 t1 从已完成列表里滤掉。
    // 等审批不受这条约束（决策 7）。
    const isCurrent =
      currentId !== null &&
      input.threadId === currentId &&
      input.slot === currentSlot;
    if (input.unread && !isCurrent) {
      finished.push({
        slot: input.slot,
        threadId: input.threadId,
        title: input.title,
        outcome: input.outcome ?? "completed",
        completedAt: input.completedAt,
      });
    }
  }
```

2. 修改 `desktop/src/lib/island/stateMachine.ts:9-25`：
```ts
const itemKey = (item: { slot: string; threadId: string }): string =>
  `${item.slot}\0${item.threadId}`;

/**
 * 判断新模型相对旧模型是否出现了需要短暂自动展开（peek）的关键事件：
 * 新增 `awaiting` 条目或新增 `finished` 条目。仅 `running` 变化不触发。
 */
export function detectPeekTrigger(prev: IslandModel, next: IslandModel): boolean {
  const prevAwaiting = new Set(prev.awaiting.map(itemKey));
  for (const item of next.awaiting) {
    if (!prevAwaiting.has(itemKey(item))) return true;
  }

  const prevFinished = new Set(prev.finished.map(itemKey));
  for (const item of next.finished) {
    if (!prevFinished.has(itemKey(item))) return true;
  }

  return false;
}
```

3. 修改 `desktop/src/App.tsx:4664-4669`：
```ts
    const next = buildIslandModel(
      // 侧栏列表描述的是**当前活动槽位**的会话（非活动槽位的帧不写视图，见
      // `ownsThreadView`），故每一条都带当前槽位。浮窗跳转据此先切回来。
      collectIslandInputs(sess.groups, sess.pinned, store, activeSlotRef.current),
      sess.currentId,
      activeSlotRef.current,
    );
```

- [ ] **Step 4: 运行前端单测验证通过**

Run: `cd desktop && npx vitest run src/lib/island/model.test.ts src/lib/island/stateMachine.test.ts`
Expected: PASS。

- [ ] **Step 5: 提交 Task 2**

```bash
git add desktop/src/lib/island/model.ts desktop/src/lib/island/stateMachine.ts desktop/src/App.tsx desktop/src/lib/island/model.test.ts desktop/src/lib/island/stateMachine.test.ts
git commit -m "fix(island): key current-thread filter and peek detection by (slot, threadId)"
```

---

### Task 3: 主窗口闭环回归测试与项目进度文档同步

**Files:**
- Test: `desktop/src/App.test.tsx`（在现有灵动岛上报测试区块补充闭环用例）
- Modify: `docs/project-management/desktop.md`（若记录了灵动岛已知缺陷或条目则同步更新）

**Interfaces:**
- Consumes: Task 1 与 Task 2 的完整链路行为

- [ ] **Step 1: 在 `desktop/src/App.test.tsx` 灵动岛测试区块添加「打开已完成会话后上报空模型」闭环测试**

在 `desktop/src/App.test.tsx` 现有的灵动岛上报 `describe` 块内（参考附近「后台会话完成后上报 finished」的测试夹具写法），新增一条用例：
1. 初始选中 `t1`，让后台会话 `t2` 收到 `turn/completed`；断言最后一次 `island_report` 的 `finished` 包含 `t2`。
2. 点击侧栏（或触发 `island://open-thread`）打开 `t2`；断言最新一次 `island_report` 发出空模型 `{ awaiting: [], running: [], finished: [], finishedOverflow: 0 }`。

- [ ] **Step 2: 运行 `App.test.tsx` 与全量前端测试**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "灵动岛|island"`
然后运行全量前端测试：
Run: `cd desktop && npm test`
Expected: 全部 PASS。

- [ ] **Step 3: 同步项目进度文档并运行全量门禁**

检查 `docs/project-management/desktop.md` 与 `docs/project-management/bug-list.md`，按项目规则记录本次修复的可验证判据（代码位置与测试命令）；如有条目数变化同步 `docs/project-management/README.md`。

运行完整门禁：
```bash
cd yi-agent-rs && cargo fmt --all && just ci
cargo test --manifest-path ../desktop/src-tauri/Cargo.toml
cd ../desktop && npm test
```
Expected: 全部绿灯。

- [ ] **Step 4: 提交 Task 3**

```bash
git add desktop/src/App.test.tsx docs/project-management/
git commit -m "test(island): cover clearing finished thread on open and update project docs"
```
