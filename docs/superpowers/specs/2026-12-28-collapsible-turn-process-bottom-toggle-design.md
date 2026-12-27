# `collapsible_turn_process` 底部折叠按钮与视口保位设计文档

- **日期**：2026-12-28
- **状态**：待实现（已规划实现计划并投递看板）
- **关联实验开关**：`collapsible_turn_process`（`yi-agent-flags`，`default: false`，dev-only）
- **前置设计**：`docs/superpowers/specs/2026-12-27-collapsible-turn-process-design.md`

---

## 1. 背景与目标

在已实现的 `collapsible_turn_process` 实验功能中，每轮 Agent 的执行过程（思考、工具调用、中间说明文本）被收进 `<TurnProcessFold>` 容器，仅在容器**顶部**提供了一个展开/折叠标题栏按钮。

当某一轮 AI 的工作过程非常长（例如几十次工具调用、数千像素高度）且处于展开态时：
- 用户正在阅读过程区下方的内容，或正准备收起该过程去查看紧随其后的最终报告；
- 当前用户必须手动向上滚动几千像素、找到顶部的折叠标题栏才能点击收起，操作开销极大。

本设计在 `<TurnProcessFold>` 处于**展开态**时，于过程区**底部**增设一个简洁的折叠按钮，让用户在下方即可一键收起执行过程，同时保证折叠瞬间视口不发生剧烈跳动或迷失上下文。

### 1.1 核心目标

1. **展开态底部一键收起**：当 `TurnProcessFold` 处于 `expanded === true` 时，在过程内容底部渲染一个轻量的「收起执行过程」按钮；折叠态（`expanded === false`）不渲染该按钮，保持折叠后的极简单行外观。
2. **单一状态源**：底部按钮与顶部标题栏共享 `ChatView` 的 `manualOverrides` 状态与 `toggleFold` 路径，绝不维护第二份折叠状态；进行中回合手动收起后依然遵守「仍可再次点开、完成后保持收起」的既有状态机规则。
3. **底部折叠视口保位（防 WKWebView 跳动）**：在 macOS WKWebView（无原生 CSS scroll anchoring）下，点击底部按钮卸载上方数千像素内容时，通过 `TranscriptScrollCoordinator` 单一写入路径将视口平滑定位到该回合的锚点（或贴底保持），避免视口被浏览器 clamp 后跳到无关历史位置。
4. **严格遵守既有契约**：
   - 仅在 `collapsible_turn_process` 开关开启时生效，关闭时零 DOM / 零行为变化。
   - 不破坏三件行属性唯一来源契约：`TurnProcessFold` 外壳及底部按钮**绝不**输出 `data-item-id`、`data-item-index` 或 `data-transcript-region`。

### 1.2 非目标（Out of Scope）

- 不修改 `collapsible_turn_process` 的实验开关默认态（仍为 `default: false`，dev-only）。
- 不新增粘性悬浮（`position: sticky`）的折叠条——粘性条在长对话滚动时容易遮挡工具卡或与上方标题栏重叠；底部静态按钮位置可预期、零遮挡。
- 不改变折叠区顶部的标题栏文案、计时器与步数副标签逻辑。

---

## 2. 详细设计

### 2.1 组件结构与交互（`desktop/src/components/TurnProcessFold.tsx`）

扩展 `TurnProcessFoldProps`：

```ts
export type TurnProcessToggleSource = "top" | "bottom";

export interface TurnProcessFoldProps {
  groupKey: string;
  isActive: boolean;
  expanded: boolean;
  onToggle: (source?: TurnProcessToggleSource) => void;
  timing: TurnTiming | null;
  stepCount: number;
  toolCallCount: number;
  children: ReactNode;
}
```

> 说明：`source` 参数设为可选（`"top" | "bottom"`），保证既有调用方与测试向后兼容。

展开态 DOM 结构（`expanded === true`）：

```tsx
<div
  data-turn-process-fold={groupKey}
  data-collapsed={expanded ? "false" : "true"}
  className="my-1 self-start"
>
  {/* 既有顶部标题栏按钮 */}
  <button
    type="button"
    data-turn-process-top-toggle=""
    aria-expanded={expanded}
    onClick={() => onToggle("top")}
    className="flex w-full max-w-full items-center gap-1.5 rounded-md border border-line bg-raised/40 px-2.5 py-1 text-left text-xs text-fg-muted transition-colors hover:bg-raised/70"
  >
    ...
  </button>

  {expanded && (
    <div
      data-turn-process-body=""
      className="mt-1 ml-2 border-l border-line pl-2.5"
    >
      {children}
      <div className="mt-1.5 flex items-center">
        <button
          type="button"
          data-turn-process-bottom-toggle=""
          aria-expanded={true}
          onClick={() => onToggle("bottom")}
          className="inline-flex items-center gap-1 rounded-md border border-line bg-raised/40 px-2 py-0.5 text-xs text-fg-muted transition-colors hover:bg-raised/70 hover:text-fg"
        >
          <span aria-hidden="true" className="shrink-0">
            ▴
          </span>
          <span>{t("chat.turnProcess.collapseBottom")}</span>
        </button>
      </div>
    </div>
  )}
</div>
```

设计要点：
1. **放在 `data-turn-process-body` 内部底部**：与过程内容共享 `ml-2 border-l border-line pl-2.5` 的视觉缩进与左侧引导线，让用户明确感知该按钮收起的是「这一段左侧竖线包裹的执行过程」，而不是下面的最终报告。
2. **仅在展开态渲染**：`expanded === false` 时整个 `data-turn-process-body` 不挂载，底部按钮随之消失，折叠态 DOM 依然只剩 1 个顶部按钮。
3. **不设最小高度阈值隐藏**：只要处于展开态即渲染，行为简单一致、无需额外 `ResizeObserver` 测量过程区高度；按钮本身高度仅约 24px 且极轻量，对短过程也不造成视觉负担。
4. **DOM 契约**：`data-turn-process-top-toggle` 与 `data-turn-process-bottom-toggle` 为专用语义属性，**绝不**添加 `data-item-id`、`data-item-index` 或 `data-transcript-region`。

### 2.2 底部点击折叠时的视口保位机制（`desktop/src/components/ChatView.tsx`）

#### 问题分析
当用户在非贴底状态下展开并阅读一个 3000px 高的执行过程，在底部点击「收起执行过程」时：
- `expanded` 从 `true` 变为 `false`，过程区内部几十个 `ChatItem` 瞬间卸载；
- 滚动容器 `scrollHeight` 骤降约 3000px；
- 在 macOS WKWebView（无原生 scroll anchoring）中，如果当前 `readingAnchor` 恰好落在刚被卸载的某个过程项上，该锚点在 DOM 中消失，协调器无法计算位移差，浏览器只能 clamp `scrollTop` 或停在错误偏移，导致视口跳到上一轮甚至更早的历史内容。

#### 保位策略（100% 走 `TranscriptScrollCoordinator` 单一写入路径）

在 `ChatView.tsx` 中：

1. 将 `toggleFold` 签名扩展为：
   ```ts
   const toggleFold = useCallback(
     (groupKey: string, expanded: boolean, source: TurnProcessToggleSource = "top") => { ... },
     [...],
   );
   ```
2. 新增 ref：`pendingBottomCollapseRef = useRef<{ itemId: string; index: number; keepBottom: boolean } | null>(null)`。
3. 当 `expanded === false && source === "bottom"` 时：
   - **情况 1：用户当前处于贴底跟随态（`isFollowing() === true`）**（典型场景：AI 正在底部流式输出，用户看累了直接点底部收起）：
     - 记录 `{ itemId: "", index: -1, keepBottom: true }`；
     - 折叠提交后在 `useLayoutEffect` 中调用 `followIfAtBottom()` + `planLayout()`，保持视口贴底，无底部大片空白。
   - **情况 2：用户处于非贴底阅读态（`isFollowing() === false`）**（典型场景：展开回看某一历史长回合，滚到过程底部后点收起）：
     - 从 `blocks` 中找到 `block.kind === "turn" && block.groupKey === groupKey` 的块；
     - 优先取该回合的 `userIndex` 对应条目（`items[block.userIndex]`）；若无有效 id，则回退取 `block.finalReportIndex` 对应条目；
     - 记录 `pendingBottomCollapseRef.current = { itemId: anchorItem.id, index: anchorIndex, keepBottom: false }`；
     - 执行 `setFoldExpanded(groupKey, false)`。
4. 在 `useLayoutEffect`（依赖 `[manualOverrides, followIfAtBottom, requestRestore, planLayout, hostApi]`）中消费 `pendingBottomCollapseRef`：
   - 取出并清空 `pendingBottomCollapseRef.current`；
   - 若 `keepBottom === true`：调用 `followIfAtBottom()` + `planLayout()`；
   - 否则检查 `elRef.current?.querySelector(\`[data-item-id="${CSS.escape(itemId)}"]\`)`：
     - **已挂载在当前窗口内**：调用 `requestRestore({ itemId, offset: 12 })` + `planLayout()`。视口立刻平稳对位到该回合的用户消息上方 12px 处，用户一眼同时看到「用户提问 + 已折叠的耗时条 + 紧接其下的最终报告」。
     - **因过程区超长导致用户消息已被窗口化裁出当前挂载区间**：调用 `hostApi.requestFocus({ index, before: DEFAULT_LIMITS.buffer, after: 3 * DEFAULT_LIMITS.buffer })`，由窗口收敛器把该回合拉回挂载区间并自动 `requestRestore` 对位。

> 注：点击顶部按钮收起（`source === "top"`）时，用户的视线本来就在顶部标题栏与用户消息附近，不额外强制改写滚动位置，保持原有行为不变。

---

## 3. 边界情况与错误处理

| 场景 | 预期行为 |
|---|---|
| `collapsible_turn_process` 关闭 | 不渲染 `TurnProcessFold`，零变化 |
| 折叠态（`expanded === false`） | 不渲染底部按钮，DOM 只剩 1 个顶部按钮 |
| 进行中回合展开态点底部收起 | 立即收起并写入 `manualOverrides.set(groupKey, false)`；若原本贴底则保持贴底；回合结束时保持收起态 |
| 历史长回合展开态点底部收起（非贴底） | 立即收起并将视口平滑定位至该回合用户消息（`offset: 12`），不会跳飞到无关历史 |
| 超长过程跨窗口边界（点击底部收起时 `userMessage` 已被裁出当前挂载窗口） | 通过 `hostApi.requestFocus({ index: userIndex, ... })` 重新挂载该回合起始位置并自动对位 |
| 再次点击顶部按钮重新展开 | 过程区重新展开，底部按钮同步恢复显示 |
| 搜索命中自动展开折叠区 | 展开后底部按钮同步可用，用户看完搜索命中可直接点底部收起 |

---

## 4. i18n 文案清单

需在 `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `en/shell.ts` 同步新增：

| Key | 中文（zh） | 英文（en） |
|---|---|---|
| `chat.turnProcess.collapseBottom` | `收起执行过程` | `Collapse process` |

---

## 5. 测试与验收计划

1. **单元测试（Vitest）**：
   - `desktop/src/components/TurnProcessFold.test.tsx`：
     - 折叠态不渲染 `[data-turn-process-bottom-toggle]`；
     - 展开态在 `[data-turn-process-body]` 内渲染 `[data-turn-process-bottom-toggle]`，显示「收起执行过程」/「Collapse process」，`aria-expanded="true"`；
     - 点击顶部按钮触发 `onToggle("top")`，点击底部按钮触发 `onToggle("bottom")`；
     - 底部按钮与外壳均不输出 `data-item-id`、`data-item-index`、`data-transcript-region`。
   - `desktop/src/components/ChatView.test.tsx`（在 `collapsibleTurnProcess experimental mode` 套件中补充）：
     - 展开历史回合后点击底部按钮可折叠，再次点击顶部按钮可重新展开；
     - 非贴底状态下点击底部按钮收起，验证视口滚动到该回合用户消息（`scrollTop` 对齐 `userMessage` 顶边附近，不跳飞）；
     - 贴底状态下进行中回合点底部按钮收起，保持贴底跟随；
     - `collapsibleTurnProcess={false}` 时零变化。
   - `desktop/src/lib/i18n/i18nCoverage.test.ts`：校验中英文 key 完整对称。
2. **视觉与端到端验收**：
   - 通过 `ui-screenshot` 或本地 dev 构建开启 `collapsible_turn_process`，检查亮/暗主题下底部按钮的对齐、引导线延续与交互手感。
3. **CI 门禁**：
   - 运行 `just ci`（含 `desktop-check`：`npx tsc --noEmit` + `npx vitest run`）全绿。
