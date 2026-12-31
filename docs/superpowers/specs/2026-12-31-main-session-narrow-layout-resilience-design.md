# 主会话窄视口与侧边栏挤压场景下的布局缩放与文字防遮挡设计

**日期**：2026-12-31
**状态**：待实施

---

## 1. 背景与问题诊断

当外部窗口缩小、尤其是同时打开左侧会话侧边栏与右侧详情面板（含文件分栏、实时预览、副会话等）时，主会话画面会出现明显的缩放异常、内容被裁切、以及文字被其他元素遮挡或重叠的现象。

经过全链路代码审计，根因由**三层问题叠加**而成：

### 1.1 第一层：三栏外壳缺少共享宽度预算，主会话区可被压缩至极窄甚至归零

- Tauri 桌面窗口最小宽度为 `900px`（`desktop/src-tauri/tauri.conf.json:19`、`desktop/src-tauri/src/window.rs:10-21`；小工作区或 Web 场景可进一步缩至 `768px`）。
- 主外壳 `MainLayout.tsx:1096` 水平排布三列：
  - 左侧栏 `ThreadSidebar`（`MainLayout.tsx:1117`、`ThreadSidebar.tsx:2651`）：`shrink-0`，范围 `200–480px`（默认 `256px`），**无任何视口安全上限**。
  - 主会话列 `.app-main`（`MainLayout.tsx:1174`）：`min-w-0 flex-1`，**无任何最小宽度保护**。
  - 右侧详情栏 `ThreadDetailPanel`（`ThreadDetailPanel.tsx:612`）：`shrink-0`，范围 `260–960px`（默认 `360px`），文件分栏或预览演示会自动加宽到 `640px`（`ThreadDetailPanel.tsx:70,78,368-374`）。其 `viewportSafeWidth`（`ThreadDetailPanel.tsx:98-107`）仅按**整窗宽度的 60%** 钳制，**完全没有扣除左侧栏宽度**。

在典型窗口尺寸下，主会话实际剩余宽度推演如下：

| 视口宽度 | 左侧栏 | 右侧栏 | 主区剩余 | 现象 |
|---:|---:|---:|---:|---|
| 900px | 256px | 关闭 | 644px | 正常 |
| 900px | 256px | 默认 360px | **284px** | 偏窄，多处组件开始裁切/重叠 |
| 900px | 256px | 自动加宽 540px | **104px** | 严重挤压，文字大面积被裁切 |
| 900px | 480px（最大） | 默认 360px | **60px** | 几乎不可用 |
| 900px | 480px | 自动加宽 540px | **0px（溢出 120px）** | 主区归零，右栏被推出视口 |
| 768px | 256px | 自动加宽 460px | **52px** | 桌面断点边界处崩坏 |

此外，移动端抽屉直接继承桌面端持久化的 `style={{ width }}`（`ThreadSidebar.tsx:2652`），若此前保存过 `480px`，在手机 `390px` 视口下抽屉会超出屏幕并被 `body overflow:hidden` 裁切。

### 1.2 第二层：主会话内容区静默横向裁切、固定列宽与绝对定位浮层遮挡文字

1. **静默横向裁切与视口断点错配**：
   - `ChatView.tsx:2347` 使用 `overflow-x-hidden` 与固定 `px-4`，且 `md:[scrollbar-gutter:stable_both-edges]` 绑定整窗视口断点 `md:`（`>= 768px`），桌面端无论主区被挤得多窄都恒占 `32px + 12px = 44px` 横向边距，且任何子元素溢出均被静默裁掉。
2. **气泡与文本缺少断词/截断保护**：
   - 用户气泡（`ChatView.tsx:249`）只有 `whitespace-pre-wrap` 无 `break-words` / `overflow-wrap: anywhere`，长 URL/路径/token 溢出后被裁；内联链接（`UserMessageText.tsx:29-35`）同理。
   - 用户气泡附件 chip（`ChatView.tsx:258`）、来信气泡 `@ project` 与附件 chip（`IncomingSessionBubble.tsx:146-169`）、通知胶囊（`ChatView.tsx:213-224`）及 retrying 提示（`ChatView.tsx:2488`）均缺 `max-w-full` / 截断 / 断词。
   - 展开态推理块（`ReasoningBlock.tsx:353`）缺 `break-words`。
   - 行内 KaTeX 公式（`index.css:1079`）无横向溢出处理，长 `$...$` 公式因 KaTeX 默认 `white-space: nowrap` 溢出后被 `overflow-x-hidden` 永久裁掉。
3. **固定列宽与 `shrink-0` 导致文字重叠或挤出卡片**：
   - `ToolCallCard.tsx:266` 工具名 `shrink-0`，长 MCP 工具名把摘要压到 0 并把右侧状态徽标顶出卡片；结果 `<pre>`（`:341`）缺 `overflow-x-auto` / `break-words`。
   - `HelpCard.tsx:44` 命令列固定 `w-[8.5rem] shrink-0 whitespace-nowrap`，长命令（如 `/persistent [on|off]`）直接越过 `gap-3` **覆盖到右侧说明文字上**。
   - `ContextCard.tsx:160-180` 明细行右侧三列固定宽度 + 间距共占用 `234px`，窄主区下标签列被压到仅剩约 `10px`；标题行（`:197`）无 `flex-wrap`。
   - `ApprovalBanner.tsx:39` Jump 按钮长工具名无截断。
4. **悬浮控件覆盖正文**：
   - `SearchBar.tsx:49,67`（挂载于 `MainLayout.tsx:1525`）绝对定位在转录区右上角且固定 `w-40`（总宽 `300–340px`），既覆盖第一行正文，又在窄主区向左越界裁切。
   - `ScrollToBottomButton.tsx:47` 固定 `40×40` 悬浮右下角，在窄主区遮挡右下角 20% 宽度的正文。
   - `TurnMilestoneRail.tsx:439` 在 `leftSlack = 48–51px` 临界区间内右缘可压入正文列 `2px`。

### 1.3 第三层：状态栏、输入区芯片及弹出菜单缺少窄容器收口

- `StatusBar.tsx:361-472` 无 `min-w-0` / `overflow-hidden`，左侧远程徽标与右侧用量组均 `shrink-0 whitespace-nowrap`，主区变窄时内容直接溢出画到右栏上方或将路径压没；`index.css:601` 注释口径也与实际 `minWidth: 900` 不一致。
- `UsagePanel.tsx:62` 固定 `w-64` + `right-4`，窄主区向左越界。
- `ModelPicker.tsx:328,350,394,415`、`ModeChip.tsx:118,155`、`SlashPopup.tsx:30-38` 下拉菜单与错误提示缺最大宽度与截断约束。
- `AttachmentChips.tsx:103,123,131` 单 chip 缺 `max-w-full` 且移除按钮负偏移容易重叠；`QuoteChips.tsx:49` 固定 `max-w-[18rem]` 大于极窄卡片内宽。
- `MessageInput.tsx` 与 `HomeHero.tsx` 的响应断点仍依赖整窗 `max-md:`，桌面端侧栏挤窄主区时不触发。

---

## 2. 设计目标与非目标

### 2.1 设计目标

1. **主会话区最小宽度保障**：桌面端三栏引入共享宽度预算，主会话列保底 `MIN_MAIN_WIDTH = 360px`（视口本身小于 `360px` 时侧栏退让为 0）；双栏同时打开或缩小窗口时按确定规则平滑让步，绝不把主区压至归零或把右栏推出视口；临时钳制**不覆盖**持久化用户宽度偏好，拉宽窗口后自动恢复。
2. **移动端抽屉安全边界**：移动端侧栏抽屉宽度受视口约束，不因继承桌面持久化 `480px` 而在手机屏幕上溢出裁切。
3. **主会话容器查询**：在 `.app-main` 启用 CSS 容器查询（`@container/main`），让内边距、滚动条留白、卡片列宽、输入工具栏与首页标题响应主区自身宽度，而非整窗视口宽度。
4. **文字零遮挡与零静默裁切**：在主区宽度 `320px–650px`（及移动端宽度）下，正文、气泡、链接、行内/块级公式、工具卡片、结构化卡片、搜索栏、滚到底按钮、状态栏与输入区浮层均不出现文字被覆盖、相互重叠或被容器静默裁掉的情况。

### 2.2 非目标

- 不修改 Tauri 窗口配置中的 `minWidth: 900` 与 `window.rs` 最小尺寸逻辑。
- 不改变 `ReasoningBlock` 折叠态的跑马灯单行滚动语义（保持 `test:browser:reasoning-marquee` 既有行为），仅补齐展开态长词断行保护。
- 不重构全局 `--font-scale` 体系或 `InferencePanel` 图表组件。
- 不改变宽屏（如 `1280px` 及以上、总宽度未超预算时）的既有视觉布局与默认尺寸。

---

## 3. 详细设计

### 3.1 模块 A：三栏共享宽度预算引擎

#### 3.1.1 纯函数：`desktop/src/lib/layoutWidthBudget.ts`

新增独立、无副作用的纯函数模块，统一管理桌面端水平三栏的宽度分配：

```ts
export const MIN_MAIN_WIDTH = 360;
export const DETAIL_VIEWPORT_SAFETY_RATIO = 0.6;

export interface DesktopLayoutBudgetInput {
  /** 当前窗口视口宽度（px）；非有限数或 <= 0 时视为未知，原样返回期望宽度。 */
  viewportWidth: number;
  sidebarOpen: boolean;
  desiredSidebarWidth: number;
  detailOpen: boolean;
  desiredDetailWidth: number;
}

export interface DesktopLayoutBudgetResult {
  sidebarWidth: number;
  detailWidth: number;
  mainWidth: number;
}
```

分配规则（当 `viewportWidth` 为有效正有限数时）：

1. **预算计算**：
   - `railBudget = Math.max(0, viewportWidth - MIN_MAIN_WIDTH)`
   - `detailHardCap = Math.floor(viewportWidth * DETAIL_VIEWPORT_SAFETY_RATIO)`
2. **双栏均关闭**：`{ sidebarWidth: 0, detailWidth: 0, mainWidth: viewportWidth }`。
3. **仅左侧栏打开**：
   - `sidebarWidth = Math.min(desiredSidebarWidth, railBudget)`
   - `mainWidth = viewportWidth - sidebarWidth`
4. **仅右侧栏打开**：
   - `detailWidth = Math.min(desiredDetailWidth, detailHardCap, railBudget)`
   - `mainWidth = viewportWidth - detailWidth`
5. **左右双栏同时打开**：
   - 先对右栏施加单栏视口比例上限：`cappedDetail = Math.min(desiredDetailWidth, detailHardCap)`。
   - 若 `desiredSidebarWidth + cappedDetail <= railBudget`：双方均满足期望，直接返回 `{ sidebarWidth: desiredSidebarWidth, detailWidth: cappedDetail, mainWidth: viewportWidth - desiredSidebarWidth - cappedDetail }`。
   - 若超出 `railBudget`：
     - **常规桌面压缩**（`railBudget >= MIN_SIDEBAR_WIDTH + MIN_PANEL_WIDTH`，即 `railBudget >= 460` / `viewportWidth >= 820`，覆盖所有 Tauri 窗口）：
       - 先各保底最小宽度：`baseLeft = MIN_SIDEBAR_WIDTH`（200）、`baseRight = MIN_PANEL_WIDTH`（260），剩余弹性空间 `extra = railBudget - 460`。
       - 计算各自超额需求：`leftNeed = Math.max(0, desiredSidebarWidth - baseLeft)`、`rightNeed = Math.max(0, cappedDetail - baseRight)`。
       - 若 `leftNeed + rightNeed === 0`：取 `{ sidebarWidth: baseLeft, detailWidth: baseRight }`。
       - 否则按超额需求等比分配 `extra`：
         `leftExtra = Math.min(leftNeed, Math.round((extra * leftNeed) / (leftNeed + rightNeed)))`
         `rightExtra = Math.min(rightNeed, extra - leftExtra)`
         `sidebarWidth = baseLeft + leftExtra`，`detailWidth = baseRight + rightExtra`。
     - **极端窄桌面压缩**（`railBudget < 460`，例如 Web 端 `768–819px`）：
       - 按最小宽比 `200 : 260` 分配 `railBudget`：
         `sidebarWidth = Math.floor((railBudget * MIN_SIDEBAR_WIDTH) / (MIN_SIDEBAR_WIDTH + MIN_PANEL_WIDTH))`
         `detailWidth = railBudget - sidebarWidth`
       - 保证 `sidebarWidth + detailWidth === railBudget`，主区仍稳稳保留 `MIN_MAIN_WIDTH = 360px` 且绝不溢出视口。

改造后的宽度推演验证：

| 视口 | 左期望 | 右期望 | 左实际 | 右实际 | 主区实际 | 备注 |
|---:|---:|---:|---:|---:|---:|---|
| 1280px | 256 | 640（文件分栏） | 256 | 640 | **384px** | 宽屏完全不变 |
| 900px | 256 | 360（默认） | 229 | 311 | **360px** | 此前 284px，现保底 360px |
| 900px | 256 | 640（文件分栏） | 213 | 327 | **360px** | 此前 104px，现保底 360px，目录树自动转抽屉 |
| 900px | 480 | 640 | 240 | 300 | **360px** | 此前 0px 且溢出 120px，现彻底消除 |
| 768px | 256 | 640 | 177 | 231 | **360px** | 此前 52px，现保底 360px |

#### 3.1.2 单向数据流接线

- `sidebarWidth.ts` 已存在 `publishSidebarWidth` / `subscribeSidebarWidth`（实时广播左侧栏用户期望宽度）。
- 在 `panelWidth.ts` 中新增完全对称的 `publishPanelDesiredWidth` / `currentPanelDesiredWidth` / `subscribePanelDesiredWidth` / `resetPanelDesiredWidthForTest`，由 `ThreadDetailPanel` 发布当前期望宽度（`autoWide` 激活时为 `Math.max(width, DEMO_PREVIEW_WIDTH / SPLIT_FILE_PANEL_WIDTH)`，否则为持久化 `width`）。
- `MainLayout` 监听 `window.resize` 维护 `viewportWidth`，通过 `useSyncExternalStore` 订阅左右两栏期望宽度，调用 `computeDesktopLayoutWidths` 计算出 `{ sidebarWidth, detailWidth }`：
  - 将 `effectiveWidth={budget.sidebarWidth}` 传给 `ThreadSidebar`（桌面端渲染 `<aside style={{ width: effectiveWidth ?? width }}>`；拖拽时以当前实际宽度为起点、以用户期望写入 `saveSidebarWidth`，不因窗口缩窄而破坏持久化偏好）。
  - 将 `effectiveWidth={budget.detailWidth}` 传给 `ThreadDetailPanel`（未传该 prop 时回退保留既有 `viewportSafeWidth` 计算，确保所有独立渲染 `ThreadDetailPanel` 的单测继续兼容；传入时直接作为 `effectiveWidth`，驱动 `isDrawerMode` 与 `clampedTreeWidth`）。
- **外壳防溢出与移动端抽屉修复**：
  - `MainLayout.tsx:1096` 横向主行补 `overflow-x-hidden`。
  - `MainLayout.tsx:1174` `.app-main` 补 `@container/main overflow-x-hidden`。
  - `ThreadSidebar.tsx:2652` 在 `isMobile` 时改为 `style={{ width: `min(${width}px, 85vw)` }}`，`index.css:567` `.app-sidebar` 补 `max-width: 100vw`。
  - 修正 `index.css:601` 注释中的“最小 800px”为“最小 900px”。

---

### 3.2 模块 B：主会话内容区容器查询与文字防裁切/防重叠

1. **`ChatView` 滚动区与消息气泡**：
   - `ChatView.tsx:2347`：改为默认紧凑内边距 `px-2.5`，在主区宽于 `520px` 时恢复宽裕排版与双侧滚动条留白：`px-2.5 @[520px]/main:px-4 @[520px]/main:[scrollbar-gutter:stable_both-edges]`（保留普通块级滚动容器，不加 `flex-col`，遵守 WKWebView 布局约束）。
   - `ChatView.tsx:249` 用户气泡：补 `min-w-0 break-words [overflow-wrap:anywhere]`；`:258` 附件 chip 补 `max-w-full min-w-0 truncate`。
   - `UserMessageText.tsx:29-35`：内联链接补 `[overflow-wrap:anywhere]`。
   - `ChatView.tsx:213-224` 通知胶囊 & `:2488` retrying 提示：补 `max-w-full break-words`。
   - `IncomingSessionBubble.tsx:146-169`：`@ project` chip 与附件 chip 补 `max-w-full truncate`。
2. **行内数学公式防裁切**：
   - `desktop/src/index.css:1079`：对 `.prose .katex` 增加 `max-width: 100%; overflow-x: auto; overflow-y: hidden; display: inline-block; vertical-align: middle;`（`.prose .katex-display > .katex` 保持 `display: block` / `white-space: nowrap` 不受影响），确保超长行内 `$...$` 公式可在自身盒内横向滚动而非被 `overflow-x-hidden` 永久裁掉。
3. **工具调用卡片、推理块与审批横幅**：
   - `ToolCallCard.tsx:266`：工具名去掉硬 `shrink-0`，有摘要时使用 `min-w-0 max-w-[55%] truncate`，无摘要时使用 `min-w-0 flex-1 truncate`，保证右侧状态徽标与生成中 token 永不被挤出卡片。
   - `ToolCallCard.tsx:341`：结果 `<pre>` 补齐 `overflow-x-auto break-words`。
   - `ReasoningBlock.tsx:353`：展开态补 `break-words [overflow-wrap:anywhere]`。
   - `ApprovalBanner.tsx:28` 补 `flex-1`；`:39` Jump 按钮补 `max-w-full truncate`。
4. **结构化信息卡片（`HelpCard` / `ContextCard` / `UsageCard` / `ConfigCard`）**：
   - `HelpCard.tsx:44,69`：命令列改为 `min-w-[8.5rem] max-w-full break-words`（去掉导致压到说明文字上的固定 `w-[8.5rem] shrink-0 whitespace-nowrap`），行容器加 `flex-wrap gap-x-3 gap-y-0.5`；详情标签列使用 `w-20 @[480px]/main:w-24 shrink-0`。
   - `ContextCard.tsx:160-180,197`：标题行加 `flex-wrap`；明细行外层加 `flex-wrap gap-x-2 gap-y-0.5 @[460px]/main:flex-nowrap @[460px]/main:gap-3`，标签列加 `min-w-[7rem] flex-1`，右侧三项数值包在 `ml-auto flex shrink-0 items-baseline gap-2 @[460px]/main:gap-3` 中，使窄主区下自动折为两行而非把标签压成 `10px`。
   - `ContextCard.tsx:138`、`UsageCard.tsx:30,43,61,65`、`ConfigCard.tsx:139` 标签列改为 `w-20 @[480px]/main:w-24 shrink-0`，行容器增加 `min-w-0`。

---

### 3.3 模块 C：主会话浮层与悬浮控件避让正文

1. **`SearchBar` 不再覆盖正文且不向左越界**：
   - 将 `SearchBar` 从转录区 `absolute right-3 top-3` 浮层改为转录区顶部文档流行（位于 `MainLayout.tsx` 中 `ChatView` 上方、`shrink-0 border-b border-line bg-panel px-3 py-1.5`），内部右对齐弹性容器 `ml-auto flex w-full max-w-sm items-center gap-2`，输入框改为 `min-w-0 flex-1 bg-transparent text-sm`（移除固定 `w-40`）。
   - 效果：在任何宽度下均 **0 遮挡第一行正文**，且在 `360px` 窄主区下输入框自适应收缩、不裁切左侧字符。
2. **`ScrollToBottomButton` 窄主区缩小与底部缓冲**：
   - `ScrollToBottomButton.tsx:47`：在 `@max-[480px]/main` 下缩小为 `h-8 w-8 right-3 bottom-3`（宽主区维持 `h-10 w-10 right-5 bottom-4`）。
   - `ChatView.tsx:2354` 内容列底部保持足够缓冲区（`pb-10`），避免用户接近底部阅读最后一行文字时被按钮遮住。
3. **`TurnMilestoneRail` 边界修正**：
   - `TurnMilestoneRail.tsx:439`：轨道容器实际宽 `36px`（`px-1.5` + `w-6`），将 `railLeftPx` 修正为 `Math.max(4, Math.min(Math.floor((leftSlack - 36) / 2), leftSlack - 36))`，确保 `leftSlack >= 48` 时轨道右缘严格 `<= leftSlack`，不压入正文。

---

### 3.4 模块 D：状态栏、输入区与弹出菜单窄宽收口

1. **`StatusBar` 窄主区防溢出**：
   - `StatusBar.tsx:361`：根容器补 `min-w-0 overflow-hidden`，响应主区容器宽度：`px-2.5 gap-2 @[520px]/main:px-4 @[520px]/main:gap-3`。
   - `:380-390` 远程环境徽标：外层改为 `min-w-0 shrink`（而非硬 `shrink-0`），括号内的 `(host)` 段增加 `hidden @[560px]/main:inline`（保留外层 `title` 悬浮显示完整 host）。
   - `:400` 右侧组：加 `min-w-0 shrink overflow-hidden gap-2 @[520px]/main:gap-3`，确保绝不顶出状态栏边界覆盖右栏。
2. **输入区与芯片**：
   - `MessageInput.tsx:1481,1514` 与 `HomeHero.tsx:13`：在既有 `max-md:` 基础上同步增加 `@max-[480px]/main:` 容器变体，使桌面窄主区与移动端获得一致的紧凑排版。
   - `AttachmentChips.tsx:103,123,131`：单 chip 补 `max-w-full min-w-0`，文件名改 `min-w-0 flex-1 max-w-[11rem] truncate`，移除按钮由 `-right-1.5 -top-1.5` 收敛至 `-right-1 -top-1` 且行容器维持 `gap-2.5`，避免与相邻 chip 重叠。
   - `QuoteChips.tsx:49`：改 `max-w-[min(18rem,100%)]`。
3. **弹出菜单边界约束**：
   - `UsagePanel.tsx:62`：补 `max-w-[calc(100%-2rem)]`。
   - `ModelPicker.tsx:328,394`：菜单补 `max-w-[min(20rem,calc(100vw-2rem))]`，菜单项内文字加 `truncate`；`:350,415` 错误提示补 `max-w-full break-words`。
   - `ModeChip.tsx:118,155`：按钮补 `min-w-0 max-w-full truncate`，菜单补 `max-w-[calc(100vw-2rem)]`。
   - `SlashPopup.tsx:30-38`：命令段补 `min-w-0 max-w-[60%] shrink-0 truncate`，避免长 usage 将说明挤出弹窗。

---

## 4. 验证策略

1. **单元测试（Vitest）**：
   - 新增 `desktop/src/lib/layoutWidthBudget.test.ts`：覆盖 `1280` / `900` / `820` / `768` / `320` / `0` / `NaN` 视口下的无栏、单左栏、单右栏、双栏默认、双栏自动加宽、双栏超限等所有分支，并断言 `sidebarWidth + detailWidth + mainWidth === viewportWidth` 且 `mainWidth >= Math.min(viewportWidth, MIN_MAIN_WIDTH)`。
   - 新增/更新 `desktop/src/lib/panelWidth.test.ts`：覆盖 `publishPanelDesiredWidth` / `subscribePanelDesiredWidth`。
   - 更新组件单测：`ThreadDetailPanel.test.tsx`、`ThreadSidebar.test.tsx`、`ChatView.test.tsx`、`ToolCallCard.test.tsx`、`HelpCard.test.tsx`、`ContextCard.test.tsx`、`SearchBar.test.tsx`、`StatusBar.test.tsx`、`AttachmentChips.test.tsx`、`TurnMilestoneRail.test.tsx`。
2. **构建与浏览器自动化回归**：
   - `cd desktop && npm test && npm run build`
   - `cd desktop && npm run test:browser:session-view && npm run test:browser:composer-alignment && npm run test:browser:reasoning-marquee`
3. **视觉截图验收**：
   - 使用 `ui-screenshot` 在窄视口下抽检 `session-view` 等 fixture，确认文字无遮挡、无重叠、无静默裁切。
