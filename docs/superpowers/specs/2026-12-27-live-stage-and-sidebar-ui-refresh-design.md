# LiveStage 与左侧会话栏 UI 视觉升级设计

## 1. 背景与目标

对照视觉参考稿，对桌面端做两项协同的视觉升级（均同时适配 Light / Dark / Auto 三套主题，严禁组件内硬编码色值）：

1. **左侧会话栏（`ThreadSidebar` + 全局语义 Token）**
   - 浅色主题下统一并提亮侧栏底色（接近 `#f6f7f9` 的清爽冷灰白），消除顶部品牌区与下方列表区之间的深灰割裂感，`New thread` 按钮升级为纯白轻边框圆角卡片。
   - 引入青蓝主色系（Teal-Cyan Accent）语义 token，作为当前选中会话行、多选态以及 LiveStage 交互激活态的统一视觉焦点。
2. **右侧详情栏顶栏（`ThreadDetailPanel`）与 LiveStage（`LivePreviewPanel`）**
   - **字体颜色与语义层级**：主画布纯白通透、三级灰阶清晰、交互激活态收敛至青蓝色系、连接/直播状态点使用柔和翠绿。
   - **布局重构**：详情栏顶栏改为底部指示线 Tab；LiveStage 顶部收紧为清晰的「服务与视口（2 行）+ 播控与时间轴（3 行）+ 主画布」结构，已探测 URL 下拉合并进地址栏右侧，视口切换改为图标分段控件，`Auto reload` 升级为拨动开关，进度条升级为带节点圆点的定制时间轴。
   - **整洁的状态变化气泡**：统一顶部连接状态、回放 `Back to live` 胶囊、`Hot Reload` 浮层提示气泡的圆角描边与状态点样式。
   - **圆角矩形可视画面**：给主预览画布留出四周呼吸留白，将 `<iframe>` 装入 `rounded-2xl` 描边轻阴影视框中，并在右上角叠加一键展开/还原演示宽度的悬浮按钮。

## 2. 作用域与边界

### 包含
- `desktop/src/index.css`：浅色主题表面色微调 + 新增 Light / Dark 同构青蓝强调 token（`--accent-tint`、`--accent-fg`、`--accent-border`、`--accent-solid`、`--accent-track`）。
- `desktop/src/themeContrast.test.ts`：更新浅色侧栏表面层次断言，并新增 `--accent-fg` 在 `--accent-tint` / `--surface` / `--panel` 上的 WCAG 4.5:1 对比度门禁。
- `desktop/src/components/ThreadSidebar.tsx`：选中会话行与多选态切到青蓝 token；选中行内时间戳同步为青蓝文字。
- `desktop/src/components/ThreadDetailPanel.tsx`：顶栏增加底部分隔线，激活 Tab 从灰色底块改为青蓝文字 + 2px 青蓝底部指示线。
- `desktop/src/components/LivePreviewPanel.tsx`：重构控制区、播控区、步骤胶囊栏、状态气泡与圆角矩形主预览画布。
- 相关单元测试同步更新：`ThreadSidebar.test.tsx`、`ThreadDetailPanel.test.tsx`、`LivePreviewPanel.test.tsx`。

### 不包含
- 不修改中间聊天区消息流、工具调用卡片、输入框与底部状态栏样式。
- 不修改 `usePreviewState`、RPC 协议、`preview.ts` 校验逻辑、iframe 保活机制及后端代码。
- 不新增第三方图标库或 CSS 依赖（所有图标使用内联轻量 SVG）。

## 3. 详细设计

### 3.1 语义色 Token（`desktop/src/index.css`）

#### Light 主题（`[data-theme="light"]`）
| Token | 新值 | 说明 |
|---|---|---|
| `--surface` | `#ffffff` | 主画布纯白 |
| `--panel` | `#f6f7f9` | 侧栏与轻量容器底色 |
| `--panel-top` | `#f6f7f9` | 与 `--panel` 统一，消除侧栏顶部分层灰块 |
| `--raised` | `#eceff3` | 悬停态、分段控件槽底色 |
| `--accent-soft` | `#ffffff` | `New thread` 纯白圆角卡片底（仍严格亮于 `--panel-top`） |
| `--accent-soft-hover` | `#f9fafb` | `New thread` 悬停底 |
| `--accent-soft-border` | `#e2e6ec` | `New thread` 细边框 |
| `--line` | `#e6e9ef` | 1px 极细分隔线与描边 |
| `--line-strong` | `#d3d9e2` | 强边框 |
| `--accent-tint` | `#dff3f6` | 选中会话行、Pause 按钮、Auto 视口选中、选中步骤胶囊底色 |
| `--accent-fg` | `#0b6b7d` | 选中态文字与图标（在 `#dff3f6` 上约 5.3:1，在 `#ffffff` 上约 5.9:1，满足 `>= 4.5:1`） |
| `--accent-border` | `#8cd0dc` | 选中胶囊与激活按钮描边 |
| `--accent-solid` | `#0d94a8` | 激活 Tab 下划线、时间轴已走过轨道与滑块描边 |
| `--accent-track` | `#74c7d5` | `Auto reload` 开启时的拨动开关轨道底色 |

#### Dark 主题（`:root`）
保留现有深炭底色（`--surface` / `--panel` / `--panel-top` / `--raised` 不变），新增同构青蓝 token：
| Token | 值 | 说明 |
|---|---|---|
| `--accent-tint` | `#12333b` | 暗青蓝实色底（便于 `themeContrast.test.ts` 直接用 6 位 hex 测对比度） |
| `--accent-fg` | `#67e8f9` | 柔和亮青文字（在 `#12333b` 上 > 8:1，满足 `>= 4.5:1`） |
| `--accent-border` | `#1f5a67` | 选中胶囊与激活按钮描边 |
| `--accent-solid` | `#22d3ee` | 激活 Tab 下划线、时间轴进度轨道与滑块描边 |
| `--accent-track` | `#0e7490` | `Auto reload` 开启时的拨动开关轨道底色 |

并在 `@theme inline` 中暴露对应的 Tailwind 工具类：
- `--color-accent-tint` → `bg-accent-tint`
- `--color-accent-fg` → `text-accent-fg` / `border-accent-fg`
- `--color-accent-border` → `border-accent-border` / `ring-accent-border`
- `--color-accent-solid` → `bg-accent-solid` / `border-accent-solid`
- `--color-accent-track` → `bg-accent-track`

#### 对比度门禁（`desktop/src/themeContrast.test.ts`）
- `new thread button surface hierarchy` 测试保持「`--accent-soft` 亮于 `--panel-top`」的关系检查，浅色精确值同步更新为 `#ffffff` 和 `#e2e6ec`。
- 新增 `accent semantic contrast` 测试组：验证 Light / Dark 两套主题下 `--accent-fg` 在 `--accent-tint`、`--surface`、`--panel` 上的对比度均 `>= 4.5:1`，且 5 个新增 token 均为 6 位 hex。

### 3.2 左侧会话栏（`desktop/src/components/ThreadSidebar.tsx`）

1. **顶部区域**：保留 `data-sidebar-top=""` 和 `bg-panel-top` 类名（使已有布局结构与测试稳定），由于浅色下 `--panel-top` 与 `--panel` 同色 `#f6f7f9`，顶部分割线弱化为 `border-line/70`，呈现参考图里统一清爽的浅色侧栏。
2. **会话行选中态**：
   - 当前激活会话（`active === true`）：使用 `bg-accent-tint text-accent-fg font-medium`，移除原有的 `bg-raised` 与 `ring-line-strong` 灰色内描边。
   - 多选态（`isSelected(thread.thread_id) && !active`）：使用 `bg-accent-tint/70 text-fg ring-1 ring-accent-border ring-inset`。
   - 普通态：`text-fg-muted hover:bg-raised/60`。
   - 激活会话行内的相对时间戳（`sidebarAge(thread)`）同步使用 `text-accent-fg/80`（非激活行保持 `text-fg-faint`）。

### 3.3 右侧详情栏顶栏（`desktop/src/components/ThreadDetailPanel.tsx`）

1. 顶栏容器增加 `border-b border-line` 并微调内边距（`px-3`），使 Tab 底部指示线紧贴分隔线上沿。
2. `tabClass(t)` 调整：
   - 激活态：`text-accent-fg font-medium border-b-2 border-accent-solid`（取消 `bg-panel` 灰块，底部 2px 青蓝下划线）。
   - 非激活态：`text-fg-muted hover:text-fg border-b-2 border-transparent`。
   - 保持 `shrink-0 whitespace-nowrap` 与 `focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle`。

### 3.4 LiveStage 面板（`desktop/src/components/LivePreviewPanel.tsx`）

所有既有 `data-testid` 完整保留，确保交互与自动化测试无缝衔接：
`preview-panel`、`preview-status`、`preview-url-input`、`preview-url-error`、`preview-detected-select`、`preview-refresh`、`preview-open-external`、`preview-viewport-auto|desktop|tablet|mobile`、`preview-scale-badge`、`preview-auto-reload`、`preview-demo-width`、`preview-guide-toggle`、`preview-play`、`preview-speed`、`preview-back-to-live`、`preview-progress`、`preview-capsule-<step>`、`preview-skip-<step>`、`preview-file-<file>`、`preview-canvas`、`preview-stage`、`preview-frame`、`preview-hot-reload`、`preview-empty`。

#### 区块 1：顶部服务与视口控制区（`border-b border-line px-3.5 py-2.5 flex flex-col gap-2.5`）
- **第 1 行（状态 + 胶囊地址栏 + 图标按钮）**：
  - 状态标识：`data-testid="preview-status"` 状态点（`size-2 rounded-full`，live 翠绿 `bg-trace-success` / replay 琥珀 `bg-trace-warning` / disconnected `bg-fg-faint`）+ 紧随其后的紧凑状态文案（`text-[12px] font-medium text-fg-muted`）。
  - 圆角胶囊地址栏容器：`flex min-w-0 flex-1 items-center rounded-xl border border-line bg-surface px-2.5 py-1.5 focus-within:border-accent-border`。
    - 内部 `<input data-testid="preview-url-input">` 占满主宽度，透明底无自带边框，`font-mono text-[12px] text-fg placeholder:text-fg-faint`。
    - 当 `state.detectedUrls.length > 0` 时，在地址栏右内侧嵌入紧凑的 `<select data-testid="preview-detected-select">`（只显示柔和下拉箭头与选中触发区，不再另占一行）。
  - 右侧两颗独立圆角图标按钮：`preview-refresh`（线性刷新 SVG）与 `preview-open-external`（线性外部打开 SVG），`rounded-lg p-1.5 text-fg-muted hover:bg-raised hover:text-fg`。
  - URL 校验错误（`preview-url-error`）以紧凑红字提示显示在地址栏下方。
- **第 2 行（视口分段器 + Auto reload 拨动开关 + Demo width + 说明）**：
  - 视口分段器：`role="group"` 包裹在 `flex items-center gap-0.5 rounded-xl bg-panel/90 p-0.5 border border-line/70` 中：
    - `auto` 按钮显示线性自适应框图标 + 文字（选中态 `bg-accent-tint text-accent-fg font-medium rounded-lg px-2 py-1`）；
    - `desktop` / `tablet` / `mobile` 按钮显示对应设备线性 SVG 图标（`aria-label` 与 `title` 保留原 i18n 文本，选中态同样 `bg-accent-tint text-accent-fg`）；
    - 缩放时紧随其后展示 `preview-scale-badge`（`rounded-md border border-line bg-surface px-1.5 py-0.5 font-mono text-[10px] tabular-nums text-fg-subtle`）。
  - `Auto reload` 开关：`<button data-testid="preview-auto-reload" role="switch" aria-checked={state.autoReload} aria-pressed={state.autoReload}>`，左侧显示 `Auto reload` 文案（`text-[11px] text-fg-muted`），右侧渲染胶囊拨动轨道（宽 30px 高 18px，开启为 `bg-accent-track` + 右移纯白圆钮，关闭为 `bg-line-strong` + 左移纯白圆钮）。
  - `Demo width` 按钮：圆角描边按钮（`rounded-xl border px-2.5 py-1 text-[11px] inline-flex items-center gap-1`），展开态 `border-accent-border bg-accent-tint text-accent-fg`，默认态 `border-line bg-surface text-fg-muted hover:bg-panel`。
  - 使用说明按钮（`preview-guide-toggle`）：轻量圆形/圆角 `?` 图标按钮（`aria-label` / `title` 保持 `t("app.preview.guide.button")`），开启态高亮 `bg-accent-tint text-accent-fg`。

#### 区块 2：播控、时间轴与步骤胶囊区（`steps.length > 0` 时渲染，`px-3.5 pt-2.5 pb-2 flex flex-col gap-2.5`）
- **第 1 行（播控 + 速度 + 步数 + Back to live）**：
  - 播放/暂停按钮（`preview-play`）：青蓝柔和胶囊（`rounded-xl bg-accent-tint text-accent-fg font-medium px-3 py-1 text-[12px] inline-flex items-center gap-1.5 border border-accent-border/50`），带线性播放/暂停 SVG 图标。
  - 速度下拉（`preview-speed`）：圆角描边下拉（`rounded-xl border border-line bg-surface px-2.5 py-1 text-[11px] text-fg-muted`）。
  - 右侧计数：等宽次级文案（`ml-auto font-mono text-[11px] tabular-nums text-fg-subtle`）。
  - `Back to live` 胶囊按钮（`preview-back-to-live`，`checkoutStep !== null` 时显示）：圆角白底描边胶囊（`inline-flex items-center gap-1.5 rounded-xl border border-line bg-surface px-2.5 py-1 text-[11px] font-medium text-fg hover:bg-panel shadow-2xs`），左侧带 `size-1.5 rounded-full bg-trace-success` 翠绿小圆点。
- **第 2 行（定制时间轴进度条）**：
  - 在一个相对定位轨道容器中叠加：
    1. 底层水平灰线（`h-0.5 bg-line`）与已走过进度段（`h-0.5 bg-accent-solid`，按当前步位置计算百分比）；
    2. 每个步骤对应一个节点圆点（已走过 `bg-accent-solid`，未到 `bg-surface border border-line-strong`）；
    3. 当前位置处渲染居中圆角方形滑块（`size-3.5 rounded-[4px] border-2 border-accent-solid bg-surface shadow-xs`）；
    4. 顶层透明原生 `<input data-testid="preview-progress" type="range" ...>` 覆盖全宽，保留全部键盘/拖拽/单测 `fireEvent.change` 语义。
- **第 3 行（步骤胶囊栏 + 文件芯片）**：
  - 横向可滚动步骤胶囊（`flex items-center gap-1.5 overflow-x-auto [scrollbar-width:none]`）：
    - 每项外框：`rounded-xl border px-2 py-1`，选中态 `border-accent-border bg-accent-tint text-accent-fg`，未选中态 `border-line bg-panel/60 text-fg-muted hover:bg-panel`，跳过态 `opacity-45`。
    - 按钮文本：`01` 两位补零序号（`font-mono text-[10px] opacity-60 mr-1`）+ 截断摘要；右侧内嵌简洁 `×` / `○` 跳过按钮（无硬竖线分隔，悬停高亮）。
  - 当前步的文件芯片（`currentFiles.length > 0` 时渲染）：紧凑圆角描边标签（`rounded-lg border border-line bg-surface px-2 py-0.5 font-mono text-[10px] text-fg-subtle hover:border-accent-border hover:text-accent-fg`）。

#### 区块 3：圆角矩形可视画面 & 状态变化气泡（`preview-canvas`）
- 画布外容器（`data-testid="preview-canvas"`）：`relative flex min-h-0 flex-1 flex-col overflow-auto bg-surface p-3.5`。
- 有 `liveUrl` 时：
  - 将 `preview-stage` 渲染为圆角矩形视框：`rounded-2xl overflow-hidden border border-line bg-surface shadow-sm`（在 `layout.scaled` 缩放模式与 `auto` 撑满模式下均保持 `rounded-2xl overflow-hidden` 和 `mx-auto` 居中）。
  - 视框右上角悬浮展开按钮（`data-testid="preview-canvas-expand"`）：`absolute right-2.5 top-2.5 z-10 flex size-8 items-center justify-center rounded-xl border border-line bg-surface/90 text-fg-muted shadow-sm backdrop-blur-sm transition-colors hover:bg-surface hover:text-fg`，点击调用 `state.toggleDemoWide()`，图标随 `state.demoWide` 在「展开/还原」间切换。
  - 状态变化气泡（`data-testid="preview-hot-reload"`）：位于视框左上角（避免与右上角展开按钮重叠），`pointer-events-none absolute left-2.5 top-2.5 z-10 flex max-w-[75%] items-center gap-1.5 rounded-full border border-line bg-surface/95 px-2.5 py-1 text-[11px] text-fg shadow-sm backdrop-blur-sm`，前缀 `size-1.5 rounded-full bg-trace-success` 翠绿圆点 + `Hot Reload` 粗体标签 + 截断文件名。
- 无 `liveUrl` 空态（`preview-empty`）：装入同规格 `rounded-2xl border border-dashed border-line bg-panel/40 p-5` 圆角卡片，进程列表项同样使用 `rounded-xl border border-line bg-surface px-3 py-2`。

## 4. 验证策略

1. **自动化单测**（在 `desktop/` 下执行）：
   - `npx vitest run src/themeContrast.test.ts src/components/ThreadSidebar.test.tsx src/components/ThreadDetailPanel.test.tsx src/components/LivePreviewPanel.test.tsx`
   - 完整桌面检查：`npm run typecheck && npm run test`
2. **视觉截图验收**：
   - 使用 `ui-screenshot` skill 分别在 Light 与 Dark 主题下截取侧栏与 LiveStage 视图，核对：
     - 浅色侧栏统一浅灰白底 + 青蓝选中行；
     - 右侧详情栏青蓝下划线 Tab；
     - LiveStage 控件两行排布、拨动开关、定制时间轴节点、步骤胶囊、状态气泡及 `rounded-2xl` 圆角矩形画布。
