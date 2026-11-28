# 长历史向上滚动颤抖修复设计

日期：2026-11-28
分支：`fix/transcript-scroll-jitter`
范围：桌面/移动转录区（`ChatView` / `useTranscriptScroll` / `TranscriptScrollCoordinator`）在长历史中向上滚动时的位置协调与尺寸观察行为。

## 1. 问题与根因

### 1.1 现象
在包含较长历史记录（超过窗口首屏 60 条，存在未挂载 spacer 与窗口翻页）的会话中，用鼠标滚轮或触控板持续向上滑动时，视口反复“颤抖”（向上滚出一段后又被拽回，一进一退、顿挫明显）。

### 1.2 根因链

通过排查 `ChatView.tsx`、`useTranscriptScroll.ts`、`transcriptScroll.ts`、`useTranscriptWindow.ts` 与 `transcriptWindow.ts`，确认由两条直接缺陷耦合导致：

1. **用户滚动后 `planLayout` 仍回退到陈旧的 `lastLayout.anchor`，把用户刚滚出的位移当成锚点漂移拽回去**
   - `TranscriptScrollCoordinator.acceptUserScroll(top, maxTop)` 清空了 `this.readingAnchor = null`，但**保留了 `this.lastLayout`**（上一次 `planLayout()` 时刻的几何快照）。
   - `TranscriptScrollCoordinator.planLayout()` 在 `!this.followingIntent` 分支写的是：
     ```ts
     const held = this.readingAnchor ?? this.lastLayout?.anchor ?? null;
     ```
   - 用户持续向上滚动时：
     - 帧 T：`planLayout()` 记下 `lastLayout`（例如 `scrollTop = 5000`，锚点 `A` 偏移 `offset`）。
     - 帧 T → T+1：用户滚轮向上滚动，浏览器把 `scrollTop` 推到 `4920`，`onScroll` 调 `acceptUserScroll(4920, max)` 清空 `readingAnchor`。
     - 帧 T+1 任意触发一次 `planLayout()`（窗口向上翻页、`setSpacerMedian` 重渲染、流式增量、`ResizeObserver` 回调）：`readingAnchor` 为 `null`，于是回退取 `this.lastLayout.anchor`（5000 时刻的偏移）。此时锚点 `A` 自身坐标未变（或仅因翻页变了 Δ），`desired = heldTop - oldOffset = 5000 != 4920`，协调器把用户刚滚走的 80px 误判为“需要纠正的漂移”，直接执行 `el.scrollTop = 5000`，把视口硬拽回去。
   - 即使在窗口向上翻页确实需要补偿上方新增高度（`Δ > 0`）的场景下，由于 `lastLayout.anchor` 存的是**上次布局**时的偏移而非**本次滚动后**的偏移，补偿也会顺带把用户在两帧之间滚出的位移一并抹平（表现为每翻一页就往回弹）。

2. **`useTranscriptScroll` 无依赖 `useEffect` 每次渲染都 `disconnect()` + 全量重新 `observe()` 最多 400 个行节点和 spacer**
   - `useTranscriptScroll.ts:269-276` 没有依赖数组，且先 `disconnect()` 再重新 `observe(el)` 及所有 `[data-item-id], [data-spacer]`。
   - 按 `ResizeObserver` 规范，每次重新 `observe(node)` 都会在下一帧无条件触发一次初始回调，经 `rAF` 再次调用 `planLayout()`。
   - 因此只要滚动过程中触发一次窗口翻页或 `setSpacerMedian` 重渲染，下一帧**必然**会收到一次假的 `ResizeObserver` 回调并调用 `planLayout()`，与缺陷 1 完美撞车，把用户正在惯性滑动的 `scrollTop` 拽回上一帧位置；程序化写入又会打断 WKWebView 的原生惯性滚动曲线，叠加出强烈的“反复颤抖”体感。

### 1.3 为什么短会话不明显而长会话明显
- 短会话（≤ 60 条）无窗口化（`win.start === 0`、`spacerVisible === false`），向上滚动期间不触发翻页、不触发 `setSpacerMedian`，`ChatView` 基本不重渲染。
- 长会话向上滚动会频繁触发向上翻页（`start -= 200`）与 `setSpacerMedian` 二连渲染，每次渲染又附带 `ResizeObserver` 全量重绑导致的下一帧 `planLayout()`，高频触发回拉。

## 2. 设计目标与不变量

### 2.1 必须保持的既有不变量（不得回退）
沿用 `2026-11-08-session-completeness-repair-design.md` §4.4：
1. **入场锚点恢复**：`requestRestore(anchor)` 在目标挂载且可容纳后精确对位一次；用户主动滚动后取消未完成的恢复。
2. **静止阅读时的上方增高补偿**：用户停在某处阅读（不再滚动），其上方出现图片迟到、工具卡展开、或窗口向上翻页/中位数变化导致上方高度改变时，视口仍以当前阅读的消息锚点保位，不整体跳走。
3. **下方增高不动**：锚点下方有新消息或内容长高时，`scrollTop` 不动。
4. **单写入者与回声过滤**：每次布局最多一个 `scrollTop` 写入；自身程序化写入触发的 `scroll` 回声不改变意图也不清空阅读锚点。
5. **不改窗口参数**：保持 `initialSize=60`、`pageSize=200`、`maxMounted=400`、`buffer=20`。

### 2.2 新增核心契约（消除颤抖）

1. **用户滚动必须同步更新锚点基准，绝不回退到滚动前的 `lastLayout.anchor`**
   - 用户真实滚动（`acceptUserScroll`）发生时，旧 `lastLayout` 描述的是滚动**之前**的视口位置，对“用户现在在看哪里”已经作废。
   - 解决分两层：
     - **纯状态机层（`TranscriptScrollCoordinator`）**：
       - `acceptUserScroll(top, maxTop, anchor?)` 支持接收当前真实视口锚点（由 `onScroll` 同步读出，或在不传时显式作废 `lastLayout`）。
       - 当 `acceptUserScroll` 收到当前真实 `anchor`（非空且用户非贴底）时，直接把 `this.readingAnchor = anchor`（并作废旧 `this.lastLayout = null`）；若未传 `anchor`（例如旧调用点或视口落在空白 spacer 中），则同时将 `this.readingAnchor = null` 且 `this.lastLayout = null`。
       - 这样：
         - 用户滚动后，若随后发生窗口翻页 / spacer 变化 / 上方图片加载：`planLayout()` 拿到的是**用户刚刚滚到的最新锚点**（不是上一帧的旧锚点），只会精确补偿“上方真实新增的 Δ”，**零回拉**用户自己滚出的距离。
         - 用户滚动后，若上方没有任何布局位移（例如仅因重渲染或观察器触发 `planLayout()`）：`heldTop - held.offset === layout.scrollTop`，差值 < 1px，`planLayout()` 返回 `{ kind: "none" }`，**完全不写 `scrollTop`**，不打断原生惯性滚动。
         - 即使 `onScroll` 时视口落在空白 spacer 中（读不到锚点）：`readingAnchor` 和 `lastLayout` 都是 `null`，`planLayout()` 返回 `{ kind: "none" }`，绝不把用户拽回旧位置。
     - **DOM 接线层（`useTranscriptScroll`）**：
       - 在 `onScroll` 确认是用户真实滚动（非自身 `echoRef` 回声）时，同步读取当前视口顶部锚点（仅在 `!atBottom` 时读取，避免贴底时的无谓 DOM 扫描），连同 `(top, max, anchor)` 一起传给 `coord.acceptUserScroll(top, max, anchor)`。
       - 读取逻辑复用轻量的单次视口锚点查找：只查容器内 `[data-item-id]`，找到当前视口顶那条即可；若视口落在空白 spacer 里（没有行与视口相交，或所有行都在视口之外），返回 `null`（满足 §4.4 第 6 条：空白占位区不采集远处挂载行作为锚点）。

2. **`ResizeObserver` 改为增量 diff 观察，禁止每次渲染 `disconnect()` 全量重绑**
   - 在 `useTranscriptScroll` 中维护当前已观察节点集合 `observedRef = useRef<Set<Element>>(new Set())`。
   - 每次渲染后的 effect 只做集合差分：
     - 对不再存在（已从 DOM 卸载）的节点调用 `observer.unobserve(node)` 并从集合移除；
     - 只对**新挂载**且不在集合中的节点调用 `observer.observe(node)` 并加入集合。
   - 同时在 `ResizeObserver` 回调中记录各节点上次已知高度（`WeakMap<Element, number>`），**首次观测回调（建立基线）或高度变化 < 0.5px 时不触发 `onLayoutChange`**，只有真实尺寸发生变化才调度 `rAF -> planLayout()`。
   - 结果：普通重渲染不会再触发任何虚假的 `ResizeObserver` 回调；窗口翻页新挂载 200 行时，初始回调只建立高度基线，不会在下一帧凭空多跑一次 `planLayout()` 来和用户滚动打架；而图片迟到、工具卡展开、窗口 resize 等真实尺寸变化仍会在同一帧内精确触发补偿。

## 3. 边界条件分析

1. **视口落在空白 spacer 里滚动**：
   - `readVisibleAnchor` 检查是否有行与视口相交（`bottom > scrollTop && top < scrollTop + clientHeight`）；若无相交行返回 `null`。
   - `acceptUserScroll(top, max, null)` 将 `readingAnchor` 和 `lastLayout` 都置为 `null`。
   - 后续 `planLayout()` 不写 `scrollTop`，直到窗口收敛把真实行挂载进视口或用户停在真实内容上。
2. **贴底与回到底部**：
   - `max - top <= 1` 时 `followingIntent = true`，`readingAnchor = null`，`lastLayout = null`。行为与既有测试完全一致。
3. **程序化写入的回声**：
   - `echoRef` 命中时直接 `return`，不进入 `acceptUserScroll`，既不改意图也不覆盖 `readingAnchor`。
4. **无 `acceptUserScroll` 第三参数的旧调用点与单测**：
   - 第三参数 `anchor?: ViewAnchor | null` 可选，缺省为 `null`。原有单测（如“用户自己滚到别处：之后即使布局变化也不该把人拽回锚点”）保持 100% 通过，且语义更严格正确（不再因 `lastLayout` 漏网）。
5. **切换会话（`ownerKey` 变化）或卸载**：
   - `useEffect([ownerKey, mounted])` 清理时 `observer.disconnect()` 并清空 `observedRef.current` 与高度基线 `WeakMap`，不泄漏旧节点引用。

## 4. 验证计划

1. **纯状态机单测（`desktop/src/lib/transcriptScroll.test.ts`）**：
   - 复现缺陷 1（RED）：建立 `lastLayout`（`scrollTop=5000`）→ 用户上滑到 `4920`（`acceptUserScroll(4920, 9000)`）→ 触发一次无位移的 `planLayout()` → 断言返回 `{ kind: "none" }`（修复前会错误返回 `{ kind: "write", top: 5000 }`）。
   - 验证滚动后翻页补偿：用户上滑到 `4920`（带实时锚点）→ 上方真实增高 `300px` → `planLayout()` 精准补偿到 `5220`（而不是拉回 `5300`）。
2. **Hook DOM 接线单测（`desktop/src/hooks/useTranscriptScroll.test.tsx`）**：
   - 复现缺陷 1 + 2（RED）：挂载带行元素的容器 → `planLayout()` 建立 `lastLayout` → 模拟用户上滑并触发 `scroll` 事件 → 再触发 `planLayout()`（无上方位移）→ 断言 `scrollTop` 保持用户新位置不被拉回。
   - 复现缺陷 2（RED）：mock `ResizeObserver` 统计 `disconnect` / `observe` / `onLayoutChange` 调用次数 → 在节点集合不变的 rerender 下，断言不调用 `disconnect()`、不重复 `observe()` 已有节点、不因首次基线回调触发 `onLayoutChange`；当某个节点高度真实变化时，才触发 `onLayoutChange`。
3. **回归套件**：
   - `cd desktop && npx vitest run src/lib/transcriptScroll.test.ts src/hooks/useTranscriptScroll.test.tsx src/hooks/useTranscriptWindow.test.tsx src/components/ChatView.test.tsx`
   - `cd desktop && npm test`（全量前端单测）
   - 若环境支持 headless Chrome，补跑 `npm run test:browser:session-completeness` 确认真实浏览器几何收敛用例全部通过。
