# 设置界面 Checkbox 动效设计 Spec

日期：2026-12-27
范围：桌面端与移动端设置面板中的 checkbox 控件（`desktop/src/`）

## 1. 背景与目标

当前设置界面有 4 个标签页直接使用浏览器原生 `<input type="checkbox">`：

1. `desktop/src/components/SettingsFeaturesTab.tsx`（灵动岛、推理速度可视化、实时演播台、CES Demo）
2. `desktop/src/components/SettingsFlagsTab.tsx`（实验功能开关列表）
3. `desktop/src/components/SettingsWebSearchTab.tsx`（启用联网搜索）
4. `desktop/src/components/SettingsKanbanTab.tsx`（看板调度窗口「全天」）

原生 checkbox 在深浅双主题和不同平台（macOS WKWebView / Windows WebView2 / iOS / 浏览器）下观感不统一、缺少交互动效，且在移动端通过 `size-11` 直接放大原生勾选框会导致视觉比例失调。

本设计引入统一的 `Checkbox` 基础组件，提供**描边绘勾 + 轻弹反馈**动效和**高对比极简黑白**双主题配色，同时完整保留原生无障碍语义与现有测试兼容性。

## 2. 非目标

- 不改动 `SettingsMcpTab.tsx` 中 `role="switch"` 的拨动开关（语义为即时生效开关，与 checkbox 区分）。
- 不改动设置界面之外的 checkbox（如 `RemoteDirPicker.tsx`）。
- 不引入第三方动画库，全部采用纯 CSS 关键帧、SVG `stroke-dashoffset` 与 React 最小状态实现。

## 3. 架构与接口设计

### 3.1 新建基础组件 `desktop/src/ui/Checkbox.tsx`

对外导出：

```ts
export interface CheckboxProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  "aria-label"?: string;
  id?: string;
  disabled?: boolean;
  /** 移动端扩展点击热区至 44x44px，同时保持视觉方框为 16x16px。 */
  touchTarget?: boolean;
  className?: string;
}

export function Checkbox(props: CheckboxProps): JSX.Element;
```

实现约束：

1. **原生语义层**：内部渲染真实的 `<input type="checkbox" className="peer sr-only" ... />`，保留 `role="checkbox"`、`<label>` 自动联动、Tab 键盘聚焦、空格切换和读屏支持。所有现有测试中的 `getByRole("checkbox")`、`HTMLInputElement.checked` 和 `fireEvent.click` 无需修改即可继续工作。
2. **自定义视觉层**：包裹在 `<span>` 容器内，由 `peer` 驱动焦点环（`peer-focus-visible:...`）和禁用态（`peer-disabled:...`），视觉方框固定为 `16px × 16px`（`size-4 rounded-[4px]`）。
3. **移动端热区**：当 `touchTarget` 为 `true` 时，外层点击包装盒扩展为 `size-11`（`44px × 44px`）并居中对齐 `16px × 16px` 的视觉方框；当为 `false`（默认）时，容器紧贴 `16px × 16px`。
4. **首次渲染不误播弹跳动画**：组件内部维护 `interacted` 状态（或 `useRef` 追踪是否发生过用户切换 / `checked` 从 `false` 跃迁到 `true`）。
   - 组件首次挂载时若 `checked === true`，直接静态渲染勾选完成态，**不添加**回弹动画类（`data-animate-pop` 为 `false` / 不挂 `.ui-checkbox-pop`）。
   - 仅当 `checked` 在挂载后由 `false` 变为 `true` 时，给视觉方框挂上 `.ui-checkbox-pop` 播放轻弹动画；取消勾选时移除该类。

## 4. 视觉与动效规格

所有视觉颜色必须使用 `desktop/src/index.css` 既有的语义 token（严禁硬编码字面色值），天然适配深色与浅色主题：

### 4.1 静态配色（高对比极简黑白）

| 状态 | 背景 | 边框 | 对勾描边 |
|---|---|---|---|
| 未勾选（默认） | `bg-surface` | `border-line-strong`（`1.5px`） | 不可见（`stroke-dashoffset: 1`） |
| 未勾选（悬停） | `bg-surface` | `border-fg-subtle` | 不可见 |
| 已勾选 | `bg-fg` | `border-fg` | `text-surface`（深色主题深色勾 / 浅色主题白勾） |
| 键盘聚焦 | 保持当前态 | `peer-focus-visible:ring-2 peer-focus-visible:ring-fg-subtle/50 peer-focus-visible:ring-offset-1 peer-focus-visible:ring-offset-surface` | 保持当前态 |
| 禁用态 | 整体 `opacity-50` + `cursor-not-allowed` | 同上 | 同上 |

### 4.2 动效编排（`desktop/src/index.css`）

1. **按下微缩**：非禁用状态下，鼠标/触摸按下（`:active`）时视觉方框缩放到 `scale(0.92)`，过渡 `100ms ease-out`。
2. **勾选轻弹（Spring Pop）**：
   - 关键帧 `@keyframes ui-checkbox-pop`：
     - `0%`: `transform: scale(1)`
     - `30%`: `transform: scale(0.88)`
     - `65%`: `transform: scale(1.08)`
     - `100%`: `transform: scale(1)`
   - 类 `.ui-checkbox-pop`：`animation: ui-checkbox-pop 240ms cubic-bezier(0.34, 1.56, 0.64, 1);`
3. **方框填充过渡**：`.ui-checkbox-box` 对 `background-color`、`border-color`、`transform` 做 `160ms ease-out` 过渡。
4. **描边绘勾（SVG Path Draw）**：
   - SVG `viewBox="0 0 16 16"`，内嵌 `<path d="M3.5 8.5L6.5 11.5L12.5 4.5" pathLength="1" />`，`stroke="currentColor"`、`strokeWidth="2"`、`strokeLinecap="round"`、`strokeLinejoin="round"`、`fill="none"`。
   - `.ui-checkbox-check` 默认 `stroke-dasharray: 1; stroke-dashoffset: 1; transition: stroke-dashoffset 120ms ease-out;`（取消勾选时 120ms 利落收起）。
   - `.ui-checkbox-check[data-checked="true"]` 设为 `stroke-dashoffset: 0; transition: stroke-dashoffset 220ms cubic-bezier(0.65, 0, 0.35, 1) 40ms;`（勾选时延迟 40ms 从左至右一笔画出，与方框填充衔接）。
5. **减少动态效果（无障碍强制约束）**：
   - 在 `desktop/src/index.css` 的 `@media (prefers-reduced-motion: reduce)` 中，明确将 `.ui-checkbox-box`、`.ui-checkbox-pop`、`.ui-checkbox-check` 的 `animation` 与 `transition` 全部设为 `none`，确保开启系统「减弱动态效果」时即时切换、零动画播放。

## 5. 设置页面接入范围

1. `desktop/src/components/SettingsFeaturesTab.tsx`：4 处原生 checkbox 替换为 `<Checkbox>`，外层 `<label>` 增加 `cursor-pointer select-none`。
2. `desktop/src/components/SettingsFlagsTab.tsx`：列表项右侧原生 checkbox 替换为 `<Checkbox>`（保持 `aria-label` 与 `onChange` 签名一致）。
3. `desktop/src/components/SettingsWebSearchTab.tsx`：顶部「启用联网搜索」原生 checkbox 替换为 `<Checkbox>`，外层 `<label>` 增加 `cursor-pointer select-none`。
4. `desktop/src/components/SettingsKanbanTab.tsx`：调度时间窗口「全天」原生 checkbox 替换为 `<Checkbox touchTarget={isMobile} />`，移除原本直接放大方框的 `className={isMobile ? "size-11" : undefined}`，外层 `<label>` 增加 `cursor-pointer select-none`。

## 6. 测试与验收标准

1. **组件单元测试 `desktop/src/ui/Checkbox.test.tsx`**：
   - 渲染原生 `role="checkbox"` 并正确反映 `checked`、`aria-label`、`disabled`、`id`。
   - 点击触发 `onChange(!checked)`，禁用态点击不触发。
   - 初始 `checked={true}` 挂载时不带 `.ui-checkbox-pop`；从 `false` 切换到 `true` 后带上 `.ui-checkbox-pop`；再切回 `false` 时移除。
   - `touchTarget={true}` 时外层容器含 `size-11` 热区类，内部视觉方框仍为 `size-4`。
2. **CSS 约束测试 `desktop/src/checkboxCss.test.ts`**：
   - 断言 `desktop/src/index.css` 定义了 `@keyframes ui-checkbox-pop`、`.ui-checkbox-box`、`.ui-checkbox-check` 及 `stroke-dashoffset` 过渡规则。
   - 断言 `@media (prefers-reduced-motion: reduce)` 块中禁用了 `.ui-checkbox-box`、`.ui-checkbox-pop`、`.ui-checkbox-check` 的 `animation` 与 `transition`。
3. **回归验证**：
   - `cd desktop && npm test` 全量通过（含 `SettingsFeaturesTab.test.tsx`、`SettingsFlagsTab.test.tsx`、`SettingsWebSearchTab.test.tsx`、`SettingsKanbanTab.test.tsx`、`SettingsDialog.test.tsx`、`App.test.tsx`）。
   - `cd desktop && npm run build` 零错误。
