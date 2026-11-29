# 手机端看板 UI/UX 重设计

**日期：** 2026-11-30
**范围：** `desktop/src/`（手机端看板视图、`ProjectKanban`、`kanbanColumns`、`App.tsx` 接线）
**原则：** 桌面端四列并排布局逐字节不变；只针对 `isMobile === true` 重新设计手机端看板布局与卡片信息密度。

---

## 1. 背景与问题

当前 `ProjectKanban` 在桌面与手机上共用同一套四列网格布局（`grid grid-cols-4 gap-3`），且卡片标题使用单行 `truncate`。在手机竖屏宽度（约 375–390px）下，扣除页面内边距与列间距后每列仅剩约 75px，标题只能显示两三个字，用户无法辨认哪张卡对应哪个任务，合并 / 取消排队按钮也因拥挤而极易误触。

---

## 2. 用户目标与设计决策

- **核心场景**：在手机上打开项目看板时，快速扫一眼全局各状态数量，盯住「进行中 / 待处理」的卡片，并能直接点「合并 / 取消排队 / 解锁」或点进对应会话。
- **状态顺序**：保持与桌面端一致的流转顺序——`排队中 → 进行中 → 待处理 → 已完成`（`COLUMN_ORDER`）。
- **平台隔离**：`App.tsx` 将已有的 `isMobile`（来自 `useIsMobile()`）作为可选 prop（默认 `false`）传入 `ProjectKanban`。`isMobile === false` 时完全走既有桌面四列渲染，DOM 结构与样式保持不变。

---

## 3. 交互与界面设计

### 3.1 顶部状态概览条（固定在滚动区之上）

位于看板页头下方、卡片滚动区上方，不随卡片列表滚走（`shrink-0`）：

- 按 `COLUMN_ORDER` 横向等宽排列 4 个紧凑胶囊按钮（`grid grid-cols-4 gap-1.5`），每格上下两行：第一行状态名称（`排队中` / `进行中` / `待处理` / `已完成`），第二行卡片总数（数字）。
- 当 `needDecision`（待处理）计数 > 0 时，该格带强调边框与加粗数字样式，一打开即可吸引视线。
- 点击任意一格：
  1. 若对应分组处于折叠态，自动将其展开；
  2. 将滚动区平滑定位到该分组头部（调用该分组元素的 `scrollIntoView({ behavior: "smooth", block: "start" })`）。

### 3.2 纵向单列分组

在滚动区内按 `COLUMN_ORDER`（`排队中 → 进行中 → 待处理 → 已完成`）纵向单列展示，每组占满可用宽度：

- **空分组（`allCards.length === 0`）**：收成紧凑单行（如 `排队中 (0)` + 右侧 `暂无任务`），不再绘制 `min-h-36` 的大块空框，避免把后面的「进行中 / 待处理」顶出首屏。
- **活队列非空分组（`queued` / `doing` / `needDecision`）**：默认展开；分组头为可点击按钮（带展开/收起指示与 `aria-expanded`），允许手动折叠或展开。
- **「已完成」分组（`done`）**：
  - 无论有多少张卡，默认折叠为一行头（`已完成 (N)` + 展开指示）；
  - 点开后沿用 `visibleDoneCards(allCards, doneExpanded)` 规则：默认显示最新 `DONE_COLLAPSED_LIMIT`（10）张，超出部分提供「展开其余 N 张 / 收起」按钮。
- **状态重置**：切换 `project` 或 `enabled` 变为 `false` 时，重置所有分组折叠态回到默认（活队列展开、已完成折叠）。

### 3.3 全宽卡片设计

每张卡片占满分组宽度，采用两段式结构（上方标题与状态，下方独立操作栏），避免嵌套 `<button>`：

- **完整标题**：取消单行 `truncate`，改用 `break-words whitespace-normal text-left text-sm leading-snug` 自动换行完整展示。
- **可进入会话的视觉提示**：当 `card.threadId && onOpenThread` 时，标题按钮右侧显示轻量的 `›` 指示符，并保证最小触控高度（`min-h-10`）；不可打开会话时禁用按钮且不显示 `›`。
- **明确的状态副标签**：在标题下方渲染一行状态标签，使用纯函数 `cardStatusLabel(card)` 生成，让同列内不同子状态一眼可辨：
  - `card.merging === true` → `"合并中"`
  - `card.state === "merge_queued"` → `card.mergeQueuePosition != null ? "合并队列 #" + card.mergeQueuePosition : "合并排队中"`
  - `card.state === "pre_queued"` → `"待入队"`
  - `card.state === "queued"` → `"排队中"`
  - `card.state === "running"` → `card.stale ? "执行中 · 已失联" : "执行中"`
  - `card.state === "needs_you"` → `"需要处理"`
  - `card.state === "awaiting_merge"` → `"待合并"`
  - `card.state === "done"` → `"已完成"`
  - `card.state === "failed"` → `"失败"`
  - `card.state === "cancelled"` → `"已取消"`
  - 兜底（未知状态）→ `card.stale ? "进行中 · 已失联" : "进行中"`
- **防误触的底部操作行**：
  - 仅在需要操作按钮时渲染（`awaiting_merge` 的「合并 / 加入合并队列」、`merge_queued` 的「取消排队」）；`merging` 已通过状态副标签展示，不再重复渲染无动作标签。
  - 操作按钮置于卡片底部独立区域（带顶部分隔间距），增大触控尺寸（`min-h-9 px-3 py-1.5 text-xs`），方便拇指点击且不易误触标题打开会话。

### 3.4 顶部合并异常条（`MergeBlockBanner`）手机适配

`MergeBlockBanner` 接收可选 `isMobile` prop（默认 `false`）：

- `isMobile === true` 时：
  - 标题取消 `truncate`，改为 `break-words`，避免长卡片名在异常条里被截断；
  - 「打开会话」「确认并解锁」「转为待处理并解锁」「标为已完成并解锁」按钮放大触控尺寸（`min-h-9 px-3 py-1.5 text-xs`），按钮组支持换行。
- `isMobile === false` 时：保持现有样式不变。

---

## 4. 代码架构与文件边界

| 文件 | 变更 | 职责 |
|---|---|---|
| `desktop/src/lib/kanbanColumns.ts` | 修改 | 新增纯函数 `cardStatusLabel(card: KanbanCard): string` |
| `desktop/src/lib/kanbanColumns.test.ts` | 修改 | 为 `cardStatusLabel` 补充全状态与组合单测 |
| `desktop/src/components/MobileKanbanView.tsx` | 新增 | 手机端看板视图：顶部状态概览条、分组折叠与滚动定位、全宽卡片与操作按钮 |
| `desktop/src/components/ProjectKanban.tsx` | 修改 | 新增 `isMobile?: boolean`（默认 `false`）；`MergeBlockBanner` 支持 `isMobile`；`isMobile` 时渲染 `MobileKanbanView`，否则保持原桌面四列 |
| `desktop/src/components/ProjectKanban.test.tsx` | 修改 | 新增手机端看板交互测试套件（概览条、折叠、标题换行、状态副标签、动作按钮、异常条） |
| `desktop/src/App.tsx` | 修改 | `<ProjectKanban isMobile={isMobile} ... />` 透传已有的 `isMobile` |
| `desktop/src/App.test.tsx` | 修改 | 补充手机端打开看板向 `ProjectKanban` 传 `isMobile` 的回归测试 |

**边界约束**：
- 数据轮询（`useKanbanBoard`）、合并/取消/解锁 RPC 调用（`handleMergeRequest` / `handleMergeCancel` / `handleMergeRecover`）、`actionError` 与 `mergeBlock` 仍由 `ProjectKanban` 统一持有，通过 props 传给 `MobileKanbanView`，不复制任何业务或网络逻辑。
- `MobileKanbanView` 只持有手机端纯展示状态（各分组的展开/折叠布尔表、滚动定位用的 section ref），并通过 `project` / `enabled` 变化重置。
- 不修改任何 Rust 后端或 RPC 协议。

---

## 5. 验收与验证

1. **单元测试**：`cd desktop && npm test` 全量通过（含 `kanbanColumns.test.ts`、`ProjectKanban.test.tsx`、`App.test.tsx`）。
2. **类型检查与前端构建**：`cd desktop && npm run build` 零错误。
3. **桌面回归保护**：`isMobile` 未传或为 `false` 时，既有 `ProjectKanban.test.tsx` 全部断言无需修改且全部通过。
4. **真浏览器手机视口检查**：在 390×844 手机视口下验证单列全宽排版、标题自动换行、空组单行、已完成默认折叠、操作按钮触控区域与主题对比度。
