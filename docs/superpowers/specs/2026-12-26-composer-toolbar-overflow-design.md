# 桌面端窄主列下输入框工具栏防溢出设计

- 日期：2026-12-26
- 状态：已定稿（方案 A）

## 1. 背景与问题

在桌面端（窗口宽度 >= 768px）打开右侧详情栏（`ThreadDetailPanel`）并向左拖拽拉宽（或拖窄窗口）时，中间主会话列（`.app-main`）通过 `flex-1 min-w-0` 收缩，实际宽度可被压缩至 200px–450px。

由于浏览器视口宽度仍大于 Tailwind `md` 断点（768px），目前仅挂在 `max-md:` 下的工具栏换行与收缩样式全部不生效：

1. `MessageInput` 工具栏容器 `[data-composer-toolbar]` 仅配置了 `max-md:flex-wrap`，桌面端为单行不换行（`flex-nowrap`）且缺少 `min-w-0`。
2. `[data-composer-toolbar]` 内的右侧控件组（`ModeChip`、`ModelPicker`、运行态 `Stop` 按钮、`Send` 按钮）仅配置了 `max-md:flex-wrap max-md:min-w-0 max-md:basis-full`，桌面端既不换行也不允许收缩。
3. `ModelPicker` 外层容器 `flex items-center gap-1` 缺少 `min-w-0 max-w-full flex-wrap`，模型按钮上限为固定 `max-w-[16rem]`（256px），档位按钮上限为 `max-w-[10rem]`（160px），包裹层缺少 `min-w-0 max-w-full`。当卡片宽度小于按钮组合宽度时，右侧按钮直接溢出 `[data-testid="composer-card"]` 的右边界。

## 2. 目标与非目标

### 目标
- 无论桌面端右侧边栏拖拽到何种宽度，主会话输入框卡片 `[data-testid="composer-card"]` 内的所有工具栏按钮（附件、权限模式、模型选择、推理档位、停止、发送）都必须完全落在卡片内部，不超出卡片左右边界。
- 宽屏（卡片空间充足）时，工具栏布局与现状保持一致（单行、附件在左、其余控件在右）。
- 手机端（`max-md` / `isMobile`）既有两行布局与全部契约测试保持不变。
- 不对卡片使用 `overflow: hidden`，确保 `ModeChip`、`ModelPicker`、effort 下拉菜单及 `SlashPopup` / `LinkPopover` 浮层不被裁剪。

### 非目标
- 不限制右侧边栏（`ThreadDetailPanel`）的可拖拽宽度上限（用户明确选择方案 A，不叠加方案 B 的拖拽底线限制）。
- 不改动任何后端 / RPC / 协议逻辑。

## 3. 设计方案（方案 A）

### 3.1 `MessageInput` 工具栏（`desktop/src/components/MessageInput.tsx`）

- **`[data-composer-toolbar]`**：
  - 将 `className` 升级为：`flex min-w-0 flex-wrap items-center justify-between gap-2 max-md:flex-wrap max-md:justify-start ...`
  - 宽屏时 `justify-between` 仍使附件按钮居左、右侧控件组居右、同行排列。
  - 桌面窄主列时，允许工具栏折行且受限于父容器宽度。
- **附件按钮**：
  - 补充 `shrink-0`，避免窄宽度下图标按钮被压扁。
- **右侧控件组（`ModeChip` + `modelPicker` + `Stop` + `Send`）**：
  - 将 `className` 升级为：`flex min-w-0 max-w-full flex-wrap items-center justify-end gap-2 ml-auto max-md:ml-0 max-md:justify-start max-md:flex-wrap max-md:min-w-0 max-md:basis-full`
  - `min-w-0 max-w-full flex-wrap` 确保桌面窄主列下整组宽度不超过卡片内宽，放不下时自动折行而不溢出；`ml-auto` 与 `justify-end` 保证桌面端折行后视觉仍贴右对齐。
  - 保留全部 `max-md:*` 类名并补 `max-md:ml-0 max-md:justify-start`，确保手机端两行布局及既有单测契约逐项维持。
- **桌面运行态 `Stop` 按钮**：
  - 补充 `shrink-0 whitespace-nowrap`，防止按钮文字在折行临界点被拆成两行或压缩变形。

### 3.2 `ModelPicker` 控件（`desktop/src/components/ModelPicker.tsx`）

- **外层容器**：
  - 从 `flex items-center gap-1` 改为 `flex min-w-0 max-w-full flex-wrap items-center gap-1`。
- **模型触发器及其包裹层**：
  - 包裹层从 `relative inline-block` 改为 `relative inline-block min-w-0 max-w-full`。
  - 按钮宽度上限从 `max-w-[16rem] max-md:max-w-[8rem]` 改为 `max-w-[min(16rem,100%)] max-md:max-w-[8rem]`，在父容器窄于 16rem 时随父容器收缩并通过内部 `span.truncate` 正常省略。
- **Effort 触发器及其包裹层**：
  - 包裹层从 `relative inline-block` 改为 `relative inline-block min-w-0 max-w-full`。
  - 按钮宽度上限从 `max-w-[10rem] max-md:max-w-[8rem]` 改为 `max-w-[min(10rem,100%)] max-md:max-w-[8rem]`。

## 4. 验收标准

1. **单元测试（Vitest）**：
   - `MessageInput.test.tsx` 新增用例验证桌面视口下 `[data-composer-toolbar]` 与右侧控件组均包含 `flex-wrap`、`min-w-0`（及右组 `max-w-full`），且既有移动端与布局契约测试全部通过。
   - `ModelPicker.test.tsx` 新增用例验证外层容器含 `min-w-0`、`max-w-full`、`flex-wrap`，两个触发器包裹层含 `min-w-0`、`max-w-full`，且按钮上限使用 `max-w-[min(16rem,100%)]` / `max-w-[min(10rem,100%)]`，既有测试全部通过。
2. **真实浏览器几何验证（Headless Chrome）**：
   - 扩展 `desktop/scripts/browser/composer-alignment.tsx` 与 `composer-alignment-check.mjs`（或新增独立场景），在桌面视口（1280x800）下模拟左侧栏 + 拖宽后的右侧栏（使主列宽降至如 360px、280px），渲染包含长模型名 `ModelPicker` 且 `turnActive=true`（同时展示 `Stop` 与 `Send`）的 `MessageInput`。
   - 断言 `[data-composer-toolbar]` 内所有可见 `button` 的 `getBoundingClientRect()` 满足 `button.left >= card.left` 且 `button.right <= card.right`。
   - 断言宽屏（1280px 无挤占）下所有工具栏按钮仍在同一行且对齐测试继续通过。
3. **CI 与构建**：
   - `cd desktop && npm test && npm run build` 全部通过。
   - 按项目规范在 `yi-agent-rs/` 下跑 `just ci` 全绿（含前端构建与检查）。
