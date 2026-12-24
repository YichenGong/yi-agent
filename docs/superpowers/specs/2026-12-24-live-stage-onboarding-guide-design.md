# 实时演播台新手引导卡片设计

日期：2026-12-24
状态：已确认，待实施

## 1. 背景与目标

桌面端「实时演播台」（Live Stage）已从实验特性毕业为正式版「特色功能」，支持本地 dev server 热重载预览、自动地址探测、多视口缩放、演示加宽以及文件变更时间轴倒带回放。但新用户首次打开该面板时，只看到「尚未连接预览地址」的空态和一排工具按钮，不清楚如何让 AI 配合启动本地服务，也不了解边改边看与时间轴回放的完整用法。

本次目标：

1. **演播台面板内嵌新手引导卡片（`LiveStageGuideCard`）**：首次打开「实时演播台」面板时默认展开，用清晰的三步上手流程和可一键复制的示例提示词帮助用户快速理解并操作，不遮挡左侧对话区与演播台地址栏；
2. **关闭即记已读**：点击卡片右上角关闭按钮、底部「知道了」按钮，或再次点击顶栏「使用说明」按钮收起时，在 `localStorage` 记录已读，后续进入面板默认收起；
3. **随时可重开**：演播台顶栏常驻「使用说明」（英文 `Guide`）切换按钮，用户随时可再次打开或收起引导卡片；
4. **完整中英文 i18n 与主题适配**：成对提供 `zh-CN` 与 `en` 文案，全部样式沿用语义色 token（`bg-surface` / `bg-raised` / `bg-panel` / `border-line` / `text-fg-*`），自动适配浅色、深色与 auto 主题。

### 非目标

- 不新增或修改任何 Rust 后端代码或 RPC 协议（纯前端轻量状态，写入 `localStorage`，不落服务端 `preferences.json`）。
- 不新增独立弹窗或遮罩层（卡片内嵌在演播台面板内，保持与窄侧栏一致的节奏）。
- 不自动向当前会话发送示例提示词（提供一键复制按钮，由用户自行决定是否发送）。

---

## 2. 模块划分与边界

所有前端改动拆分为职责单一、可独立单测的模块：

| 单元 | 路径 | 职责 |
|---|---|---|
| 已读状态纯逻辑 | `desktop/src/lib/liveStageGuide.ts` | `localStorage` 已读状态读写（`hasSeenLiveStageGuide` / `markLiveStageGuideSeen`，支持 `StorageLike` 注入与异常兜底） |
| 引导卡片组件 | `desktop/src/components/LiveStageGuideCard.tsx` | 展示标题栏、三步上手流程、可一键复制的示例提示词区与底栏「知道了」按钮 |
| 宿主接线 | `desktop/src/components/LivePreviewPanel.tsx` | 顶栏「使用说明」切换按钮、控制栏/播控条下方内嵌渲染 `LiveStageGuideCard`、首次自动展开与关闭记已读 |
| 国际化文案 | `desktop/src/lib/i18n/messages/zh/shell.ts`、`desktop/src/lib/i18n/messages/en/shell.ts` | 成对新增 `app.preview.guide.*` 全部键值 |

---

## 3. 详细设计

### 3.1 已读状态纯逻辑：`desktop/src/lib/liveStageGuide.ts`

沿用 `desktop/src/lib/kanbanGuide.ts` 的存储模式：

- 存储键：`LIVE_STAGE_GUIDE_STORAGE_KEY = "yi-agent.liveStage.guide.seen"`
- 版本值：`LIVE_STAGE_GUIDE_VERSION = "v1"`
- 接口：
  - `export interface StorageLike { getItem(key: string): string | null; setItem(key: string, value: string): void; }`
  - `export function hasSeenLiveStageGuide(storage?: StorageLike | null): boolean`
    - 仅当读到的值严格等于 `LIVE_STAGE_GUIDE_VERSION` 时返回 `true`。
    - `storage` 为 `null`、`localStorage` 不可用或 `getItem` 抛错时返回 `false`（安全降级，不崩溃）。
  - `export function markLiveStageGuideSeen(storage?: StorageLike | null): void`
    - 写入 `LIVE_STAGE_GUIDE_VERSION`。
    - `storage` 为 `null` 或 `setItem` 抛错时静默忽略，不阻塞关闭交互。

### 3.2 内嵌引导卡片：`desktop/src/components/LiveStageGuideCard.tsx`

纯展示 + 轻交互组件，Props：

```ts
export interface LiveStageGuideCardProps {
  onDismiss: () => void;
}
```

#### 布局与视觉规范

- 根容器：`data-testid="live-stage-guide-card"`、`role="region"`、`aria-label={t("app.preview.guide.title")}`，外框采用 `border-b border-line bg-surface px-2.5 py-2 text-xs text-fg`，内部使用紧凑卡片样式（`rounded-lg border border-line bg-raised/60 p-2.5`），确保在右侧窄栏（320px–420px）下不产生横向溢出，且与上方控制栏、下方画布层次分明。
- **标题栏**：
  - 左侧标题：`t("app.preview.guide.title")`（「快速上手实时演播台」 / `"Quick start: Live Stage"`），`font-medium text-fg`。
  - 右侧关闭按钮：`data-testid="live-stage-guide-close"`、`aria-label={t("app.preview.guide.close")}`、`title={t("app.preview.guide.close")}`，点击调用 `onDismiss()`。
- **三步上手流程**（有序列表 `<ol>`，带 `1` / `2` / `3` 圆形序号徽章）：
  1. **连上本地页面**：让 AI 启动项目 dev server（会自动探测本机地址），或在上方地址栏手动填入 `http://localhost:...`。
  2. **边改边看**：AI 修改文件后画面自动刷新；可按需切换视口宽度，或点击「演示加宽」放大舞台。
  3. **时间轴回放**：每次文件变更自动留快照，支持拖动进度条或自动回放历史画面、点击文件名跳 Git Diff，随时点「回到 LIVE」切回最新。
- **快捷示例提示词区**：
  - 小标题：`t("app.preview.guide.promptLabel")`（「试试对 AI 说」 / `"Try asking AI"`）。
  - 提示词正文：`data-testid="live-stage-guide-prompt"`，展示 `t("app.preview.guide.promptText")`：
    - 中文：`帮我启动这个项目的本地 dev server，方便我在右侧实时演播台里预览效果。`
    - 英文：`Start this project's local dev server so I can preview it in the Live Stage panel.`
  - 复制按钮：`data-testid="live-stage-guide-copy"`，默认文案 `t("app.preview.guide.copy")`（「复制」 / `"Copy"`）；点击后调用 `navigator.clipboard?.writeText(promptText)`：
    - 成功时切换为 `t("app.preview.guide.copied")`（「已复制」 / `"Copied"`），1500ms 后自动恢复为「复制」（组件卸载时清理定时器）。
    - 若 `navigator.clipboard` 不可用或 `writeText` reject，静默捕获不抛未处理异常，保持按钮可用。
- **底栏**：
  - 右对齐主操作按钮：`data-testid="live-stage-guide-dismiss"`，文案 `t("app.preview.guide.gotIt")`（「知道了」 / `"Got it"`），点击调用 `onDismiss()`。

### 3.3 演播台面板接线：`desktop/src/components/LivePreviewPanel.tsx`

1. **状态初始化**：
   - 在 `LivePreviewPanel` 内部增加本地状态：
     ```ts
     const [guideOpen, setGuideOpen] = useState<boolean>(() => !hasSeenLiveStageGuide());
     ```
   - 关闭回调 `dismissGuide`：
     ```ts
     const dismissGuide = () => {
       markLiveStageGuideSeen();
       setGuideOpen(false);
     };
     ```
   - 切换回调 `toggleGuide`：
     ```ts
     const toggleGuide = () => {
       setGuideOpen((prev) => {
         if (prev) {
           markLiveStageGuideSeen();
           return false;
         }
         return true;
       });
     };
     ```
2. **顶栏「使用说明」按钮**：
   - 放在顶部服务控制栏第二行右侧按钮组（`preview-auto-reload`、`preview-demo-width` 旁边）。
   - 属性：`type="button"`、`data-testid="preview-guide-toggle"`、`aria-pressed={guideOpen}`、`onClick={toggleGuide}`，样式与同组 `preview-auto-reload` / `preview-demo-width` 保持一致（激活时 `bg-raised text-fg`，未激活时 `text-fg-subtle hover:text-fg-muted`）。
   - 文案：`t("app.preview.guide.button")`（「使用说明」 / `"Guide"`）。
3. **卡片挂载位置**：
   - 置于第 2 段（播控与阶段胶囊条）下方、第 3 段（主预览画布 `preview-canvas`）上方：
     ```tsx
     {guideOpen && <LiveStageGuideCard onDismiss={dismissGuide} />}
     ```
   - 无论当前处于空态还是已连接预览画面，展开与收起行为完全一致，不遮挡顶栏控件，也不与画布内 `Hot Reload` 提示胶囊重叠。

### 3.4 国际化文案（`zh/shell.ts` 与 `en/shell.ts`）

在 `app.preview.*` 区块下成对新增以下 key：

| Key | 中文 (`zh/shell.ts`) | 英文 (`en/shell.ts`) |
|---|---|---|
| `app.preview.guide.button` | `使用说明` | `Guide` |
| `app.preview.guide.title` | `快速上手实时演播台` | `Quick start: Live Stage` |
| `app.preview.guide.close` | `关闭使用说明` | `Close guide` |
| `app.preview.guide.step1Title` | `连上本地页面` | `Connect a local page` |
| `app.preview.guide.step1Body` | `让 AI 启动项目 dev server（会自动探测本机地址），或在上方地址栏手动填入 http://localhost:...` | `Ask AI to start your dev server (auto-detected), or enter http://localhost:... in the address bar above.` |
| `app.preview.guide.step2Title` | `边改边看` | `Live preview as you edit` |
| `app.preview.guide.step2Body` | `AI 修改文件后画面自动刷新；可按需切换视口宽度，或点击「演示加宽」放大舞台。` | `The preview reloads after file edits. Switch viewport presets or toggle Demo width for a wider stage.` |
| `app.preview.guide.step3Title` | `时间轴回放` | `Timeline replay` |
| `app.preview.guide.step3Body` | `每次文件变更自动留快照，支持拖动进度条或自动回放历史画面、点击文件名跳 Git Diff，随时点「回到 LIVE」切回最新。` | `Each file change saves a snapshot. Scrub or auto-replay history, click files to open Git Diff, or return to LIVE anytime.` |
| `app.preview.guide.promptLabel` | `试试对 AI 说` | `Try asking AI` |
| `app.preview.guide.promptText` | `帮我启动这个项目的本地 dev server，方便我在右侧实时演播台里预览效果。` | `Start this project's local dev server so I can preview it in the Live Stage panel.` |
| `app.preview.guide.copy` | `复制` | `Copy` |
| `app.preview.guide.copied` | `已复制` | `Copied` |
| `app.preview.guide.gotIt` | `知道了` | `Got it` |

---

## 4. 测试与验收计划

1. **单元测试**：
   - `desktop/src/lib/liveStageGuide.test.ts`：未写入返回 `false`、标记后返回 `true`、版本不匹配返回 `false`、`null` 或抛错 storage 安全降级。
   - `desktop/src/components/LiveStageGuideCard.test.tsx`：渲染三步引导文案、中英文切换、点击关闭与「知道了」触发 `onDismiss`、点击「复制」写入剪贴板并展示「已复制」且 1.5s 后恢复、剪贴板失败不崩溃。
   - `desktop/src/components/LivePreviewPanel.test.tsx`：首次渲染默认展开引导卡片、关闭卡片后落盘 `yi-agent.liveStage.guide.seen = "v1"` 且重新挂载不再默认展开、点击顶栏「使用说明」按钮可随时重新打开与收起。
   - `desktop/src/lib/i18n/i18nCoverage.test.ts`：确保中英文 key 完整成对、无遗漏。
2. **构建与全量检查**：
   - `cd desktop && npx tsc --noEmit`
   - `cd desktop && npx vitest run`
   - `cd desktop && npm run build`
3. **项目进度维护**：
   - 同步更新 `docs/project-management/desktop.md` 与 `docs/project-management/README.md` 对应条目与计数。
