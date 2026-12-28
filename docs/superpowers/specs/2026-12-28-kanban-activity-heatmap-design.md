# 看板年度提交活跃度热力图设计

- **日期**：2026-12-28
- **状态**：待评审
- **范围**：桌面端项目级看板（`ProjectKanban`）+ 看板后端数据投影（`yi-agent-kanban-core`、`yi-agent-kanban-runner`）

---

## 1. 背景与目标

用户希望在项目看板画面中，能够像查看 GitHub Contribution Graph 一样，直观回顾过去一年每天提交到看板的卡片数量：提交多的日期颜色更深，提交少的日期颜色更浅，从全局视角感知过去一年的任务推进节奏。

本特性的核心目标：
1. **完整覆盖过去一年**：包含已被自动归档的历史卡片，不因看板界面只展示未归档卡片而缺失历史数据。
2. **不挤压主看板空间**：看板主视图保持现有的四列布局，通过顶栏入口按钮打开独立弹窗查看热力图。
3. **零加载延迟与低复杂度**：复用现有 `kanban/board` 数据通道，不新增 IPC/RPC 接口和额外轮询。
4. **双主题与多端一致**：同时适配桌面端深/浅色主题、中英文 i18n 以及窄屏/移动端横向滚动查看。

### 非目标（YAGNI）
- 不支持点击热力图格子后下钻查看/筛选当天的具体卡片列表（后续如有需要可独立扩展）。
- 不支持按自然年切换或自定义时间区间，固定展示「过去一年（截止至今天）」。
- 不支持按状态切换统计口径（如仅看 `Done`），固定按提交/入队时间统计。
- 不跨项目聚合，始终对应当前打开的项目看板。

---

## 2. 统计口径与后端设计

### 2.1 统计口径
- **计入范围**：当前项目 `board.json` 中所有 `kind == CardKind::Implementation` 的卡片，**包含**已归档卡片（`archived == true`）以及所有状态（`PreQueued`、`Queued`、`Running`、`NeedsYou`、`AwaitingMerge`、`MergeQueued`、`Done`、`Failed`、`Cancelled`）。
  - 排除 `CardKind::Merge`：合并卡多为实现卡合入阶段派生的辅助卡，排除后避免同一需求被重复计数。
  - 若历史归档卡曾被用户执行 `kanban purge` 物理删除，则不再存在于 `board.json` 中，自然不计入。
- **日期归属**：以 `card.enqueued_at` 对应的**本地时区（`chrono::Local`）**自然日 `YYYY-MM-DD` 归属。
- **统计窗口**：后端仅聚合 `[today - 371 days, today]` 范围内的卡片（较 365 天多保留 1 周冗余，确保前端按周对齐生成 53 周完整网格时不丢失首周前几天）。晚于 `today` 的异常未来时间戳忽略不计。

### 2.2 后端聚合函数（`yi-agent-kanban-core`）
在 `yi-agent-kanban-core` 中为 `Board` 新增纯函数：

```rust
pub fn submission_activity(
    &self,
    today: chrono::NaiveDate,
    window_days: u32,
) -> std::collections::BTreeMap<String, u32>
```

- 起点日期为 `start = today - chrono::Duration::days(i64::from(window_days))`（包含两端 `[start, today]`）。
- 遍历 `self.cards`（包含 `archived == true`）：
  - 若 `card.kind != CardKind::Implementation`，跳过。
  - 取 `day = card.enqueued_at.date_naive()`（`enqueued_at` 本身为 `DateTime<Local>`）。
  - 若 `day < start || day > today`，跳过。
  - 以 `day.format("%Y-%m-%d").to_string()` 为键累加计数。
- 返回稀疏 `BTreeMap<String, u32>`（仅包含计数 `> 0` 的日期，键按日期升序排列，序列化输出稳定）。

### 2.3 `list` 应答契约（`yi-agent-kanban-runner`）
在 `yi-agent-kanban-runner/src/service.rs` 构造 `list` JSON 应答时，于顶层新增 `activity` 字段：

```json
{
  "activity": {
    "days": {
      "2026-01-15": 2,
      "2026-12-28": 5
    }
  }
}
```

- `window_days` 固定传 `371`（53 × 7 天），`today` 取 `chrono::Local::now().date_naive()`。
- 稀疏对象最多含 372 个键，实际项目日常仅数十至百余条，JSON 体积通常不足 1–2 KB，对现有 5 秒轮询无显著负担。
- `yi-agent-app-server` 的 `kanban/board` 原样透传 `list` 载荷，无需改动转发层。

### 2.4 向后兼容与降级
- 当桌面端连接到尚未包含 `activity` 字段的旧版看板 daemon 时，前端不报错、不隐藏入口，自动回退为基于 `cards[]` 中 `kind === "implementation"` 且存在合法 `enqueuedAt` 的可见卡片按本地日期聚合。
- 当 `activity.days` 存在但结构异常（非对象、含非法日期键或非正整数值）时，前端安全过滤无效条目，绝不抛出渲染异常。

---

## 3. 前端设计与交互规范

### 3.1 入口位置（`KanbanHeader`）
- 在 `KanbanHeader` 右侧操作区（刷新 / 设置 / 使用说明按钮旁）新增「活跃度」按钮。
- 图标采用内联轻量 SVG（3×3 或 4×3 微型热力格），风格与 `BoardIcon` / `RefreshIcon` 一致。
- **可见条件**：仅当 `isReadyBoard === true` 且传入 `onOpenActivity` 回调时渲染；非就绪态（加载中、冷启动、停用、未添加、故障）不显示，避免用户打开空白弹窗。
- 弹窗开关状态由 `ProjectKanban` 持有（`activityOpen: boolean`）；当 `project` 切换或 `enabled` 变为 `false` 时自动重置为 `false`。

### 3.2 弹窗结构（`KanbanActivityModal`）
沿用 `KanbanGuideModal` 的居中遮罩弹窗规范：
- **关闭方式**：点击遮罩背景、按 `Esc` 键、点击右上角关闭按钮。
- **尺寸**：桌面端 `max-w-[820px] w-full`，内边距适中，完整一屏容纳 53 周网格无需横向滚动；移动端/窄屏弹窗内边距收紧，网格容器启用 `overflow-x-auto` 横向滚动，并在弹窗打开时自动将滚动条定位到最右侧（最近月份）。

弹窗内容自上而下分为 4 个区域：
1. **标题栏**：展示项目名 +「年度提交活跃度（过去一年）」+ 关闭按钮。
2. **汇总指标条（3 项）**：
   - **过去一年提交**：过去一年窗口内的总提交卡片数（单位：张）。
   - **活跃天数**：提交数 `> 0` 的自然日天数（单位：天）。
   - **最长连续活跃**：过去一年窗口内连续每日至少提交 1 张卡片的最大天数（单位：天）。
   - 汇总指标的计算范围统一为「过去 365 天（含今天，即 `[today - 364, today]`）」，避免因首周对齐多出 1–6 天导致总计数随星期几波动。
3. **53 周 × 7 天绿色活动网格**：
   - **网格构造**：
     - 终点为 `today`（本地日期）。
     - 最后一列（第 52 列，0-based）包含 `today` 所在的周（周日为第 0 行，周六为第 6 行）；`today` 之后的未来单元格留空不渲染（不响应悬浮，不占可聚焦节点）。
     - 往前推 52 个完整周，共 53 列 × 7 行。
   - **星期标注**：左侧纵向仅展示第 1、3、5 行（周一、周三、周五；中文 `一 / 三 / 五`，英文 `Mon / Wed / Fri`），与 GitHub 保持一致。
   - **月份标注**：顶部横向在每个自然月第一次出现「该月 1 日」或网格首列对应的列上方显示月份缩写（中文 `1月`…`12月`，英文 `Jan`…`Dec`）。若第 0 列与下一个月份标签之间间距小于 3 列，隐藏第 0 列标签以防文字重叠。
   - **单格样式**：`11px × 11px`，行列间距 `3px`，圆角 `2px`；悬浮或键盘聚焦时带 `1px` 细描边高亮，便于视线追踪。
4. **底部说明与色阶图例**：
   - 左侧：轻量口径说明（「按每日提交的实现卡片统计，含已归档记录」；若触发旧版 daemon 降级，可维持同样简洁说明不误导）。
   - 右侧：图例 `少 [L0] [L1] [L2] [L3] [L4] 多`。

### 3.3 悬浮提示（Tooltip）
- 鼠标悬浮（`onMouseEnter`）或键盘聚焦（`onFocus`）任意有效日期格子时显示，移出/失焦时隐藏。
- 文案格式（走 i18n）：
  - `count > 0`：`2026-12-28 · 提交 3 张卡片` / `2026-12-28 · 3 cards submitted`
  - `count === 0`：`2026-12-28 · 无提交` / `2026-12-28 · No submissions`
- 定位策略：显示在目标格子正上方；位于最左几列或最右几列时自动改为左对齐或右对齐，防止被弹窗容器裁切。

### 3.4 色阶分档算法与双主题配色
#### 色阶分档（Level 0 ~ Level 4）
给定当前渲染的 53 周网格内所有有效日期的单日最大提交数 `maxCount`：
- `count === 0` → `Level 0`
- `count > 0 && maxCount <= 4` → `Math.min(count, 4)`（即 1→L1, 2→L2, 3→L3, ≥4→L4），避免低频项目仅提交 1 张卡片就显示最深绿色。
- `count > 0 && maxCount > 4` → `Math.min(4, Math.max(1, Math.ceil((count / maxCount) * 4)))`。

#### 双主题 CSS 变量（`desktop/src/index.css`）
新增 5 组语义化颜色变量，随深/浅色主题自动切换：

| Level | 深色主题（Dark） | 浅色主题（Light） |
|---|---|---|
| `--heatmap-0` | `#161b22` | `#ebedf0` |
| `--heatmap-1` | `#0e4429` | `#9be9a8` |
| `--heatmap-2` | `#006d32` | `#40c463` |
| `--heatmap-3` | `#26a641` | `#30a14e` |
| `--heatmap-4` | `#39d353` | `#216e39` |

同时提供极淡单元格内描边变量（如 `--heatmap-cell-border`），确保 `Level 0` 空格子在深色与浅色背景上都清晰可辨而不刺眼。

---

## 4. 模块边界与文件改动清单

| 层级 | 文件 | 职责 |
|---|---|---|
| 后端核心 | `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs` | 新增 `Board::submission_activity(today, window_days)` 纯函数与单元测试 |
| 后端服务 | `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` | `list` 应答注入 `activity: { days }` 与集成测试 |
| 前端纯逻辑 | `desktop/src/lib/kanbanActivity.ts` | 解析 `activity.days`（含旧 daemon 降级）、构建 53×7 网格与月份标签、计算色阶与 3 项汇总指标 |
| 前端测试 | `desktop/src/lib/kanbanActivity.test.ts` | 网格对齐、跨年/闰年、色阶分档、连续天数、旧 daemon 降级等单元测试 |
| 前端弹窗 | `desktop/src/components/KanbanActivityModal.tsx` | 热力图弹窗 UI、Tooltip、键盘/遮罩关闭、移动端默认右滚 |
| 前端弹窗测试 | `desktop/src/components/KanbanActivityModal.test.tsx` | 渲染、汇总指标、悬浮/聚焦 Tooltip、关闭交互、空态测试 |
| 顶栏与看板 | `desktop/src/components/KanbanHeader.tsx`、`ProjectKanban.tsx` | 接入「活跃度」按钮、弹窗挂载与切项目自动关闭，并更新对应测试 |
| 样式与国际化 | `desktop/src/index.css`、`desktop/src/lib/i18n/messages/{zh,en}/kanban.ts` | 新增 `--heatmap-*` 双主题变量与中英文文案 |

---

## 5. 测试与验收标准

1. **后端单元测试（`yi-agent-kanban-core`）**：
   - 仅统计 `CardKind::Implementation`，排除 `CardKind::Merge`。
   - 同时统计未归档与已归档（`archived == true`）卡片，以及所有状态卡片。
   - 同一天多张卡片正确累加。
   - 超出窗口起点（`< today - window_days`）与晚于 `today` 的卡片被忽略。
   - 空看板返回空映射。
2. **后端服务测试（`yi-agent-kanban-runner`）**：
   - 卡片完成并归档后，`list` 应答中 `cards[]` 不再包含该卡，但 `activity.days` 仍保留其提交计数。
3. **前端纯逻辑测试（`kanbanActivity.test.ts`）**：
   - `parseKanbanActivity` 正确解析合法 `activity.days`，过滤非法条目，在旧版 payload 缺字段时回退到可见 `cards[]`。
   - `buildActivityGrid` 在一周不同星期几（周日/周三/周六）及闰年场景下，最后一列正确截止到 `today`，未来日期标记为不可见。
   - 月份标签在首列过近时自动防重叠。
   - 色阶算法在 `maxCount === 0`、`maxCount <= 4`、`maxCount > 4` 下均返回预期 Level 0–4。
   - 汇总指标（过去 365 天总提交数、活跃天数、最长连续活跃天数）计算准确。
4. **前端组件测试**：
   - `KanbanHeader` 在就绪态渲染活跃度入口按钮，非就绪态隐藏。
   - `KanbanActivityModal` 正确展示汇总指标、网格格子、图例；悬浮/聚焦格子显示正确 Tooltip；按 `Esc`、点遮罩、点关闭按钮均可关闭。
   - `ProjectKanban` 切换项目时自动关闭已打开的活跃度弹窗。
5. **视觉与门禁验收**：
   - 通过 `ui-screenshot` 验证深色与浅色主题下热力图弹窗的排版、月份对齐、绿色阶对比度与 Tooltip 效果。
   - 实现分支内通过 `just ci-fast`，合并前后通过 `just ci`。
