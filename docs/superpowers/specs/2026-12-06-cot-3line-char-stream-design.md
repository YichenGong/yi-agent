# CoT 折叠态三行逐字高速吐出（聚光前沿 + 字元微弹入）UI/UX 设计

- 日期：2026-12-06
- 范围：桌面端与移动/Web 前端会话视图（`desktop/src/`）的 CoT 思考块（`ReasoningBlock`）及相关测试与浏览器视觉验证
- 目标：在保持极简克制视觉风格的前提下，将 CoT 折叠态从「单行整行翻页」升级为「固定最多 3 行预览 + 60fps 弹性逐字吐出 + 聚光前沿 + 字元微弹入 + 满行顺滑上推」，让大模型的高速推理过程直观可见；全站统一「3 行预览 ↔ 展开全文」两态，思考结束后保留最后 3 行静态预览。

---

## 1. 背景与体验目标

此前版本（`docs/superpowers/specs/2026-12-05-cot-marquee-design.md`）在折叠态内联展示 1 行快翻走马灯，但存在三点可优化空间：

1. **块状跳变感**：模型推来的 `reasoningDelta` 往往按 chunk 到达，按行翻页时看不到字一颗一颗高速往外蹦的过程。
2. **信息窗偏窄**：单行只露出一小截，很难连贯感受思维流的高速推进。
3. **结束后信息清空**：思考一结束就收拢为孤立的 `▸ 思考`，用户无法在未展开的情况下扫一眼模型最后得出的思路。

本次升级明确以下设计约束：

1. **极简克制**：不增加仪表盘、字数/速度数字或花哨装饰，纯粹通过文字节奏、亮度梯度与微小位移传递高速推理感。
2. **逐字往外蹦 + 明显的速度感**：前端用 `requestAnimationFrame` 驱动弹性逐字吐出，叠加「聚光前沿（亮色尾迹）」与「字元微弹入（75ms 微位移淡入）」和细竖光标，让视线自然追随高速写入的前沿。
3. **最多 3 行预览**：不足 3 行按实际行数（1–2 行）自然展示；达到 3 行后锁定 `3lh` 高度，新行折出时整块顺滑上推，顶部雾化渐隐。
4. **全站统一两态 + 结束保留最后 3 行**：无论思考中、刚结束还是历史对话，默认均为「3 行预览态」，点击切换「展开全文态」，再点回到「3 行预览态」。思考结束时不再折叠成单行，而是静默定格在最后 3 行（移除光标与亮锋，统一 `text-fg-faint`）。

---

## 2. 视觉与交互设计

### 2.1 三种视觉呈现

#### 状态 A：思考进行中 · 3 行预览态（默认）

```text
┌──────────────────────────────────────────────────────────┐
│ ▸ [◌] 思考                                               │
│ ░ 正在检查 session.ts 里的事件路由逻辑，准备先确认       │  ← 第 1 行（超过 3 行时顶部雾化渐隐）
│ ▒ 服务端下发的 reasoningDelta 切片边界是否会导致抖       │  ← 第 2 行（渐清晰）
│ █ 动，接下来看一下 ChatView 里的 LiveTail 渲染路径▌      │  ← 第 3 行（最清晰 + 聚光前沿 + 微弹入 + 细光标）
└──────────────────────────────────────────────────────────┘
```

- **外框容器**：`my-1 max-w-[min(100%,38rem)] self-start rounded-md border border-line px-2.5 py-1.5 text-xs text-fg-subtle`，深浅主题沿用语义 token。
- **头部行**：
  - 折叠指示符：`▸`
  - 10px（`size-2.5`）旋转 spinner（沿用 `useSpinPhase` WAAPI 驱动，`prefers-reduced-motion` 下静止）
  - 标签文案：`思考`（`font-medium text-fg-subtle`）
- **3 行预览视窗**（位于头部下方，`mt-1`）：
  - 高度规则：总行数 `n <= 3` 时按自然高度展示（`n * 1lh`）；总行数 `n > 3` 时视窗高度锁定为 `height: 3lh`，`overflow: hidden`。
  - **顶部雾化遮罩**：仅当总行数 `> 3`（或正在发生第 4 行上推）时应用顶部渐隐遮罩：
    `linear-gradient(to bottom, transparent 0%, black 38%, black 100%)`
    底部保持 100% 不透明，确保当前正在写入的末行绝对清晰。总行数 `<= 3` 且未发生上推时不加遮罩。
  - **整卡点击切换**：折叠态下，头部与 3 行预览区共同构成 `<button type="button" aria-expanded={false}>`，点击任意处即可展开全文。

#### 状态 B：思考结束 · 3 行预览态（含历史对话默认态）

```text
┌──────────────────────────────────────────────────────────┐
│ ▸ 思考                                                   │
│ ░ 正在检查 session.ts 里的事件路由逻辑，准备先确认       │  ← 总行数 > 3 时保留顶部柔和渐隐，提示上方仍有内容
│ ▒ 服务端下发的 reasoningDelta 切片边界是否会导致抖       │
│ █ 动，接下来看一下 ChatView 里的 LiveTail 渲染路径       │  ← 无光标、无亮锋、无微弹入，统一 text-fg-faint
└──────────────────────────────────────────────────────────┘
```

- 旋转 spinner、细竖光标、聚光尾迹与微弹入动效全部撤除，文字统一为 `text-fg-faint`。
- 保留最后 3 行静态内容；若总行数 `> 3`，顶部仍保留柔和渐隐遮罩作为“上方还有折叠内容”的视觉暗示；若总行数 `<= 3`，无遮罩直接完整显示 1–3 行。
- 思考中 → 思考结束切换时，预览区高度保持不变，**零垂直布局抖动**。

#### 状态 C：展开全文态（思考中 & 思考结束）

```text
┌──────────────────────────────────────────────────────────┐
│ ▾ [◌] 思考                                               │  ← 思考结束时无 [◌]
│                                                          │
│ 完整的思考正文，whitespace-pre-wrap 实时追加显示……        │
└──────────────────────────────────────────────────────────┘
```

- 展开时隐藏 3 行预览窗，仅头部按钮负责收起（`<button aria-expanded={true}>`），下方正文 `div` 不拦截点击，保证用户可自由框选复制思考正文。
- 正文保持既有三态：
  - `redacted === true` → `已加密的思考`
  - `text !== ""` → `text`（`whitespace-pre-wrap`）
  - 其余 → `已推理（无明文）`
- 再次点击头部收起回 3 行预览态：若仍在思考中，直接同步 `revealedCount` 到当前最新字数（不重播历史），后续新到的字继续逐字蹦出；若已结束，直接显示最后 3 行静态预览。

### 2.2 特殊情况与无障碍

- **空文本或 `redacted`**：`text.trim() === ""` 或 `redacted === true` 时，折叠态不渲染 3 行预览区，仅展示头部 `▸ [◌] 思考`（或 `▸ 思考`）。
- **`prefers-reduced-motion`**：
  - 关闭 spinner 旋转；
  - 跳过 `rAF` 逐字吐出，直接展示完整 `text` 切出的最后 3 行；
  - 关闭 `cot-char-pop` 微弹入、聚光尾迹与上推 `transform` 过渡。
- **ARIA**：3 行预览视窗与 spinner 均标注 `aria-hidden="true"`，避免高频更新干扰读屏器；按钮保留 `aria-expanded={expanded}` 与明确标签 `思考`。

---

## 3. 逐字高速吐出引擎与动效机制

### 3.1 弹性逐字吐出（`requestAnimationFrame`）

为了消除网络 chunk 到达时的停顿与块状跳变，在 `streaming && !redacted && !expanded && !reduced` 期间，组件用 `rAF` 维护按 Unicode 码点计数的游标 `revealedCount`：

1. **按码点数组索引**：用 `Array.from(text)` 切分码点，避免把双代理对（emoji / 生僻汉字）拦腰截断。
2. **自适应步长函数 `computeRevealStep(backlog: number, flushing: boolean): number`**：
   - `backlog <= 0`：返回 `0`；
   - **正常流式（`flushing === false`）**：
     - 积压超大（`backlog > 240`，例如隐藏标签页切回）：直接跳进 `backlog - 40`，留 40 字高速逐字吐完，防止落后实时进度；
     - 常规范围：`Math.min(8, Math.max(1, Math.ceil(backlog / 6)))`。
       - `backlog 1..6` → 1 字/帧（~60 字/秒，逐字清晰）
       - `backlog 7..12` → 2 字/帧（~120 字/秒）
       - `backlog 13..48` → 3–8 字/帧（~180–480 字/秒，随模型爆发速度自然加速）
   - **结束冲刷（`flushing === true`，`streaming` 刚从 `true` 变为 `false`）**：
     - 若残余 `backlog > 40`：直接落地到末尾（返回 `backlog`），避免思考结束后预览窗继续拖尾巴；
     - 若残余 `backlog <= 40`：每帧按 `Math.max(4, Math.ceil(backlog / 4))` 冲刷，约 60–120ms 内收尾定格。
3. **静止态零开销**：
   - 组件首次挂载时若 `streaming === false`（如历史对话或已结束思考块），初始 `revealedCount = chars.length`，**绝不注册 `rAF`**；
   - 展开全文或 `streaming` 冲刷落地后立即取消 `rAF`。
4. **单帧新字区间**：记录本帧推进前的游标 `prevRevealed` 与推进后的 `revealedCount`，使得 `[prevRevealed, revealedCount)` 成为「刚蹦出来的字」，在渲染中触发一次性微弹入。

### 3.2 聚光前沿 + 字元微弹入（方案三核心）

只对当前正在写入的**最后一行尾部最多 6 个字符**做轻量分层渲染，前两行以及末行前面所有历史字符均保持普通文本节点，保证 DOM 节点数恒定极小（每帧最多新增/替换 <= 8 个微小 `span`）：

```text
末行文本切分（纯函数 `sliceHighlightTail`）：
  base   : [0 .. len - 6)            -> text-fg-faint（普通文本）
  warm   : [len - 6 .. len - 3)      -> text-fg-subtle（回落过渡）
  bright : [len - 3 .. len - fresh)  -> text-fg-muted（次亮尾迹）
  fresh  : [len - fresh .. len)      -> text-fg + .cot-char-pop（刚蹦出的字，逐字 span）
```

- **微弹入动画（`desktop/src/index.css`）**：
  ```css
  @keyframes cot-char-pop {
    from {
      opacity: 0;
      transform: translateY(2px);
    }
    to {
      opacity: 1;
      transform: translateY(0);
    }
  }
  .cot-char-pop {
    display: inline-block;
    animation: cot-char-pop 75ms ease-out both;
  }
  ```
- **防重复闪烁**：`fresh` 区间内的每个字符用其在全文中的绝对码点索引 `globalCharIndex` 作为 React `key`。当下一帧新字到来、该字符退入 `bright` 或 `warm` 区间时，已完成的弹入不会重新触发；空白字符保留普通空格（不设 `inline-block` 避免折叠空白宽度丢失，或使用 `\u00a0` 保持宽度）。
- **行尾细光标**：紧跟在末行末尾，宽 `1.5px`、高 `0.95em`、`align-[-0.12em]`、`bg-fg-muted/80`；仅在 `isActivelyAnimating`（思考中或短暂冲刷中）显示，定格后立即消失。

### 3.3 三行软折行与 4 行上推轨道

1. **三行软折行：`wrapReasoningLines(text: string, maxUnits = 64): WrappedLine[]`**：
   - 按 `\r\n` / `\n` 拆段，合并段内连续水平空白并跳过空段；
   - **不再按句号强制断行**，而是按视觉宽度（ASCII 计 1，CJK 宽字符计 2）软折行到 `MAX_LINE_UNITS = 64`（约 32 个汉字或 64 个英文字符，贴合 `38rem` 容器内宽），英文优先在末尾 `WORD_BREAK_LOOKBACK_UNITS = 14` 范围内的空格处断词；
   - 每行返回 `{ text: string; startChar: number; endChar: number }`（基于 `Array.from(visibleText)` 或规范化后的码点偏移），便于精准映射末行前沿高亮。
   - 前缀稳定：追加字符只会扩展最后一行或在其后新增一行，不会改动前面已折好的行。
2. **4 行顺滑上推轨道**：
   - 组件维护 `windowStart`（当前视窗顶部行索引，初始为 `Math.max(0, lines.length - 3)`）和 `scrollPhase: "idle" | "moving"`；
   - 当 `lines.length - windowStart <= 3`：直接渲染 1–3 行，`transform: translateY(0px)`；
   - 当新字折出第 4 行（`lines.length - windowStart > 3`）且 `scrollPhase === "idle"`：
     - 目标 `nextWindowStart = lines.length - 3`（落后 1 行时逐行上推，若极端情况落后多行则直接对准最后 3 行，渲染的 4 行轨道为 `[oldLine0, newLine0, newLine1, newLine2]`，无缝衔接到最新 3 行）；
     - 轨道切换为 `transform: translateY(-1lh)`，`transition: transform 85ms ease-out`；
     - `onTransitionEnd` 或 `85ms + 50ms = 135ms` 兜底定时器落地：更新 `windowStart = nextWindowStart`、`scrollPhase = "idle"`，`transition: "none"` 瞬时归零，无闪烁。
   - **宽度与溢出保护**：每行固定 `height: 1lh`，`whitespace-nowrap overflow-hidden text-ellipsis`（仅作极端超长无空格串的最后兜底，正常情况下 `MAX_LINE_UNITS = 64` 已在容器内折完）。

---

## 4. 模块边界与验证计划

### 4.1 文件改动范围

| 文件 | 职责 |
|---|---|
| `desktop/src/lib/reasoningStream.ts` | 纯函数模块：`visualUnits`、`wrapReasoningLines`（三行软折行）、`computeRevealStep`（弹性吐字步长）、`sliceHighlightTail`（前沿亮色与弹入分段） |
| `desktop/src/lib/reasoningStream.test.ts` | 纯函数全量单测：软折行、英文断词、前缀稳定性、弹性步长与冲刷策略、前沿分段边界 |
| `desktop/src/lib/reasoningMarquee.ts` (+ `.test.ts`) | 清理废弃的单行切片模块（无其它引用方） |
| `desktop/src/index.css` | 新增 `@keyframes cot-char-pop` 与 `.cot-char-pop`（含 `@media (prefers-reduced-motion: reduce)` 禁用） |
| `desktop/src/components/ReasoningBlock.tsx` | 重构为 3 行预览 + `rAF` 逐字吐字引擎 + 4 行上推轨道 + 聚光前沿 & 微弹入 + 统一两态展开/收起 |
| `desktop/src/components/ReasoningBlock.test.tsx` | 组件单测：逐字推进、微弹入与光标、满行 4 行轨道上推、思考结束保留最后 3 行静态预览、历史思考块默认 3 行预览与零 `rAF`、展开/收起、空/`redacted`、`prefers-reduced-motion` |
| `desktop/src/components/ChatView.test.tsx` | 更新对 `ReasoningBlock` 折叠态与结算态的断言 |
| `desktop/scripts/browser/reasoning-marquee.*` | 更新真实浏览器几何回归 fixture 与验收脚本，校验 3 行视窗高度（`3lh`）、1–2 行自适应高度、顶部遮罩、深浅主题对比度与零高度抖动 |

`Session.activeReasoningId`、`ChatView.tsx` 的 `LiveTail` 透传和 `App.tsx` 的接线无需改动，直接沿用。

### 4.2 验证计划

1. **前端单测**：在 worktree 下运行 `cd desktop && npm test`，全部通过。
2. **类型与构建**：`cd desktop && npm run build`，确认 TypeScript 与 Vite 打包全绿。
3. **真实浏览器几何回归**：运行更新后的 `reasoning-marquee-check.mjs`，验证 1–3 行高度、上推几何、结算态无抖动。
4. **视觉截图验收**：使用 `ui-screenshot` skill 在 headless Chrome 中截取深色与浅色主题下的「思考中（逐字吐出 + 聚光前沿 + 顶部雾化）」「思考结束（保留最后 3 行静态预览）」「不足 3 行短思考」「展开全文态」，肉眼检查排版与对比度。
5. **合并门禁**：在 worktree 与合并回 `main` 后按仓库规范跑完整验证。
