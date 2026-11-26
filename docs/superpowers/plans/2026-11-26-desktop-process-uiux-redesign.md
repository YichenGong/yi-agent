# Desktop 侧边栏后台进程 UI/UX 重新设计 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 desktop 右侧详情栏的「后台进程」列表、详情日志阅读器、Tab 栏与状态栏入口全面升级，对齐「子 agent」的设计语言与深浅主题语义色系统。

**Architecture:** 纯前端演进，不改动 Rust 协议与 `useProcessState` 轮询逻辑。先在 `desktop/src/lib/processes.ts` 建立单一事实来源 `processPresentation()` 与纯函数原语，再新建共享图标 `ProcessStatusIcon.tsx`，随后依次重构 `ProcessRail.tsx`（无边框线性列表 + 筛选条）、`ProcessDetail.tsx`（`‹ 全部` 面包屑 + `ⓘ` 元数据 + `stdout/stderr` 分段 Tab + 浮钮追尾 + 内联终止确认），最后更新 `ThreadDetailPanel.tsx` 与 `App.tsx` 的入口感知，并用真实浏览器夹具截图验收。

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (semantic CSS tokens), Vitest + Testing Library, Headless Chrome CDP (`npm run shot`).

## Global Constraints

- **工作目录**：所有代码修改与提交都在独立 worktree `.worktrees/desktop-process-uiux`（分支 `feat/desktop-process-uiux`）内进行，严禁在 `main` 上修改。
- **不改 Rust 协议与后端**：仅改动 `desktop/` 与文档；不新增 JSON-RPC 方法；兼容旧版 sidecar（`prevent_idle_sleep` 一律经 `requestsIdleSleepPrevention()` 读取）。
- **语义色 token**：组件禁止硬编码 `text-emerald-400` / `text-amber-400` / `text-red-400` / `border-sky-600` / `border-red-800` / `text-red-300` 等字面色阶，必须使用 `index.css` 中的语义 token（`text-trace-success` / `text-trace-warning` / `text-trace-danger` / `text-trace-info` / `bg-diff-del-bg` / `text-fg*` / `bg-surface|panel|raised` / `border-line*`）。
- **颜色不是唯一信号**：所有状态图标均设 `aria-hidden="true"`，状态中文文案必须同时出现在视觉文本或 `aria-label` 中。
- **窄栏适配**：右侧详情栏最窄 260px、默认 360px；所有交互（包括终止二次确认、长命令、`cwd`、长日志行）在 260px 宽下不得横向溢出或撑破面板。
- **验证要求**：每个任务先写失败测试再实现，所有变更跑通 `cd desktop && npm test` 与 `npm run build`，并通过 `ui-screenshot` 真实浏览器截图检查深浅主题与窄/宽视口。

---

### Task 1: 状态表示与纯函数原语（`desktop/src/lib/processes.ts`）

**Files:**
- Modify: `desktop/src/lib/processes.ts`
- Test: `desktop/src/lib/processes.test.ts`

**Interfaces:**
- Consumes: `ProcessInfo`, `ProcessReadResult`, `ProcessStatus` from `desktop/src/lib/protocol.ts`
- Produces:
  - `export type ProcessTone = "neutral" | "info" | "success" | "warning" | "danger"`
  - `export interface ProcessPresentation { label: string; active: boolean; tone: ProcessTone; colorClass: string }`
  - `export function processPresentation(status: ProcessStatus, exitCode?: number | null): ProcessPresentation`
  - `export function isActive(status: ProcessStatus): boolean`
  - `export function statusLabel(status: ProcessStatus, exitCode?: number | null): string`
  - `export function statusColor(status: ProcessStatus, exitCode?: number | null): string`
  - `export function activeProcessCount(processes: readonly ProcessInfo[]): number`
  - `export function formatElapsed(sec: number): string`
  - `export function countLines(text: string): number`
  - `export function partitionProcesses(processes: ProcessInfo[]): { active: ProcessInfo[]; finished: ProcessInfo[] }`
  - `export function processDisplayName(p: ProcessInfo): string`
  - `export function requestsIdleSleepPrevention(info: ProcessInfo | ProcessReadResult): boolean`

- [ ] **Step 1: 编写失败测试**

更新 `desktop/src/lib/processes.test.ts`，保留原有向后兼容断言，补充 `processPresentation`（覆盖 `starting` / `running` / `ready` / `exited(0)` / `exited(1)` / `exited(null)` / `killed` / `failed_to_start` / 未知状态，验证语义色类）、`activeProcessCount`、`formatElapsed`（负数/0/秒/分/小时）、`countLines`（空串/单行/带尾换行/多行）的测试。

```ts
import { describe, it, expect } from "vitest";
import {
  activeProcessCount,
  countLines,
  formatElapsed,
  isActive,
  partitionProcesses,
  processDisplayName,
  processPresentation,
  requestsIdleSleepPrevention,
  statusColor,
  statusLabel,
} from "./processes";
import type { ProcessInfo, ProcessStatus } from "./protocol";
```

重点断言：
- `processPresentation({ state: "starting" })` → `{ label: "启动中", active: true, tone: "warning", colorClass: "text-trace-warning" }`
- `processPresentation({ state: "running" })` → `{ label: "运行中", active: true, tone: "info", colorClass: "text-trace-info" }`
- `processPresentation({ state: "ready" })` → `{ label: "就绪", active: true, tone: "success", colorClass: "text-trace-success" }`
- `processPresentation({ state: "exited" }, 0)` → `{ label: "已退出", active: false, tone: "neutral", colorClass: "text-fg-subtle" }`
- `processPresentation({ state: "exited", code: 1 })` → `{ label: "异常退出", active: false, tone: "danger", colorClass: "text-trace-danger" }`
- `processPresentation({ state: "exited" }, 137)` → `{ label: "异常退出", active: false, tone: "danger", colorClass: "text-trace-danger" }`
- `processPresentation({ state: "killed" })` → `{ label: "已终止", active: false, tone: "neutral", colorClass: "text-fg-subtle" }`
- `processPresentation({ state: "failed_to_start" })` → `{ label: "启动失败", active: false, tone: "danger", colorClass: "text-trace-danger" }`
- `formatElapsed(-3)` → `"0.0s"`，`formatElapsed(1.54)` → `"1.5s"`，`formatElapsed(65)` → `"1m 05s"`，`formatElapsed(3665)` → `"1h 01m"`
- `countLines("")` → `0`，`countLines("a\n")` → `1`，`countLines("a\nb")` → `2`，`countLines("a\nb\n")` → `2`
- `activeProcessCount([running, ready, exited, failed])` → `2`

- [ ] **Step 2: 运行单测确认失败**

Run: `cd .worktrees/desktop-process-uiux/desktop && npx vitest run src/lib/processes.test.ts`
Expected: FAIL（`processPresentation` / `activeProcessCount` / `countLines` 未导出，且旧色值与 `formatElapsed` 不匹配）。

- [ ] **Step 3: 实现 `desktop/src/lib/processes.ts`**

在 `desktop/src/lib/processes.ts` 中实现 `processPresentation`、`activeProcessCount`、`countLines`、升级 `formatElapsed`，并让 `isActive` / `statusLabel` / `statusColor` 全部委托给 `processPresentation`。

- [ ] **Step 4: 运行单测确认通过**

Run: `cd .worktrees/desktop-process-uiux/desktop && npx vitest run src/lib/processes.test.ts`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd .worktrees/desktop-process-uiux
git add desktop/src/lib/processes.ts desktop/src/lib/processes.test.ts
git commit -m "feat(desktop): unify process status presentation and formatting helpers"
```

---

### Task 2: 共享状态图标组件（`desktop/src/components/ProcessStatusIcon.tsx`）

**Files:**
- Create: `desktop/src/components/ProcessStatusIcon.tsx`
- Create: `desktop/src/components/ProcessStatusIcon.test.tsx`

**Interfaces:**
- Consumes: `processPresentation` from `../lib/processes`, `supportsWaapi` from `../lib/spinPhase`, `useSpinPhase` from `../lib/useSpinPhase`, `ProcessStatus` from `../lib/protocol`
- Produces:
  - `export function ProcessStatusIcon({ status, exitCode, size = "sm" }: { status: ProcessStatus; exitCode?: number | null; size?: "sm" | "md" })`
  - DOM attributes: `aria-hidden="true"`, `data-process-status-icon=""`, `data-state={status.state}`, `data-variant={"ring" | "ready" | "check" | "cross" | "dash"}`

- [ ] **Step 1: 编写失败测试**

创建 `desktop/src/components/ProcessStatusIcon.test.tsx`，验证：
- `starting` 与 `running` 渲染 `data-variant="ring"`，且 `starting` 带 `border-t-trace-warning`、`running` 带 `border-t-fg`；
- `ready` 渲染 `data-variant="ready"` 且含 `bg-trace-success`；
- `exited`（`exitCode={0}` 或 `null`）渲染 `data-variant="check"`；
- `exited`（`exitCode={1}`）与 `failed_to_start` 渲染 `data-variant="cross"`；
- `killed` 与未知状态渲染 `data-variant="dash"`；
- 所有变体均带 `aria-hidden="true"`；`size="md"` 渲染 14px 尺寸。

- [ ] **Step 2: 运行单测确认失败**

Run: `cd .worktrees/desktop-process-uiux/desktop && npx vitest run src/components/ProcessStatusIcon.test.tsx`
Expected: FAIL（模块不存在）。

- [ ] **Step 3: 实现 `desktop/src/components/ProcessStatusIcon.tsx`**

参照 `SubagentStatusIcon.tsx` 的结构：
- 无条件调用 `useSpinPhase(ringRef, spinning)`（`spinning = status.state === "starting" || status.state === "running"`）；
- `ready` 用外层 `inline-flex items-center justify-center` 12px/14px 盒 + 实心 `bg-trace-success` 圆点 + 柔和外环 `ring-2 ring-trace-success/25`；
- `exited`（`tone === "neutral"`）用 `text-fg-subtle` 对勾 SVG；
- `tone === "danger"` 用 `text-trace-danger` 叉号 SVG；
- 其余（`killed` / 未知）用 `text-fg-faint` 横杠 SVG。

- [ ] **Step 4: 运行单测确认通过**

Run: `cd .worktrees/desktop-process-uiux/desktop && npx vitest run src/components/ProcessStatusIcon.test.tsx`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd .worktrees/desktop-process-uiux
git add desktop/src/components/ProcessStatusIcon.tsx desktop/src/components/ProcessStatusIcon.test.tsx
git commit -m "feat(desktop): add ProcessStatusIcon with shape-and-tone encoding"
```

---

### Task 3: 进程列表视图升级（`desktop/src/components/ProcessRail.tsx`）

**Files:**
- Modify: `desktop/src/components/ProcessRail.tsx`
- Modify: `desktop/src/components/ProcessRail.test.tsx`

**Interfaces:**
- Consumes: `ProcessInfo` from `../lib/protocol`, `formatElapsed`, `partitionProcesses`, `processDisplayName`, `processPresentation`, `requestsIdleSleepPrevention` from `../lib/processes`, `ProcessStatusIcon` from `./ProcessStatusIcon`
- Produces:
  - `export function ProcessRail({ processes, selectedProcessId, onOpen, embedded = false }: { processes: ProcessInfo[]; onOpen: (processId: string) => void; selectedProcessId?: string | null; embedded?: boolean })`

- [ ] **Step 1: 更新 `desktop/src/components/ProcessRail.test.tsx` 编写失败测试**

覆盖 spec §5 全部行为：
- 空态：显示「暂无后台进程」与说明文案；
- 顶部筛选条：存在活跃与已结束进程时，渲染 `全部 N` 与 `运行中 M`，默认「全部」下活跃在前、已结束在后；点击「运行中」仅显示活跃进程；当活跃进程数归零时自动隐藏「运行中」按钮并展示全部进程（不卡在空列表）；
- 行渲染：无 `[运行中]` 方括号，渲染 `ProcessStatusIcon`、进程名（无 name 时回退 `process_id`）、格式化耗时、活跃行副行展示等宽命令（`starting` 带 `启动中 · `）、正常退出展示 `已退出 · 退出码 0`、异常退出展示 `异常退出 · 退出码 1`、启动失败展示 `启动失败 · permission denied`、已终止展示 `已终止`；
- 防休眠角标：活跃且 `prevent_idle_sleep: true` 时显示「防休眠」，已结束或 false/undefined 时不显示；
- 选中态 `aria-current="true"` 与点击回调 `onOpen(process_id)`；`aria-label` 包含名称、状态与 pid。

- [ ] **Step 2: 运行单测确认失败**

Run: `cd .worktrees/desktop-process-uiux/desktop && npx vitest run src/components/ProcessRail.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 重写 `desktop/src/components/ProcessRail.tsx`**

严格对齐 `SubagentRail.tsx` 的结构与类名：
- 顶部筛选条 `px-3 py-1.5 text-xs` + `全部 N` / `运行中 M`（派生 `effectiveFilter = active.length > 0 ? filter : "all"`）；
- 线性行 `border-l-2 py-1.5 pl-3 pr-2`，无外层卡片边框，hover `bg-panel`，选中 `border-fg bg-raised`，内嵌焦点环 `focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle`；
- 居中 `EmptyState`（18px 线性终端 SVG + 主副文案）；
- 保留 `embedded` 与独立 `aside` 两种形态。

- [ ] **Step 4: 运行单测确认通过**

Run: `cd .worktrees/desktop-process-uiux/desktop && npx vitest run src/components/ProcessRail.test.tsx`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd .worktrees/desktop-process-uiux
git add desktop/src/components/ProcessRail.tsx desktop/src/components/ProcessRail.test.tsx
git commit -m "feat(desktop): redesign ProcessRail as linear list with filter bar"
```

---

### Task 4: 进程详情视图升级（`desktop/src/components/ProcessDetail.tsx`）

**Files:**
- Modify: `desktop/src/components/ProcessDetail.tsx`
- Modify: `desktop/src/components/ProcessDetail.test.tsx`

**Interfaces:**
- Consumes: `ProcessInfo` from `../lib/protocol`, `countLines`, `formatElapsed`, `isActive`, `processDisplayName`, `processPresentation`, `requestsIdleSleepPrevention` from `../lib/processes`, `ProcessStatusIcon` from `./ProcessStatusIcon`
- Produces:
  - `export function ProcessDetail({ info, output, onClose, onKill }: { info: ProcessInfo; output: { stdout: string; stderr: string; truncated: boolean } | null; onClose: () => void; onKill: () => Promise<void> })`

- [ ] **Step 1: 更新 `desktop/src/components/ProcessDetail.test.tsx` 编写失败测试**

覆盖 spec §6 全部行为：
- 面包屑：`‹ 全部`（`aria-label="返回进程列表"`）点击回调 `onClose`；
- 头部摘要：渲染 `ProcessStatusIcon`、进程名、状态词、pid、耗时、终态退出码、活跃防休眠标记；进入详情时聚焦标题；
- `ⓘ` 详情信息面板：默认收起，点击后展开命令、`cwd`、`process_id`、退出策略（`kill` / `keep` 中文文案）、防休眠状态；切换 `info.process_id` 时重置收起；
- 启动失败横幅：`status.state === "failed_to_start"` 且有 `reason` 时直接展示原因，无需展开 `ⓘ`；
- `stdout` / `stderr` 分段 Tab：默认选中 `stdout`，点击切到 `stderr` 展示 stderr 内容；`stderr` 非空时在 `stderr` Tab 展示行数与红点；
- 复制按钮：点击复制当前流文本，空输出时 `disabled`；
- 输出状态：`output === null` 显示「正在读取输出…」，空字符串显示「暂无 stdout 输出」/「暂无 stderr 输出」，`truncated: true` 显示「较早输出已滚出缓冲区」；
- 自动追尾与「回到最新 ↓」浮钮：上滚离开底部时浮现「回到最新 ↓」（`aria-label="回到最新输出"`），点击后滚到底部并隐藏浮钮；切换流时恢复追尾；
- 内联终止确认：活跃态显示「终止进程」，点击原地切换为 `role="region" aria-label="确认终止进程"`（不再出现 `role="dialog"` 遮罩弹窗），支持 Escape 取消、防双击重复提交、失败时复位并提示「终止失败，请重试」；终态隐藏终止栏。

- [ ] **Step 2: 运行单测确认失败**

Run: `cd .worktrees/desktop-process-uiux/desktop && npx vitest run src/components/ProcessDetail.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 重写 `desktop/src/components/ProcessDetail.tsx`**

严格按 spec §6 实现：
- 面包屑 + `ⓘ` 折叠元数据 + 精简头部 + `failed_to_start` 横幅；
- `stdout` / `stderr` 分段 Tab 工具栏 + 复制按钮（带 2s 复位 timer 并在卸载/切换时清理）；
- 唯一纵向滚动日志区 + 自动追尾 + 右下角「回到最新 ↓」浮钮；
- 底部内联二次确认终止条（`submittedRef` + `killing` + `killError` + Escape 取消 + 切换进程或转终态自动清理）。

- [ ] **Step 4: 运行单测确认通过**

Run: `cd .worktrees/desktop-process-uiux/desktop && npx vitest run src/components/ProcessDetail.test.tsx`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd .worktrees/desktop-process-uiux
git add desktop/src/components/ProcessDetail.tsx desktop/src/components/ProcessDetail.test.tsx
git commit -m "feat(desktop): redesign ProcessDetail with tabbed logs and inline kill confirm"
```

---

### Task 5: Tab 栏与状态栏入口运行态感知（`ThreadDetailPanel.tsx` + `App.tsx`）

**Files:**
- Modify: `desktop/src/components/ThreadDetailPanel.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.test.tsx`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `activeProcessCount`, `isActive` from `../lib/processes`, `ProcessStatusIcon` from `./ProcessStatusIcon`
- Produces:
  - `ThreadDetailPanel` 的「后台进程」Tab 在有活跃进程时展示 `ProcessStatusIcon` + `${active}/${total}`，全结束时展示 `后台进程 ${total}`，无进程时展示 `后台进程`；
  - `App.tsx` 的底部状态栏「会话详情面板」按钮在有活跃后台进程时展示运行态感知，不再只反映子 agent。

- [ ] **Step 1: 补充并更新失败测试**

1. 在 `desktop/src/components/ThreadDetailPanel.test.tsx`：
   - 更新原先查找 `关闭进程详情` 按钮的断言为 `返回进程列表`；
   - 新增 `describe("后台进程 Tab 的计数", ...)`：
     - 空列表：`后台进程`；
     - 有 `running` / `starting` 进程：包含 `ProcessStatusIcon`（`data-variant="ring"`）与 `active/total`；
     - 仅有 `ready` 活跃进程：包含 `ProcessStatusIcon`（`data-variant="ready"`）与 `active/total`；
     - 全部终态：显示 `后台进程 N`，不含 `ProcessStatusIcon`。
2. 在 `desktop/src/App.test.tsx`：
   - 更新 `App 后台进程接线` 中 `关闭进程详情` 的按钮定位为 `返回进程列表`；
   - 新增用例：无子 agent 但有活跃后台进程时，面板收起状态下「会话详情面板」按钮可见 `1/1` 与 `ProcessStatusIcon`；有活跃子 agent 且同时有活跃后台进程时，两者均可见。

- [ ] **Step 2: 运行单测确认失败**

Run: `cd .worktrees/desktop-process-uiux/desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx src/App.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 更新 `desktop/src/components/ThreadDetailPanel.tsx` 与 `desktop/src/App.tsx`**

1. `ThreadDetailPanel.tsx`：
   - 计算 `activeProcesses = activeProcessCount(processProps.processes)`；
   - 计算用于 Tab 图标的汇总状态：存在 `starting` 或 `running` 时 `{ state: "running" }`，否则 `{ state: "ready" }`；
   - 「后台进程」Tab 采用与「子 agent」Tab 相同的 `flex items-center gap-[3px]` 结构。
2. `App.tsx`：
   - 在 `panelActiveChildren` 旁计算 `panelActiveProcesses = activeProcessCount(proc.processes)` 与汇总进程状态；
   - 更新底部状态栏「会话详情面板」按钮的色阶（有子 agent 或有后台进程时均为 `text-fg-muted`）与徽标渲染逻辑（按 spec §4.2）。

- [ ] **Step 4: 运行单测确认通过**

Run: `cd .worktrees/desktop-process-uiux/desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx src/App.test.tsx`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
cd .worktrees/desktop-process-uiux
git add desktop/src/components/ThreadDetailPanel.tsx desktop/src/components/ThreadDetailPanel.test.tsx desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): surface active background processes in detail tab and status bar"
```

---

### Task 6: 真实浏览器调试夹具、截图验收与全量验证

**Files:**
- Create: `desktop/scripts/browser/process-panel.html`
- Create: `desktop/scripts/browser/process-panel.tsx`
- Modify: `desktop/scripts/browser/shot.mjs`（在 `PAGES` 中注册 `"process-panel"`）

**Interfaces:**
- Produces: `window.processProbe`（支持切换 `view: "list" | "empty" | "detail" | "detailFailed"`、`theme: "dark" | "light"`、`width: number`、`openInfo()`、`openKillConfirm()`、`selectStderr()`、`scrollUp()`）供 `npm run shot -- --page process-panel` 截图验收。

- [ ] **Step 1: 创建浏览器夹具并注册到 `shot.mjs`**

创建 `desktop/scripts/browser/process-panel.html` 与 `desktop/scripts/browser/process-panel.tsx`，直接渲染真实的 `ThreadDetailPanel`（`tab="processes"`），包含：
- `ready`（带 `prevent_idle_sleep: true`）、`running`、`starting`、`exited(0)`、`exited(1)`、`failed_to_start`（带 `reason`）、`killed` 混合列表；
- 长 `stdout` + 非空 `stderr`（含长无空格路径）的详情数据；
- `window.processProbe` 同步驱动场景切换、主题切换与栏宽设置。

在 `desktop/scripts/browser/shot.mjs` 的 `PAGES` 注册 `"process-panel": "/scripts/browser/process-panel.html"`。

- [ ] **Step 2: 跑 `ui-screenshot` 截图并用 `view_image` 肉眼检查**

Run:
```bash
cd .worktrees/desktop-process-uiux/desktop
npm run shot -- --page process-panel --viewport 400x760 --probe "processProbe.set({ width: 360, theme: 'dark', view: 'list' })"
npm run shot -- --page process-panel --viewport 400x760 --probe "processProbe.set({ width: 360, theme: 'light', view: 'list' })"
npm run shot -- --page process-panel --viewport 300x760 --probe "processProbe.set({ width: 260, theme: 'dark', view: 'detail', infoOpen: true, killConfirm: true })"
npm run shot -- --page process-panel --viewport 400x760 --probe "processProbe.set({ width: 360, theme: 'light', view: 'detail', stream: 'stderr' })"
```
使用 `view_image` 逐张检查：
- 260px 窄栏下 Tab 条、列表行、面包屑、分段 Tab、内联终止确认均无横向溢出；
- 深色/浅色主题下语义色、对比度、红点与「回到最新 ↓」浮钮清晰可读。
如发现视觉瑕疵，就地修好再重截确认。

- [ ] **Step 3: 跑全量前端测试、构建与 `shot:check`**

Run:
```bash
cd .worktrees/desktop-process-uiux/desktop
npm test
npm run build
npm run shot:check
```
Expected: 全部通过，0 error。

- [ ] **Step 4: 提交**

```bash
cd .worktrees/desktop-process-uiux
git add desktop/scripts/browser/process-panel.html desktop/scripts/browser/process-panel.tsx desktop/scripts/browser/shot.mjs
git commit -m "test(desktop): add browser fixture for background process panel visual checks"
```
