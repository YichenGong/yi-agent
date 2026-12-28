# 修复长会话虚拟窗口 60fps 乒乓闪动设计方案

- **日期**：2026-12-28
- **范围**：桌面端前端（`desktop/src/lib/transcriptWindow.ts`、`desktop/src/components/ChatView.tsx` 及对应 Vitest 单测）
- **复现样例**：看板会话 `看板 · 2026-12-28-rpc-typed-responses-and-app-slimming-design`（`thread-fd70a76b-c6f5-40f6-9bd4-bb30351c1951`，230+ 条消息，3 个回合，已开启 `collapsible_turn_process` 实验特性）

## 1. 问题现象与复现证据

当桌面端打开消息总数大于 `DEFAULT_LIMITS.maxMounted`（160 条）的长会话并处于贴底跟随态时（尤其在 `collapsible_turn_process` 开启、已完结回合的执行过程被折叠为单行摘要后，或高分辨率大视口下末尾窗口实际 DOM 高度不足以填满 `viewportHeight + bufferPx` 时），聊天区出现高频（~60fps）内容整屏跳变/闪动：

- 会话尾部内容与更早历史（或底部空白 `spacerBottom`）每帧交替闪烁；
- 即使没有任何新的流式输出、用户也未触碰滚动条，闪动也不会自行停止。

在 Node 中对 `nextWindow` 输入与该会话等价的参数（`itemCount = 232`，`limits = DEFAULT_LIMITS`，视口高度 `800px`，`following = true`，且窗口挂载 DOM 高度 `< 800 + bufferPx`）可直接复现无限振荡：

```text
init   -> [172, 232), following: true
frame1 -> [ 72, 232), following: false  // gapTopPx >= -bufferPx 触发 up 翻页
frame2 -> [  0, 159), following: false  // 再次 up + maxMounted=160 裁掉尾部 end
frame3 -> [ 72, 232), following: true   // 外部协调器仍传 following: true，强拉回尾部
frame4 -> [  0, 159), following: false  // 下一帧再次 up 并裁尾，无限乒乓
```

## 2. 根因分析

闪动由两个独立缺陷耦合构成「永动机」：

### 2.1 状态撕裂：`nextWindow` 在调用方显式声明 `input.following === true` 时仍执行 `up` 翻页并裁掉尾部

- `desktop/src/hooks/useTranscriptWindow.ts`（第 214–228 行）每帧从滚动协调器读取权威贴底意图 `followIntent = followingRef.current?.()`，并以 `following: followIntent` 传给 `nextWindow`。
- 当已完结回合被 `TurnProcessFold` 折叠（过程消息不挂载 DOM）或高屏视口大于末尾 60~160 条实际渲染高度时，即使滚动条贴在最底，`measureTranscript` 测得的历史区顶边依然满足 `edge.gapTopPx >= -limits.bufferPx`（默认 `bufferPx = 20 * 50 = 1000`）。
- 然而 `desktop/src/lib/transcriptWindow.ts`（第 204–252 行）在计算 `up` 时没有检查 `input.following === true`：
  1. 第 204 行算出 `up = true`，第 224–226 行执行 `start -= pageSize` 并**私自把局部 `following` 改为 `false`**；
  2. 当 `end - start` 超过 `limits.maxMounted`（160）时，第 247 行 `decideTrimStart` 看到 `following === false` 且 `visible.first` 靠近 `start`，返回 `false`，于是第 249 行执行 `end = start + capacity`——**把正在跟随的尾部裁掉**，输出 `[0, 159), following: false`；
  3. 下一帧，`TranscriptScrollCoordinator.isFollowing()` 仍为 `true`（用户从未向上滚动），`useTranscriptWindow` 再次把 `following: true` 传给 `nextWindow`；第 201 行强制 `end = itemCount` 并把 `start` 裁回 `[72, 232)`。
- 由此产生 `[72, 232)` 与 `[0, 159)` 之间每帧一次的窗口来回撕扯。

### 2.2 回声绕过收敛预算：`ChatView` 额外挂了未过滤程序化 `scrollTop` 写入的裸 `scroll` 监听

- `useTranscriptWindow` 内部原本有收敛器预算（`TranscriptConvergence`，同一周期最多推进 4 步后自动停步），防止纯布局重算进入死循环；只有 `recompute("user")` 才会清空 `cycleRef` 开启新一轮预算。
- `desktop/src/hooks/useTranscriptScroll.ts`（第 228–257 行）已经内置了 `echoRef` 程序化回声过滤，并在吞掉回声后提供 `onUserScroll` 回调。
- 但 `desktop/src/components/ChatView.tsx`：
  - 第 845–848 行调用 `useTranscriptScroll` 时**没有传 `onUserScroll`**；
  - 第 1198–1204 行又单独在 `el` 上挂了一个裸 `el.addEventListener("scroll", () => nudge())`，完全绕过了 `echoRef` 回声过滤。
- 每当窗口切换、`ChatView` 的 `useLayoutEffect` 调 `planLayout()` 程序化改写 `el.scrollTop` 时，浏览器异步派发的 `scroll` 回声事件直接触发 `nudge()` → `recompute("user")` → 清空 `cycleRef` 预算 → 驱动下一轮乒乓。

## 3. 修复方案与核心不变量

### 3.1 修复 1：`nextWindow` 尊重调用方权威 `input.following === true`（`desktop/src/lib/transcriptWindow.ts`）

- **不变量**：当调用方显式传入 `input.following === true`（即滚动协调器确认用户正处于贴底跟随态）时，`nextWindow` **禁止执行 `up` 向上翻页**，不得将 `following` 私自翻为 `false`，也不得裁掉尾部 `end`。
- **精确改动**：在 `desktop/src/lib/transcriptWindow.ts` 第 204 行，将：
  ```ts
  const up = edge !== null && start > 0 && edge.gapTopPx >= -limits.bufferPx;
  ```
  改为：
  ```ts
  const up =
    input.following !== true &&
    edge !== null &&
    start > 0 &&
    edge.gapTopPx >= -limits.bufferPx;
  ```
- **向后兼容性**：
  - 当调用方未传 `input.following`（`input.following === undefined`，如 `transcriptWindow.test.ts` 中无外部滚动协调器的纯算法单测）时，`input.following !== true` 为 `true`，原有「视口触顶自动向上分页并令 `following` 转假」语义保持 100% 不变。
  - 当用户真实向上滚动离开底部时，`TranscriptScrollCoordinator.acceptUserScroll` 会将 `followingIntent` 置为 `false`，此时 `input.following === false`，`up` 正常生效，用户可无缝向上翻页加载更早历史。
  - 当 `focus`（如搜索跳转）生效时，走 `if (focus)` 分支，不受本条件影响。

### 3.2 修复 2：`ChatView` 通过 `useTranscriptScroll` 的 `onUserScroll` 驱动 `nudge`（`desktop/src/components/ChatView.tsx`）

- **不变量**：只有经过 `useTranscriptScroll` 的 `echoRef` 过滤、确认为真实用户滚动的事件，才能调用 `nudge()` 触发 `recompute("user")` 重置窗口收敛预算；程序化 `scrollTop` 写入产生的 `scroll` 回声不得触发 `nudge()`。
- **精确改动**：
  1. 在 `ChatView.tsx` 第 844 行附近，沿用现有 `layoutTickRef` 的 ref 转达模式，新增 `userScrollTickRef = useRef<() => void>(() => {})`，并在 `useTranscriptScroll({ ... })` 中传入 `onUserScroll: () => userScrollTickRef.current()`。
  2. 在 `useTranscriptWindow` 返回 `nudge` 之后，将 `userScrollTickRef.current = () => nudge()` 绑定到最新的 `nudge`。
  3. 删除 `ChatView.tsx` 第 1192–1204 行重复且无回声过滤的裸 `el.addEventListener("scroll", onScroll)` `useEffect`（保留第 1206–1240 行负责 `win.start === 0` 时拉取更早历史的 `maybeLoadOlder` 监听）。

## 4. 边界条件与交互验证

1. **贴底态 + 折叠导致实际 DOM 矮于视口 + `itemCount > maxMounted`**：
   - `input.following === true` → `up === false` → 窗口稳定停留在末尾区间（如 `[172, 232)`），`end === itemCount`，`following === true`，零裁剪尾部、零乒乓。
2. **用户从贴底态向上滚轮/触控板翻看历史**：
   - `start > 0` 时 `spacerTop > 0`，滚动容器存在可向上滚动空间；用户向上滚动后 `el.scrollTop` 减小，`useTranscriptScroll` 的 `onScroll` 识别非回声滚动 → `acceptUserScroll` 将 `followingIntent` 置 `false` → 调用 `onUserScroll` → `nudge()` → `nextWindow` 收到 `following: false` → 正常触发 `up` 向上翻页。
3. **用户拖回底部**：
   - `acceptUserScroll` 将 `followingIntent` 恢复为 `true` → `onUserScroll` → `nudge()` → `useTranscriptWindow` 将窗口收回尾部并稳定停住，不再反弹。
4. **程序化 `scrollToBottom` / `planLayout` 写 `scrollTop`**：
   - `useTranscriptScroll` 的 `echoRef` 吞掉随之派发的 `scroll` 事件，`onUserScroll` 不被触发，不清空 `TranscriptConvergence` 的收敛预算。

## 5. 测试策略

1. **纯算法层（`desktop/src/lib/transcriptWindow.test.ts`）**：
   - 新增回归测试：传入 `input.following: true` 且 `gapTopPx >= -bufferPx`、`itemCount = 232 > maxMounted`，连续推进多帧后窗口必须稳定收敛在尾部（`end === 232`、`following === true`），绝不裁尾、绝不振荡；
   - 新增对比测试：当 `input.following` 切换为 `false`（模拟用户上滚脱离贴底）时，同样几何条件下正常触发向上翻页；
   - 确保既有 `input.following === undefined` 测试全部通过。
2. **Hook 收敛层（`desktop/src/hooks/useTranscriptWindow.test.tsx`）**：
   - 新增回归测试：模拟 `itemCount = 232`、`following: () => true`、折叠后 `measure` 始终返回 `gapTopPx: 0`（挂载区顶边在视口内），连续 `nudge()` 与多帧 tick 后，窗口保持 `end === 232`、`following === true` 且不再变化。
3. **组件集成层（`desktop/src/components/ChatView.test.tsx`）**：
   - 验证程序化写 `scrollTop` 触发的回声 `scroll` 不会引起 `nudge()` 驱动的窗口反复重算，而真实用户向上滚动仍能正常触发窗口向上翻页与 `onLoadOlder`。
   - 全量跑通 `desktop` 的 Vitest 用例与 TypeScript 类型检查。

## 6. Non-Goals（本设计明确排除项）

- **不修改折叠态 `spacerTop` / `spacerBottom` 的估算高度模型**：折叠回合按原始条数估算 spacer 高度会导致滚动条滑块比例偏长，但调整它涉及 `HeightBook`、`TranscriptPositionIndex`、`estimateFocusIndex` 与搜索定位对位，风险面与本 bugfix 无关，留作后续独立任务处理。
- **不改动 `TranscriptConvergence` 预算值或 `DEFAULT_LIMITS` 常量**（`initialSize: 60`、`pageSize: 100`、`maxMounted: 160`、`bufferPx` 保持不变）。
