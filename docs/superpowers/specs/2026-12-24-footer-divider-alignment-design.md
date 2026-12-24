# 侧栏底栏与主会话状态栏分隔线对齐设计说明

- 日期：2026-12-24
- 范围：`desktop` 前端左侧会话侧栏底栏（`ThreadSidebar`）与右侧主会话底栏（`StatusBar`）

## 1. 背景与调研结论

桌面端窗口底部左右相邻的两块底栏分别为：
- **左侧**：`ThreadSidebar` 底部设置区（`desktop/src/components/ThreadSidebar.tsx:2760`），使用 `border-t border-line p-2`。
- **右侧**：`StatusBar` 窗口级状态栏（`desktop/src/components/StatusBar.tsx:207`），使用 `app-statusbar relative flex items-center gap-3 border-b border-line bg-panel px-4 py-2 text-xs text-fg-muted`。

### 错位原因（实测与盒模型拆解）

在 `box-sizing: border-box`、`--font-scale: 1` 下：

| 维度 | 左侧侧栏底栏（`ThreadSidebar`） | 右侧底栏（`StatusBar`） |
|---|---|---|
| 顶部边框 | `border-t border-line`（真实 1px 顶部线） | **缺失**（原为 `border-b border-line`，落在窗口最底边；视觉上仅靠 `bg-panel` 与上方 `bg-surface` 的色差形成界线） |
| 上下内边距 | `p-2`（8px + 8px） | `py-2`（8px + 8px） |
| 边框占位 | 1px | 1px |
| 内容区高度 | 24px（设置按钮 `p-1` + `size-4`）；`UpdateButton` 显示时为 26px | 默认 16px（`text-xs` 行高）；SSH 徽章或「重新配对」按钮出现时为 22px；随字体档位 small/standard/large 在 15px/16px/18px 之间波动 |
| 总高度（顶缘距窗口底） | **41px**（无更新按钮）/ **43px**（有更新按钮） | **33px**（默认）/ **39px**（带徽章或按钮） |

结论：
1. **高度不一致**：默认状态下左侧底栏高 **41px**，右侧底栏高 **33px**，左侧分隔线比右侧高 **8px**；随着字体档位（small/standard/large）、更新按钮（`UpdateButton`）、SSH 徽章或重连按钮的出现，两侧各自随内容撑高，始终无法保持对齐。
2. **顶边框语义不对称**：左侧绘制了 `border-t border-line`，而右侧绘制的是落在视口底部的 `border-b border-line`，缺少与左侧连续贯穿的 `border-t border-line`。

## 2. 目标

1. **统一以侧栏底栏高度（`41px`）为基准对齐**：
   - 在 `desktop/src/index.css` 中定义共享高度 token `--app-footer-height: 41px;`（与当前侧栏设置区默认高度 `1px border-t + 16px padding + 24px button = 41px` 完全一致）。
   - 左侧 `ThreadSidebar` 底栏与右侧 `StatusBar` 共同锚定到 `h-[var(--app-footer-height)]`（`41px`，`box-sizing: border-box`、`shrink-0`），内部元素垂直居中（`items-center`），垂直方向改用 `py-0`（高度由 `h-[var(--app-footer-height)]` 唯一决定，不再由 `py-2 + 子元素行高` 自由撑开）。
2. **右侧底栏补齐连续顶部边框**：
   - `StatusBar` 根元素将 `border-b border-line` 改为 `border-t border-line`，使左右两栏的 `1px` `border-line` 顶边框在同一水平线上首尾相接，贯穿整个窗口底部。
   - 同步移除落在窗口底边缘且多余的 `border-b`。
3. **动态状态与字号下仍严格对齐**：
   - 左侧出现 `UpdateButton`（`available` / `downloading` / `installing` / `error`，按钮高 26px）时，位于 `41px`（含 1px 顶边框，可用内容高 40px）容器内垂直居中，上下各有 7px 留白，**不撑高**侧栏底栏。
   - 右侧出现 `remoteEnvironment`（SSH 徽章，22px）、`onRepair` 按钮（22px）、`inferenceBadge` 或切换字体档位（`small` / `standard` / `large`，`text-xs` 行高 15px–18px）时，均在 40px 可用高度内垂直居中，**不撑高**状态栏。
   - 左侧底栏设置按钮、活跃会话计数、更新按钮与右侧状态栏所有信息在单行内垂直居中、无裁切。
4. **双主题与全视图一致**：
   - 深色与浅色主题下均使用 `border-t border-line` 与 `bg-panel`，首页空态（`home`）、普通会话、流式输出、看板视图（`ProjectKanban`）均保持左右底栏分隔线像素级对齐（差值 `0px`）。
   - 移动端（`[data-mobile="true"]`）保持 `.app-statusbar` 的 `white-space: nowrap` 规则以及底部安全区规则不受破坏；移动端安全区（`padding-bottom: env(safe-area-inset-bottom)`）在手机端生效时，应使用 `min-h-[var(--app-footer-height)]` 或仅对桌面端固定 `h-[var(--app-footer-height)]` 避免安全区被固定 `height` 吃掉（具体策略见第 4 节）。

## 3. 非目标（Out of Scope）

- **不改**侧栏上方多选条（`selectionBar`）与环境切换条的布局和边框。
- **不改** `ApprovalBanner`（位于 `StatusBar` 上方，有待处理后台审批时临时出现）的位置与样式。
- **不改** `MessageInput`（Composer）与 `ChatView` 的内边距、边框或对齐规则。
- **不改** `UsagePanel`（绝对定位 `bottom-full` 向上展开）的展开内容与交互。
- **不改**任何后端协议、状态存储或主题颜色值。

## 4. 关键设计细节与约束

1. **共享高度单一真源**：
   - 在 `desktop/src/index.css` 的 `:root` 中新增 `--app-footer-height: 41px;`。
   - 左侧 `ThreadSidebar` 底栏（`desktop/src/components/ThreadSidebar.tsx:2760`）：
     - 保留 `mt-auto flex shrink-0 items-center gap-1.5 border-t border-line`，将 `p-2` 调整为 `h-[var(--app-footer-height)] px-2`（水平留白 8px 不变，垂直由固定高度 + `items-center` 控制），并补充稳定属性 `data-sidebar-footer=""` 供测试与浏览器校验脚本定位。
   - 右侧 `StatusBar`（`desktop/src/components/StatusBar.tsx:207`）：
     - 保留 `app-statusbar relative flex shrink-0 items-center gap-3 bg-panel px-4 text-xs text-fg-muted`，将 `border-b border-line` 改为 `border-t border-line`，将 `py-2` 替换为 `h-[var(--app-footer-height)]`（41px）。
2. **移动端安全区兼容**：
   - 检查 `desktop/src/index.css` 中 `[data-mobile="true"]` 对 `.app-statusbar` 与 `.app-sidebar aside` 的安全区规则：若移动端给 `.app-statusbar` 加 `padding-bottom: env(safe-area-inset-bottom)` 或通过 `body` 统一加底安全区，则 `.app-statusbar` 在 `box-sizing: border-box` 下使用 `h-[var(--app-footer-height)]` 不会与 `body` 安全区冲突；若存在针对 `.app-statusbar` 自身的底 padding，则在 `[data-mobile="true"] .app-statusbar` 中覆盖为 `height: auto; min-height: var(--app-footer-height);`，确保移动端不被挤压。
   - 桌面端（无 `[data-mobile="true"]`）始终严格执行 `height: var(--app-footer-height)`（41px）。
3. **测试锚点与现有契约**：
   - `StatusBar` 根元素继续保留 `app-statusbar` 类名（`StatusBar.test.tsx:59` 契约）。
   - `UsagePanel` 使用 `bottom-full`，会自然锚定在 `StatusBar` 的新顶边框之上，无需改动定位逻辑。
   - `ThreadSidebar` 底部拖拽手柄（`role="separator"`）为 `absolute inset-y-0 right-0`，不参与高度计算。

## 5. 验证标准

1. **单元测试（Vitest）**：
   - `desktop/src/components/StatusBar.test.tsx`：
     - 断言 `.app-statusbar` 根元素包含 `border-t`、`border-line`、`h-[var(--app-footer-height)]`、`shrink-0`，且不再包含 `border-b`。
   - `desktop/src/components/ThreadSidebar.test.tsx`：
     - 断言 `[data-sidebar-footer]` 根元素包含 `border-t`、`border-line`、`h-[var(--app-footer-height)]`、`shrink-0`（与 `StatusBar` 共享同一高度 token 与顶部边框类）。
   - `cd desktop && npm test` 全量通过。
2. **类型检查与构建**：
   - `cd desktop && npm run build` 通过。
3. **真实浏览器几何校验与视觉验收**：
   - 在 `desktop/scripts/browser/home-page.tsx`（或新增专用检查脚本）中同时渲染 `ThreadSidebar` 与 `StatusBar`（补齐 `home-page` fixture 缺失的窗口级 `StatusBar`），并在以下场景下用真实 Chrome 测量 `[data-sidebar-footer].getBoundingClientRect().top` 与 `.app-statusbar.getBoundingClientRect().top`：
     - 默认态（无更新按钮、无 SSH 徽章）
     - 左侧有 `UpdateButton`（`?updater=available`）
     - 浅色主题与深色主题
   - 断言两侧顶缘 `Math.abs(sidebarFooterRect.top - statusBarRect.top) === 0` 且两者高度均为 `41px`（误差 `<= 0.5px`）。
   - 使用项目级 `ui-screenshot` skill 截图肉眼复核深色/浅色主题下左右底栏顶边框连成一条直线、无文字裁切或垂直偏移。
