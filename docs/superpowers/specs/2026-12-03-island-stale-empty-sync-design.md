# 灵动岛空状态同步与跨槽位键修复设计

## 1. 背景与问题

用户反馈：已经打开了已完成的任务，灵动岛上依然显示该任务；且在部分情况下再次点击该残留条目无任何反应。

静态链路追踪确认了主因与两处边界缺口：

### 1.1 主因：空模型不推事件 + `island_resize` 无条件 `show()`

当最后一条已完成任务被打开时，主窗口与桌面壳之间的真实时序如下：

1. 用户点击浮窗里的最后一条已完成行（或在主窗口打开它，同时浮窗正处于收起过渡）：
   - 浮窗 `open()`（`desktop/src/island.tsx:316-331`）发出 `island_open_thread`，随后 `setHovered(false); setPeeking(false)`，状态机进入 `collapsing` 并启动 `COLLAPSE_FALLBACK_MS`（260ms）兜底定时器。
2. 主窗口 `selectThread` 同步调用 `store.select(id)` 与 `sess.setCurrentId(id)`，紧接着重渲染触发无依赖 effect（`desktop/src/App.tsx:4656-4683`），推导出空 `IslandModel` 并调用 `invoke("island_report", { model: empty })`。
3. Rust 侧 `island_report`（`desktop/src-tauri/src/island.rs:341-357`）：
   - 先将空模型写入 `IslandSnapshot`（`:353-355`）；
   - 再调用 `apply_model`（`:193-231`），命中 `if model.is_empty()`（`:225-228`），**只调用 `window.hide()?` 后直接返回，从未向浮窗发送 `island://model` 事件**。
4. 浮窗 webview 的 React `model` 状态仍然停留在上一帧（包含那条已完成任务），`island.tsx:174-182` 的空模型清零/停定时器/切 `hidden` 分支完全不可达。
5. ~260ms 后（或 `transitionend` 触发时），浮窗收起完成进入 `compact` 态，layout effect（`island.tsx:236-249`）调用 `reportSize(compactWidth, height)` → `invoke("island_resize", ...)`。
6. Rust 侧 `island_resize`（`desktop/src-tauri/src/island.rs:406-451`）在设完正尺寸后**无条件调用 `window.show()`**（`:439`），把刚隐藏的浮窗重新拉回屏幕，渲染的依然是旧 `model` 的「1 完成 ✓」紧凑态与旧完成行。
7. 此时 `IslandSnapshot` 已经是空的，用户再次点击该残留条目会命中 `IslandSnapshot::contains == false` 返回 `Err("unknown thread ...")`，浮窗侧 `.catch(() => {})` 吞错，表现为「点了没反应」。

同时，推（`island://model`）与拉（`island_state`）在空模型语义上不对称：`island_state` 会原样返回空模型，而 `apply_model` 从不推送空模型。

### 1.2 次要缺口：跨槽位键未收口

`7ebabc29`（island slot tracking）为 `IslandAwaiting` / `IslandRunning` / `IslandFinished` 与 `islandModelsEqual` 补齐了 `slot` 字段，但遗漏两处仍按裸 `threadId` 比较的位置：

1. `buildIslandModel`（`desktop/src/lib/island/model.ts:102-135`）：`input.unread && input.threadId !== currentId` 只比对 `threadId`，未比对 `currentSlot`。跨槽位存在同名 `threadId` 时，打开本机 `t1` 会误把远端 `gpu-1` 的 `t1` 从完成列表滤掉。
2. `detectPeekTrigger`（`desktop/src/lib/island/stateMachine.ts:13-25`）：用裸 `threadId` 构造 `Set`，另一槽位出现同名 `threadId` 的新完成/待审批条目时不会触发 peek。

## 2. 目标与非目标

### 目标

1. **推送空模型**：`apply_model` 在窗口已存在且收到空模型时，必须先向 `dynamic-island` 定向发送空模型事件 `island://model`，再调用 `window.hide()`，保证浮窗内部状态与 `IslandSnapshot` 始终一致。
2. **防迟到尺寸复活窗口**：`island_resize` 在收到正尺寸前先核对 `IslandSnapshot`；若最新快照已为空，不得调用 `window.show()`（应保持/确保隐藏），阻断任何迟到 `ResizeObserver` / 收起定时器把空浮窗拉回屏幕。
3. **跨槽位键一致**：
   - `buildIslandModel` 支持可选的 `currentSlot` 参数（默认 `"local"` 保持兼容），按 `(slot, threadId)` 排除当前正在查看的会话；`App.tsx` 上报处传入 `activeSlotRef.current`。
   - `detectPeekTrigger` 按 `${item.slot}:${item.threadId}` 作为去重键。
4. **测试闭环**：补齐 Rust 侧空模型推送 + 迟到 resize 不复活的单元测试，以及前端侧模型/状态机/App 接线回归测试。

### 非目标

- 不改动浮窗的视觉布局、刘海几何或动画时长。
- 不在本轮重构 `ThreadStore` 跨槽位隔离或侧车重启后的未读水位语义（两者属于独立数据源课题，若需处理另立卡片）。
- 不修改 `island_open_thread` 的静默吞错策略（正常竞态下的拒绝本就不应弹窗，主因修复后不再出现残留行导致的死点）。

## 3. 设计细节

### 3.1 Rust 侧：`apply_model` 与 `island_resize`（`desktop/src-tauri/src/island.rs`）

1. **`apply_model` 空模型分支（`island.rs:225-228`）**：
   - 当 `window` 已存在且 `model.is_empty()` 时，先 `emit_to(ISLAND_WINDOW, "island://model", model)`，再 `window.hide()?`。
   - 保持 `window` 不存在且 `model.is_empty()` 时直接返回 `Ok(())`（不新建空窗）。
   - 为方便单测与避免重复，可抽出 `emit_model` 辅助函数，同时被空分支与 `show_model` 复用。

2. **`island_resize` 空快照守卫（`island.rs:406-451`）**：
   - 在处理正尺寸之前，读取 `app.try_state::<IslandSnapshot>()`：若快照存在且 `snapshot.is_empty()`，则执行 `let _ = window.hide(); return Ok(());`，既不改尺寸也不 `show()`。
   - 保留非空快照时的 `window.show()`（继续保护「首次测量 0x0 隐藏后，模型到达再报正尺寸自愈」的既有行为）。
   - 给 `IslandSnapshot` 增加 `pub fn is_empty(&self) -> bool` 方法（锁失败时按 `true` 安全回退，不凭空复活窗口）。

### 3.2 前端：`buildIslandModel` 与 `detectPeekTrigger`

1. **`buildIslandModel`（`desktop/src/lib/island/model.ts`）**：
   - 签名改为：
     ```ts
     export function buildIslandModel(
       inputs: readonly IslandInput[],
       currentId: string | null,
       currentSlot: string = "local",
     ): IslandModel
     ```
   - 排除判据由 `input.unread && input.threadId !== currentId` 改为：
     ```ts
     const isCurrent =
       currentId !== null &&
       input.threadId === currentId &&
       input.slot === currentSlot;
     if (input.unread && !isCurrent) { ... }
     ```
   - `desktop/src/App.tsx:4664-4669` 调用点传入第三个参数 `activeSlotRef.current`。

2. **`detectPeekTrigger`（`desktop/src/lib/island/stateMachine.ts`）**：
   - 新增内部辅助 `const itemKey = (item: { slot: string; threadId: string }) => `${item.slot}\0${item.threadId}`;`（使用 `\0` 分隔，避免槽位名含 `:` 导致拼接碰撞）。
   - `prevAwaiting` 与 `prevFinished` 均以 `itemKey(item)` 建 `Set` 并比对。

### 3.3 边界与回归测试

1. **Rust 侧（`desktop/src-tauri/src/island.rs`）**：
   - `apply_model` 在窗口存在时收到空模型：必须向 `ISLAND_WINDOW` 发出 `island://model` 事件（载荷为空模型）且窗口不可见。
   - `IslandSnapshot::is_empty()`：初始为空、记录非空后为假、记录空模型后回到真。
   - `island_resize` 在快照为空时收到正尺寸（如 `220x32`）：窗口保持隐藏，不会被重新 `show()`；快照非空时收到正尺寸：正常 `show()`。
2. **前端侧**：
   - `desktop/src/lib/island/model.test.ts`：同名 `threadId` 位于不同 `slot` 时，`currentSlot` 为 `"local"` 只排除 `local:t1`，不误删 `gpu-1:t1`。
   - `desktop/src/lib/island/stateMachine.test.ts`：已有 `local:f1` 时新增 `gpu-1:f1`（以及 `awaiting` 同理），`detectPeekTrigger` 返回 `true`。
   - `desktop/src/App.test.tsx`：闭环验证「后台会话完成后上报 `finished`，随后打开该会话，`island_report` 立即收到空模型」。

## 4. 全局约束

- 所有 Rust 测试与前端测试均须通过，且提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci`，在 `desktop/` 下跑 `npm test`。
- `buildIslandModel` 第三参数 `currentSlot` 必须带默认值 `"local"`，不破坏既有两参调用点与单测。
- `IslandSnapshot` 与 `island_resize` 的空快照守卫不得破坏「非空模型下首次 0x0 隐藏后由正尺寸 `show()` 自愈」的行为。
- 完成后同步更新 `docs/project-management/desktop.md`（若涉及条目计数则同步 `docs/project-management/README.md`）。

## 5. 验收方式

1. 自动化：`desktop/` 下 `npx vitest run` 与 `desktop/src-tauri/` 下 `cargo test` 全部通过，`yi-agent-rs/` 下 `just ci` 全绿。
2. 手工验收：开启灵动岛，让一个后台会话跑完，灵动岛只剩该一条已完成任务；点击灵动岛里的该任务打开它（或从主窗口侧栏打开），等待超过 1 秒观察灵动岛彻底隐藏、不再回弹显示「1 完成 ✓」。
