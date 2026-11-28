# 流式长会话触控板滑动抖动根治设计

**日期**：2026-11-28
**状态**：Draft（待审阅 / 入队实现）
**关联文档**：
- `docs/superpowers/specs/2026-11-08-session-completeness-repair-design.md`（§4.4 单写入者与阅读锚点契约）
- `docs/superpowers/specs/2026-11-28-transcript-scroll-jitter-fix-design.md`（前一次长历史静止上滑颤抖修复，commit `55198aed`）

---

## 1. 问题与根因

### 1.1 现象
在**同时满足以下两个条件**的会话中（典型复现样本：运行中的看板会话 `看板 · 2026-11-28-mid-turn-stale-generation-refresh-design`，300+ 条消息、持续工具调用与流式输出），用户使用 macOS 触控板上下滑动（尤其是惯性滑动期间），画面反复回弹、一顿一顿地抖动。

### 1.2 为什么前一次修复（`55198aed`）未能消除本场景的抖动

`55198aed` 引入了 `userScrolledSinceLayout` 标志，仅覆盖了「用户触发 `scroll` 事件 → 紧接着一次 `planLayout()`」这一单帧场景，但保留了按 `desired = heldTop - held.offset` 直接覆写 `scrollTop` 的机制。在**一边流式输出、一边触控板滑动**的真实场景下，以下两条路径仍会高频触发错误回拉：

#### 路径 A：`readingAnchor` 分支不检查锚点自身是否发生内容位移
- `ChatView.tsx:995` 的滚动采集 `capture()` 在 `requestAnimationFrame` 中调用 `holdAnchor(next)`，将某个时刻的 `{ itemId, offset }` 写入 `TranscriptScrollCoordinator.readingAnchor`，同时把 `userScrolledSinceLayout` 重置为 `false`。
- 当用户触控板持续滑动时，WKWebView（macOS 原生滚动合成器）会先推进视觉与 `el.scrollTop`，而 `scroll` 事件派发与 React 流式增量渲染（`useLayoutEffect -> planLayout()`）存在帧级竞态：
  1. 帧 T：`capture()` 在 `scrollTop = 4950` 时写入 `readingAnchor = { itemId: "m-200", offset: 40 }`（此时 `m-200` 的内容坐标 `top = 4990`）。
  2. 帧 T+1：触控板继续向上惯性滑动，`el.scrollTop` 推进到 `4880`；在 `scroll` 事件清掉 `readingAnchor` 之前，流式增量触发 React 提交并执行 `useLayoutEffect -> planLayout()`。
  3. `planLayout()` 进入 `if (this.readingAnchor !== null)` 分支：`m-200` 自身内容坐标**仍然是 `4990`（零位移）**，但代码计算 `desired = 4990 - 40 = 4950`，与当前 `scrollTop = 4880` 差 `70px >= 1px`，于是直接执行 `el.scrollTop = 4950`，将用户刚滑走的 70px 硬拽回去并打断原生惯性滑动。

#### 路径 B：`acceptLayout()` 每次布局重置 `userScrolledSinceLayout = false`，流式重绘直接失效前一次修复
- 即使 `scroll` 事件抢在重绘前清空了 `readingAnchor` 并置 `userScrolledSinceLayout = true`：
  1. 帧 T：流式增量触发 `planLayout()`，`useTranscriptScroll.ts:207` 随后调用 `coord.acceptLayout(layout)`，**将 `userScrolledSinceLayout` 重置为 `false`**，并把 `lastLayout` 记为 `scrollTop = 4920` 时的几何。
  2. 帧 T+1：触控板惯性继续滑到 `4840`；在下一帧 `scroll` 事件到达前，下一个流式 token 再次触发 `useLayoutEffect -> planLayout()`。
  3. 此时 `userScrolledSinceLayout` 已经是 `false`，`planLayout()` 进入 `else if (this.lastLayout !== null && !this.userScrolledSinceLayout)` 分支，拿着 `4920` 时的旧 `offset` 算出 `desired = 4920 != 4840`，直接把 `scrollTop` 拽回 `4920`。

#### 根本症结（统一视角）
两条路径的本质是同一个缺陷：**`TranscriptScrollCoordinator` 用 `desired = heldTop - held.offset` 来决定是否补偿，但这个公式同时把“内容上方增高引起的 `heldTop` 变化”和“用户自己滚动引起的 `scrollTop` 变化”混在一起**。

当 `heldTop` 根本没变（上方内容零位移）、只有 `scrollTop` 变了时，正确的补偿量是 **0**，而不是把 `scrollTop` 改回 `heldTop - oldOffset`。

---

## 2. 设计原则与不变量

### 2.1 必须保持的既有不变量（不得回退）
1. **入场锚点恢复（`pendingRestore`）**：`requestRestore(anchor)` 属于显式跳转（切换会话恢复阅读位置、搜索命中跳转），目标挂载且内容可容纳时仍按 `target.top - pendingRestore.offset` 精确写一次，写入后消费 `pendingRestore` 并记录该锚点当时的基线坐标 `readingAnchorTop`。
2. **静止阅读时的上方增高补偿**：用户停在某处阅读，其上方出现图片迟到、工具卡展开、窗口向上翻页或 `spacerMedian` 变化导致锚点行内容坐标 `top` 发生真实位移（`delta = currTop - baseTop`，`|delta| >= WRITE_EPSILON_PX`）时，视口按 `scrollTop + delta` 精确跟进，用户盯住的那条消息在屏幕内静止不动。
3. **下方增高不动**：锚点下方有新消息、流式回复长高时，锚点行内容坐标不变（`delta === 0`），`planLayout()` 返回 `{ kind: "none" }`，不写 `scrollTop`。
4. **跟随贴底不变**：`followingIntent === true` 时保持贴底；用户滚离底部放弃跟随；用户滚回底部（`maxTop - top <= 1`）或显式 `requestLatest()` 恢复跟随。
5. **程序化写入回声不破坏锚点**：`acknowledgeWrite` 与 `echoRef` 保持既有语义。
6. **不改窗口参数**：保持 `initialSize=60`、`pageSize=200`、`maxMounted=400`、`buffer=20`。

### 2.2 核心修复方案：纯内容位移补偿（Content-Delta Only）

把非贴底状态下的保位算法从“按旧偏移反推绝对 `scrollTop`”彻底收敛为**“只补偿参照行在内容坐标系中的真实位移 `delta`”**：

#### 2.2.1 协调器内部基线（`desktop/src/lib/transcriptScroll.ts`）

在 `TranscriptScrollCoordinator` 中显式维护参照行上次已知的**内容坐标**，不再依赖「假设 `scrollTop` 自上次布局后没动」：

1. **为 `readingAnchor` 维护已知内容坐标 `readingAnchorBaseTop: number | null`**：
   - `pendingRestore` 成功落地写入时：
     - `this.readingAnchor = this.pendingRestore;`
     - `this.readingAnchorBaseTop = target.top;`
     - `this.pendingRestore = null;`
   - `holdAnchor(anchor: ViewAnchor, anchorTop?: number | null)`：
     - `this.readingAnchor = anchor;`
     - `this.readingAnchorBaseTop = anchorTop ?? this.lastLayout?.positions?.[anchor.itemId] ?? (anchor.itemId === this.lastLayout?.anchor?.itemId ? this.lastLayout.anchorTop : null) ?? null;`
     - 若调用时坐标尚未知（`null`），则在后续首次观测到该行坐标时**只建立基线，不反推 `scrollTop`**（见 2.2.2 边界说明）。
   - `acceptUserScroll(top, maxTop, anchor?)`：
     - `this.pendingRestore = null;`
     - `atBottom` 时：`followingIntent = true; readingAnchor = null; readingAnchorBaseTop = null; lastLayout = null;`
     - 非 `atBottom` 时：`followingIntent = false; readingAnchor = anchor ?? null;` 若 `anchor` 非空，从 `lastLayout` 查询其基线坐标（若无则为 `null`），否则 `readingAnchorBaseTop = null`。
   - `requestLatest()`：清空 `pendingRestore`、`readingAnchor`、`readingAnchorBaseTop`。

2. **统一非贴底分支的位移计算（删除 `userScrolledSinceLayout` 补丁状态）**：
   当 `!this.followingIntent` 且无 `pendingRestore` 时：
   - **优先用 `this.readingAnchor`**：
     - 查当前坐标 `currTop = layout.positions?.[held.itemId] ?? layout.readingAnchorTop ?? (held.itemId === layout.anchor?.itemId ? layout.anchorTop : null)`。
     - 查基线坐标 `baseTop = this.readingAnchorBaseTop ?? this.lastLayout?.positions?.[held.itemId] ?? (held.itemId === this.lastLayout?.anchor?.itemId ? this.lastLayout.anchorTop : null)`。
     - 若 `currTop != null`：
       - 更新 `this.readingAnchorBaseTop = currTop`（无论是否写入，下次比较都以本次真实坐标为基准，避免重复补偿同一笔位移）。
       - 若 `baseTop != null` 且 `Math.abs(currTop - baseTop) >= WRITE_EPSILON_PX`：
         - `delta = currTop - baseTop`
         - `desired = layout.scrollTop + delta`
         - 若 `desired >= 0 && desired <= maxTop`，返回 `this.write(clamp(desired, 0, maxTop), false)`。
       - 否则（`baseTop == null` 首次建基线，或 `|currTop - baseTop| < WRITE_EPSILON_PX` 即内容本身没动）：**返回 `{ kind: "none" }`，绝不写 `scrollTop`**。
   - **无 `readingAnchor` 时，退回 `this.lastLayout` 同行坐标差**：
     - 仅当 `this.lastLayout !== null && this.lastLayout.maxTop > 0` 时，依次尝试两个参照 id：`this.lastLayout.anchor?.itemId` 与 `layout.anchor?.itemId`。
     - 只要能找到某条消息在 `this.lastLayout`（`prevTop`）和本次 `layout`（`currTop`）中**同时有坐标**：
       - 计算 `delta = currTop - prevTop`；
       - 仅当 `Math.abs(delta) >= WRITE_EPSILON_PX` 时，按 `desired = layout.scrollTop + delta`（在 `[0, maxTop]` 范围内）补偿；
       - 若 `|delta| < WRITE_EPSILON_PX`（内容本身没动，只有用户在滚），**返回 `{ kind: "none" }`，绝不写 `scrollTop`**。

3. **为什么这能同时解决路径 A、路径 B 且不引入新竞态**：
   - 无论 `scroll` 事件是在流式重绘之前还是之后到达，无论 `capture()` 的 `holdAnchor()` 是在哪一帧调用的，只要锚点行上方没有真实增高，`currTop - baseTop === 0`，`planLayout()` **永远不会把 `scrollTop` 拽回旧值**。
   - 当用户向上滑动并触发窗口向上翻页或 `spacerMedian` 变化，导致锚点行在内容坐标系里真的下移了 `+300px` 时，`currTop - baseTop === +300`，协调器执行 `layout.scrollTop + 300`，**精准补偿上方增高，同时 100% 保留用户刚刚滑出的所有距离**。
   - 移除 `userScrolledSinceLayout` 布尔状态：不再依赖「是否已经收到 `scroll` 事件」来区分用户滚动与内容位移，从根源消灭事件时序竞态。

#### 2.2.2 兼容与边界条件检查

1. **`holdAnchor` 传入坐标（`desktop/src/components/ChatView.tsx` & `desktop/src/hooks/useTranscriptScroll.ts`）**：
   - `ChatView.tsx:990-995` 在 `capture()` 中已经量出了所有行的 `boxes`（含每行的内容坐标 `top`），可以直接把选中锚点的 `top` 传给 `holdAnchor(next, chosenTop)`，避免首次建基线需要多等一次 `planLayout()`。
   - `holdAnchor(anchor, anchorTop?)` 第二参数设为可选，兼容所有旧单测与外部调用；若省略，自动从 `lastLayout` 回查或在下一次 `planLayout` 建基线。
2. **仅传 `anchorTop` 不传 `positions` 的旧单测（如 `transcriptScroll.test.ts`）**：
   - `requestRestore` 落地时已把 `readingAnchorBaseTop = target.top`（如 `4990`）。
   - 下一次 `planLayout({ generation: 2, maxTop: 9240, anchor, anchorTop: 5230 })` 虽未传 `positions` 与 `acceptLayout`，但 `currTop = 5230`、`baseTop = 4990`、`delta = +240`，`desired = 5000 + 240 = 5240`，完全保持兼容。
3. **用户刚滚完、上方增高、随后 `acceptUserScroll` 没传 `anchor` 的旧单测（`transcriptScroll.test.ts:93-103`）**：
   - `acceptUserScroll(2000, 9000)` 清空 `readingAnchor` 与 `readingAnchorBaseTop`，并且由于没有 `lastLayout`（该用例未调 `acceptLayout`），随后 `planLayout` 返回 `{ kind: "none" }`，完全保持兼容。
4. **空白 spacer 中滚动**：
   - 视口落在未挂载 spacer 里时，没有可视行或没有共同参照行，返回 `{ kind: "none" }`，不写 `scrollTop`。
5. **窗口翻页导致 `readingAnchor` 被卸载出挂载区**：
   - `currTop` 为 `null`（不在 `layout.positions` 中），此时不误改 `readingAnchorBaseTop`，也不回拉 `scrollTop`，继续退回 `lastLayout` 与本次 `layout` 共有行的位移比较（或返回 `{ kind: "none" }`）。
6. **`desired` 越界处理**：
   - 若 `delta < 0`（例如上方工具卡收起，内容变短）导致 `scrollTop + delta < 0`，clamp 到 `0` 并写入（原代码 `desired >= 0` 在 `desired < 0` 时不写，导致收起后停在错位；允许 `clamp(desired, 0, maxTop)` 且只在 `Math.abs(clamped - layout.scrollTop) >= WRITE_EPSILON_PX` 时写入更合理，需确认不破坏既有测试）。
   - 核对既有测试：`desired <= maxTop` 的守卫是为了避免内容不足以容纳时误写到 `maxTop`；对于纯 `delta` 补偿，`scrollTop <= maxTop` 且 `delta` 来自真实坐标差，若 `desired > maxTop` 同样不应把视口强行推到贴底，保持 `desired <= maxTop` 守卫（与现有逻辑一致）。

---

## 3. 涉及文件与职责边界

| 文件 | 变更内容 |
|---|---|
| `desktop/src/lib/transcriptScroll.ts` | 将非贴底保位统一改为纯内容位移 `delta = currTop - baseTop` 补偿；用 `readingAnchorBaseTop` 替代 `userScrolledSinceLayout`；`holdAnchor` 支持可选 `anchorTop` 参数。 |
| `desktop/src/lib/transcriptScroll.test.ts` | 新增流式重绘与触控板滑动竞态单测（覆盖路径 A：`holdAnchor` 后 `scrollTop` 移动且未先收到 `scroll` 事件；路径 B：`acceptLayout` 重置后 `scrollTop` 继续移动；以及滑动期间上方真实增高只补偿 `delta` 不回拉）。 |
| `desktop/src/hooks/useTranscriptScroll.ts` | 透传 `holdAnchor(anchor, anchorTop?)` 的可选 `anchorTop` 参数。 |
| `desktop/src/hooks/useTranscriptScroll.test.tsx` | 新增 DOM 接线层回归测试：模拟 `holdAnchor` + 持续流式 `planLayout()` + 触控板滑动（`scrollTop` 变化先于 `scroll` 事件），验证绝不回拉 `scrollTop`。 |
| `desktop/src/components/ChatView.tsx` | `capture()` 调用 `holdAnchor` 时同步传入已量出的锚点行内容坐标 `top`。 |

---

## 4. 验证计划

1. **纯状态机单测**：`cd desktop && npx vitest run src/lib/transcriptScroll.test.ts`
   - 路径 A 复现与通过：`holdAnchor` 后 `scrollTop` 移动、锚点行坐标未变、`planLayout()` 必须返回 `{ kind: "none" }`。
   - 路径 B 复现与通过：`acceptLayout` 后 `scrollTop` 继续移动（模拟流式重绘夹在两次 `scroll` 事件之间）、内容坐标未变、`planLayout()` 必须返回 `{ kind: "none" }`。
   - 复合场景：流式滑动期间上方真实增高 `300px`，`planLayout()` 精准补偿 `scrollTop + 300`，不回拉用户位移；紧接着下一次无位移 `planLayout()` 返回 `{ kind: "none" }`（不重复补偿）。
   - 既有 18 条用例全部保持通过。
2. **Hook DOM 接线层单测**：`cd desktop && npx vitest run src/hooks/useTranscriptScroll.test.tsx`
   - 模拟流式运行 + 触控板滑动竞态，断言 `planLayout()` 返回 `null` 且 `scrollTop` 不被回拉。
3. **前端回归测试与构建**：
   - `cd desktop && npm test`（全量前端单测，含 `ChatView.test.tsx`、`App.test.tsx`、`useTranscriptWindow.test.tsx`）
   - `cd desktop && npm run build`（TypeScript 类型检查与 Vite 打包）
4. **真实浏览器几何收敛验证（若本机 Chrome 可用）**：
   - `cd desktop && npm run test:browser:session-completeness`
