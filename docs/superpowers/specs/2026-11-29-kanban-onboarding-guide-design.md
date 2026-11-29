# 看板用户说明与首次可视化新手引导设计

日期：2026-11-29
分支：`feat/kanban-onboarding-guide`
状态：已确认，待写实施计划

## 1. 背景与目标

桌面端项目看板已经具备按项目显式添加、四列阶段视图、点击跳会话、合并队列排位与在线解锁等完整能力，但仍缺少面向首次使用者的上手体验：

- 新用户第一次接触看板时，只看到四个空列，不清楚看板的设计理念（为什么先写 spec + plan 再入队、为什么用 worktree 隔离和串行合并队列）；
- 看板依赖 [superpowers](https://github.com/obra/superpowers) 技能集（`brainstorming`、`writing-plans`、`executing-plans` 等）配合工作，但界面既没有告知这项前提，也没有提供便捷的安装入口；
- 仓库里缺少面向普通用户的看板完整使用文档。

本次目标：

1. **桌面端可视化新手引导弹窗（`KanbanGuideModal`）**：用 3 步可视化图解讲清设计理念、四列流转与前置准备，支持深浅主题自适应；
2. **首次自动弹出 + 随时可重看**：首次点击「添加看板」或首次打开项目看板时自动弹出一次，之后在看板顶栏与「尚未启用看板」空态页均可随时重新打开；
3. **Superpowers 实时检测与一键起会话安装**：通过现有 `skill/list` 通道检测 superpowers 是否已装；未装时提供「一键安装 Superpowers」按钮，点击后自动关闭引导、新建会话并发送安装任务给 agent 执行；
4. **配套用户文档**：新增 `docs/kanban-guide.md`（配 Mermaid 流程图与操作速查），并在 `README.md` 与 `docs/guide.md` 挂入口。

### 非目标

- 不新增或修改任何 Rust 后端 / RPC 协议（复用现有 `skill/list`、`thread/start`、`turn/start`）。
- 不把「是否看过看板引导」写入服务端 `preferences.json`（作为本机 UI 轻量引导状态存放在 `localStorage`，读取失败安全降级）。
- 不自动在后台静默执行 `git clone` 绕过用户审批：一键安装走正常的 agent 会话，安装过程透明可见、按当前权限模式正常审批。
- 不改变 `superpowers_kanban` 开关的 dev-only 门控策略，也不改动看板四列的卡片状态归属规则。

---

## 2. 模块划分与边界

所有前端逻辑拆成三个职责清晰、可独立单测的单元：

| 单元 | 路径 | 职责 |
|---|---|---|
| 纯逻辑模块 | `desktop/src/lib/kanbanGuide.ts` | 已读状态读写（`localStorage` + `StorageLike` 注入）、Superpowers 安装检测纯函数、一键安装 prompt 常量 |
| 引导弹窗组件 | `desktop/src/components/KanbanGuideModal.tsx` | 3 步可视化引导 UI（理念双轨 SVG 图、四列流转缩略图、Superpowers 检测与一键安装）、键盘 Esc/焦点管理 |
| 宿主接线 | `desktop/src/components/ProjectKanban.tsx`、`desktop/src/App.tsx` | 顶栏与空态重看入口、首次触发判定、一键安装触发新建会话并发送指令 |

---

## 3. 详细设计

### 3.1 纯逻辑模块：`desktop/src/lib/kanbanGuide.ts`

#### 3.1.1 已读状态记忆

- 存储键：`KANBAN_GUIDE_STORAGE_KEY = "yi-agent.kanban.guide.seen"`
- 存储值：`KANBAN_GUIDE_VERSION = "v1"`
- 接口（支持注入 `StorageLike` 便于单测，默认使用 `globalThis.localStorage` 并 `try/catch` 兜底）：
  - `hasSeenKanbanGuide(storage?: StorageLike): boolean` — 仅当读取到的值等于 `KANBAN_GUIDE_VERSION` 时返回 `true`；`localStorage` 不可用或抛错时返回 `false`（不崩溃）。
  - `markKanbanGuideSeen(storage?: StorageLike): void` — 写入 `KANBAN_GUIDE_VERSION`；写入失败静默忽略。

#### 3.1.2 Superpowers 安装状态检测

- 核心技能列表：
  ```ts
  export const SUPERPOWERS_CORE_SKILLS = [
    "brainstorming",
    "writing-plans",
    "using-superpowers",
    "executing-plans",
  ] as const;
  ```
- 判定函数：`detectSuperpowersInstall(list: SkillList): SuperpowersStatus`
  ```ts
  export interface SuperpowersStatus {
    installed: boolean;
    /** 在 project / user / system 任意 scope 中命中的核心 skill 名称（按 CORE 顺序去重） */
    matchedSkills: string[];
    /** 缺少的核心 skill 名称 */
    missingSkills: string[];
  }
  ```
- 判据：收集 `list.groups` 所有 scope 中的 `skill.name` 集合；当 `matchedSkills.length >= 2` 且包含 `brainstorming` 和 `writing-plans`（看板入队依赖 spec + plan 的两个最核心流程）时，判定 `installed = true`；否则 `installed = false`。
- 检测失败（RPC 报错或无连接）时，UI 展示「无法自动检测安装状态」，仍允许用户点击「一键安装 Superpowers」或展开手动安装命令，不阻塞引导流。

#### 3.1.3 一键安装指令（`SUPERPOWERS_INSTALL_PROMPT`）

点击「一键安装 Superpowers」后自动发送到新会话的提示词，要求清晰、幂等、可验证：

- 克隆 `https://github.com/obra/superpowers.git`（`--depth 1`）到临时目录（如 `/tmp/superpowers-install`）；
- 确保 `~/.yi-agent/skills` 目录存在，并将克隆仓库中 `skills/` 下全部子目录复制到 `~/.yi-agent/skills/`；
- 清理临时目录；
- 检查 `~/.yi-agent/skills/` 下已包含 `brainstorming` 与 `writing-plans`，向用户简短汇报安装结果（已装好的 skill 列表，以及下一轮对话即可生效）。

同时导出手动命令常量 `SUPERPOWERS_MANUAL_INSTALL_CMD`，用于折叠区的复制展示，与 `README.md` 保持一致：

```bash
git clone --depth 1 https://github.com/obra/superpowers.git /tmp/superpowers
mkdir -p ~/.yi-agent/skills
cp -r /tmp/superpowers/skills/* ~/.yi-agent/skills/
rm -rf /tmp/superpowers
```

---

### 3.2 触发时机与宿主接线

#### 3.2.1 两处自动触发入口（`App.tsx`）

在 `App.tsx` 中维护模态开关 `kanbanGuideOpen: boolean`（默认 `false`）：

1. **首次点击「添加看板」**：在 `addKanban(cwd)` 成功调用 `kanban/add` 并 `refreshKanbanAdded()` 后：
   - 若 `!hasSeenKanbanGuide()`：设置 `setKanbanProject(cwd)` 打开该项目看板，并设置 `setKanbanGuideOpen(true)`。
   - 若已看过：维持原行为，不打扰用户。
2. **首次打开项目看板**：在 `onOpenKanban(cwd)` 打开看板时：
   - 调用 `setKanbanProject(cwd)`；
   - 若 `!hasSeenKanbanGuide()`：设置 `setKanbanGuideOpen(true)`。

#### 3.2.2 关闭即记已读

关闭回调 `closeKanbanGuide()`：
- 调用 `markKanbanGuideSeen()`；
- `setKanbanGuideOpen(false)`。

无论是点击「开始使用」、右上角「关闭」、按 `Esc`、点击遮罩层，还是点击「一键安装 Superpowers」，均会标记已读，后续不再自动弹出。

#### 3.2.3 随时重看入口（`ProjectKanban.tsx`）

`ProjectKanban` 新增可选 prop `onOpenGuide?: () => void`：

1. **顶栏右侧**：在 `{cards.length} 张卡` 旁增加轻量按钮「使用说明」（仅当 `onOpenGuide` 传入时渲染），点击调用 `onOpenGuide()`。
2. **「尚未启用看板」空态（`reason === "not_added"`）**：在引导文案下方增加次级按钮「查看看板使用说明」，点击调用 `onOpenGuide()`。

#### 3.2.4 一键起会话安装（`App.tsx`）

新增动作 `installSuperpowers(project?: string): Promise<void>`，传给 `KanbanGuideModal` 的 `onInstallSuperpowers`：

1. 调用 `newThread(project)` 并让 `newThread` 返回新建成功的 `thread_id: string | null`（失败或未连接时返回 `null`；`newThread` 内部已自动将 `kanbanProject` 置为 `null` 并切到新会话视图）；
2. 若返回 `null`，抛出明确错误给弹窗内联展示，不关闭弹窗；
3. 若拿到 `threadId`，先调用 `markKanbanGuideSeen()` 与 `setKanbanGuideOpen(false)`，随后复用现有 `send(SUPERPOWERS_INSTALL_PROMPT)`（或显式针对该新建会话发 `turn/start`，确保在 `currentId` 已切到新会话后发送，不依赖 React 异步 state 刷新窗口——最稳妥的做法是把 `send` 依赖的 `store.currentId` 与 `newThread` 中 `store.select(t.thread_id)` 同步衔接，确认 `send` 读的是 `store.currentId`）。

> 实现时核对 `send` 的 `id` 来源：若 `send` 从 `store.currentId` 读取，则 `await newThread(project)` 完成后 `store.currentId` 已经是新会话 ID；若 `send` 依赖 React state，则让 `send` 支持可选 `threadIdOverride` 参数或直接走新会话发送路径，避免发送落到旧会话。

---

### 3.3 可视化引导弹窗：`desktop/src/components/KanbanGuideModal.tsx`

#### 3.3.1 外壳与主题适配

- 全屏半透明遮罩 `fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4`，点击遮罩可关闭；
- 居中卡片 `w-full max-w-[40rem] max-h-[85vh] flex flex-col rounded-xl border border-line-strong bg-panel text-fg shadow-xl`；
- 全部颜色使用语义 token（`bg-panel` / `bg-surface` / `bg-raised` / `border-line` / `border-line-strong` / `text-fg` / `text-fg-muted` / `text-fg-subtle` / `var(--trace-info)` / `var(--trace-success)` / `var(--trace-warning)`），确保深色与浅色主题下对比度均达标；
- 无障碍属性：`role="dialog"`、`aria-modal="true"`、`aria-labelledby`；支持 `Escape` 键关闭；
- 顶栏：标题「认识项目看板」 + 右上角关闭按钮；
- 步骤导航栏（3 个可点击 tab，带序号圆点）：
  1. `1. 设计理念`
  2. `2. 四列运转`
  3. `3. 准备与上手`
- 底部操作栏：左侧步骤指示文案（如「1 / 3」），右侧「上一步」（第 1 步隐藏）+「下一步」（第 1、2 步）或「开始使用」（第 3 步）。

#### 3.3.2 第 1 步：设计理念 — 把「想清楚」和「写代码」拆开

- 一句话主旨：看板不是待办清单，而是把「人与 AI 对齐需求」和「AI 后台自动实现」解耦的工程流水线。
- **双轨可视化流程图（纯内联 SVG，响应式 `viewBox`，使用 CSS 变量着色）**：
  - 上轨标注「你和 AI 对齐（前台对话）」：
    `头脑风暴 brainstorming` → `设计稿 spec` → `实施计划 plan` → `说一句「加到看板」`
  - 向下虚线箭头「入队交接」连接至下轨；
  - 下轨标注「看板自动推进（后台隔离）」：
    `独立 worktree 开发` → `自动跑测与验证` → `串行合并队列 → main`
- **三张核心价值小卡（3 列网格）**：
  1. **不用守着屏幕**：对齐完 spec/plan 即可把任务交给看板，立刻开下一个需求。
  2. **多任务互不污染**：每张卡在独立 git worktree 里编码，主分支始终干净。
  3. **串行合并更安全**：写代码可并行，合入 `main` 按队列串行把关，需要拍板时才叫你。

#### 3.3.3 第 2 步：四列运转 — 一眼看懂每张卡在哪、何时需要你

- **迷你四列可视化示意图（4 列网格，与真实看板列名一一对应）**：
  - 列与列之间用轻量箭头连接，顶部配图例色点区分「AI 自动推进（`--trace-info`）」「需要你介入（`--trace-warning`）」「已结束（`--trace-success`）」；
  - **排队中**：示意卡「待排期想法（pre_queued）」「已就绪任务（queued）」— 说明：按入队顺序等待空位自动领取。
  - **进行中**：示意卡「实现中 · 独立 worktree」「合并队列 #1 / 合并中」— 说明：AI 自动写代码或按序合入主分支。
  - **待处理**（高亮边框强调「唯一需要你介入的列」）：示意卡「待确认决策」「已完成 · [合并]」— 说明：遇到歧义或等待你点「合并」时停在这里。
  - **已完成**：示意卡「已合入 main」— 说明：终态归档，默认折叠展示最新 10 张。
- 底部轻量提示条：点击任意卡片标题可直接进入该任务的完整对话，随时查看过程或补充指令。

#### 3.3.4 第 3 步：准备与上手 — Superpowers 检测与一键安装

- **Superpowers 环境检测卡片**：
  - 弹窗挂载（打开）时自动调用 `listSkills(rpc, project)`，结果按 `detectSuperpowersInstall` 渲染四种状态：
    - `checking`：显示「正在检测 Superpowers 安装状态…」；
    - `installed`：绿色状态点 +「Superpowers 已就绪」，以胶囊标签展示已识别的核心 skill（`brainstorming`、`writing-plans` 等），右侧提供次要按钮「重新安装 / 更新」；
    - `missing`：琥珀色状态点 +「尚未安装 Superpowers」，简短说明「看板需要配合 Superpowers 的 spec 与 plan 流程使用」，提供主按钮 **「一键安装 Superpowers」**（点击后进入「正在启动安装会话…」禁用态，调用 `onInstallSuperpowers`）；
    - `error`：提示「无法自动检测安装状态」，仍提供「一键安装 Superpowers」按钮。
  - 若 `onInstallSuperpowers` 失败，在检测卡片内联显示错误原因并恢复按钮可点。
  - 下方可折叠 `<details>`：「手动安装命令」，展示 `SUPERPOWERS_MANUAL_INSTALL_CMD` 并提供「复制命令」按钮（点击反馈「已复制」）。
- **三步快速上手清单**：
  1. 在项目里新建会话，和 AI 聊需求并确认 spec 与 plan；
  2. 对 AI 说一句「**加到看板**」（还没细化的想法可以先说「先记着」占位）；
  3. 回到看板观察进度，完成后在「待处理」列点击 **「合并」**。

---

### 3.4 配套用户文档

#### 3.4.1 新增 `docs/kanban-guide.md`

面向终端用户的完整中文手册，结构如下：

1. **什么是项目看板 & 设计理念**：拆解「前台对齐 spec/plan」与「后台 worktree 并行 + 串行合并队列」的工作流，附 Mermaid 流程图。
2. **前置条件：安装 Superpowers**：
   - 方式一：桌面端看板引导里点击「一键安装 Superpowers」（推荐）
   - 方式二：终端手动安装命令（与 `README.md` 同源）
3. **快速上手（4 步）**：
   - 第 1 步：为项目添加看板（右键项目 →「添加看板」，仅对该项目生效）
   - 第 2 步：在对话里产出 spec & plan 并说「加到看板」（及「先记着」预占位用法）
   - 第 3 步：在看板里看四列进度、点卡片进会话、处理「待处理」任务
   - 第 4 步：点击「合并」加入串行合并队列（说明排位 `#1/#2`、「取消排队」与「合并中」）
4. **状态与异常说明**：
   - 四列与 9 种卡片状态对照表
   - 「合并待确认」解锁说明（重启或中断后如何人工确认解锁）
   - 移除看板与全局开关暂停的区别（两者都保留 `.yi-agent/superpowers-kanban/` 数据不丢失）
5. **常用对话口令与 CLI 速查**：列出自然语言口令及对应 `yi-agent kanban` 子命令。

#### 3.4.2 文档入口联动

- `README.md`：在「配合 superpowers 使用」小节末尾补充一行链接指向 [看板使用指南](docs/kanban-guide.md)。
- `docs/guide.md`：新增「项目看板（Superpowers Kanban）」小节简介并链接到 [看板使用指南](docs/kanban-guide.md)。

---

## 4. 验证策略

1. **纯逻辑单测（`desktop/src/lib/kanbanGuide.test.ts`）**：
   - `hasSeenKanbanGuide` / `markKanbanGuideSeen` 的读写、版本不匹配重弹、存储抛错降级；
   - `detectSuperpowersInstall` 在全齐、仅有 `brainstorming` + `writing-plans`、缺关键项、空列表、跨 scope 命中下的返回值。
2. **组件单测（`desktop/src/components/KanbanGuideModal.test.tsx`）**：
   - 3 步切换（按钮与顶部 tab）、`Esc` 关闭与完成回调；
   - `skill/list` 返回已安装 / 未安装 / 报错时的 UI 渲染；
   - 点击「一键安装 Superpowers」触发 `onInstallSuperpowers`、提交中防重、失败内联报错；
   - 手动安装命令展开与复制。
3. **集成单测（`desktop/src/components/ProjectKanban.test.tsx` 及 `App.test.tsx`）**：
   - `ProjectKanban` 顶栏「使用说明」按钮与 `not_added` 空态「查看看板使用说明」按钮触发 `onOpenGuide`；
   - 首次点「添加看板」或首次打开看板时自动弹出引导，关闭后再次打开不再自动弹出；
   - 点击「一键安装 Superpowers」新建会话并向该新会话发送 `SUPERPOWERS_INSTALL_PROMPT`。
4. **视觉自检（`ui-screenshot`）**：
   - 在深色与浅色主题下分别检查 3 个步骤的排版、SVG 图清晰度与文字对比度。
5. **收尾检查**：
   - 桌面端 `npm test` 与 `npm run build` 通过；
   - 同步更新 `docs/project-management/` 中对应模块记录（如适用）。
