# 首页视觉与布局改造设计

日期：2026-12-08
参考方案：`/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/test/yi-agent-ref/home-page/home-page.css`

## 1. 目标与约束

- **核心目标**：参照给定首页视觉方案，对桌面端整体壳层、语义色阶、空会话首页及输入卡片做视觉与布局改造。
- **功能不变原则**：不新增、不删除任何现有功能。保留搜索、置顶、工作区分组与附属根、看板、组长头像、多选批量操作、环境切换器、斜杠命令、附件与拖放、模型/推理档位选择、权限模式切换、审批弹窗/横幅、旁支会话、状态栏、右侧详情面板、主题切换、字号缩放及移动端抽屉布局。
- **主题原则**：双主题（深色默认 / 浅色）同步改造，保持现有默认主题与跟随系统逻辑不变；所有语义色继续通过 `themeTokens.test.ts` 与 `themeContrast.test.ts`（正文 >= 4.5:1、焦点环 >= 3:1、高亮注释/关键字 >= 4.5:1）。

## 2. 双主题语义色阶（`desktop/src/index.css`）

不引入字面色阶，全部通过语义 token 表达。新增 `--panel-top`（及 Tailwind 工具类 `bg-panel-top`）用于左侧栏顶部品牌 + 新建按钮区，还原参考稿中侧栏顶部略深、列表区略浅的冷灰层次。

### 浅色主题（`[data-theme="light"]`）

| Token | 色值 | 用途 |
|---|---|---|
| `--surface` | `#fefefe` | 主画布与输入卡片底色 |
| `--panel` | `#eef0f3` | 侧栏列表区、状态栏底色 |
| `--panel-top` | `#dfe1e8` | 侧栏顶部品牌与新建按钮区底色 |
| `--raised` | `#e4e6eb` | 悬浮、选中行、二级按钮底色 |
| `--line` | `#e2e4e9` | 轻分隔线 |
| `--line-strong` | `#cdd1da` | 卡片边框与控件边框（对 `--surface` < 3:1，满足焦点环反向门禁） |
| `--fg` | `#121417` | 主文字 |
| `--fg-muted` | `#525760` | 次级文字 |
| `--fg-subtle` | `#5a606a` | 辅助文字与焦点环 |
| `--fg-faint` | `#636973` | 占位符与最弱层级文字（在 `--raised` 上 >= 4.5:1） |

### 深色主题（`:root` 默认）

保持同构冷炭灰阶与单调层级：

| Token | 色值 | 用途 |
|---|---|---|
| `--surface` | `#0e1013` | 主画布与输入卡片底色 |
| `--panel` | `#16191e` | 侧栏列表区、状态栏底色 |
| `--panel-top` | `#1c2026` | 侧栏顶部品牌与新建按钮区底色 |
| `--raised` | `#242933` | 悬浮、选中行、二级按钮底色 |
| `--line` | `#262b34` | 轻分隔线 |
| `--line-strong` | `#39414f` | 卡片边框与控件边框（对 `--surface` < 3:1） |
| `--fg` | `#f3f5f8` | 主文字 |
| `--fg-muted` | `#b2b9c5` | 次级文字 |
| `--fg-subtle` | `#9ca5b3` | 辅助文字与焦点环 |
| `--fg-faint` | `#8f99a8` | 占位符与最弱层级文字（在 `--raised` 上 >= 4.5:1） |

说明：实现阶段以 `themeContrast.test.ts` 的实际 WCAG 对比度计算为准，如个别色值距边界过近，在同色相内微调亮度确保全部用例通过。

## 3. 通顶双栏壳层与侧栏结构

移除独立横贯全宽的 `<TitleBar />` 顶栏分割线，改为通顶左右分栏（macOS `titleBarStyle: "Overlay"` 下红黄绿交通灯落在左侧栏顶部）：

### 3.1 左侧栏顶部（`ThreadSidebar.tsx`）

- 最顶部放一层 `bg-panel-top border-b border-line` 区块：
  - 桌面端顶部保留 `h-9` 的 `data-tauri-drag-region` 净空条（类名为 `app-titlebar`，移动端由 `[data-mobile="true"] .app-titlebar { display: none }` 隐藏，避免与 iOS 安全区叠加）。
  - 其下展示品牌名 `Yi-Agent`（左对齐、`px-3 pb-2 text-base font-semibold tracking-tight text-fg select-none`，桌面端不遮挡交通灯）。
  - 若传入 `environmentSwitcher`，置于品牌名下方。
  - 其下放置「新建会话」按钮：满宽圆角卡片样式（`rounded-xl border border-line bg-surface/90 py-2 text-center text-sm font-medium text-fg shadow-2xs hover:bg-surface`），保留既有波纹动画与工作区下拉菜单。
- 下方列表区背景为 `bg-panel`：
  - 保留搜索框、置顶区、工作区分组与附属根、看板入口、组长头像、多选操作栏、底部设置齿轮与运行中状态跑马灯。
  - 列表项微调圆角（`rounded-lg`）与横向留白，选中态更克制柔和。

### 3.2 右侧主画布顶部（`App.tsx`）

- 顶部增加一条通顶透明拖拽条（`app-titlebar` + `data-tauri-drag-region`，高度 `h-9`，无底边框，融入 `bg-surface`；移动端隐藏）。
- 拖拽条右端放**会话详情面板开关**按钮（仅桌面端且 `sess.currentId` 非空时显示；按钮设 `data-tauri-drag-region="false"` 或独立定位确保可点击；保留原有 `aria-label={tr("app.aria.detailPanelToggle")}`、`aria-expanded={sess.panelOpen}` 与图标/点击逻辑，同时从 `StatusBar` 的 `actions` 中移除重复按钮）。

## 4. 右侧空会话首页与输入框形态

### 4.1 空会话态判定

在 `App.tsx` 中用纯派生布尔值 `isHomeEmpty` 判定，不引入新状态：

```ts
const isHomeEmpty =
  kanbanProject === null &&
  conversation.kind === "main" &&
  (current?.session.items.length ?? 0) === 0 &&
  !(isRemoteClient() && (syncing || syncError !== null)) &&
  approval === null;
```

其中 `syncing` / `syncError` 复用当前传给 `ChatView` 的同一份计算结果。

### 4.2 空会话首页布局

- 当 `isHomeEmpty` 为真时，主区中央渲染居中容器（`flex min-h-0 flex-1 flex-col items-center justify-center px-6 pb-12`）：
  1. `<HomeHero />`：展示 i18n 标语（中文 `开始构建你的想法`，英文 `Build your future.`），字号桌面 `text-[28px]`、窄屏 `max-md:text-2xl`，`font-medium tracking-tight text-fg mb-7`。
  2. 限宽容器（`w-full max-w-3xl`）依次承载 `composerFeedback`、`SessionErrorBanner`、`<MessageInput variant="home" ... />` 与 `DelegationWarningNotice`。
- 当 `isHomeEmpty` 为假时，走现有对话态：`ChatView` 占满 `flex-1` 滚动区域，下方依次渲染 `composerFeedback`、`SessionErrorBanner`、`<MessageInput variant="chat" ... />`、`DelegationWarningNotice`。
- `StatusBar` 始终常驻最底部。

### 4.3 `MessageInput` 双形态（`variant?: "chat" | "home"`）

- 缺省值 `"chat"`，保证全部既有单测与调用方零破坏。
- `variant="home"`：
  - 外层容器去掉 `border-t border-line bg-panel p-3`，改为 `relative w-full`（直接融入主画布）。
  - 内部卡片（`data-testid="composer-card"`）使用 `rounded-2xl border border-line-strong bg-surface shadow-sm transition-colors focus-within:border-fg-subtle`；textarea 内边距更舒展（`px-4 pt-3.5 pb-1`），工具栏 `px-3.5 pb-3`。
- `variant="chat"`：
  - 外层容器保持停靠底部，底色改为 `bg-surface px-4 pb-3 pt-2`（弱化厚重底栏感），内部卡片同步采用 `rounded-2xl border border-line-strong bg-surface shadow-xs`。
- 两个形态共用同一套输入、IME、斜杠命令弹窗、附件芯片、拖放高亮、模式切换、模型选择、中断/发送逻辑与 DOM 测试锚点。

## 5. 组件清单与边界

| 文件 | 变更 |
|---|---|
| `desktop/src/index.css` | 双主题冷灰语义 token + `--panel-top` / `--color-panel-top` |
| `desktop/src/components/HomeHero.tsx` | 新增：无状态空会话居中标语组件 |
| `desktop/src/components/ThreadSidebar.tsx` | 顶部通顶品牌与新建按钮区（`bg-panel-top`），列表圆角/间距微调 |
| `desktop/src/components/MessageInput.tsx` | 新增 `variant?: "chat" | "home"` 样式分支，统一圆角卡片语言 |
| `desktop/src/App.tsx` | 移除全宽 `<TitleBar />`，主区顶部透明拖拽条 + 右上角详情面板开关，接入 `isHomeEmpty` 居中首页布局 |
| `desktop/src/lib/i18n/messages/en/shell.ts` | 新增 `home.headline: "Build your future."` |
| `desktop/src/lib/i18n/messages/zh/shell.ts` | 新增 `home.headline: "开始构建你的想法"` |
| `desktop/src/components/TitleBar.tsx` / `TitleBar.test.tsx` | 若不再使用，清理或保留并同步测试（见实现计划） |

## 6. 移动端与测试验收

- **移动端**：`[data-mobile="true"]` 下的 `.app-titlebar { display: none }`、`.app-main { padding-top: 48px }`、安全区与抽屉行为完全保留，`mobileLayout.test.ts` 全绿。
- **单元测试**：
  - `themeContrast.test.ts`、`themeTokens.test.ts`（含新增 `--panel-top` 校验）
  - `i18nCoverage.test.ts`
  - `MessageInput.test.tsx`（补充 `variant="home"` 与 `variant="chat"` 渲染与交互用例）
  - `ThreadSidebar.test.tsx`（品牌区与新建按钮结构）
  - `App.test.tsx`（空会话展示 `HomeHero` + `variant="home"`；有消息时切回 `ChatView` + 底部 `variant="chat"`；详情面板开关位于右上角且可切换）
- **视觉验收**：使用 `ui-screenshot` 技能在 headless Chrome 截取浅色/深色主题下的首页空会话与对话态截图并目视确认。
