# 侧栏会话行选中态圆角矩形设计说明

- 日期：2026-12-24
- 范围：`desktop` 前端侧栏会话列表（`desktop/src/components/ThreadSidebar.tsx`）

## 1. 背景与调研结论

目前桌面端会话侧栏（`ThreadSidebar`）中，会话行（`[data-thread-row]`）与项目看板入口行（`[data-kanban-row]`）在选中（或悬停）时表现为贴边直角矩形：

- `renderThread`（`desktop/src/components/ThreadSidebar.tsx:1537-1543`）：未设置 `rounded-*` 与水平外边距，选中态（`active` / `isSelected`）渲染 `bg-raised` 及 `ring-1 ring-line-strong ring-inset`，形成通栏直角矩形。
- `data-kanban-row`（`desktop/src/components/ThreadSidebar.tsx:2417-2438`）：激活态（`activeKanbanProject === g.workspace`）渲染 `bg-raised/40 text-fg`，同样为通栏直角矩形。

### 全项目圆角曲率调研

调研 `desktop/src/` 下各模块既有曲率层级：

| 曲率档位 | CSS 值 | 典型组件 |
|---|---|---|
| `rounded-2xl` | `1rem` (16px) | 主输入卡片（`MessageInput`） |
| `rounded-xl` | `0.75rem` (12px) | 大号主按钮（侧栏 `+ New Thread`）、下拉浮层外框（`ModeChip` / `ModelPicker` 菜单） |
| **`rounded-lg`** | **`0.5rem` (8px)** | **侧栏工作区组头（主根与附属根：`mx-1 ... rounded-lg`）、侧栏搜索框、主会话工具调用卡片（`ToolCallCard`）、信息卡片（`ContextCard` / `HelpCard` / `ConfigCard` / `UsageCard`）、输入栏工具按钮与下拉菜单选项行（`ModeChip` / `ModelPicker`）** |
| `rounded-md` | `0.375rem` (6px) | 紧凑小控件（`size-7` 工具图标按钮、右键菜单容器、分组框 `data-group-box` 外框、表单输入框） |

结论：**与同层级可交互行/卡片模块保持一致，侧栏会话行与看板入口行应统一采用 `rounded-lg`（`0.5rem` / `8px`）**，并与同侧栏工作区组头的 `mx-1` 水平边距保持同源，使圆角矩形四角的曲率完整可见，不贴边裁切。

## 2. 目标

1. **会话行圆角矩形（`renderThread`）**：
   - 覆盖所有会话行形态：置顶区（`data-pinned-row`）、主项目直属会话（`indentLevel: 0`）、看板驱动会话（`indentLevel: 1`）、附属目录会话（`indentLevel: 2`）、分组框内成员会话（`inGroupBox: true`）、组长会话（`data-lead-row`）。
   - 为 `[data-thread-row]` 容器统一增加 `mx-1 rounded-lg`。
   - 选中态（当前会话 `active`、多选 `isSelected`）、拖拽落点态（`dropOverThread`）以及悬停态（`hover:bg-raised/50`）的背景与 `ring-1 ring-inset` 均沿 `rounded-lg` 曲率绘制；未选中且未悬停时背景透明，视觉无额外框线；悬停至选中切换无形状跳变。
   - 保持既有缩进类名（`pl-3` / `pl-5` / `pl-7` / `pl-10` / `pl-12`）不变，与既有排版基线和测试契约完全兼容。
2. **分组框内成员行呼吸间距（`renderGroupBox`）**：
   - 分组框（`data-group-box`）展开渲染成员列表时，外包一层 `py-1` 容器（`<div className="py-1">`），使框内首尾成员行的 `rounded-lg` 选中矩形与分组框边框保持 4px 间距，不与外框边框硬贴。
3. **侧栏看板入口行同步圆角（`data-kanban-row`）**：
   - `[data-kanban-row]` 是侧栏中与会话行同级的另一处可激活行（`activeKanbanProject === g.workspace`），同步改为 `mx-1 flex w-[calc(100%-0.5rem)] items-center gap-1 rounded-lg py-1 pl-7 pr-2 ...`，避免 `w-full` 叠加 `mx-1` 造成横向溢出，同时保持激活/悬停态与会话行曲率一致。
4. **双端与双主题一致**：
   - 桌面端与移动端抽屉共用同一份 `ThreadSidebar` 渲染树，深色与浅色主题沿用既有语义 token（`bg-raised`、`ring-line-strong`），无需新增或修改 CSS 变量。

## 3. 非目标（Out of Scope）

- **不改**侧栏分组框（`data-group-box`）本身的 `ml-7 mr-2 my-1` / `ml-12 mr-2 my-1` 与 `rounded-md` 外框样式。
- **不改**会话行的点击、多选（Cmd/Ctrl/Shift）、右键菜单、移动端长按菜单、拖拽重排/归组与键盘导航逻辑。
- **不改** `+ New Thread` 按钮（`rounded-xl`）、搜索框（`rounded-lg`）、工作区组头（`mx-1 rounded-lg`）或侧栏宽度拖拽手柄。
- **不改**任何后端协议、状态存储或主题颜色 token。

## 4. 视觉与交互约束

- `renderThread` 根节点为 `<div>`（块级 `width: auto`），添加 `mx-1` 后会自动在左右各收进 4px，不会产生水平滚动条。
- `data-kanban-row` 根节点为 `<button>`，使用 `mx-1 w-[calc(100%-0.5rem)]` 保证占满剩余宽度且不溢出父容器。
- 既有单测中对 `pl-3` / `pl-5` / `pl-7` / `pl-10` / `pl-12` 及 `data-group-box` 的 `ml-7` / `ml-12` / `mr-2` 断言必须继续通过，不删改任何已有断言。

## 5. 验证标准

1. **单元测试（`desktop/src/components/ThreadSidebar.test.tsx`）**：
   - 断言当前选中会话行（`aria-current="true"`）包含 `rounded-lg` 与 `mx-1`，且与工作区组头（`[data-ws-header]`）曲率一致。
   - 断言 Cmd/Ctrl 多选态会话行、置顶区会话行、分组框内展开后的成员行均包含 `rounded-lg` 与 `mx-1`。
   - 断言 `[data-kanban-row]` 在激活态与普通态均包含 `rounded-lg` 与 `mx-1` 且不包含会导致溢出的裸 `w-full`。
   - 既有 `ThreadSidebar.test.tsx` 全部用例绿灯。
2. **构建与全量前端测试**：
   - `cd desktop && npm test -- ThreadSidebar.test.tsx` 通过。
   - `cd desktop && npm run build` 类型检查与打包通过。
3. **视觉验收**：
   - 使用项目级 `ui-screenshot` skill 截图检查侧栏选中态（深色/浅色主题或默认主题）的圆角矩形效果，确认与工作区组头曲率一致且无边缘裁切或横向溢出。
