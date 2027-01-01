# 通用 Checkbox 脱离 `<label>` 无法点击修复设计（Standalone Hit Target）

**日期**：2027-01-01  
**影响范围**：桌面端（Tauri / WKWebView）与 Web 端通用 UI 组件 `desktop/src/ui/Checkbox.tsx` 及所有调用方（重点修复「设置 → 特色功能」页 4 个复选框）  
**触发来源**：在 `ces-live-portal` 嵌入的 yi-agent web 环境中复现，确认为前端通用 `Checkbox` 组件设计缺陷（桌面端与 Web 端均受影响）。

---

## 1. 问题与根因

### 1.1 现象
打开「设置 → 特色功能（`settings.tabs.features`）」页面：
- 直接点击右侧复选框方框（`features.dynamicIsland`、`features.inferenceTelemetry`、`features.liveStage`、`features.cesDemo`），鼠标悬停有 `cursor-pointer` 与边框高亮，但点击完全无响应（无法勾选/取消）。
- 点击左侧功能名称文字（`<label htmlFor="feature-...">`）可以正常切换。

### 1.2 根因定位
`desktop/src/ui/Checkbox.tsx` 当前 DOM 结构存在隐含前提——它只能在外部被 `<label>` 包裹时才能通过点击视觉方框触发切换：
1. 根容器为 `<span className="group/cb relative inline-flex shrink-0 items-center justify-center ...">`，而非 `<label>`。
2. 原生 `<input type="checkbox">` 挂了 `className="peer sr-only"`，在浏览器中被裁切为 `1px×1px`（`clip-path: inset(50%); position: absolute; overflow: hidden`），无法覆盖点击区域。
3. 视觉方框 `<span aria-hidden="true" className="ui-checkbox-box ...">` 位于 `<input>` 之后，既无 `onClick`，也不在 `<label>` 内。

### 1.3 全站调用点盘点
检索 `desktop/src/` 与 `yi-agent-rs/` 全部复选框用法（共 8 处 `<Checkbox>` + 1 处原生 `<input type="checkbox">`）：

| 位置 | 调用方式 | 当前是否可点击方框 |
|---|---|---|
| `desktop/src/components/SettingsFeaturesTab.tsx:95` (`features.dynamicIsland`) | 直接作为 `SettingsRow` 的 `children`（右侧 `<div>` 无 `<label>`） | 否（失效） |
| `desktop/src/components/SettingsFeaturesTab.tsx:110` (`features.inferenceTelemetry`) | 直接作为 `SettingsRow` 的 `children` | 否（失效） |
| `desktop/src/components/SettingsFeaturesTab.tsx:125` (`features.liveStage`) | 直接作为 `SettingsRow` 的 `children` | 否（失效） |
| `desktop/src/components/SettingsFeaturesTab.tsx:140` (`features.cesDemo`) | 直接作为 `SettingsRow` 的 `children` | 否（失效） |
| `desktop/src/components/SettingsWebSearchTab.tsx:161` (`websearch.enable`) | 外层包裹 `<label>` | 是 |
| `desktop/src/components/SettingsKanbanTab.tsx:783` (`kanban.autoMerge`) | 外层包裹 `<label>` | 是 |
| `desktop/src/components/SettingsKanbanTab.tsx:873` (`kanban.windows.allDay`) | 外层包裹 `<label>` | 是 |
| `desktop/src/components/SettingsFlagsTab.tsx:214` (`flags`) | 外层包裹 `<label>` | 是 |
| `desktop/src/components/RemoteDirPicker.tsx:714` | 原生可见 `<input type="checkbox">` 包裹在 `<label>` 内 | 是（不涉及） |

`SettingsRow`（`desktop/src/components/settings/SettingsPrimitives.tsx:94-131`）仅在左侧标题使用 `<label htmlFor={htmlFor}>`，右侧 `children` 容器为 `<div className="shrink-0">{children}</div>`。`SettingsRow` 承载多种控件（下拉框、分段按钮、Checkbox、纯文本等），不应强行把右侧包裹成 `<label>`；问题根源在于 `Checkbox` 本身不具备独立可点击热区。

---

## 2. 设计目标与全局约束

### 2.1 目标
1. **组件自洽**：`Checkbox` 脱离外层 `<label>` 独立渲染时，点击整个视觉方框（以及 `touchTarget` 模式的 44×44px 扩展热区）均可稳定触发原生 `<input type="checkbox">` 的 `change` 事件。
2. **向后兼容**：外层已包裹 `<label>` 的 4 处调用点保持完全兼容，点击方框或点击标签文字均严格只触发一次 `onChange`（不出现嵌套 `<label>` 或双触发）。
3. **交互与无障碍完整保留**：
   - 保留原生 `<input type="checkbox">` 的无障碍角色、`id`、`aria-label`、键盘空格切换、`htmlFor` 关联能力。
   - 保留 `peer-focus-visible:ring-2 ...` 键盘焦点环。
   - 保留 `group-hover/cb:border-fg-subtle` 悬停高亮与 `group-active/cb:scale-[0.92]` 按压反馈。
   - 保留 `disabled` 状态下的 `cursor-not-allowed`、`opacity-50`、禁止触发 `onChange` 与无按压缩放。
   - 保留 `touchTarget={true}` 下的 44×44px（`size-11`）热区，视觉方框仍保持 16×16px（`size-4`）。
   - 保留首次挂载已选不弹跳、`false -> true` 播放 `.ui-checkbox-pop` 动效及 `prefers-reduced-motion` 支持。

### 2.2 全局约束
- **不改对外 Props 签名**：`CheckboxProps` 保持原样，不破坏现有调用方。
- **严禁嵌套 `<label>`**：不得把 `Checkbox` 根元素 `<span>` 改为 `<label>`（否则与 WebSearch / Kanban / Flags 4 处外层 `<label>` 产生非法 HTML 嵌套）。
- **通用修复、无模式门控**：本问题为桌面端与 Web 端通用 UI Bug，不加 `ces_demo_enabled` 等开关限制。
- **零新依赖**：不引入任何新 npm 包。

---

## 3. 技术方案

### 3.1 `desktop/src/ui/Checkbox.tsx` 改造
将 `<input type="checkbox">` 从 `peer sr-only` 改为透明满铺热区覆盖整个根容器，同时为视觉方框 `.ui-checkbox-box` 添加 `pointer-events-none`：

- **保持 DOM 顺序不变**：`<input>` 仍在 `.ui-checkbox-box` 之前，确保 Tailwind 的 `peer-focus-visible:*`（依赖 CSS 通用兄弟选择器 `~`）继续生效。
- **原生 `<input>` 类名调整**：
  ```tsx
  className={`peer absolute inset-0 z-10 m-0 size-full appearance-none opacity-0 ${
    disabled ? "cursor-not-allowed" : "cursor-pointer"
  }`}
  ```
  - `absolute inset-0 size-full`：完整覆盖外层 `<span>` 的热区（普通态 16×16px，`touchTarget` 态 44×44px）。
  - `z-10` + 视觉方框 `pointer-events-none`：双保险确保在所有浏览器引擎（WKWebView / Chromium / Gecko）中，指针点击视觉方框任意像素均直接命中 `<input>` 而不会被后面的 `.ui-checkbox-box` 遮挡。
  - `m-0 appearance-none opacity-0`：消除浏览器默认 checkbox margin 与原生绘制，同时保持其位于可交互命中树和无障碍树中（`opacity: 0` 元素在浏览器中正常接收 pointer/focus/keyboard 事件）。
  - `cursor-pointer` / `cursor-not-allowed`：与外层容器光标语义保持一致。
- **视觉方框 `.ui-checkbox-box` 类名调整**：
  - 增加 `pointer-events-none`，其余视觉与动效类（`peer-focus-visible:*`、`group-active/cb:scale-[0.92]`、`group-hover/cb:border-fg-subtle`、`ui-checkbox-pop`）完全不变。
  - 因为 `<input>` 位于 `group/cb` 根 `<span>` 内部，鼠标悬停/按下 `<input>` 时根容器同样处于 `:hover` / `:active`，因此 `group-hover/cb` 和 `group-active/cb` 均正常触发。
- **外层 `<label>` 兼容性**：
  - 根据 HTML 规范，当 `<input>` 被 `<label>` 包裹且用户点击直接命中 `<input>` 本身时，浏览器仅激活 `<input>` 一次，不会由祖先 `<label>` 再派发第二次点击；点击 `<label>` 内文字时则由 `<label>` 转发激活 `<input>` 一次。

### 3.2 `SettingsRow` 与调用方
- `SettingsRow`（`SettingsPrimitives.tsx`）和 `SettingsFeaturesTab.tsx` 无需改动 DOM 结构：`<Checkbox>` 具备独立可点击热区后，`SettingsFeaturesTab` 的 4 个开关自动修复，未来任何新页面将 `<Checkbox>` 放进 `SettingsRow` 或任意普通容器也都天然可用。

---

## 4. 测试与验证策略

原单测未暴露此 Bug 的原因是 `fireEvent.click(screen.getByRole("checkbox"))` 直接向 `<input>` 派发事件，绕过了真实浏览器的几何命中测试（jsdom 不计算 `sr-only` 裁切后的 hit-test）。本次测试补强覆盖两层：

1. **`desktop/src/ui/Checkbox.test.tsx`（单元测试）**：
   - 验证 `<input>` 不含 `sr-only`，具备全热区透明覆盖类（`peer`、`absolute`、`inset-0`、`size-full`、`z-10`、`opacity-0`）及正确的光标类（正常 `cursor-pointer` / 禁用 `cursor-not-allowed`）。
   - 验证视觉方框 `.ui-checkbox-box` 具备 `pointer-events-none`，且 `<input>` 在 DOM 中位于 `.ui-checkbox-box` 之前（保障 `peer-focus-visible`）。
   - 验证 `touchTarget={true}` 时根容器为 `size-11` 且 `<input>` 保持 `size-full`。
   - 验证在**无外层 `<label>`** 与**有外层 `<label>`** 两种模式下，点击 `<input>` 均严格触发 `onChange` 1 次（无双触发），点击外层 `<label>` 文本也触发 1 次，`disabled` 时不触发。
2. **`desktop/src/components/SettingsFeaturesTab.test.tsx`（页面回归测试）**：
   - 验证「特色功能」页 4 个开关（`dynamicIsland` / `inferenceTelemetry` / `liveStage` / `cesDemo`）的复选框均不含 `sr-only`、视觉方框均带 `pointer-events-none`。
   - 验证既可通过点击左侧 `<label htmlFor="...">` 触发回调，也可直接点击复选框控件触发回调。
3. **前端构建与全量检查**：
   - `cd desktop && npm test` 全绿。
   - `cd desktop && npm run build`（`tsc && vite build`）全绿。
   - 合并前按仓库规范执行 `just desktop-check` 与 `just ci-merge`。
