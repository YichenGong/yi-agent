# Kanban UI/UX 全面重塑设计规格

**日期**：2026-12-04  
**范围**：纯前端重塑（`desktop/`，不改 Rust 后端与 RPC 契约）  
**关联历史规格**：
- `docs/superpowers/specs/2026-11-27-kanban-empty-and-merge-ui-design.md`
- `docs/superpowers/specs/2026-11-28-kanban-merge-uncertain-ux-design.md`
- `docs/superpowers/specs/2026-11-29-kanban-done-collapse-design.md`
- `docs/superpowers/specs/2026-11-29-kanban-onboarding-guide-design.md`
- `docs/superpowers/specs/2026-11-30-mobile-kanban-ui-redesign-design.md`

---

## 1. 背景与目标

看板在完成自愈、合并队列、合并异常解锁、新手引导与手机端单列视图之后，核心业务闭环已稳定，但在日常使用中存在四类明显体验断层：

1. **信息层级与视觉焦点弱**：桌面四列卡片目前仅展示单行截断的标题与局部合并按钮，无法一眼区分同列子状态（例如「已完成」列里 `done` / `failed` / `cancelled` 外观完全一致，「待处理」列里 `needs_you` 与 `awaiting_merge` 无区分），四列视觉完全平权，「待处理」缺乏焦点。
2. **后端已返回的关键事实被丢弃**：`kanban/board` 已返回卡片级 `detail`（失败/中断原因）、`kind`（`implementation` / `merge`）、`source` / `base`、`spec_path` / `plan_path`、`workdir`、`origin_thread_id`、`merge_queued_at`、`session_observation`、`observed_at` / `last_alive_at`，以及板级 `launch_blocked`、`drain`、`conflicts`、`dependencies`，但当前前端在 `toCards()` 阶段直接丢弃。
3. **顶部双层重复顶栏且缺少检索**：`App.tsx` 在看板上方画了一行「项目名 + 关闭看板」，`ProjectKanban` 内部又画了一行「看板 + N 张卡 + 使用说明」；卡多时没有搜索、没有「只看需关注」筛选，也没有手动刷新入口。
4. **缺少卡片详情查看层**：点卡片标题会直接跳出会话，用户无法在不打断看板浏览的前提下查看失败原因、路径、合并分支、心跳诊断或来源讨论会话。

**本次改造目标**：在不修改 Rust 后端与 RPC 契约的前提下，全面升级桌面端（并同步打磨移动端）看板的视觉层级、信息密度、状态表达、筛选检索与详情交互，并借机将 718 行的 `ProjectKanban.tsx` 拆分为职责清晰、可独立单测的模块化子组件。

---

## 2. 不可违背的硬约束与非目标

### 硬约束（必须保持零回退）
1. **四列骨架与状态归属不变**：`COLUMN_ORDER = ["queued", "doing", "needDecision", "done"]`（排队中 → 进行中 → 待处理 → 已完成）；9 个状态映射不变，未知状态继续归 `doing`。
2. **列内排序规则不变**：`queued` / `doing` / `needDecision` 保持后端 FIFO 顺序；仅 `done` 列按最新完成在前重排（`terminalAt ?? enqueuedAt` 降序），默认折叠为 `DONE_COLLAPSED_LIMIT = 10` 张，展开态不持久化（切项目或关闭重置）。
3. **空态语义不变**：桌面端看板就绪但 0 张卡时仍完整渲染四个列框与列内「暂无任务」；移动端空分组继续收成紧凑单行。各不可用态（`disabled` / `starting` / `busy` / `not_added` / `unavailable`）保持分流文案与折叠诊断。
4. **合并队列安全门零松动**：
   - `uncertain` 允许在线解锁；卡片仍 `running` 时必须由用户二选一（`needs_you` / `done`），界面绝不替模型编结论。
   - `corrupt` 只解释原因，绝不提供一键删除按钮。
   - `merging` 期间不提供取消按钮；`mergeBusy` 在存在 `mergeBlock`、任一卡 `merging` 或 `merge_queued` 时均为 `true`。
   - 操作按钮与卡片主点击区绝不嵌套 `<button>`。
5. **设计系统与无障碍红线**：
   - 严禁使用 `neutral-<n>` 等字面色阶（受 `themeTokens.test.ts` 门禁约束）；颜色全部走 `surface` / `panel` / `raised` / `line` / `line-strong` / `fg` / `fg-muted` / `fg-subtle` / `fg-faint` 及 `--trace-success` / `--trace-warning` / `--trace-danger` / `--trace-info` 语义 token。
   - 遵循 `index.css` 约定：`--trace-*` 只用于状态点与轻描边，正文文字继续使用 `fg` / `fg-muted`，确保深浅双主题均满足 ≥ 4.5:1 对比度。
   - 不引入外部图标库，沿用内联 `<svg fill="none" stroke="currentColor">` 或极简字形（带 `aria-hidden="true"`）。
6. **不修改后端与 RPC**：不改 `yi-agent-rs/`，仅消费现有 7 个 `kanban/*` RPC 与 `kanban/board` 返回体。

### 非目标
- 不新增桌面端写操作入口（新建卡片 / 预排队 / 并发窗口设置 / 启停开关），留待后续前后端联调迭代。
- 不支持拖拽改列或调整队列顺序（队列由后端 FIFO 调度）。
- 不改变 `useKanbanBoard` 的轮询策略、退避间隔与防闪屏逻辑。

---

## 3. 信息架构与组件拆分

将现有单体 `ProjectKanban.tsx` 拆分为 1 个容器 + 4 个专注子组件 + 1 个数据/纯函数模块 + 同步升级的 `MobileKanbanView`：

| 模块 | 职责 | 边界 |
|---|---|---|
| `desktop/src/lib/kanbanColumns.ts` | 形状收敛与纯逻辑：完整 `KanbanCard`、`KanbanBoardMeta`、子状态视觉元信息（文案 + tone）、筛选、相对时间格式化、`needsAttention` 判定 | 纯函数，零 React/DOM 依赖，100% 单测覆盖 |
| `desktop/src/components/KanbanHeader.tsx` | 合并后的单层顶栏：项目名、总览/筛选计数、同步提示、搜索框、需关注切换、手动刷新、使用说明、关闭看板 | 纯受控展示组件 |
| `desktop/src/components/KanbanSystemBanners.tsx` | 板级系统提示区：`actionError`、`MergeBlockBanner`、`launch_blocked`、`drain`、`conflicts` 折叠条 | 纯受控展示组件 |
| `desktop/src/components/KanbanCardItem.tsx` | 桌面端单张卡片：2 行标题、语义子状态徽章、分支/时间/失联元信息、快捷跳会话按钮、合并动作区、选中态高亮 | 按钮兄弟布局，不嵌套 `<button>` |
| `desktop/src/components/KanbanCardDrawer.tsx` | 卡片详情侧滑抽屉：展示完整元信息、失败 `detail`、时间线、路径一键复制、执行/来源会话跳转、合并/取消操作 | 支持 Esc 与遮罩关闭，桌面侧滑 / 手机全宽 |
| `desktop/src/components/MobileKanbanView.tsx` | 手机端单列视图：保留四格概览 + 纵向折叠，接入语义色点、筛选空态、卡片点击打开详情抽屉、快捷进入会话 | 纯受控展示组件 |
| `desktop/src/components/ProjectKanban.tsx` | 状态容器：持有 `useKanbanBoard`、筛选状态、选中卡片 ID、`pendingCards`、`actionError`、`recovering`、`doneExpanded` | 统一编排桌面与移动端，项目切换/禁用时复位全部局部状态 |
| `desktop/src/App.tsx` | 移除看板上方的冗余顶栏 div，把 `onClose={() => setKanbanProject(null)}` 传入 `ProjectKanban` | 保持点击任意会话退出看板与首次引导逻辑不变 |

---

## 4. 详细设计

### 4.1 数据层扩展（`desktop/src/lib/kanbanColumns.ts`）

#### `KanbanCard` 新增字段（全部来自 `service.rs:2806-2874` 已返回字段）
```ts
export type KanbanCardKind = "implementation" | "merge";
export type KanbanSessionObservation = "loaded" | "not_loaded" | "unknown";

export interface KanbanCard {
  id: string;
  title: string;
  state: string;
  column: KanbanColumn;
  kind: KanbanCardKind;              // 默认 "implementation"
  threadId?: string;
  originThreadId?: string;           // 发起讨论会话
  specPath?: string;
  planPath?: string;
  workdir?: string;
  source?: string;                   // 合并卡源分支
  base?: string;                     // 合并卡目标分支
  originCard?: string;               // 合并卡来源实现卡 id
  detail?: string;                   // 失败/落地原因
  stale: boolean;
  merging: boolean;
  mergeQueuePosition?: number;
  enqueuedAt?: string;
  mergeQueuedAt?: string;
  terminalAt?: string;
  sessionObservation?: KanbanSessionObservation;
  observedAt?: string;
  lastAliveAt?: string;
}
```

#### `KanbanBoardMeta`（顶层健康/阻塞字段，来自 `service.rs:2792-2804`）
```ts
export type KanbanDrainState =
  | { state: "idle" }
  | { state: "other_plugin" }
  | { state: "draining"; phase?: string }
  | { state: "unknown"; detail?: string };

export interface KanbanConflict {
  name: string;
  paths: string[];
}

export interface KanbanBoardMeta {
  launchBlocked?: string;
  drain?: KanbanDrainState;
  conflicts: KanbanConflict[];
}
```
纯函数 `parseBoardMeta(board: unknown): KanbanBoardMeta` 做安全收敛，缺字段时返回 `{ conflicts: [] }`，兼容旧版 daemon。

#### 子状态语义元信息（`cardStatusMeta(card)`）
桌面端与移动端统一复用同一套子状态定义，取代零散文案：

```ts
export type KanbanStatusTone = "neutral" | "info" | "warning" | "danger" | "success";

export interface KanbanStatusMeta {
  label: string;
  tone: KanbanStatusTone;
  /** 是否需要用户关注（驱动「需关注」筛选与角标）。 */
  needsAttention: boolean;
}
```

映射规则：
| 条件 | `label` | `tone` | `needsAttention` |
|---|---|---|---|
| `card.merging` | `合并中` | `info` | `false` |
| `state === "merge_queued"` | `合并队列 #N` / `合并排队中` | `info` | `false` |
| `state === "pre_queued"` | `待入队` | `neutral` | `false` |
| `state === "queued"` | `排队中` | `neutral` | `false` |
| `state === "running"` 且 `stale` | `执行中 · 已失联` | `warning` | `true` |
| `state === "running"` | `执行中` | `info` | `false` |
| `state === "needs_you"` | `需要处理` | `warning` | `true` |
| `state === "awaiting_merge"` | `待合并` | `warning` | `true` |
| `state === "done"` | `已完成` | `success` | `false` |
| `state === "failed"` | `失败` | `danger` | `true` |
| `state === "cancelled"` | `已取消` | `neutral` | `false` |
| 其它未知状态 | `进行中 · 已失联` / `进行中` | `stale ? "warning" : "info"` | `card.stale` |

`cardStatusLabel(card)` 保留导出并委托给 `cardStatusMeta(card).label`，保持向后兼容。

#### 筛选与相对时间纯函数
- `isCardAttention(card: KanbanCard): boolean` → 等价于 `cardStatusMeta(card).needsAttention`。
- `filterCards(cards: KanbanCard[], query: string, onlyAttention: boolean): KanbanCard[]`：
  - `onlyAttention === true` 时仅保留 `isCardAttention(card)`。
  - `query` 去除首尾空白后转小写，匹配 `card.title`、`card.detail`、`card.id`、`card.source`、`card.base`、`cardStatusMeta(card).label` 任一包含即命中。
- `formatRelativeTime(iso: string | undefined, nowMs = Date.now()): string | null`：
  - 无法解析或缺失返回 `null`。
  - `< 60s` → `刚刚`；`< 60m` → `N 分钟前`；`< 24h` → `N 小时前`；`< 30d` → `N 天前`；更久返回 `YYYY-MM-DD`。
- `cardPrimaryTimestamp(card: KanbanCard): string | undefined`：
  - `done` 列优先 `terminalAt ?? enqueuedAt`；`merge_queued` 优先 `mergeQueuedAt ?? enqueuedAt`；其余用 `enqueuedAt`。

---

### 4.2 顶栏与系统横幅（`KanbanHeader` & `KanbanSystemBanners`）

#### 单层合并顶栏（`KanbanHeader`）
- 吸收原 `App.tsx:5533-5544` 的项目名与「关闭看板」按钮，消除双层顶栏。
- **桌面布局**：单行 `flex items-center justify-between gap-3 border-b border-line bg-surface px-4 py-2.5`：
  - 左区：2×2 看板 SVG 图标 + 项目名（`project.split("/").filter(Boolean).pop() ?? project`，`title={project}`）+ 计数徽章（无筛选显示 `{totalCount} 张卡`，有筛选显示 `{filteredCount} / {totalCount} 张卡`）+ 同步状态提示（仅 `syncNotice !== null` 时显示带脉冲圆点的「看板服务启动中…」/「正在同步…」）。
  - 右区：
    - 搜索框（`w-44 focus-within:w-56 transition-all`），`aria-label="筛选卡片"`，支持输入与清空按钮 `×`；看板就绪时按 `/` 聚焦搜索框（若当前焦点不在 `input`/`textarea`/`contentEditable`）。
    - 「需关注」切换按钮（`aria-pressed={onlyAttention}`），当 `attentionCount > 0` 时展示 `--trace-warning` 圆点 + 数量；激活态为 `border-line-strong bg-raised text-fg`。
    - 刷新按钮（`aria-label="刷新看板"`），点击触发 `onRefresh()`，避免重复占位。
    - 「使用说明」按钮（`onOpenGuide` 存在时显示）。
    - 「关闭看板」按钮（`onClose` 存在时显示）。
- **移动端布局**（`isMobile === true`）：自动折为两行——上行放项目名 + 计数 + 刷新/说明/关闭，下行放全宽搜索框 + 「需关注」按钮，所有按钮触控高度 `min-h-9`。
- **非就绪态**（`!isReadyBoard`）：隐藏搜索框与「需关注」按钮，仅保留项目名、同步/说明与关闭入口，避免出现无效控件。

#### 系统状态横幅区（`KanbanSystemBanners`）
按严重度顺序渲染在列区上方，无内容时返回 `null`：
1. `actionError !== null`：`role="alert"`，左侧 `border-l-2 border-l-trace-danger` + 关闭按钮。
2. `mergeBlock !== null`：沿用 `MergeBlockBanner` 的完整语义与按钮逻辑，视觉升级为带语义色点与清晰主次按钮层次（`uncertain` 用 `border-trace-warning/60`，`corrupt` 用 `border-trace-danger/60`）。
3. `meta.launchBlocked` 非空：`role="status"`，带 `--trace-warning` 色点，标题「当前暂停派发新任务」+ 原文说明。
4. `meta.drain` 为 `"other_plugin"` 或 `"draining"`：轻量中性提示条，说明「队列排空中（{phase}）」或「当前由其他插件占用，新任务暂缓派发」。
5. `meta.conflicts.length > 0`：可折叠 `<details>`，summary 显示「检测到 N 个 Skill 命名冲突」，展开列出每个冲突的 `name` 与 `paths`。

---

### 4.3 桌面端四列与精炼卡片（`ProjectKanban` & `KanbanCardItem`）

#### 列容器视觉层级
四列继续使用 `grid grid-cols-4 gap-3`（宽屏均衡布局，外层容器 `min-h-0 flex-1 overflow-y-auto p-4`），每列独立视觉标识：
- 列头：`flex items-center justify-between px-1 pb-2.5`
  - 左侧：8px 语义圆点（`queued`: `bg-fg-faint`、`doing`: `bg-trace-info`、`needDecision`: `bg-trace-warning`、`done`: `bg-trace-success`）+ 列名（`text-xs font-medium text-fg`）+ 计数胶囊（`rounded-full bg-raised px-1.5 py-0.5 text-[11px] tabular-nums text-fg-muted`，始终显示**列内真实总数**；若开启筛选且可见数 < 总数，显示 `visible/total`）。
- 列体容器：
  - 普通列：`rounded-lg border border-line bg-panel/70 p-2.5`。
  - 「待处理」列当 `columns.needDecision.length > 0` 时：边框升级为 `border-trace-warning/50 bg-panel`，形成柔和但一眼可辨的视觉锚点。
- 列内空态：
  - 看板真的无卡：`暂无任务`（居中柔和占位）。
  - 有卡但被筛选条件过滤为空：`无匹配卡片`（区分“真的没任务”与“被筛选隐藏”）。

#### 精炼卡片（`KanbanCardItem`）
每张卡片采用三段式紧凑结构，严格控制在轻卡片密度：
1. **顶部主区（点击选中打开详情抽屉）**：
   - 外层为非按钮容器 `li`，选中态带 `border-line-strong bg-raised/50 ring-1 ring-line-strong/60`，悬停态 `hover:border-line-strong hover:bg-raised/30 transition-colors`。
   - 标题行：主按钮（`type="button"`）包裹 2 行截断标题（`line-clamp-2 text-[13px] font-medium leading-snug text-fg`），点击打开该卡的详情抽屉（`onSelectCard(card.id)`）。
   - 右上角快捷操作（与主按钮为**兄弟节点**）：若 `card.threadId && onOpenThread`，渲染一个紧凑图标按钮（`aria-label="打开会话"`，`title="直接打开会话"`），鼠标悬停卡片时更明显，让想“一键直达会话”的老习惯依然一步到位。
2. **中段元信息行**：
   - 语义子状态徽章：色点（`bg-trace-*` 或 `bg-fg-faint`）+ `meta.label`（如 `待合并`、`执行中`、`失败`、`已取消`、`待入队`），`rounded-full bg-raised/80 px-2 py-0.5 text-[11px] text-fg-muted`。
   - 若 `card.kind === "merge"` 且有 `source`：显示紧凑分支标签（`font-mono text-[11px] text-fg-subtle`，如 `source → base`）。
   - 相对时间（右侧对齐，`text-[11px] text-fg-faint tabular-nums`）。
   - 若存在 `card.detail`（典型是 `failed` 或 `needs_you` 原因）：展示单行截断摘要（`truncate text-[11px] text-fg-subtle mt-1`），让用户在列里就能扫到失败线索，点开抽屉看全文。
3. **底部动作区（仅合并相关状态渲染）**：
   - `awaiting_merge`：右对齐主操作按钮（`合并` / `加入合并队列` / `提交中…`），使用强调边框 `border-line-strong bg-raised hover:bg-panel font-medium`。
   - `merge_queued`：左「合并队列 #N」状态，右「取消排队」按钮。
   - `merging`：状态徽章已展示「合并中」（带脉冲 `bg-trace-info` 圆点），不渲染取消按钮。

---

### 4.4 右侧详情抽屉（`KanbanCardDrawer`）

当用户点击桌面端卡片或移动端卡片主体时，打开卡片详情抽屉，实时绑定当前 `cards` 中的最新快照（轮询刷新时抽屉内状态自动更新；若卡片从板面消失则自动关闭抽屉）。

#### 容器形态
- **桌面端**：覆盖在看板主区域右侧的滑出抽屉（`absolute inset-y-0 right-0 z-20 w-[380px] max-w-[90%] border-l border-line-strong bg-panel shadow-xl`），带浅半透明背景遮罩（点击遮罩或按 `Esc` 关闭），不挤压四列宽度导致排版抖动。
- **移动端**：全屏/92% 宽度滑出抽屉，顶部带返回/关闭按钮（`min-h-10` 触控区）。
- **无障碍**：`role="dialog"`、`aria-modal="true"`、`aria-labelledby` 指向标题；支持 `Esc` 关闭。

#### 抽屉内容分区（有值才渲染，避免空占位噪音）
1. **头部**：
   - 子状态徽章（色点 + 文案）+ 卡片类型标签（`实现任务` / `合并任务`）+ 右上关闭按钮 `×`。
   - 完整不截断的标题（`text-sm font-semibold text-fg break-words`）+ 卡片 ID（`font-mono text-[11px] text-fg-faint` + 一键复制按钮）。
2. **主操作条**（吸顶在正文上方）：
   - 若 `card.threadId && onOpenThread`：主按钮「打开执行会话」。
   - 若 `card.originThreadId && card.originThreadId !== card.threadId && onOpenThread`：次按钮「打开来源讨论」。
   - 若 `awaiting_merge` / `merge_queued`：同步提供「合并 / 加入合并队列」或「取消排队」按钮（复用同一份 `pendingCards` 与回调）。
3. **异常 / 状态说明区**（当 `card.detail` 非空或 `card.stale` 或 `sessionObservation === "unknown"` 时显示）：
   - `card.detail`：完整换行展示，使用 `rounded-md border` 区块（`failed` 用 `border-trace-danger/50`，其余用 `border-line`）。
   - `card.stale` 或 `sessionObservation` 观测诊断：准确呈现「当前宿主未加载（历史可能仍存在）」/「当前宿主未观测到」，并附 `observedAt` / `lastAliveAt` 时间。
4. **分支与关联**（当 `source` / `base` / `originCard` 非空时显示）：
   - 源分支 → 目标分支（`font-mono`）、关联实现卡 ID。
5. **时间线**（仅展示存在的时刻）：
   - 入队时间（`enqueuedAt`）、进入合并队列时间（`mergeQueuedAt`）、终态时间（`terminalAt`）、最近心跳（`lastAliveAt`），同时显示相对时间与本地绝对时间。
6. **关联文件与目录**（仅展示存在的路径）：
   - `specPath`、`planPath`、`workdir`：等宽字体展示，每行带一键「复制路径」按钮（点击反馈「已复制」1.5s）。

---

### 4.5 移动端同步打磨（`MobileKanbanView`）

保留 2026-11-30 已验证的移动端核心架构（固定顶部四格概览条 + 纵向单列可折叠分组 + 空分组单行 + 「已完成」默认折叠），并同步吸收本次升级：
1. **四格概览条**：为每格增加 6px 语义色点，保持仅「待处理」非空时高亮边框；开启筛选时，若列内有隐藏卡则在分组头明确提示 `visible / total`。
2. **卡片交互升级**：
   - 点击卡片主体（标题区）改为打开全宽 `KanbanCardDrawer` 查看完整详情（失败原因、路径、时间线、来源会话）。
   - 卡片右上保留「打开会话 ›」快捷按钮（当 `threadId && onOpenThread` 时渲染，与标题按钮为兄弟节点），保持一键进会话效率。
   - 卡片内新增语义色点状态徽章、`detail` 单行预览与相对时间。
3. **系统横幅与筛选空态**：`topNotices` 直接接收 `KanbanSystemBanners`（自动获得 `launch_blocked` / `drain` / `conflicts` 展示）；当有筛选条件且全板无匹配时显示「没有匹配的卡片」+「清除筛选」快捷按钮。

---

## 5. 测试与视觉验收策略

1. **纯函数单测（`desktop/src/lib/kanbanColumns.test.ts`）**：
   - 覆盖 `toCards` 扩展字段解析与非法/缺省回落、`parseBoardMeta`、`cardStatusMeta` 全状态矩阵、`filterCards` 搜索与需关注组合、`formatRelativeTime` 边界。
2. **组件单测（Vitest + Testing Library）**：
   - `KanbanHeader.test.tsx`：单层顶栏渲染、筛选计数、搜索清空、需关注切换、刷新与关闭回调、非就绪态隐藏筛选器。
   - `KanbanSystemBanners.test.tsx`：错误条、合并 `uncertain`（含 running 二选一）与 `corrupt`、`launch_blocked`、`drain`、`conflicts` 折叠展开。
   - `KanbanCardDrawer.test.tsx`：抽屉字段展示、Esc/遮罩关闭、执行会话与来源会话跳转、合并/取消操作、路径复制反馈。
   - `ProjectKanban.test.tsx` & `MobileKanbanView.test.tsx`：保持所有既有核心断言（四列空态、冷启动、防闪屏、合并安全门、done 折叠复位、手机端滚动与折行），补充新交互测试（点卡开抽屉、快捷进会话、搜索与需关注过滤）。
   - `App.test.tsx`：确认看板打开时不再出现双层顶栏，关闭看板按钮仍正常工作。
3. **静态与视觉验收**：
   - 运行 `cd desktop && npm test && npm run build`（含 `themeTokens.test.ts` 与 `themeContrast.test.ts` 静态门禁）。
   - 使用 `ui-screenshot` skill 在 headless Chrome 下对深色/浅色主题及桌面（1280×800）/手机（390×844）视口截图目视核对布局、折行、对比度与抽屉叠层。
