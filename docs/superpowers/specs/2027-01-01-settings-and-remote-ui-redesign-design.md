# 设置页面与远程访问页面视觉重设计规格

## 1. 背景与问题诊断

当前桌面端（`desktop/`）的设置弹窗、远程访问页面及独立配对页在视觉层级、排版对齐和组件一致性上存在明显割裂，整体观感粗糙：

1. **设置弹窗外壳局促、导航态不可辨（`desktop/src/components/SettingsDialog.tsx`）**
   - 弹窗尺寸为 `h-[70vh] w-[70vw] max-w-3xl rounded-lg`，在常规桌面分辨率下显得狭窄拥挤。
   - 左侧导航（`w-40 p-2`）为纯文字裸列表：无分类图标、**无选中底色或指示条**（仅依赖 `aria-selected:text-fg` 对比未选中 `text-fg-muted`，几乎看不出当前激活项）。
   - 顶栏仅显示极小的 `text-xs text-fg-subtle` “设置”字样和裸文本 `×`，未体现当前分类标题，缺少现代桌面设置窗的视觉重心。

2. **远程访问页是重灾区（`SettingsDialog.tsx` + `RemoteSettings.tsx` + `SettingsRemoteTab.tsx` + `PairingScreen.tsx`）**
   - **严重对齐断层**：`SettingsDialog.tsx` 将 `<RemoteSettings />` 与 `<SettingsRemoteTab />` 直接叠放在 `<div className="flex flex-col gap-6">` 中；`RemoteSettings` 自身**零内边距**（内容贴死弹窗左/右/上边缘），而下方的 `SettingsRemoteTab` 带有 `p-5`，导致上下两块内容左右错位 20px。
   - **`RemoteSettings.tsx`（SSH 远程服务器）**：服务器条目缺乏卡片层次与信息分组；「连接 / 添加文件夹 / 配置模型 / 编辑 / 删除」5 个按钮全部是同质裸边框 `border-line px-2 py-1 text-xs`，无 hover 反馈、无主次与危险态区分；状态圆点硬编码 `bg-emerald-500` / `bg-red-500`；表单输入框为 `bg-transparent` 且无聚焦态；无服务器时仅有一行裸灰字。
   - **`SettingsRemoteTab.tsx`（配对与中继）**：配对码+二维码、中继地址、已配对设备三个独立功能块平铺在单一 `<section>` 中，无卡片边界；二维码直接裸露在暗色面板上，缺少白色静区外框（深色主题下扫码识别率与观感均差）；配对码字号与排版松散；主操作按钮（「生成配对码」「保存」）采用弱描边灰字而非主按钮样式；输入框 `focus:outline-none` 无任何聚焦指示；错误提示硬编码 `text-red-400`。
   - **`PairingScreen.tsx`（独立配对页）**：主提交按钮与辅助按钮样式无主次，输入框无聚焦态，错误与离线提示硬编码 `text-red-400` / `text-amber-400`。

3. **其余设置子页视觉不统一**
   - `SettingsRuntimeTab.tsx` 与 `SettingsModelList.tsx` 已具备较好的卡片分组、左右分栏、主按钮（`bg-fg text-surface`）和焦点环，可作为视觉标杆。
   - 其余子页明显滞后：
     - `SettingsKanbanTab.tsx`：卡片底色 `bg-panel` 与弹窗背景 `bg-panel` 同色（零对比层次），错误提示用 `text-fg` 而非语义危险色。
     - `SettingsGeneralTab.tsx`：主题/语言分段控件缺少轨道背景与选中态立体感，「关于」区为裸文本。
     - `SettingsFeaturesTab.tsx`、`SettingsTagsTab.tsx`、`SettingsFlagsTab.tsx`：纯堆叠表单，无分组卡片，混用 `text-red-400`。
     - `SettingsMcpTab.tsx`、`SettingsModelsTab.tsx`：分别存在硬编码 `bg-emerald-500` 与 `amber-400/500`。
     - 各子页外层 padding 在 `p-0`、`p-4`、`p-5` 之间随意混用。

## 2. 设计目标与硬性约束

### 2.1 设计目标
- 建立一套统一的现代桌面设置视觉语言（对齐 macOS / Linear / Raycast 设置窗质感）：清晰的表面层次、克制的卡片分组、明确的主/次/危险按钮层级、一致的表单聚焦态。
- 重点彻底重塑 **设置弹窗外壳** 与 **远程访问全链路页面**（SSH 远程服务器、中继配对、已配对设备、独立配对页）。
- 将所有其余设置子页的容器间距、卡片底色、控件样式和语义色统一到同一套标准。

### 2.2 全局约束（不可违反）
- **样式技术栈**：严格使用项目现有的 Tailwind CSS v4（`desktop/src/index.css`）及语义 CSS 变量 token（`--surface`、`--panel`、`--panel-top`、`--raised`、`--line`、`--line-strong`、`--fg`、`--fg-muted`、`--fg-subtle`、`--fg-faint`、`--accent-solid`、`--trace-success`、`--trace-warning`、`--trace-danger`、`--trace-info`）。
- **禁止硬编码字面色阶**：在所有被修改的设置与远程组件中，禁止使用 `text-red-*`、`bg-red-*`、`bg-emerald-*`、`text-emerald-*`、`text-amber-*`、`bg-amber-*`、`border-amber-*` 等字面 Tailwind 色阶（二维码白色静区容器 `bg-white` 除外，因二维码对比度规范要求浅色静区）。
- **双主题对比度**：深色与浅色主题下均需视觉清晰，且 `desktop/src/themeContrast.test.ts` 必须保持通过。
- **零新增第三方依赖**：不安装图标库或 UI 组件库，所有图标使用轻量化内联 SVG（`width="15" height="15"` / `16`，`stroke="currentColor"`，`aria-hidden="true"`）。
- **i18n 规范**：不引入硬编码面向用户的中文或英文文案；如需新增提示文案，必须在 `desktop/src/lib/i18n/messages/zh/` 与 `en/` 同步补齐键值。
- **移动端挂点不可破坏**：`desktop/src/index.css` 的 `[data-mobile="true"]` 样式依赖 `.settings-shell`、`.settings-nav`、`.settings-body`、`.settings-header`、`.settings-panel`、`.settings-categories`、`[data-settings-backdrop]`、`[data-settings-category]`，这些类名与属性必须完整保留。
- **无障碍与既有测试契约不可破坏**：
  - 保留 11 个设置 Tab 的精确顺序、`id`、`aria-controls`、`aria-labelledby`、`role="tablist"`、`role="tab"`、`role="tabpanel"`、`aria-orientation`、键盘导航（`ArrowUp`/`ArrowDown`/`Home`/`End`）。
  - 图标必须带 `aria-hidden="true"`，避免污染按钮或 Tab 的 accessible name（如 `getByRole("tab", { name: "远程访问" })`）。
  - 保留 `data-settings-section="about"`、`data-settings-section="language"` 等测试定位属性，`role="alert"` / `role="status"`、`aria-pressed`、`aria-expanded` 等 ARIA 语义。

## 3. 详细设计

### 3.1 统一设置基础原语（`desktop/src/components/settings/SettingsPrimitives.tsx`）

新建轻量级原语模块，集中定义设置体系共享的布局容器、卡片、按钮、表单控件与语义提示组件，避免各 Tab 各自手写零散 class：

- **样式常量导出**：
  - `SETTINGS_INPUT_CLASS`：`w-full rounded-lg border border-line bg-surface px-3 py-1.5 text-sm text-fg placeholder:text-fg-subtle transition-colors focus:border-line-strong focus:outline-none focus:ring-2 focus:ring-fg-muted/20 disabled:opacity-50`
  - `SETTINGS_SELECT_CLASS`：与输入框同高同边框，包含清晰聚焦态。
  - `SETTINGS_BTN_PRIMARY`：`inline-flex items-center justify-center gap-1.5 rounded-lg bg-fg px-3.5 py-1.5 text-xs font-medium text-surface transition-opacity hover:opacity-90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 disabled:opacity-45`
  - `SETTINGS_BTN_SECONDARY`：`inline-flex items-center justify-center gap-1.5 rounded-lg border border-line-strong bg-raised/70 px-3 py-1.5 text-xs font-medium text-fg transition-colors hover:bg-raised focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 disabled:opacity-45`
  - `SETTINGS_BTN_GHOST`：`inline-flex items-center justify-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium text-fg-muted transition-colors hover:bg-raised/70 hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 disabled:opacity-45`
  - `SETTINGS_BTN_DANGER`：`inline-flex items-center justify-center gap-1.5 rounded-lg border border-trace-danger/35 bg-trace-danger/5 px-3 py-1.5 text-xs font-medium text-trace-danger transition-colors hover:bg-trace-danger/15 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-trace-danger/40 disabled:opacity-45`
  - 移动端触控增高通过 `isMobile ? "min-h-10 px-3.5 text-sm" : ""` 组合，兼容既有测试与 44px 触控需求。

- **布局与语义组件**：
  - `SettingsPageContainer`：统一设置子页外层容器（`p-6 space-y-6`，可选 `className` 与 `data-settings-page`）。
  - `SettingsSection`：标准卡片分组。props 包含 `title`、`description?`、`action?`、`children`、`className?`、`bodyClassName?`、`dataSection?`（映射到 `data-settings-section`）、`ariaBusy?`。外层包含精致的分组标题栏（标题 `text-xs font-semibold tracking-wide text-fg-muted` + 可选说明 `text-xs text-fg-subtle` + 右侧 `action`），主体包裹在 `rounded-xl border border-line bg-surface/55` 卡片容器内（与 `bg-panel` 弹窗底色形成清晰层次）。
  - `SettingsRow`：卡片内标准设置行（`@container flex flex-col gap-2.5 px-4 py-3.5 @md:flex-row @md:items-center @md:justify-between @md:gap-6`），左侧标题与说明，右侧控件。
  - `SettingsSegmentedControl<T>`：带轨道背景（`inline-flex rounded-lg border border-line bg-panel p-0.5`）与浮起选中态（`aria-pressed="true"` 时 `bg-raised text-fg font-medium shadow-xs`，未选中 `text-fg-muted hover:text-fg`）的分段切换器。
  - `SettingsBanner`：支持 `tone: "danger" | "warning" | "info" | "success"`，对应 `border-trace-*/35 bg-trace-*/10 text-trace-*`，支持 `role="alert" | "status"`。
  - `SettingsEmptyState`：统一空态容器（居中轻描边图标 + 主文案 + 可选副文案与操作按钮），替代干瘪单行灰字。
  - `SettingsSwitch`：语义化开关，开启态使用 `bg-trace-success`，关闭态使用 `bg-raised border border-line-strong`，彻底替代硬编码 `bg-emerald-500`。

### 3.2 设置弹窗外壳重设计（`desktop/src/components/SettingsDialog.tsx` + `SettingsIcons.tsx`）

- **弹窗尺寸与质感**：
  - 桌面端 `.settings-shell` 调整为 `h-[78vh] max-h-[760px] min-h-[520px] w-[86vw] max-w-4xl rounded-xl border border-line bg-panel shadow-2xl overflow-hidden`。
  - 移动端 `[data-mobile="true"] .settings-shell` 保持全屏铺满不变。
- **顶栏（`.settings-header`）**：
  - 高度与留白升级为 `px-5 py-3.5 border-b border-line bg-panel-top/60`。
  - 桌面端左侧显示「设置」与当前激活 Tab 的标题（如 `设置 / 远程访问`，主标题 `text-xs text-fg-subtle`，当前分类 `text-sm font-semibold text-fg`）；移动端一级/二级页逻辑保持不变。
  - 右侧关闭按钮升级为 28×28 圆角图标按钮（内联 SVG 叉号，`hover:bg-raised hover:text-fg`），完整保留 `aria-label={t("settings.close")}`。
- **左侧导航栏（`.settings-nav`）**：
  - 宽度扩至 `w-52 shrink-0 border-r border-line bg-panel-top/35 p-2.5`，支持独立纵向滚动（`overflow-y-auto`）。
  - 新建 `desktop/src/components/settings/SettingsIcons.tsx`，为全部 11 个分类提供风格统一的 15×15 线性内联 SVG 图标（`aria-hidden="true"`）：
    - `general`（滑块/齿轮）、`features`（闪光/模块）、`runtime`（终端/仪表）、`models`（芯片/神经网络）、`skills`（书本/技能）、`mcp`（插头/连接）、`websearch`（地球/搜索）、`remote`（服务器+无线）、`kanban`（看板三列）、`tags`（标签）、`flags`（旗帜/实验）。
  - 每个 Tab 按钮：`flex items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-[13px] transition-colors text-fg-muted hover:bg-raised/60 hover:text-fg aria-selected:bg-raised aria-selected:text-fg aria-selected:font-medium aria-selected:shadow-xs`。
  - 严格保持现有 11 个 Tab 的顺序、ID 和键盘导航行为。

### 3.3 远程访问页面重设计（重点）

#### A. 面板容器统一（`SettingsDialog.tsx`）
- 移除 `active === "remote"` 下的裸 `<div className="flex flex-col gap-6">`，改用 `<SettingsPageContainer>`（`p-6 space-y-6`）统一包裹 `<RemoteSettings />` 和 `<SettingsRemoteTab />`。
- `RemoteSettings` 与 `SettingsRemoteTab` 自身不再设置相互冲突的外层 padding，二者在视觉上完全左右对齐、间距一致。

#### B. SSH 远程服务器（`desktop/src/RemoteSettings.tsx`）
- 使用 `SettingsSection` 包裹，标题为既有 `settings.remote.title`，右上角放置 Primary 按钮「添加服务器」（`SETTINGS_BTN_PRIMARY`，含加号图标）。
- **状态胶囊（`StatusPill`）**：
  - 替换硬编码 `bg-emerald-500`/`bg-red-500` 为带语义背景与圆点的胶囊徽标：
    - `connected`：`bg-trace-success/12 text-trace-success border-trace-success/30` + `bg-trace-success` 圆点
    - `connecting`：`bg-trace-warning/12 text-trace-warning border-trace-warning/30` + `bg-trace-warning animate-pulse` 圆点
    - `error`：`bg-trace-danger/12 text-trace-danger border-trace-danger/30` + `bg-trace-danger` 圆点
    - `disconnected`：`bg-raised text-fg-subtle border-line` + `bg-fg-subtle` 圆点
- **服务器卡片列表**：
  - 每台服务器渲染为结构化卡片（`p-4`），上半区为服务器图标 + 名称 + 状态胶囊，副行等宽字体展示 `user@host:port`（有错误信息时下方以 `SettingsBanner` danger 展示）。
  - 下半区操作栏按使用频率和风险清晰分级：
    - 左侧主/常用操作：「连接」（未连接时用 `SETTINGS_BTN_PRIMARY`，已连接时展示可点击/禁用次态）、「添加文件夹」与「配置模型」（`SETTINGS_BTN_SECONDARY`）。
    - 右侧管理操作：「编辑」（`SETTINGS_BTN_GHOST`）与「删除」（`SETTINGS_BTN_DANGER`）。
  - 无服务器时使用 `SettingsEmptyState` 呈现带服务器图标的引导卡片。
- **添加/编辑服务器表单**：
  - 以带顶部微底色标题栏的卡片呈现，字段采用清晰的两列网格（如名称+地址、端口+用户名、SSH Key 路径单独成行），全部输入框采用 `SETTINGS_INPUT_CLASS`，底部右对齐「取消」（`SETTINGS_BTN_GHOST`）与「保存」（`SETTINGS_BTN_PRIMARY`）。表单错误使用 `SettingsBanner`。

#### C. 中继配对与已配对设备（`desktop/src/components/SettingsRemoteTab.tsx`）
将原先平铺在单一 `<section>` 的内容拆分为 3 个独立且层次清晰的 `SettingsSection` 卡片：

1. **配对新设备卡片**：
   - 使用 `@container` 响应式双栏布局（`@md:grid-cols-[1fr_auto] items-center gap-6 p-4`）：
     - 左栏：说明文案、大号 6 位配对码展示块（`rounded-lg border border-line bg-panel px-4 py-3 font-mono text-2xl font-semibold tracking-[0.28em] text-fg`）及剩余有效期胶囊，下方为 Primary 按钮「生成配对码」（`SETTINGS_BTN_PRIMARY`）。
     - 右栏：固定尺寸二维码卡片，有二维码时以**纯白静区外框**（`rounded-xl bg-white p-3 shadow-sm border border-line`）包裹 `h-40 w-40` 二维码图片；未生成时显示柔和虚线占位框（`rounded-xl border border-dashed border-line bg-panel/60 h-[184px] w-[184px]`），确保布局稳定不跳动。
   - 配对加载错误使用 `SettingsBanner`（`role="alert"`）。

2. **中继服务地址卡片**：
   - 采用 `SettingsRow` / 表单布局：清晰标签与说明 + `SETTINGS_INPUT_CLASS` 输入框 + `SETTINGS_BTN_SECONDARY`（或有未保存改动时 `SETTINGS_BTN_PRIMARY`）保存按钮。
   - 保存成功/失败提示使用 `SettingsBanner`（`role="status"` / `role="alert"`）。

3. **已配对设备卡片**：
   - 列表项使用 `divide-y divide-line` 分隔，每行左侧展示设备图标 + 设备名称 + 配对时间（`text-xs text-fg-subtle`），右侧为 `SETTINGS_BTN_DANGER`「撤销」按钮。
   - 无已配对设备时展示 `SettingsEmptyState`。

#### D. 独立配对页（`desktop/src/components/PairingScreen.tsx`）
- 居中卡片容器升级为 `w-full max-w-md rounded-2xl border border-line bg-panel p-6 shadow-xl`。
- 顶部增加简洁图标徽章与清晰标题/副标题层级。
- 6 位配对码输入框采用 `SETTINGS_INPUT_CLASS` 叠加 `text-center font-mono text-xl font-semibold tracking-[0.3em] py-2.5`。
- 中继地址与设备名称输入框统一使用 `SETTINGS_INPUT_CLASS`。
- 主按钮「连接 / 配对」升级为 `SETTINGS_BTN_PRIMARY w-full py-2.5 text-sm`，扫码/取消等辅助按钮使用 `SETTINGS_BTN_SECONDARY` / `SETTINGS_BTN_GHOST`。
- 彻底替换 `text-red-400`、`text-amber-400` 为 `SettingsBanner` 语义色。

### 3.4 其余设置子页视觉统一

在不改变任何业务逻辑与测试契约的前提下，将所有剩余设置子页对齐到同一套视觉规范：

- **`SettingsGeneralTab.tsx`**：
  - 使用 `SettingsPageContainer` + 3 个 `SettingsSection`（外观、语言、关于），保留 `data-settings-section="language"` 与 `data-settings-section="about"`。
  - 外观和语言切换升级为 `SettingsSegmentedControl`（保留 `aria-pressed`）。
  - 「关于」区使用 `SettingsRow` 整齐呈现版本等信息。
- **`SettingsFeaturesTab.tsx`**：
  - 使用 `SettingsPageContainer` + `SettingsSection` + `SettingsRow` 卡片化各项特性开关，错误提示改用 `SettingsBanner`（清除 `text-red-400`）。
- **`SettingsKanbanTab.tsx`**：
  - 使用 `SettingsPageContainer`，各卡片底色从 `bg-panel` 统一改为 `bg-surface/55` 拉开与弹窗背景的层次；统计数字区采用清晰的 KPI 双列格；所有错误提示从 `text-fg` 改为 `SettingsBanner`（`tone="danger"`）；按钮与输入框接入统一原语。
- **`SettingsTagsTab.tsx` & `SettingsFlagsTab.tsx`**：
  - 使用 `SettingsPageContainer` + `SettingsSection`，列表项 `divide-y divide-line` 卡片化，输入框/按钮接入原语，清除所有 `text-red-400`。
- **`SettingsMcpTab.tsx`、`SettingsModelsTab.tsx`、`SettingsSkillsTab.tsx`、`SettingsWebSearchTab.tsx`、`SettingsRuntimeTab.tsx`**：
  - 统一外层容器 padding 为 `p-6`（或接入 `SettingsPageContainer`），消除 `p-4`/`p-5` 混用。
  - `SettingsMcpTab.tsx` 的开关改用语义色 `bg-trace-success`（清除 `bg-emerald-500`）。
  - `SettingsModelsTab.tsx` 的无默认模型警告横幅改用 `SettingsBanner`（`tone="warning"`，清除 `border-amber-500/40 bg-amber-500/10 text-amber-400`），错误提示统一语义危险色。

## 4. 验证与验收标准

1. **单元测试与类型/构建全绿**：
   - `cd desktop && npm test` 全量通过（包含 `SettingsDialog.test.tsx`、`RemoteSettings.test.tsx`、`SettingsRemoteTab.test.tsx`、`PairingScreen.test.tsx`、`themeContrast.test.ts` 及所有设置子页单测）。
   - `cd desktop && npm run build` 类型检查与 Vite 构建无报错。
2. **语义色静态检查**：
   - 在 `desktop/src/RemoteSettings.tsx`、`desktop/src/components/Settings*.tsx`、`desktop/src/components/PairingScreen.tsx`、`desktop/src/components/settings/*.tsx` 中检索 `(text|bg|border)-(red|emerald|amber|green|yellow)-`，结果为 0 处。
3. **双主题与响应式视觉验证**：
   - 借助 headless Chrome 截图工具或在浏览器预览中检查深色主题（dark）和浅色主题（light）下的设置弹窗（通用、远程访问、看板、功能）以及配对页：
     - 侧栏选中项清晰可见，顶栏展示当前分类标题。
     - 远程访问页上下两块（SSH 服务器 + 中继配对）完全左对齐，无错位。
     - 二维码在深/浅主题下均有清晰纯白静区外框。
     - 按钮主次分明，危险按钮视觉可辨，所有输入框聚焦态清晰。
     - 移动端 `[data-mobile="true"]` 布局与触控区域无回归。
