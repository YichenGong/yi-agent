# 侧栏 Workspaces 区域、文件夹图标与搜索按钮改造设计

日期：2026-12-08
参考方案：`/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/test/yi-agent-ref/home-page/home-page.css`

## 1. 目标与约束

- **核心目标**：参照参考 CSS 方案，完善左侧栏的 Workspaces 区域层次、工作区文件夹图标以及默认收起的可切换搜索按钮布局。
- **功能不变原则**：不新增、不删除任何现有功能。仅把已有的搜索能力收敛到参考稿同款的「放大镜图标切换展开」交互，并把已有的浏览添加工作区（`onBrowse`）映射到标题行右侧图标。
- **语义色与无障碍**：全部使用语义 token（`text-fg` / `text-fg-muted` / `text-fg-subtle` / `bg-raised` 等），不写字面 `neutral` 色阶，保持 `themeTokens.test.ts`、`themeContrast.test.ts`、`sidebarSearchCss.test.ts`、`mobileLayout.test.ts`、`i18nCoverage.test.ts` 全部通过。

## 2. Workspaces 标题栏（`ThreadSidebar.tsx`）

- **位置**：紧跟顶部 `data-sidebar-top` 区块之后、工作区/会话列表之前。
  - 桌面端（`!isMobile`）：固定在滚动容器（`overflow-y-auto`）之外，滚动会话列表时标题栏与展开的搜索框始终停靠在列表上方。
  - 手机端（`isMobile`）：随列表一起放在滚动容器内，且搜索输入框保持默认展开，确保 `mobileLayout.test.ts` 的 44px 触控目标与 16px 字号规则以及手机端既有搜索体验不受影响。
- **结构（`data-workspaces-header`）**：
  - 左侧：次级小标题，文案 `t("sidebar.workspaces")`（英文 `Workspaces`，中文 `工作区`），样式 `text-xs font-medium text-fg-subtle select-none`。
  - 右侧：两颗紧凑的线性 SVG 图标按钮（`flex items-center gap-0.5`）：
    1. **搜索切换按钮**（仅桌面端显示；手机端搜索框常驻展开）：
       - 15×15px 线性放大镜图标（`viewBox="0 0 16 16"`，`stroke="currentColor"`）。
       - `aria-label={t("sidebar.toggleSearch")}`（避免与展开后的 `<input aria-label={t("sidebar.search")}>` 重名冲突），`aria-expanded={searchVisible}`，`title={t("sidebar.search")}`，`data-sidebar-search-toggle=""`。
       - 样式：`flex size-7 items-center justify-center rounded-md transition-colors`，当 `searchVisible` 为真时使用 `bg-raised text-fg`，否则 `text-fg-subtle hover:bg-raised/70 hover:text-fg`。
       - 点击切换 `searchOpen`：打开时自动 focus 搜索输入框；关闭时若 `query` 为空直接收起，若 `query` 非空同时清空 `query` 并收起。
    2. **添加工作区按钮**（桌面与手机均可用）：
       - 15×15px 线性文件夹+加号图标（`viewBox="0 0 16 16"`，`stroke="currentColor"`）。
       - `aria-label={t("sidebar.addWorkspace")}`，`title={t("sidebar.addWorkspace")}`，`data-sidebar-add-workspace=""`。
       - 点击直接调用 `onBrowse()`（复用现有原生目录选择器，不新增功能）。

## 3. 展开态搜索输入框

- **显示条件**：`const searchVisible = isMobile || searchOpen || query !== "";`
- **视觉与交互**：
  - 当 `searchVisible` 为真时渲染 `searchBar`（位于 Workspaces 标题栏正下方）。
  - 输入框左侧内嵌 14×14px 放大镜图标（`pointer-events-none text-fg-faint`），输入区留左内边距 `pl-7`、右内边距 `pr-7`（给自定义 `×` 清除按钮留位）。
  - 保留 `type="search"`、`aria-label={t("sidebar.search")}`、`className` 包含 `thread-search-input`（满足 `sidebarSearchCss.test.ts` 与既有搜索语义）。
  - 键盘 `Escape`：若 `query !== ""`，先清空 `query`；若桌面端且 `query === ""`，再按 `Escape` 收起搜索框（`setSearchOpen(false)`）。
  - 外部 `revealRequest` 清空 `query` 时，同步 `setSearchOpen(false)`。

## 4. 工作区文件夹行与图标

- **线性文件夹图标**：
  - 在 `renderGroupNode` 的组头行（`[data-ws-header]` 和 `[data-linked-child]`）内，折叠三角形按钮之后、目录名称之前，插入 15×15px 线性文件夹 SVG 图标（`aria-hidden="true"`，`data-workspace-folder-icon=""`）。
  - 主工作区（`!isChild`）使用标准文件夹线性轮廓图标，颜色 `text-fg-subtle`（缺失目录为 `text-fg-faint`）；附属根（`isChild`）同款缩小一档或更轻颜色 `text-fg-faint`。
- **排版与间距对齐参考稿**：
  - 将工作区标题行字号由 `text-base` 调整为 `text-[13px] font-medium`（参考稿中工作区名与列表项字号接近且略克制，视觉更轻盈），行样式带圆角与适度留白：`rounded-lg px-2 py-1.5`（附属根 `py-1`）。
  - 折叠按钮（`▸`/`▾`）保持原有独立点击热区、`aria-label` 与 `disabled={searching}` 行为，确保全部既有折叠/右键菜单/长按测试不变。

## 5. 国际化与测试

- `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `en/shell.ts` 新增 3 个键：
  - `sidebar.workspaces`: `"工作区"` / `"Workspaces"`
  - `sidebar.toggleSearch`: `"搜索开关"` / `"Toggle search"`
  - `sidebar.addWorkspace`: `"添加工作区"` / `"Add workspace"`
- 测试更新与新增：
  - `ThreadSidebar.test.tsx`：
    - 桌面端既有搜索用例在输入前先点击搜索切换按钮展开搜索框。
    - 新增用例：Workspaces 标题栏渲染与定位、默认隐藏桌面搜索框、点击搜索图标展开并聚焦、Escape 清空与二次 Escape 收起、点击添加工作区图标触发 `onBrowse`、每个工作区组头渲染文件夹图标。
  - 确认 `mobileLayout.test.ts`、`sidebarSearchCss.test.ts`、`themeTokens.test.ts`、`i18nCoverage.test.ts`、`npm run build` 全绿。
