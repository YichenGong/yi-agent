# CoT 折叠态单行快翻走马灯 UI/UX 设计

- 日期：2026-12-05
- 范围：桌面端与移动/Web 前端会话视图（`desktop/src/`）的 CoT 思考块（`ReasoningBlock`）
- 目标：保持 CoT 默认折叠、不抢占正文视觉重心，同时在思考进行中通过单行纵向快翻走马灯透出实时思维流，传达「模型正在高速思考」的鲜活感；思考结束后静默收拢为极简标题，零高度抖动。

---

## 1. 背景与体验目标

当前 `desktop/src/components/ChatView.tsx` 中的 `ReasoningBlock` 在折叠态只展示静态的 `▸ 思考`，无论模型是正在高速推理还是早已结束，界面上没有任何进展反馈。用户无法直观感知模型在想什么、思考有没有卡住，只能手动展开再收起。

本次设计要同时满足四条约束：

1. **默认折叠，随时可展开**：不改变「默认折叠、点击展开完整 CoT」的主交互契约。
2. **思考中高速鲜活**：思考进行中时，在折叠条内漏出单行内容，像走马灯 / `tail -f` 尾行一样持续向上翻滚、字跳得很快。
3. **结束后静默收拢**：思考一旦结束（正文开始输出、发起工具调用、服务端 `thinking` 定稿、或本轮 `turn/completed` 结束），卡片立即收回为极简的 `▸ 思考`，历史对话保持干净无动画噪音。
4. **零垂直抖动**：思考中与思考结束两种折叠态严格保持同一单行高度，状态切换时不引起转录列表上下跳动。

---

## 2. 视觉与交互设计（方案一：单行内联快翻条）

### 2.1 三种视觉状态

#### 状态 A：思考进行中 + 折叠态（默认）

```text
┌──────────────────────────────────────────────────────────┐
│ ▸ [◌] 思考 │ 正在检查 session.ts 里的事件路由逻辑，准备 │
└──────────────────────────────────────────────────────────┘
```

- **外框容器**：单行内联卡片，`my-1 self-start rounded-md border border-line px-2 py-1 text-xs text-fg-subtle`，横向宽度随内容自然伸展但限制上限 `max-w-[min(100%,34rem)]`，避免宽屏下拖得过长。
- **整行可点击**：整个单行条本身就是 `<button type="button" aria-expanded={false}>`，点击任意位置即可展开完整思考内容。
- **左侧固定区（`shrink-0`）**：
  - 折叠指示符：`▸`
  - 状态指示器：10px（`size-2.5`）细环旋转 spinner（四边 `border-line-strong`，顶边 `border-t-fg-muted`），复用 `useSpinPhase`（WAAPI 驱动，与侧栏 `StatusBadge`、灵动岛 `RunningMarquee` 保持同一套旋转机制；`prefers-reduced-motion` 下静止不转）。
  - 标签文案：`思考`（`font-medium text-fg-subtle`）。
- **视觉分隔**：一根 `h-[0.85em] w-px shrink-0 bg-line-strong/60` 的细竖线，区分固定标签与动态走马灯。
- **右侧单行快翻窗（`min-w-0 flex-1`）**：
  - 裁切容器：`relative overflow-hidden`，高度严格锁定为 `height: 1lh`（随 `data-font-scale` 缩放，不写死 px）。
  - 上下渐隐遮罩：对裁切容器应用垂直 `mask-image`（`linear-gradient(to bottom, transparent 0%, black 18%, black 82%, transparent 100%)`），让顶出顶部与滑入底部的文字柔和过渡，做出滚筒 / 终端尾行的质感。
  - 字体颜色：`text-fg-faint`（项目已在 `index.css` 校准深浅两套主题下均满足 WCAG AA >= 4.5:1），视觉层级弱于 `思考` 标签，不喧宾夺主。
  - 单行不折行：`whitespace-nowrap truncate`，确保单行高度永远恒定为 `1lh`。
  - **首字未到达时**：如果 `text.trim() === ""`（刚进入思考块但文本仍是空白），隐藏竖分隔与右侧窗，仅显示 `▸ [◌] 思考`，避免出现空白分隔条。

#### 状态 B：思考结束 + 折叠态（历史 / 静止态）

```text
┌─────────┐
│ ▸ 思考  │
└─────────┘
```

- 当思考结束（`streaming === false`）时，旋转 spinner、竖分隔线与右侧快翻窗全部移除，回归既有极简卡片。
- 容器内外边距与行高与状态 A 完全一致，**高度变化为 0px**，不会触发转录区跳动或破坏贴底状态。

#### 状态 C：展开态（思考中 & 思考结束）

```text
┌──────────────────────────────────────────────────────────┐
│ ▾ [◌] 思考                                               │
│                                                          │
│ 完整的思考正文，whitespace-pre-wrap 实时追加显示……        │
└──────────────────────────────────────────────────────────┘
```

- 展开时头部隐藏竖分隔与单行快翻窗（避免与下方正文重复）；若仍在思考中，保留左侧 10px spinner 提示仍在生成；思考结束后 spinner 消失。
- 正文保持既有三态逻辑：
  - `redacted === true` → `已加密的思考`
  - `text !== ""` → `text`（`whitespace-pre-wrap`）
  - 其余 → `已推理（无明文）`
- 再次点击头部收起：若此时仍在思考中，立刻恢复单行快翻窗并从最新行继续；若已结束，直接回到状态 B。

### 2.2 特殊情况与无障碍

- **`redacted` 或无明文块**：即使在流式期间，只要 `redacted` 为真或没有非空明文，就不显示快翻窗。
- **`prefers-reduced-motion`**：
  - 关闭 spinner 旋转；
  - 关闭 `translateY(-1lh)` 过渡动画，改为无过渡直接展示最新一行文本，仍保留实时信息透出。
- **屏幕阅读器（ARIA）**：
  - 快翻窗与 spinner 全部标注 `aria-hidden="true"`，防止高频更新的 CoT 文本污染辅助技术的播报流；
  - 触发按钮保留 `aria-expanded={expanded}` 与清晰可读标签（`思考`）。
- **深浅主题适配**：全部使用既有语义 token（`border-line`、`bg-line-strong`、`text-fg-subtle`、`text-fg-faint`、`text-fg-muted`），深色与浅色主题自动一致。

---

## 3. 纵向快翻算法与节奏设计

### 3.1 文本切片：`splitReasoningLines(text: string): string[]`

模型输出的 CoT 既有短行，也经常是一大段不换行的长句。如果只按 `\n` 换行切分，长句期间会长时间停在同一行、失去「字跳得很快」的纵向翻滚节奏。因此将原始文本按以下确定性规则切分为单行片段：

1. 将 `\r\n` 统一为 `\n`，按换行符先拆成原始段落；
2. 每段合并连续水平空白（`/[ \t]+/g` → 单个空格）并 `trim()`，跳过空段；
3. 对每个非空段从左到右扫描并切分片段：
   - **视觉宽度估算**：ASCII 可打印字符（码点 `<= 0x7f`）计 1，其余宽字符（CJK 等）计 2；
   - **句读切点**：遇到句末标点（`。！？；.!?;`）且当前片段累计宽度 `>= 10`（约 5 个汉字或 10 个英文字符），且后面还有非空白字符时，立即在此标点后切出一段；
   - **定长软切点**：当累计宽度达到 `MAX_LINE_UNITS = 44`（约 22 个汉字或 44 个英文字符）时切出一段；若当前片段内距离末尾 12 个单位内存在空格（英文单词边界），优先在最近空格处切分，避免单词腰斩；否则硬切。
4. 过滤空字符串，返回按时间顺序排列的行数组 `lines`。

这套切片是**前缀稳定的**：只要前面已切出的行不被修改，新 delta 只会影响最后一个片段的增长或在末尾追加新片段，不会引起历史行抖动。

### 3.2 游标与两行滑动轨道

复用 `desktop/src/components/RunningMarquee.tsx` 已在真实浏览器验证过的「两行轨道 + `translateY(-1lh)` + 落地瞬时归零」机制，彻底规避「回弹 / 整帧空白」问题：

- 组件本地维护：
  - `cursor`：当前静止展示的行索引（初始为 `Math.max(0, lines.length - 1)`，避免展开再收起时从第 0 行重播）；
  - `phase`: `"idle" | "moving"`；
  - `nextIndex`：本次上滑要进入的目标行索引。
- **实时打字**：当 `phase === "idle"` 且 `cursor === lines.length - 1` 时，轨道只渲染 1 行 `lines[cursor]`，随着 delta 到达该行末尾的字实时增长。
- **触发高速上翻**：当 `phase === "idle"` 且 `lines.length - 1 > cursor` 时：
  - **积压追赶策略（`pickNextMarqueeCursor`）**：
    - 设最新行索引为 `last = lines.length - 1`，落后量为 `lag = last - cursor`。
    - 若 `lag <= 3`：`nextIndex = cursor + 1`（逐行连续快翻，视觉最流畅）。
    - 若 `lag > 3`：`nextIndex = last - 2`（跳过过旧的中间行，保留最近 3 行连贯滚过，既保证「跳得很快」又不会落后真实进度几秒）。
  - 若 `prefersReducedMotion()` 为真：不进入 `moving`，直接 `cursor = last`。
  - 否则进入 `moving`：轨道同时渲染 `[lines[cursor], lines[nextIndex]]` 两行，通过 CSS `transform: translateY(-1lh)` 与 `transition: transform 110ms ease-out` 向上翻页。
- **落地与兜底**：
  - `onTransitionEnd` 触发时（或 `110ms + 50ms = 160ms` 兜底定时器触发时，防隐藏 tab / 跳帧丢事件），将 `cursor` 设为 `nextIndex`、`phase` 设回 `"idle"`；
  - `idle` 阶段 `transition: "none"` 且 `transform: "translateY(0px)"`，归零瞬时完成无闪烁；
  - 落地后若 `lines.length - 1 > cursor` 仍成立，下一个微任务/渲染周期会立即接续下一次 110ms 上翻，形成连续高速滚动节奏（最高约 9 行/秒）。

---

## 4. 状态判定与数据流架构

### 4.1 准确判断「正在思考中」

`Session`（`desktop/src/lib/session.ts`）已经维护了 `private openReasoning: ReasoningItem | null`：
- 收到 `thread/reasoningDelta` 时创建或复用 `openReasoning`；
- 以下任何事件到达时都应断开当前思考块（`breakReasoningRun()`）：
  - `item/delta`（助手正文开始流式输出）
  - `insertAfterLastServerItem`（工具卡、用户消息、服务端 `thinking` 接管等服务端条目到达）
  - `upsertItems`（历史回放/补齐）
  - `addUserMessage` / `notice` / `noticeBody` / `thread/notice`
  - `turn/started`
  - **`turn/completed`**（补齐：当前代码里 `turn/completed` 未调用 `breakReasoningRun()`，如果一轮只思考就被中断或异常结束，不在这里断开会导致思考块一直停在「思考中」状态）
  - **`clearTurn()`**（补齐：服务端校正为 idle 时同样应断开 `openReasoning`）

在此基础上，在 `Session` 上新增只读 getter：

```ts
get activeReasoningId(): string | null {
  return this.openReasoning?.id ?? null;
}
```

### 4.2 属性传递路径与性能边界

1. **`App.tsx`**：在主会话 `<ChatView>` 传入 `activeReasoningId={current?.session.activeReasoningId ?? null}`（旁支会话为只读快照，不传，默认 `null`）。
2. **`ChatView.tsx`**：
   - `ChatView` 接收可选 prop `activeReasoningId?: string | null`（默认 `null`）。
   - **`HistoryWindow` 零改动、零开销**：历史窗口里的旧思考块恒为 `streaming = false`，不参与任何动画或重绘，完全保持既有虚拟化与 memo 冻结边界。
   - **`LiveTail`**：仅对尾部项计算 `streaming = activeReasoningId !== null && item.id === activeReasoningId`，透传给 `ChatItem` → `ReasoningBlock`。
   - `ChatItem` 的 `memo` 比较器纳入 `streaming` 比较，确保 `streaming` 从 `true` 翻为 `false`（即使 `text` 没变，例如 `turn/completed`）时尾部思考块能够立刻重绘并收拢。

---

## 5. 模块拆分与测试验证计划

### 5.1 文件边界

| 文件 | 职责 |
|---|---|
| `desktop/src/lib/reasoningMarquee.ts` | 纯函数：视觉宽度估算、`splitReasoningLines` 切片算法、`pickNextMarqueeCursor` 追赶策略 |
| `desktop/src/lib/reasoningMarquee.test.ts` | 纯函数单测：换行、中英文句读、定长软切、空白清洗、前缀稳定性、追赶跳行边界 |
| `desktop/src/components/ReasoningBlock.tsx` | 从 `ChatView.tsx` 拆出的独立组件：单行快翻条、状态切换、展开态、WAAPI spinner、reduced-motion 与 ARIA |
| `desktop/src/components/ReasoningBlock.test.tsx` | 组件单测：思考中折叠展示快翻窗、delta 增长触发翻页与落地、结束时收拢回极简 `▸ 思考`、点击展开/收起、`redacted` / 空文本占位、`prefers-reduced-motion` 降级 |
| `desktop/src/lib/session.ts` (+ `session.test.ts`) | 新增 `activeReasoningId` getter；在 `turn/completed` 与 `clearTurn()` 补齐 `breakReasoningRun()` |
| `desktop/src/components/ChatView.tsx` (+ `ChatView.test.tsx`) | 复用独立 `ReasoningBlock`，`LiveTail` 透传 `streaming` |
| `desktop/src/App.tsx` | 传入 `activeReasoningId` |

### 5.2 验证方式

1. **单元测试**：在 worktree 下运行 `cd desktop && npm test`，覆盖新增与既有全部前端单测。
2. **类型与构建检查**：`cd desktop && npm run build`，确认 TypeScript 与打包全绿。
3. **真实浏览器视觉验收**：使用项目级 `ui-screenshot` skill，在 headless Chrome 中对深色与浅色主题分别截图，验收「思考中折叠（含快翻窗与遮罩）」「思考结束折叠（极简 `▸ 思考`）」「展开态」的排版、对齐、对比度与单行高度一致性。
4. **收尾门禁**：合并前按项目规范跑完整校验，确保无回归。
