# Composer ModeChip 下拉宽度收紧与输入框外边框柔和化设计

- 日期：2026-12-28
- 范围：桌面端输入框（`desktop/src/components/ModeChip.tsx`、`desktop/src/components/MessageInput.tsx`、`desktop/src/index.css` 及其单元测试）
- 目标：解决当前会话输入框中的两处视觉细节问题：
  1. `Normal` / `YOLO` 选择器的下拉菜单过宽、右侧空白过大；
  2. 输入框卡片外围的实线边框（尤其是常态及聚焦态）偏硬、偏深，改为更柔和的灰色系，同时保持清晰的聚焦反馈与双主题一致性。

---

## 1. 现状与根因调研

### 1.1 ModeChip 下拉菜单过宽、右侧留白过大

代码位置：`desktop/src/components/ModeChip.tsx` L155-178

```tsx
<Popover open={open && !confirming} onClose={close}>
  <div
    role="menu"
    onKeyDown={onMenuKeyDown}
    className="absolute bottom-full left-0 z-20 mb-1.5 min-w-[8rem] rounded-xl border border-line bg-surface p-1 shadow-[var(--popover-shadow)]"
  >
    {OPTIONS.map((m, i) => (
      <button
        ...
        className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs whitespace-nowrap text-fg transition-colors hover:bg-raised/80 ${
          m === mode ? "bg-accent-soft font-medium" : ""
        }`}
      >
        <span className="w-3 text-fg-muted">{m === mode ? "✓" : ""}</span>
        {modeLabel(m, t)}
      </button>
    ))}
  </div>
</Popover>
```

根因：
- 选项仅有 `Normal`（6 字符）与 `YOLO`（4 字符），中英文环境均使用相同的英文标签（`desktop/src/lib/i18n/messages/zh/shell.ts` 与 `en/shell.ts` 中均标记 `[both-en]`）。
- 内容自然宽度约 72–80px（`w-3` 12px 勾选位 + `gap-2` 8px + 文案 ~40px + 左右内边距），但容器硬编码了 `min-w-[8rem]`（128px），导致每一项右侧平白多出约 45–55px 的空白。
- 对比同级工具栏下拉组件 `ModelPicker`（`desktop/src/components/ModelPicker.tsx` L330）与 `EffortPicker`（L394）：两者均**不设置** `min-w-[8rem]`，而是由内容自然撑开宽度。

### 1.2 输入框外围实线偏硬、需要更灰一点

代码位置：
- `desktop/src/components/MessageInput.tsx` L1048：
  ```tsx
  composer-card-surface rounded-2xl border border-line-strong bg-surface transition-colors focus-within:border-fg-subtle
  ```
- `desktop/src/index.css`：
  - 深色主题 `:root`：`--surface: #0e1013`、`--line: #262b34`、`--line-strong: #39414f`、`--fg-subtle: #9ca5b3`
  - 浅色主题 `[data-theme="light"]`：`--surface: #ffffff`、`--line: #e6e9ef`、`--line-strong: #d3d9e2`、`--fg-subtle: #5a606a`

根因：
1. **常态边框**：当前使用 `border-line-strong`（深色 `#39414f` / 浅色 `#d3d9e2`），叠加 `.composer-card-surface` 的浮起阴影（`--composer-shadow`）后，外围 1px 实线轮廓略显生硬。而设计体系已有更柔和的边框 token `--line`（深色 `#262b34` / 浅色 `#e6e9ef`），改用 `border-line` 可以直接把静态外框降一档至柔和浅灰，且不误伤全局其他使用 `--line-strong` 的组件（如按钮、分割线、滚动条等）。
2. **聚焦态边框**：当前使用 `focus-within:border-fg-subtle`（深色 `#9ca5b3` / 浅色 `#5a606a`）。当用户处于会话中（光标经常默认或正在输入框内）时，卡片呈现的是 `focus-within` 态，亮色下 `#5a606a` 几乎是深炭灰、暗色下 `#9ca5b3` 是高对比浅灰，视觉上显得输入框外围有一圈明显的深色实线。
3. **测试约束**：
   - `desktop/src/themeContrast.test.ts` L247-289 要求 `outline-*` 与 `FOCUS_RINGS`（`--fg-subtle`）达到 3:1，并对 `--line-strong` 有反向断言（确认它 < 3:1，不用于 `outline-*`）；`composer-card` 用的是 `focus-within:border-*`，不在 `outlineTokensInUse()` 扫描范围内。
   - `desktop/src/components/MessageInput.test.tsx` L206-265 明确测试了输入框卡片的边框契约：
     - 基色边框 token 与聚焦边框 token 必须使用语义 token（禁止 `neutral-*` 等字面色阶）；
     - 聚焦态 token 必须与基色 token 不同，确保聚焦时仍有可见反馈；
     - `textarea` 本身不画边框（无 `border-*` / `focus:border-*`）。

---

## 2. 设计方案

### 2.1 ModeChip 下拉菜单宽度与紧凑度调整

在 `desktop/src/components/ModeChip.tsx` 中：
1. **移除菜单容器上的 `min-w-[8rem]`**，改为 `w-max`（或直接由内容撑开，搭配 `w-max` 防止在窄父容器 `relative inline-block` 下被挤压换行），与 `ModelPicker` / `EffortPicker` 的自适应内容宽度策略一致。
2. **微调菜单项内边距与间距**，消除多余空白同时保持可点面积：
   - 菜单项由 `gap-2 px-2.5 py-1.5` 调整为 `gap-1.5 px-2 py-1.5`（保留 `py-1.5` 的点击高度，收紧水平留白，勾选位 `w-3` 保持不变以确保 `Normal` 与 `YOLO` 左对齐）。
   - 保持 `rounded-xl border border-line bg-surface p-1 shadow-[var(--popover-shadow)]`、`rounded-lg`、`hover:bg-raised/80`、`bg-accent-soft font-medium`、`whitespace-nowrap` 等既有风格与测试断言不变。
3. 触发按钮（Normal / YOLO）外观、图标、确认弹窗、键盘导航与 `aria-*` 行为保持不变。

预期视觉效果：
- 下拉框宽度从 128px 收紧至约 82–90px，紧贴 `✓ Normal` 的自然宽度，右侧留白与左侧均衡，不再显得空荡。

### 2.2 输入框卡片外围实线柔和化

在 `desktop/src/components/MessageInput.tsx` 与 `desktop/src/index.css` 中：
1. **常态边框**：将 `composer-card` 的基础边框从 `border-line-strong` 调整为 `border-line`。
   - 深色主题：`#39414f` → `#262b34`（更柔和的低对比深灰）。
   - 浅色主题：`#d3d9e2` → `#e6e9ef`（更轻盈的浅灰，搭配 `--composer-shadow` 仍清晰界定卡片边界）。
2. **聚焦态边框**：将 `composer-card` 的聚焦边框从 `focus-within:border-fg-subtle` 调整为 `focus-within:border-line-strong`。
   - 深色主题：`#9ca5b3` → `#39414f`（仍明显亮于常态 `#262b34`，叠加 `--composer-shadow-focus` 提供清晰的聚焦态反馈，不再像高对比白框一样刺眼）。
   - 浅色主题：`#5a606a` → `#d3d9e2`（仍明显深于常态 `#e6e9ef`，叠加 `--composer-shadow-focus` 提供柔和且清晰的聚焦态反馈，不再出现炭黑硬边）。
3. **保留既有规则**：
   - 不改动 `--line`、`--line-strong`、`--fg-subtle` 等全局 token 的定义，因此零副作用，不破坏 `themeContrast.test.ts` 的所有文字/焦点环对比度门禁。
   - 不改动 `dropActive` 拖拽态的 `ring-2 ring-blue-500`、圆角 `rounded-2xl`、`bg-surface`、`.composer-card-surface` 阴影过渡与 `textarea` 无边框约束。
   - `home` 与 `chat` 两种 `variant` 共享同一张 `composer-card`，同步受益。

---

## 3. 兼容性与测试影响

### 3.1 单元测试更新
1. `desktop/src/components/ModeChip.test.tsx`：
   - 补充断言：下拉菜单不再使用 `min-w-[8rem]`，且包含紧凑的水平布局（`w-max`，菜单项 `gap-1.5`、`px-2`），避免后续无意回归宽菜单。
   - 既有样式、键盘导航、YOLO 确认流与 `null` 态断言全部保留并通过。
2. `desktop/src/components/MessageInput.test.tsx`：
   - 更新 `gives the composer a visible, theme-aware focus affordance`（L206-226）与 `draws one card around the composer, with a borderless textarea`（L254-265）：
     - 基础边框断言更新为 `border-line`；
     - 聚焦边框断言更新为 `focus-within:border-line-strong`；
     - 仍断言 `focusBorder !== focus-within:${baseBorder}`、无 `neutral-*` 字面色阶、`textarea` 无边框（不含 `border-line` / `border-line-strong` / `focus:border-*`）。
3. `desktop/src/themeContrast.test.ts`：
   - 无需改动，继续全绿。

### 3.2 视觉与浏览器几何回归验证
- 使用 `ui-screenshot` 对 `composer-alignment` 与 `home-page` 在 `dark` 与 `light` 双主题下截图，肉眼确认输入框外边框柔和度及整体层次。
- 运行 `npm run test:browser:composer-alignment` 验证几何断言不受影响。

---

## 4. 非目标（Out of Scope）

- 不修改全局 `--line` / `--line-strong` / `--fg-subtle` CSS 变量值。
- 不修改 `ModelPicker` / `EffortPicker` 的样式或交互。
- 不修改 `ModeChip` 的 YOLO 二次确认对话框或触发按钮胶囊配色。
- 不涉及 Rust / `yi-agent-rs` 侧任何改动。
