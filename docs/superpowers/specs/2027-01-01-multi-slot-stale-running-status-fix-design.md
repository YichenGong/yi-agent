# 多槽位切换后会话滞留运行态（Stale Running Status）修复设计

**日期**：2027-01-01
**范围**：`desktop/`（桌面端前端状态同步、多槽位通知路由与槽位切换）

---

## 1. 问题背景与现象

在启用远端 SSH（本地 + 远端多槽位并发使用）后，会出现以下现象：
1. 某条会话在槽位 A（如本机 `local`）启动运行，用户随后切到槽位 B（如远端服务器）查看或操作其他会话。
2. 在用户停留在槽位 B 期间，槽位 A 的这条会话正常跑完并输出最终回复，服务端已将其落盘并翻回 `idle`。
3. 用户切回槽位 A 并点开这条会话后：**最终回复已经完整显示在聊天区，但会话永远卡在运行态**（Stop 按钮常驻、侧栏显示运行态、过程折叠组 `isActive=true` 无法收起），直到重启桌面端或手动点 Stop。

单槽位（未开启远端或未发生槽位切换）不触发该问题。

---

## 2. 根因分析

四个环环相扣的缺陷共同导致了该现象：

1. **非活动槽位拦截结束通知，且 `thread/status/updated` 漏刷非 `running` 状态**（`desktop/src/hooks/notificationRouter.ts`）：
   - 槽位 A 会话启动时，共享的 `ThreadStore` 收到 `turn/started` / `thread/status/updated(running)`，写入 `v.status = "running"`、`v.session.turnActive = true`、`statusSource.set(id, "live")`。
   - 用户切到槽位 B 后，槽位 A 结束时发出的 `turn/completed` 与 `thread/status/updated(idle)` 被 `if (!ownsThreadView(slot, activeSlotRef.current, n.method)) return;` 拦截，`ThreadStore` 收不到结束信号。
   - 路由层虽在 `ownsThreadView` 之前对 `turn/completed` 调了 `sess.refreshThreads(slot)`，但服务端广播 `turn/completed` 早于落盘翻 `idle`，该次刷新可能命中旧的 `running` 窗口；而真正标志服务端状态已翻回 `idle`（或进入 `awaiting_approval`）的 `thread/status/updated` 仅在 `status === "running"` 时触发刷新，`idle` / `awaiting_approval` 被直接忽略，导致非活动槽位的 `groupsBySlot[slot]` 快照本身也可能停留在 `running`。

2. **切槽位未使共享 `ThreadStore` 中的陈旧 `live` 状态锁与 `warm` 热会话集合失效**（`desktop/src/hooks/useSlotSwitching.ts`）：
   - `focusSlot(slot)` 与 `switchSlot(target)` 均未调用 `store.forgetPushStatuses()`（全局仅断线重连调用）。切回槽位 A 后，`statusSource.get(id)` 仍为 `"live"`，后续 `store.seed(threads)` 会因 `fromSnapshot = statusSource.get(id) !== "live"` 直接拒绝用快照中的 `"idle"` 覆盖 `v.status`。
   - 切槽位也未清理 `warm.current`。离开槽位期间 `ownsThreadView` 会拦截旧槽位所有内容帧；如果只修复 `v.status` 而不清理 `warm.current`，切回曾经打开过的热会话时 `selectThread` 会在阶段 5 命中 `warm.current.has(id)` 直接早退，导致后台期间产生的新消息/最终回复不会被重新拉取。
   - `focusSlot(slot)` 紧接着会被 `App.tsx` 的 `selectThread(id, { slot })` 同步调用 `selectThreadBase(id)`。`focusSlot` 既未用目标槽位已缓存的 `groupsBySlotRef.current[slot]` 同步重播种 `ThreadStore`，也未触发异步 `refreshThreads(slot)`，导致 `selectThreadBase(id)` 在阶段 4 仍读到旧的 `curView.status === "running"`，走进只读的 `runDesktopRunningSnapshot(id)`——拉出了服务端已落盘的最终回复，却永不更新 `v.status` / `turnActive`。

3. **`refreshThreads` 命中 ETag `notModified` 时跳过了活动槽位的 `store.seed`**（`desktop/src/hooks/useSessionState.ts`）：
   - 若槽位 A 在非活动期间已经拉回最新列表并写好最新 ETag（此时因非活动未 `seed`），切回槽位 A 后再调用 `refreshThreads(slot)` 会收到 `notModified: true` 并直接早退，不会将已缓存的最新 `groupsBySlotRef.current[slot]` 喂给 `ThreadStore`。

4. **`ThreadStore.seed` 用快照覆写 `idle` 时未清休眠徽章**（`desktop/src/lib/threadStore.ts`）：
   - 若会话在后台期间从持久模式休眠结束并回到 `idle`，切回后 `seed()` 将 `v.status` 翻回 `idle` 并调用 `syncTurnActiveFromStatus("idle")`，但未像 `thread/status/updated(idle)` 那样清空 `v.sleeping`。

---

## 3. 设计方案

### 3.1 通知路由：所有 `thread/status/updated` 均刷新来源槽位列表

文件：`desktop/src/hooks/notificationRouter.ts`

将 `ownsThreadView` 之前的条件：
```ts
if (n.method === "thread/status/updated" && n.params.status === "running") {
  void sess.refreshThreads(slot);
}
```
放宽为：
```ts
if (n.method === "thread/status/updated") {
  void sess.refreshThreads(slot);
}
```
保证非活动槽位在 `running`、`awaiting_approval`、`idle` 任意状态转换后都会刷新其 `groupsBySlot[slot]`（`refreshThreads` 自带 per-slot 并发去重与 ETag，不会引发风暴）。`ownsThreadView` 拦截规则保持不变，绝不向活动槽位串写非活动槽位的正文或状态。

### 3.2 `ThreadStore.seed`：快照覆写 `idle` 时同步清 `sleeping`

文件：`desktop/src/lib/threadStore.ts`

在 `seed(threads)` 的 `if (fromSnapshot)` 分支中，当覆写后的 `v.status === "idle"` 时同步清空 `v.sleeping = null`，与 `thread/status/updated(idle)` 及 `turn/completed` 口径一致。

### 3.3 `useSessionState.refreshThreads`：`notModified` 命中时对活动槽位补 `store.seed`

文件：`desktop/src/hooks/useSessionState.ts`

当 `thread/listAll` 返回 `r.notModified` 时：
```ts
if (r.notModified) {
  const cached = groupsBySlotRef.current[targetSlot] ?? EMPTY_GROUPS;
  if (targetSlot === resolveActiveSlot()) {
    store.seed(cached.flatMap((g) => g.threads));
  }
  return cached;
}
```
说明：
- 若此前 `targetSlot` 处于非活动状态拉到了最新列表与 ETag，切回后触发 `refreshThreads` 命中 `notModified` 也能把缓存快照同步给 `ThreadStore`；
- 对于活动槽位上已有 `statusSource === "live"` 的会话，`store.seed` 内部守卫会保持原样，不回滚实时状态，完全幂等。

### 3.4 `useSlotSwitching`：切槽位时清理陈旧 `live`/`warm` 状态并同步重播种

文件：`desktop/src/hooks/useSlotSwitching.ts`、`desktop/src/App.tsx`

1. `UseSlotSwitchingDeps` 扩展：
   - `sess` 的 `Pick` 类型增加 `"groupsBySlotRef"`；
   - 新增可选依赖 `warm?: { current: Set<string> }`（`App.tsx` 传入 `warm: selectionLedger.warm`）。
2. 提取内部 helper `resetSlotViewState(slot: Slot)`，在 `focusSlot(slot)` 和 `switchSlot(target)` 切换完 `activeSlotRef` / `syncActiveClientRef` 之后、`popPendingApproval` 之前调用：
   - `residencyRef.current.clear();`
   - `evictedTranscripts.current.clear();`
   - `warm?.current.clear();`（使跨槽位失效的热会话重新走对账，拉回后台期间新增的消息）
   - `store.forgetPushStatuses();`（清除陈旧 `"live"` 状态锁与旧槽位审批框）
   - 若 `sess.groupsBySlotRef.current[slot]` 非空，**同步**调用 `store.seed(cachedGroups.flatMap((g) => g.threads))`，使紧随 `focusSlot` 同步执行的 `selectThreadBase(id)` 立即看到权威状态（如 `"idle"`、`turnActive = false`），不再误走 `runDesktopRunningSnapshot`。
3. `focusSlot(slot)` 末尾补充异步兜底 `void sess.refreshThreads(slot)`（与 `switchSlot` 一致，覆盖切回瞬间后台刷新尚未完成的窗口）。

---

## 4. 关键边界与不变量

- **不破坏单槽位语义**：同槽位内不调用 `focusSlot` / `switchSlot`，`statusSource === "live"` 保护与 `warm` 快路径完全不变。
- **不破坏跨槽位隔离**：`ownsThreadView` 保持严格拦截，非活动槽位的内容帧绝不写入活动槽位的 `ThreadStore`。
- **审批框不丢失**：`store.forgetPushStatuses()` 在 `popPendingApproval(slot)` 之前执行，目标槽位在后台排队收到的审批会在之后立即重新弹出，旧槽位遗留审批则被干净清除。
- **切回仍在进行中的会话**：若目标槽位会话确实仍在运行，同步 `seed` 写入 `status = "running"`（`statusSource = "snapshot"`），`selectThreadBase` 仍正确走 `runDesktopRunningSnapshot`（绝不发 `thread/resume` 打断在跑 turn）；随后到达的任何新推送会重新写入 `statusSource = "live"`。

---

## 5. 全局约束

- 仅修改 `desktop/src/` 下的前端 TypeScript 代码与 Vitest 单测，不改动服务端协议、不引入新依赖。
- 严格遵循 TDD：每个任务先写失败单测，再写最小实现，验证转绿后提交。
- 全部修改完成后在 `desktop/` 下运行 `npx vitest run` 与 `npx tsc --noEmit` 全绿，并在 `yi-agent-rs/` 下遵守仓库 CI 门禁。

---

## 6. 验收标准

1. **核心复现用例**：槽位 A 会话 `t1` 收到 `turn/started` 进入 `running`（`statusSource = "live"`, `turnActive = true`）且在 `warm` 中；切到槽位 B；槽位 A 收到 `turn/completed` 与 `thread/status/updated(idle)`；切回槽位 A（无论走 `focusSlot` 还是 `switchSlot`）后：
   - `store.peek("t1").status === "idle"` 且 `store.peek("t1").session.turnActive === false`；
   - `warm.current.has("t1") === false`（下次选中会重新对账拉回后台期间新增内容）。
2. **ETag `notModified` 用例**：非活动槽位先刷新列表缓存了新 ETag 与 `idle` 快照，切回后 `refreshThreads` 收到 `notModified: true`，`ThreadStore` 仍能被缓存快照正确翻回 `idle`。
3. **非活动槽位 `thread/status/updated(idle)` / `awaiting_approval` 用例**：非活动槽位收到任一状态的 `thread/status/updated` 均触发该槽位 `refreshThreads(slot)`，且仍不向 `ThreadStore` 写入内容。
4. **`seed` 清休眠徽章用例**：`forgetPushStatuses()` 后 `seed` 覆写 `idle` 时同步清空 `v.sleeping`。
5. 现有 `desktop` 全量 Vitest 单测与 `tsc --noEmit` 全部通过，无回归。
