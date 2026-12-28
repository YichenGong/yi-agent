# 长对话左侧空白区时间线（Turn Milestone Rail）设计文档

- **日期**：2026-12-28
- **状态**：待实现（已规划实现计划并投递看板）
- **适用范围**：Desktop 桌面端主对话视图（`MainLayout` / `ChatView`）

---

## 1. 背景与目标

在长对话场景下（多轮连续交互，或单轮内包含大量工具调用与中间过程），对话内容高度可达数千至数万像素。用户经常需要快速回到「上一次跟大模型交互的位置」或某一历史提问处重新核对上下文，当前只能靠手动反复滚轮或 `Cmd+F` 记忆关键词搜索，操作成本较高。

桌面端宽屏下，主对话列通过 `max-w-3xl`（768px）居中排版，左右两侧存在天然的空白留白区（slack）。本设计利用**画面左侧空白区**，提供一个默认极简收起、鼠标悬浮展开关键信息、点击即刻跳转的 **Turn Milestone 时间线导航控件**。

### 1.1 核心目标

1. **零打扰的默认收起态**：在左侧空白带渲染一根轻量、低对比度的竖向时间线（细轨道 + 与每个用户轮次一一对应的刻度点/短横线），最末一条（上一次交互）略微加长/提亮，一眼可辨，不抢正文注意力。
2. **悬浮展示关键信息**：当用户鼠标悬浮到时间线轨道（或键盘 Tab 聚焦）时，向右平滑展开悬浮卡片，列出各里程碑的轮次编号（`#1`、`#2`…）、用户提问摘要（单行截断）以及可选的时间/耗时元信息；当前视口所处轮次与最新轮次有清晰标记。
3. **点击即时精准跳转**：点击任意里程碑（包括「上一次交互」），立刻将对话滚动定位至对应的用户消息处。无论目标消息当前是否已在窗口化挂载区间内，均能可靠跳转，且严格遵守 `TranscriptScrollCoordinator` 单一滚动写入者契约。
4. **严格保护既有居中排版与响应契约**：
   - 不修改 `[data-transcript-scroller]` 与 `[data-transcript-content]` 的 DOM 层级与 `mx-auto w-full max-w-3xl` / `px-4` / `md:[scrollbar-gutter:stable_both-edges]` 结构，保证 `composer-alignment` 与 `ChatView centered content column` 测试零回归。
   - 根据实测左侧空白宽度自适应显隐：桌面窄屏、左右双栏挤压或移动端（`[data-mobile="true"]`）左侧空白不足时自动隐藏，绝不遮挡正文消息。

### 1.2 非目标（Out of Scope）

- 不实现未加载更早历史（`hasOlder === true` 且尚未通过 `loadOlderItems` 拉取到内存）的跨页反向拉取跳转；仅针对当前已加载到 `session.items` 中的用户轮次生成里程碑，并在存在未加载历史时在浮层顶部展示弱化提示。
- 不在旁支对话（side conversation）或空会话首页（`isHomeEmpty`）显示时间线。
- 不更改后端协议或数据库表结构（时间元信息复用既有的 `Session.turnTimings`）。
- 不新增全局快捷键（首期聚焦鼠标悬浮与基础键盘 Tab/Enter 可访问性）。

---

## 2. 总体架构

```text
Session.items + Session.turnTimings + structuralVersion / textVersion
       │
       ▼
desktop/src/lib/turnMilestones.ts (纯函数派生 TurnMilestone[])
       │
       ▼
MainLayout.tsx (转录区 relative 容器内，与 ChatView / SearchBar 同级)
  ├── <ChatView windowApiRef={transcriptWindowRef} scrollerRef={transcriptRef} ... />
  └── <TurnMilestoneRail
        milestones={milestones}
        scrollerRef={transcriptRef}
        hasOlder={current?.hasOlder ?? false}
        onJump={(milestone) => transcriptWindowRef.current?.requestFocus(...)}
      />
```

### 2.1 为什么挂在 `MainLayout` 转录区外层而非 `ChatView` 内部？

1. `ChatView` 的 `[data-transcript-scroller]` 与 `[data-transcript-content]` 受多项布局与测试契约保护（`ChatView.test.tsx` 的 `centered content column` 与 `composer-alignment-check.mjs`），且 macOS WKWebView 下 scroller 禁止改为 `flex` 容器。
2. `MainLayout.tsx`（L1057）中已经有一个包裹 `ChatView` 与 `SearchBar` 的 `div.relative.flex.min-h-0.min-w-0.flex-1.flex-col` 容器，且 `MainLayout` 已经持有 `current?.session.items`、`turnTimings`、`transcriptRef`、`transcriptWindowRef` 与 `isMobile`。
3. 作为 `absolute` sibling 挂载在该 `relative` 容器内，不参与文档流，完全不影响正文居中列宽、滚动条槽位和底部输入框对齐。

---

## 3. 详细设计

### 3.1 数据派生纯函数（`desktop/src/lib/turnMilestones.ts`）

新建纯函数模块 `desktop/src/lib/turnMilestones.ts`：

```ts
export interface TurnMilestone {
  /** 用户消息的 item.id（稳定标识；本地乐观消息为 `local-*`） */
  id: string;
  /** 在 `session.items` 中的绝对下标，供 `requestFocus` 跳转 */
  index: number;
  /** 1-based 轮次序号（仅按已加载 `userMessage` 顺序递增） */
  ordinal: number;
  /** 清洗换行并截断后的用户消息预览文本（最多 60 字符） */
  preview: string;
  /** 派生的后端 turnId（`user-<turnId>` 去前缀；本地乐观消息回退 activeTurnId） */
  turnId: string | null;
  /** 来自 `turnTimings` 的开始时间戳（ms）；无记录时为 null */
  startedAt: number | null;
  /** 来自 `turnTimings` 的耗时（ms）；无记录时为 null */
  durationMs: number | null;
  /** 是否为当前已加载列表中的最后一条用户消息（上一次交互） */
  isLatest: boolean;
}

export function extractTurnMilestones(
  items: ReadonlyArray<Item | NoticeItem | ReasoningItem>,
  options?: {
    turnTimings?: ReadonlyMap<string, TurnTiming>;
    activeTurnId?: string | null;
    maxPreviewChars?: number;
  },
): TurnMilestone[];
```

提取规则：
1. 线性扫描 `items`，筛选所有 `item.type === "userMessage"` 的条目。
2. `ordinal` 从 1 开始递增。
3. `preview` 生成：将连续空白与换行折叠为单个空格并 `.trim()`；若超过 `maxPreviewChars`（默认 `60`），截断至 `maxPreviewChars - 1` 并追加 `…`；若文本为空（例如仅发了图片或附件），使用约定回退（若 `attachments?.length || images?.length` 返回空串，由组件按 i18n 展示「[附件/图片消息]」占位文案）。
4. `turnId` 复用 `turnProcessGroup.ts` 的相同规则：`id.startsWith("user-") ? id.slice(5) : (isLast && activeTurnId ? activeTurnId : null)`。
5. `startedAt` 与 `durationMs` 仅在 `turnId !== null` 时查 `turnTimings?.get(turnId)`，缺失时严格为 `null`（绝不伪造时间）。
6. 仅最后一条的 `isLatest` 为 `true`。
7. **React 依赖契约**：由于 `Session.items` 原地变异，调用方 `useMemo` 必须显式依赖 `[items, items.length, structuralVersion, textVersion, turnTimings, activeTurnId]`。

### 3.2 左侧空白几何测量与显隐策略

在 `TurnMilestoneRail` 内部通过 `ResizeObserver`（并兼容 `window.resize`）观测 `scrollerRef.current` 以及其内部的 `[data-transcript-content]`：

- 计算左侧可用空白：`leftSlack = contentRect.left - scrollerRect.left`。
- **最小显示阈值**：`MIN_RAIL_SLACK_PX = 48`。
  - 当 `leftSlack < 48`（窄窗口、左右侧栏同时打开挤压主列）或 `isMobile === true` 或 `milestones.length === 0` 时，组件不渲染（返回 `null`）。
  - 当 `leftSlack >= 48` 时，收起态轨道水平居中定位在左侧空白带内（`left = Math.max(8, Math.min(leftSlack / 2 - 10, leftSlack - 28))`），确保距离正文左边缘至少留出 `16px` 安全呼吸空间。
- 纵向定位：容器 `position: absolute; top: 12px; bottom: 12px; left: 0; pointer-events: none; z-index: 15;`（低于 `SearchBar` 的 `z-20`、移动端抽屉的 `z-30` 和 `ApprovalDialog` 的 `z-50`）。内部时间线轨道垂直居中，最大高度 `max-h-[65%]`，开启 `pointer-events-auto`。

### 3.3 收起态与悬浮展开态 UI / 交互规范

#### 3.3.1 默认收起态（Collapsed Rail）
- 结构：`<nav aria-label={t("chat.milestones.navAria")} data-turn-milestone-rail="">` 内包含一根紧凑的垂直刻度轨道。
- 每个 Milestone 对应一个极简刻度按钮（或可聚焦触发条）：
  - 普通轮次：水平短细线（宽 `10px`、高 `2px`，`bg-fg-faint/50`，hover 变 `bg-fg-muted`）。
  - 当前视口所处轮次（`activeMilestoneId`）：加粗加亮（宽 `16px`、`bg-fg`）。
  - 最新一次交互（`isLatest`）：底部显眼刻度（宽 `14px`、`bg-blue-500/80` 或主题强调色），即使未展开也能直接看出“上一次交互”在最下方。
- 当轮次非常多（例如超过 40 轮）时：
  - 收起态轨道按最多 `MAX_RAIL_TICKS = 32` 个视觉刻度做等距抽样展示（始终保留第 1 轮、当前活跃轮与最后 1 轮），避免轨道无限拉长；
  - 悬浮展开后的列表面板展示**全部**已加载里程碑，并带内部 `overflow-y-auto max-h-[360px]` 滚动条，默认自动滚动到当前活跃项/最新项可见位置。

#### 3.3.2 鼠标悬浮 / 键盘聚焦展开态（Expanded Popover）
- **触发方式**：
  - 鼠标 `onMouseEnter` 进入轨道或展开面板 → 立即展开（`open = true`），清除关闭定时器。
  - 鼠标 `onMouseLeave` 离开轨道与展开面板 → 启动 `140ms` 延迟定时器后关闭，防止鼠标从刻度移向浮层卡片瞬间闪关。
  - 键盘 `onFocus` / `onBlur`（判断 `!container.contains(e.relatedTarget)`）支持完整键盘操作；按 `Escape` 立即收起。
- **浮层卡片内容**：
  - 位置：紧贴轨道右侧（`left: railWidth + 8px`），垂直对齐轨道并限制在转录区上下边界内；宽 `260px`（`w-64`），`rounded-lg border border-line-strong bg-panel/95 shadow-lg backdrop-blur-sm`。
  - 顶部栏：标题「对话时间线 · 共 N 轮」+ 右侧一个显眼的快捷按钮「最新」（点击直接跳转到最后一个 Milestone，即「上一次交互」）。
  - 若 `hasOlder === true`：在列表顶部显示一行弱化提示（`text-[11px] text-fg-faint`）：「更早对话需向上滚动加载」。
  - 列表项（每条 Milestone 一个 `<button type="button">`）：
    - 左侧：`#N` 序号徽标；若是最新轮次，附带小标签「最新」。
    - 中间：用户消息摘要（单行 `truncate`）；空文本回退「[附件消息]」。
    - 右侧（可选）：若 `durationMs != null`，显示格式化耗时（复用 `formatWorkDuration`）；否则若有 `startedAt != null`，显示 `HH:mm`。
    - 当前视口所处轮次行使用 `bg-raised` 高亮并带左侧竖向指示条。
  - 点击任一项：触发 `onJump(milestone)` 并立即收起浮层（`open = false`）。

### 3.4 当前视口所处轮次追踪（Active Milestone）

- 在 `TurnMilestoneRail` 中对 `scrollerRef.current` 绑定 `passive: true` 的 `scroll` 监听，通过 `requestAnimationFrame` 节流计算当前视口对应的轮次：
  1. 读取当前 DOM 中所有 `[data-item-index]` 节点，找到第一个 `bottom > scrollerTop + 24` 的可见节点对应的 `visibleIndex`。
  2. 在 `milestones` 中二分查找满足 `milestone.index <= visibleIndex` 的最后一个里程碑作为 `activeMilestoneId`。
  3. 若找不到（如滚在第一个用户消息之前），回退为第一个里程碑的 `id`。

### 3.5 修复 `ChatView` 窗口内已有目标的 `requestFocus` 跳转边界

在调研中发现 `ChatView.tsx`（L1156–1190）存在一个潜伏边界：
- 当前 `hostApi.requestFocus(f)` 只记录 `pendingJumpRef.current = f.index` 并转发 `windowApi.requestFocus(f)`。
- 负责实际对位滚动的 `useLayoutEffect`（L1176–1190）依赖 `[win.start, win.end, items, requestRestore, planLayout, manualOverrides]`。
- **缺陷**：当用户点击的 Milestone（或搜索命中）的 `index` **已经位于当前挂载窗口 `[win.start, win.end)` 内**时，`windowApi.requestFocus` 计算出的窗口区间未发生变化，`win.start` 与 `win.end` 不变，该 `useLayoutEffect` 不会重新运行，导致点击无任何滚动反应！此外，若用户此前处于贴底跟随态（`following === true`），未显式调用 `releaseFollow()` 也可能导致后续流式更新把视口拉回底部。

**修复方案（在 `ChatView.tsx` 内，零新增滚动写入路径）**：
- 在 `hostApi.requestFocus(f)` 中：
  1. 先调用 `releaseFollow()`（跳转意味着用户主动离开贴底跟随去看目标位置）。
  2. 检查目标 `f.index` 是否已落在当前挂载窗口 `[winRef.current.start, winRef.current.end)` 内且 `elRef.current?.querySelector(...)` 已存在对应 `[data-item-id]` 节点：
     - **已挂载**：立即执行 `requestRestore({ itemId: target.id, offset: 12 })` + `planLayout()`，不等待 `win.start/end` 变化。
     - **未挂载**：记录 `pendingJumpRef.current = f.index` 并转发 `windowApi.requestFocus(f)`；待窗口更新挂载后由既有 `useLayoutEffect` 消费 `pendingJumpRef`，执行 `requestRestore({ itemId: target.id, offset: 12 })` + `planLayout()`。
- 说明：`offset: 12` 给目标用户气泡顶部留出 12px 视觉呼吸间距，不会死贴滚动容器顶边。

---

## 4. 边界情况与错误处理

| 场景 | 预期行为 |
|---|---|
| 窄屏或左右双栏同时展开挤压主列（`leftSlack < 48px`） | 时间线自动隐藏，不遮挡正文，不破坏 `composer-alignment` |
| 移动端（`[data-mobile="true"]` / `isMobile === true`） | 不渲染时间线，不与移动端抽屉菜单冲突 |
| 旁支会话（side conversation）或空首页 | 不渲染时间线 |
| 只有 1 轮超长对话（例如 1 条用户消息 + 50 步工具调用） | 显示时间线（1 个刻度，标记为「最新」），用户滚动到底部时仍可一键跳回该提问 |
| 超过 100 轮的超长会话 | 收起态最多展示 32 个抽样刻度（保首、保当前、保尾）；悬浮卡片完整列出全部已加载轮次并支持内部滚动 |
| 目标 Milestone 已在当前挂载窗口内 | 直接 `releaseFollow()` + `requestRestore` + `planLayout()` 立即对位，不出现“点了没反应” |
| 目标 Milestone 在未挂载历史窗口外（但在 `session.items` 内） | 走 `windowApi.requestFocus` 开窗 → 挂载后自动 `requestRestore` 对位 |
| 目标 Milestone 为本地乐观气泡（`local-*`） | `isAnchorableId` 排除 `local-*`，但 `ChatItem` 仍带 `data-item-id="local-*"`；`readAnchor` 基于 `[data-item-id]` 可正常定位，若尚未挂载则通过 `requestFocus` 开窗后定位 |
| `hasOlder === true` 存在未加载历史 | 仅展示已加载轮次，悬浮卡片顶部显示「更早对话需向上滚动加载」提示 |
| 切换会话 | `milestones` 与 `activeMilestoneId` 随当前会话重新派生，悬浮卡片自动收起 |
| 鼠标快速划过轨道与浮层之间 | `140ms` 离开缓冲防闪烁；点击跳转后立即收起 |

---

## 5. i18n 文案清单

需在 `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `en/shell.ts` 同步新增：

| Key | 中文（zh） | 英文（en） |
|---|---|---|
| `chat.milestones.navAria` | `对话轮次时间线` | `Conversation turn timeline` |
| `chat.milestones.header` | `对话时间线 · 共 {count} 轮` | `Timeline · {count} turns` |
| `chat.milestones.jumpLatest` | `最新` | `Latest` |
| `chat.milestones.jumpLatestAria` | `跳转到上一次交互` | `Jump to latest interaction` |
| `chat.milestones.latestBadge` | `最新` | `Latest` |
| `chat.milestones.attachmentFallback` | `[附件消息]` | `[Attachment]` |
| `chat.milestones.olderHint` | `更早对话需向上滚动加载` | `Scroll up to load earlier turns` |
| `chat.milestones.itemAria` | `跳转到第 {ordinal} 轮：{preview}` | `Jump to turn {ordinal}: {preview}` |

---

## 6. 测试与验收计划

1. **单元测试（Vitest）**：
   - `desktop/src/lib/turnMilestones.test.ts`：空列表、单轮、多轮、文本换行清洗与截断、纯附件消息回退、`turnTimings` 匹配与缺失不伪造、`local-*` 回退 `activeTurnId`。
   - `desktop/src/components/TurnMilestoneRail.test.tsx`：
     - `leftSlack < 48` 或 `isMobile` 时不渲染；
     - 默认收起态只展示刻度轨道，不展开列表面板；
     - 鼠标 `mouseEnter` 展开面板、展示序号/摘要/「最新」标签与快捷按钮、`mouseLeave` 延迟收起；
     - 点击某条里程碑与点击「最新」按钮正确触发 `onJump` 并收起；
     - 超过 32 轮时收起态抽样保留首/当前/尾，展开态列出全部；
     - `hasOlder === true` 时展示顶部提示；
     - `Escape` 键与键盘焦点可访问性。
   - `desktop/src/components/ChatView.test.tsx`：新增回归测试验证 `windowApiRef.current.requestFocus` 在目标**已处于当前挂载窗口内**时仍能立即触发 `requestRestore` 与滚动对位，且释放贴底跟随。
   - `desktop/src/lib/i18n/i18nCoverage.test.ts`：自动校验中英文 key 完整对称。
2. **浏览器几何与视觉验收**：
   - 运行既有浏览器检查：`npm run test:browser:composer-alignment`、`npm run test:browser:transcript-window`、`npm run test:browser:session-view`，确保居中列与输入框对齐零回归。
   - 使用 `ui-screenshot`（`npm run shot`）验证宽屏收起态、悬浮展开态及窄屏隐藏态在亮/暗主题下的布局表现。
3. **CI 门禁**：
   - 运行 `just ci`（含 `desktop-check`：`npx tsc --noEmit` + `npx vitest run`）全绿。
