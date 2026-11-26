# Desktop 侧边栏后台进程 UI/UX 重新设计

日期：2026-11-26
分支：`feat/desktop-process-uiux`
状态：设计已确认，待用户审阅 spec 后进入实施计划。

## 1. 目标与范围

对 desktop 右侧详情栏中的「后台进程」体验进行纯前端 UI/UX 全面升级，使其与刚刚重新设计的「子 agent」界面共享同一套视觉语言、语义色系统与交互节奏：

1. **统一状态模型与语义色**：引入 `processPresentation()` 与共享状态图标 `ProcessStatusIcon`（形状 + 颜色双编码、墙钟同步旋转相位），全部迁移到深浅主题双适配的语义 token（`--trace-success` / `--trace-warning` / `--trace-danger` / `--trace-info`），消除硬编码色阶。
2. **入口与 Tab 栏运行态感知**：在「后台进程」Tab 与底部状态栏右侧详情栏入口同步呈现活跃进程状态与计数，面板收起或停在其它 Tab 时也能感知后台服务仍在运行。
3. **无边框线性列表与筛选条（`ProcessRail`）**：以顶部 `全部 N / 运行中 M` 筛选条 + 活跃在前/已结束在后的无边框线性行替代原圆角卡片与底部折叠按钮，补齐可读耗时格式化、异常退出/启动失败原因、防休眠轻量角标与柔和居中空态。
4. **面包屑 + 分段日志阅读器 + 内联终止确认（`ProcessDetail`）**：对齐 `SubagentTrace` 的 `‹ 全部` 面包屑与 `ⓘ` 完整信息展开面板；将 `stdout` / `stderr` 改为分段 Tab 切换（`stderr` 有内容时亮红点与行数）、增加复制与右下角「回到最新 ↓」浮钮；用适配 260px 窄栏的内联二次确认替代原先会撑破侧栏的 `w-80` 遮罩弹窗。

### 保留与非目标

- **保留**：现有 Rust 协议与 `ProcessInfo` / `ProcessReadResult` 字段定义；`useProcessState` 的 500ms 详情轮询与会话归属逻辑；右侧栏三个 Tab 结构与拖拽调宽（260–720px）；切走进程 Tab 自动收起详情的既有约束。
- **非目标**：不新增 JSON-RPC 方法（不新增清空缓冲、重启进程或从 UI 手动启动进程）；不改动 Rust 侧任何代码；不新增手机端右侧栏入口；不伪造协议中不存在的逐行时间戳或合并时间线。

## 2. 状态模型与纯函数原语（`desktop/src/lib/processes.ts`）

### 2.1 `processPresentation(status: ProcessStatus, exitCode?: number | null)`

单一事实来源，所有组件统一从此读取状态标签、活跃判定、语义 tone 与颜色类：

```ts
export type ProcessTone = "neutral" | "info" | "success" | "warning" | "danger";

export interface ProcessPresentation {
  label: string;
  active: boolean;
  tone: ProcessTone;
  colorClass: string;
}
```

映射规则：

| 条件 | `label` | `active` | `tone` | `colorClass` |
|---|---|---|---|---|
| `status.state === "starting"` | `启动中` | `true` | `warning` | `text-trace-warning` |
| `status.state === "running"` | `运行中` | `true` | `info` | `text-trace-info` |
| `status.state === "ready"` | `就绪` | `true` | `success` | `text-trace-success` |
| `status.state === "exited"` 且退出码非零（`code !== null && code !== 0`） | `异常退出` | `false` | `danger` | `text-trace-danger` |
| `status.state === "exited"`（退出码为 `0` 或 `null`） | `已退出` | `false` | `neutral` | `text-fg-subtle` |
| `status.state === "killed"` | `已终止` | `false` | `neutral` | `text-fg-subtle` |
| `status.state === "failed_to_start"` | `启动失败` | `false` | `danger` | `text-trace-danger` |
| 其余未知状态 | 原样回显 `status.state` | `false` | `neutral` | `text-fg-subtle` |

退出码解析顺序：优先取 `exitCode` 参数，缺省时回落 `status.code ?? null`。原有 `isActive(status)`、`statusLabel(status)`、`statusColor(status)` 均委托给 `processPresentation()`，保持导出兼容。

### 2.2 辅助纯函数

- **`activeProcessCount(processes: ProcessInfo[]): number`**：统计 `isActive(p.status)` 为真的条目数。供状态栏入口、Tab 栏、列表筛选条共用同一判据，防止计数分叉。
- **`formatElapsed(sec: number): string`**：
  - 负数或非有限数按 `0` 处理；
  - `< 60`：`${sec.toFixed(1)}s`（例如 `0.0s`、`1.5s`、`42.3s`）；
  - `60 <= sec < 3600`：`${m}m ${String(s).padStart(2, "0")}s`（例如 `3m 05s`、`12m 04s`）；
  - `>= 3600`：`${h}h ${String(m).padStart(2, "0")}m`（例如 `1h 05m`）。
- **`countLines(text: string): number`**：统计非空输出的行数（去除末尾单个换行后按 `\n` 分割，空字符串返回 `0`），供 `stderr` 标签计数徽标使用。
- **`requestsIdleSleepPrevention(info)`**：沿用既有函数（`info.prevent_idle_sleep ?? false`），确保兼容旧版 sidecar。

## 3. 共享状态图标（`desktop/src/components/ProcessStatusIcon.tsx`）

形状 + 颜色双编码，尺寸规格 `size?: "sm" | "md"`（12px / 14px），全部 `aria-hidden="true"`（语义由相邻文案或 `aria-label` 承载），通过 `data-process-status-icon` 与 `data-variant` 暴露测试挂点：

- `starting` / `running`：`data-variant="ring"`，复用 `useSpinPhase` 墙钟同步旋转圆环（jsdom / 无 WAAPI 时回落 `motion-safe:animate-spin`），`starting` 亮边 `border-t-trace-warning`，`running` 亮边 `border-t-fg`。
- `ready`：`data-variant="ready"`，实心绿色圆点（`bg-trace-success`）配合柔和外环，直观区分「服务就绪存活」与「正在执行」。
- `exited`（正常退出）：`data-variant="check"`，中性对勾 SVG（`text-fg-subtle`）。
- `exited`（非零退出码）/ `failed_to_start`：`data-variant="cross"`，红色叉号 SVG（`text-trace-danger`）。
- `killed` / 未知：`data-variant="dash"`，中性横杠 SVG（`text-fg-faint`）。

## 4. Tab 栏与状态栏入口感知（`ThreadDetailPanel.tsx` + `App.tsx`）

### 4.1 「后台进程」Tab（`ThreadDetailPanel.tsx`）

与「子 agent」Tab 严格对称（同样 `flex items-center gap-[3px]`、不换行、内嵌焦点环）：

- `processes.length === 0`：`后台进程`
- `activeProcessCount > 0`：`后台进程` + `ProcessStatusIcon`（若存在 `starting` 或 `running` 则显示旋转环，否则全部 `ready` 时显示绿点，`size="sm"`）+ `<span className="tabular-nums">{active}/{total}</span>`
- `activeProcessCount === 0 && processes.length > 0`：`后台进程 {total}`（`tabular-nums`）

### 4.2 底部状态栏右侧栏入口（`App.tsx`）

状态栏的「会话详情面板」按钮同时感知子 agent 与后台进程：

- 当子 agent 有活跃（`panelActiveChildren > 0`）：保持现有子 agent 旋转环 + `${panelActiveChildren}/${panelRailRows.length}`；若同时有活跃后台进程（`panelActiveProcesses > 0`），在其后追加分隔与进程图标 + 活跃进程数（例如 `ProcessStatusIcon` + `${panelActiveProcesses}`）。
- 当子 agent 无活跃、但后台进程有活跃（`panelActiveProcesses > 0`）：显示 `ProcessStatusIcon` + `${panelActiveProcesses}/${proc.processes.length}`，按钮前景色提升到 `text-fg-muted`。
- 当两者均无活跃、但存在历史条目：沿用原有行为（有子 agent 时显示子 agent 总数；无子 agent 但有后台进程时显示后台进程总数）。
- 按钮 `title` 与收起/展开逻辑保持不变。

## 5. 列表视图（`desktop/src/components/ProcessRail.tsx`）

```text
┌─────────────────────────────────────────┐
│ 全部 4   运行中 2                        │
├─────────────────────────────────────────┤
│ ● dev-server               防休眠 12m 04s│
│   npm run dev -- --port 3000          › │
│                                         │
│ ◌ test-watcher                    42.3s │
│   cargo watch -x test                 › │
│                                         │
│ ✓ build-assets                     8.4s │
│   已退出 · 退出码 0                    › │
│                                         │
│ ✕ db-migrate                       0.2s │
│   启动失败 · permission denied         › │
└─────────────────────────────────────────┘
```

### 5.1 顶部筛选条

- 仅在 `processes.length > 0` 时渲染。
- 左侧：`全部 ${processes.length}` 与 `运行中 ${active.length}` 两个按钮（`aria-pressed`，样式对齐 `SubagentRail`）。
- 当 `active.length === 0` 时不渲染「运行中」按钮；通过派生状态 `effectiveFilter = active.length > 0 ? filter : "all"` 自动退回「全部」，避免出现空列表。
- 排序：「全部」视图下展示 `[...active, ...finished]`（活跃在前、已结束在后，各自保留后端顺序）；「运行中」视图仅展示 `active`。

### 5.2 无边框线性行

- 替换原有 `rounded border bg-panel` 卡片与 `[状态]` 方括号。
- 行按钮样式对齐 `SubagentRail`：`group flex w-full min-w-0 items-start gap-2 border-l-2 py-1.5 pl-3 pr-2 text-left transition-colors hover:bg-panel focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle`，选中态 `border-fg bg-raised`，未选中 `border-transparent`。
- `aria-label` 始终包含完整名称、状态中文与 pid（如有），例如 `查看进程 dev-server（就绪，pid 4242）`。
- **主行**：
  - `ProcessStatusIcon`（`size="sm"`，`mt-0.5`）
  - 进程名（`processDisplayName(p)`，`truncate text-sm`；正常退出与已终止态使用 `text-fg-muted`，活跃与异常态使用 `text-fg`）
  - 右侧区域（`shrink-0 flex items-center gap-1.5`）：
    - 若活跃且 `requestsIdleSleepPrevention(p)` 为 true：显示克制的防休眠标记（`rounded bg-raised px-1 text-[10px] text-fg-subtle` 文案「防休眠」）
    - 耗时：`font-mono text-[11px] tabular-nums text-fg-subtle` 显示 `formatElapsed(p.elapsed_sec)`
    - 悬停/聚焦引导箭头 `›`（`opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100`）
- **副行**（`mt-0.5 block truncate text-xs`）：
  - `starting`：`启动中 · ${p.command}`（命令部分等宽，`text-fg-subtle`）
  - `running` / `ready`：`${p.command}`（等宽 `font-mono text-fg-subtle`）
  - `exited`（正常）：`已退出` +（`exit_code !== null` 时 `· 退出码 ${exit_code}`）（`text-fg-subtle`）
  - `exited`（非零）：`异常退出 · 退出码 ${exit_code}`（`text-trace-danger`）
  - `failed_to_start`：`启动失败` +（`status.reason` 非空时 `· ${status.reason}`）（`text-trace-danger`）
  - `killed`：`已终止`（`text-fg-subtle`）
  - 未知状态：`statusLabel(p.status)`（`text-fg-subtle`）

### 5.3 居中空态

对齐 `SubagentRail` 的 `EmptyState`：居中柔和排版，18px 线性终端 SVG 图标（`text-fg-faint`）+ `暂无后台进程`（`text-sm text-fg-subtle`）+ `启动长期运行的服务或后台命令后，状态与实时日志会显示在这里`（`text-xs text-fg-faint`）。

## 6. 详情视图（`desktop/src/components/ProcessDetail.tsx`）

```text
┌─────────────────────────────────────────┐
│ ‹ 全部                              ⓘ   │
│ ● dev-server                            │
│   就绪 · pid 4242 · 12m 04s             │
├─────────────────────────────────────────┤
│ [stdout]  stderr · 3              复制   │
├─────────────────────────────────────────┤
│ 较早输出已滚出缓冲区                     │
│ > vite v6.0.0 ready in 312 ms           │
│ > Local: http://localhost:3000/         │
│                           [ 回到最新 ↓ ] │
├─────────────────────────────────────────┤
│                             [ 终止进程 ] │
└─────────────────────────────────────────┘
```

### 6.1 单行面包屑与精简头部

- **单行面包屑栏**（`flex items-center justify-between gap-2 border-b border-line px-3 py-1.5`）：
  - 左侧返回按钮：`‹ 全部`（`onClick={onClose}`，`aria-label="返回进程列表"`）。
  - 右侧信息开关：`ⓘ` 按钮（`aria-expanded={infoOpen}`，`aria-label="查看完整进程信息"`），点击切换下方「进程详情信息」折叠区；切换 `info.process_id` 时重置为收起。
- **头部摘要**（`px-3 py-2 border-b border-line`）：
  - 标题行：`ProcessStatusIcon`（`size="md"`）+ `<h2 ref={headingRef} tabIndex={-1} className="line-clamp-2 min-w-0 break-words text-sm font-medium text-fg focus:outline-none">`（进入或切换进程时通过 `useLayoutEffect` 聚焦标题）。
  - 元信息行（`mt-1 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-xs text-fg-subtle`）：
    - 语义状态词（使用 `presentation.colorClass`）
    - 若 `info.pid !== null`：`· pid ${info.pid}`（`tabular-nums`）
    - `· ${formatElapsed(info.elapsed_sec)}`（`tabular-nums`）
    - 若终态且 `info.exit_code !== null`：`· 退出码 ${info.exit_code}`
    - 若活跃且 `requestsIdleSleepPrevention(info)` 为 true：`· 防休眠`
- **启动失败横幅**：当 `info.status.state === "failed_to_start"` 且 `info.status.reason` 非空时，在头部下方直接展示错误原因（`border-b border-line bg-diff-del-bg px-3 py-1.5 text-xs text-trace-danger break-words`）。
- **可折叠「进程详情信息」面板**（`infoOpen === true` 时显示在头部与日志区之间，采用紧凑 `<dl>` 布局）：
  - 命令：`info.command`（`font-mono break-all`）
  - 工作目录：`info.cwd`（`font-mono break-all`）
  - 进程 ID：`info.process_id`（`font-mono break-all`）
  - 退出策略：`info.on_exit === "kill" ? "会话结束时自动终止" : "会话结束后保留运行"`
  - 防休眠：`requestsIdleSleepPrevention(info) ? "已开启" : "未开启"`

### 6.2 `stdout` / `stderr` 分段 Tab 与日志阅读区

- **工具栏**（`flex items-center justify-between gap-2 border-b border-line px-3 py-1.5`）：
  - 左侧 `role="tablist"`：
    - `stdout` Tab（`role="tab"`，`aria-selected={stream === "stdout"}`）
    - `stderr` Tab（`role="tab"`，`aria-selected={stream === "stderr"}`）：当 `stderrLines > 0` 时，标签内显示 6px 语义红点（`bg-trace-danger`）与 `tabular-nums` 行数（例如 `stderr · 3`）。
  - 右侧「复制」按钮：
    - 复制当前选中流（`stdout` 或 `stderr`）的完整文本到剪贴板（`navigator.clipboard?.writeText`），成功后显示「已复制」2 秒后复位；当前流无内容时 `disabled`。
- **截断提示条**：当 `output?.truncated` 为真时，在日志区顶部展示柔和警告条（`text-xs text-trace-warning bg-panel border-b border-line px-3 py-1`），文案「较早输出已滚出缓冲区」。
- **日志内容区**（`relative flex min-h-0 flex-1 flex-col`）：
  - 唯一纵向滚动容器（`data-testid={stream === "stdout" ? "process-stdout" : "process-stderr"}`）：
    - `output === null`：居中显示 `正在读取输出…`（`text-xs text-fg-subtle`）。
    - 当前流文本为空字符串：居中显示 `暂无 stdout 输出` 或 `暂无 stderr 输出`（`text-xs text-fg-subtle`）。
    - 有内容：`<pre className="whitespace-pre-wrap break-words px-3 py-2 font-mono text-xs leading-relaxed text-fg-muted">`。
  - **自动追尾与「回到最新 ↓」浮钮**：
    - `followingRef` 默认为 `true`，每次当前流文本更新且处于追尾状态时，将容器 `scrollTop = scrollHeight`；
    - 用户滚动时检测 `scrollHeight - scrollTop - clientHeight < 8`：离开底部时设置 `following = false`，回到距底 8px 内时恢复 `following = true`；
    - 当 `!following` 且当前流有内容时，在日志区右下角浮现「回到最新 ↓」按钮（`aria-label="回到最新输出"`），点击立即滚至底部并恢复追尾；
    - 切换 `stdout` / `stderr` 或切换 `info.process_id` 时重置 `following = true` 并滚到底部。

### 6.3 底部操作栏与内联二次确认终止

仅在活跃态（`!terminal`）渲染底部栏（`border-t border-line px-3 py-2`），终态不渲染：

- **常态**：右对齐「终止进程」按钮，使用语义色（`rounded border border-trace-danger/40 px-2.5 py-1 text-xs text-trace-danger hover:bg-diff-del-bg`）。
- **确认态**（点击「终止进程」后原地切换，不使用遮罩弹窗，确保 260px 窄栏不溢出）：
  - `role="region" aria-label="确认终止进程"`，单列紧凑布局：
    - 提示文案：`确定终止 ${processDisplayName(info)}？`（`truncate text-xs text-fg`）
    - 操作按钮行：右对齐「取消」（支持 `Escape` 键取消，终止请求在途时禁用）+ 「确认终止」（`bg-trace-danger text-white` 或高对比危险主按钮，点击后通过同步 `submittedRef` 与 `killing` state 防止重复提交，在途显示「终止中…」）。
    - 若 `onKill()` 抛出异常：复位 `submittedRef` 与 `killing`，在内联确认区展示简短错误文案（`终止失败，请重试`），不锁死界面。
- 当进程从活跃转为终态或切换 `info.process_id` 时，自动清理确认态与错误提示。

## 7. 验证策略

1. **单元测试（Vitest）**：
   - `desktop/src/lib/processes.test.ts`：覆盖 `processPresentation` 全部状态（含正常/异常退出码、未知状态）、`activeProcessCount`、`formatElapsed`（秒/分/小时边界）、`countLines`。
   - `desktop/src/components/ProcessStatusIcon.test.tsx`：覆盖各状态图标变体（`ring` / `ready` / `check` / `cross` / `dash`）与 `aria-hidden`。
   - `desktop/src/components/ProcessRail.test.tsx`：覆盖线性行渲染、顶部筛选条（全部/运行中及活跃归零自动回退）、活跃在前排序、防休眠角标、异常退出/启动失败副行、空态、选中态与点击回调。
   - `desktop/src/components/ProcessDetail.test.tsx`：覆盖 `‹ 全部` 返回、`ⓘ` 详情信息展开与重置、启动失败原因横幅、`stdout`/`stderr` Tab 切换与 `stderr` 计数徽标、复制按钮、上滚暂停追尾 + 点击「回到最新 ↓」恢复、内联终止确认（含 Escape、防双击、终态隐藏、失败复位）。
   - `desktop/src/components/ThreadDetailPanel.test.tsx` 与 `desktop/src/App.test.tsx`：覆盖「后台进程」Tab 运行态计数与状态栏入口活跃进程感知。
2. **真实浏览器截图验收（`ui-screenshot`）**：
   - 新增后台进程调试夹具，在 headless Chrome 下分别截取深色/浅色主题、260px 最窄宽与 360px 默认宽下的列表视图、详情视图（含 `stderr` 徽标、`ⓘ` 展开、内联终止确认与「回到最新 ↓」浮钮），核验对比度、窄栏折行与布局几何。
3. **CI 门禁**：
   - 在 `desktop/` 跑全量 `npm test` 与 `npm run build`（含 TypeScript 类型检查）；按项目规范合回 `main` 前完成验证。
