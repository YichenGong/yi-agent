# 设置界面「运行参数」页 UI/UX 视觉与排版精修设计

日期：2026-12-04

## 1. 背景与目标

设置弹窗的「运行参数」Tab（`desktop/src/components/SettingsRuntimeTab.tsx`）目前承载 5 个分组、15 个后端运行参数（`agent` / `compact` / `tui` / `startup` / `power`），具备完善的三态草稿、热更新回执、降级提示、跨窗口失效订阅与手机端平台裁剪能力。

但界面呈现仍停留在早期表单形态，存在四处明显的视觉与体验短板：
1. **三态枚举全用原生 `<select>`**：开关类（开/关）与二选一字段都挤在原生下拉框里，选项带「未设置（默认 xxx）」长文案，观感原始且操作多一步。
2. **「系统提示词」挤在 224px 右栏**：多行自由文本（`agent.system_prompt`）与数字输入框共用 `@lg:w-56` 右栏，编辑空间局促。
3. **状态信息与恢复按钮挤在控件下方**：`默认 xxx` / `已设为 xxx` + `（未保存）` + `宿主启动覆盖：...` + `恢复默认` 按钮全堆在控件底下 224px 的单行里，容易换行错位，右栏视觉过重。
4. **卡片层次与底栏细节偏粗**：分组容器与面板底色缺少层次，未设置的数字框是一片空白「洞」，底部粘性栏在长路径下易与按钮互相挤压，浅色主题下 `text-amber-500` 对比度偏低。

**目标**：在不改动任何后端协议、三态草稿语义、并发刷新逻辑和平台裁剪规则的前提下，完成「运行参数」页的视觉与排版精修，使桌面端（深/浅双主题）与手机端均整洁、对齐、层次清晰。

**非目标**：
- 不改动 `settings/read`、`settings/write` 协议与 `desktop/src/lib/runtimeSettings*.ts` 状态机。
- 不新增搜索框、过滤开关、分组锚点导航或新的交互流（严格保持 A：视觉与排版精修）。
- 不改变「未设置 = `null`、绝不把 `null` 归一为默认值」的核心不变量。

---

## 2. 视觉与排版设计

### 2.1 整体节奏与顶部状态条
- 主内容区：`flex-1 space-y-6 p-5`，与其它设置 Tab 留白一致。
- 顶部三类提示条（保存结果 `notice`、配置降级 `degraded`、远端并发冲突 `conflicts`）统一为圆角消息卡（`rounded-lg border px-3.5 py-2.5 text-xs leading-relaxed`）：
  - 成功态（`notice.ok === true`）：`border-line bg-raised/60 text-fg-muted`，左侧配一枚 6px 圆点（`bg-trace-success`）。
  - 错误 / 降级 / 冲突态：`border-trace-warning/35 bg-amber-500/10 text-trace-warning`（使用语义 token `--trace-warning`，保证深色 `#fbbf24`、浅色 `#b45309` 下均满足可读对比度）。

### 2.2 分组卡片（Section）
- 分组头部：
  - 标题行：`flex items-center gap-2`，左侧 `<h3>` 为 `GROUP_LABELS[group] ?? group`（`text-sm font-semibold text-fg`）。
  - 当组内存在已自定义字段（`field.value !== null` 的数量 `customCount > 0`）时，标题右侧显示一枚轻量计数胶囊：`已自定义 ${customCount} 项`（`rounded-full bg-raised px-2 py-0.5 text-[11px] font-normal text-fg-subtle`）。
  - 副标题：`GROUP_HINTS[group]`（`mt-1 text-xs text-fg-subtle`）。
- 组内列表容器：
  - `@container mt-2.5 overflow-hidden rounded-lg border border-line bg-surface/40 divide-y divide-line`
  - 深色主题下形成 `panel (#171717) -> surface/40 (微沉卡片底) -> raised (#262626 凸起控件)` 三层景深；浅色主题下 `surface/40` 落在 `#f5f5f5` 面板上呈微白卡片，层级同样清晰。

### 2.3 单行信息分区
每行内边距 `px-4 py-3.5 transition-colors hover:bg-raised/25`，按字段类型分为两种布局：

1. **常规字段（数字 / 单行文本 / 分段器 / 下拉框）**：
   - 宽容器（`@lg:`）左右两栏：`flex flex-col gap-2.5 @lg:flex-row @lg:items-center @lg:justify-between @lg:gap-6`。
   - **左栏（信息区，`min-w-0 flex-1`）**：
     - 标题与状态行：`flex flex-wrap items-center gap-x-2 gap-y-1`
       - 字段 `<label>`：`text-sm font-medium text-fg`（分段控件无单一 `<input>`，用 `<span id={labelId}>` 配合 `role="radiogroup" aria-labelledby={labelId}`，保证可访问名与其它字段一致）。
       - 状态元信息（放在左栏标题旁，释放右栏空间，让右栏所有控件右边缘严格垂直对齐）：
         - 未设置（`isUnset`）：`默认 ${labelFor(field.key, field.default)}`（`text-xs text-fg-subtle`）。
         - 已自定义（`!isUnset`）：状态胶囊 `已设为 ${labelFor(field.key, String(field.value))}`（`rounded bg-raised px-1.5 py-0.5 text-[11px] text-fg-muted`）。
         - 未保存草稿（`dirtyFieldKeys.has(field.key)`）：强调胶囊 `未保存`（`rounded bg-amber-500/15 px-1.5 py-0.5 text-[11px] text-trace-warning`），同时兼容原「未保存」语义。
         - 宿主启动覆盖 / 环境变量：独立胶囊 `宿主启动覆盖：${String(field.host_value ?? "")}` 或 `宿主环境变量：${String(field.host_value ?? "")}`（`rounded border border-line bg-panel px-1.5 py-0.5 text-[11px] text-fg-subtle`）。
         - 恢复默认按钮（仅 `!isUnset` 时渲染，未设置时不渲染）：紧跟状态胶囊后的轻量文字按钮 `恢复默认`（`text-xs text-fg-subtle underline-offset-2 hover:text-fg hover:underline disabled:opacity-50`）。
     - 说明行：`mt-1 text-xs leading-relaxed text-fg-subtle`，展示 `field.description`。
   - **右栏（控件区，`shrink-0`）**：只放干净的控件本体，不再塞状态文案或按钮。

2. **多行长文本字段（`field.key === "agent.system_prompt"`）**：
   - 改为**上下通栏布局**：上方完整复用上面的「标题与状态行 + 说明行」，下方全宽 `<textarea rows={4}>`（`mt-2.5 w-full`），不再挤在右侧窄栏。

### 2.4 四种控件形态与选型规则

| 字段特征 | 控件形态 | 尺寸与外观 |
| --- | --- | --- |
| `field.type === "select"` 且 `field.options.length === 2` | **三段式分段控件**（`RuntimeSegmentedControl`） | `inline-flex rounded-md border border-line-strong bg-panel p-0.5`，三段为 `[ 默认（<默认中文>） \| <选项1中文> \| <选项2中文> ]`。选中态：`bg-raised text-fg font-medium shadow-xs`；未选中态：`text-fg-subtle hover:text-fg`。`tui.notification_condition` 第一段用简短标签 `默认（仅失焦）`，选项用 `仅失焦` / `总是`，避免按钮过宽。 |
| `field.type === "select"` 且 `field.options.length !== 2`（如 3 项的 `startup.sandbox`、`tui.notification_method` 或未来扩展项） | **精修原生 `<select>`** | 高度 `h-8`，宽 `w-full @lg:w-48`，`appearance-none pr-8`，右侧叠加轻量 `14x14` SVG 向下箭头（`pointer-events-none`）。未设置态（值为 `""`）字体 `text-fg-muted`，已选态 `text-fg`。首项保留 `未设置（默认 ${labelFor(field.key, field.default)}）`。 |
| `field.type === "number"` 或普通 `text` | **精修输入框** | 高度 `h-8`，数字宽 `w-full @lg:w-36 tabular-nums`，普通文本宽 `w-full @lg:w-48`。`placeholder` 显示 `默认 ${labelFor(field.key, field.default)}`（仅当 `field.default !== ""`），避免未设置时呈空白洞。 |
| `field.key === "agent.system_prompt"` | **通栏多行 `<textarea>`** | `w-full min-h-24 resize-y leading-relaxed`，`placeholder="留空表示使用默认系统提示词"`。 |

- 所有输入框、下拉框共用统一的边框与聚焦环：`rounded-md border border-line-strong bg-raised px-2.5 text-sm outline-none transition-colors focus:border-fg-subtle focus:ring-1 focus:ring-fg-subtle/30 disabled:opacity-50`。
- 移动端适配：保持 `desktop/src/index.css` 中 `[data-mobile="true"] .settings-panel input/select/textarea { font-size: 16px; }` 规则不变；分段控件按钮在手机端 `py-1.5` 保证足够触控高度，窄屏下允许 `flex-wrap` 或等分铺满避免横向溢出。

### 2.5 底部粘性操作栏
- 容器：`sticky bottom-0 flex flex-wrap items-center justify-between gap-3 border-t border-line bg-panel/95 px-5 py-3 backdrop-blur-xs`。
- 左侧：路径显示 `settings.json · ${path}`（`min-w-0 flex-1 truncate font-mono text-[11px] text-fg-subtle`，`title={path}`），字号更克制、等宽更利落。
- 右侧：`flex shrink-0 items-center gap-2.5`：
  - 当 `dirty` 为真时，显示待保存计数：`已改动 ${dirtyCount} 项`（`text-xs text-trace-warning`）。
  - 「撤销改动」：`rounded-md border border-line-strong px-3 py-1.5 text-xs font-medium text-fg-muted transition-colors hover:bg-raised hover:text-fg disabled:opacity-40`。
  - 「保存」：`rounded-md bg-fg px-3.5 py-1.5 text-xs font-medium text-surface transition-opacity hover:opacity-90 disabled:opacity-40`。

---

## 3. 代码结构与职责拆分

当前 `SettingsRuntimeTab.tsx` 已有 489 行，混合了数据/并发逻辑与全部字段渲染。为了保持清晰边界，拆出两个小组件（同目录，不引入新目录层级）：

1. **`desktop/src/components/RuntimeFieldControl.tsx`**（新建，纯展示+受控输入）：
   - 职责：根据 `RuntimeField` 的 `type`、`options`、`key` 渲染对应的控件（`RuntimeSegmentedControl` / 精修 `<select>` / `<input>` / `<textarea>`）。
   - Props：`field: RuntimeField`、`value: string`、`inputId: string`、`labelId: string`、`disabled: boolean`、`onChange: (next: string) => void`、`labelFor: (key: string, raw: string) => string`。
   - 导出辅助判断 `isBinarySelectField(field: RuntimeField): boolean` 与 `isFullWidthField(field: RuntimeField): boolean`，供父组件决定行布局（左右两栏 vs 上下通栏）。

2. **`desktop/src/components/RuntimeFieldRow.tsx`**（新建，单行排版与状态徽章）：
   - 职责：渲染单个字段的完整行（左栏标题 + 状态徽章 + 恢复默认按钮 + 说明，右栏或下方 `RuntimeFieldControl`）。
   - Props：`field: RuntimeField`、`value: string`、`isDirty: boolean`、`saving: boolean`、`onChange: (next: string) => void`、`onRestore: () => void`、`labelFor: (key: string, raw: string) => string`。

3. **`desktop/src/components/SettingsRuntimeTab.tsx`**（精简与样式升级）：
   - 保留全部 RPC、并发、订阅、草稿状态机、文案常量与既有导出（`GROUP_LABELS`、`GROUP_HINTS`、`GROUP_ORDER`、`DESKTOP_ONLY_GROUPS`、`labelFor`、`SettingsRuntimeTab`）。
   - 渲染层改为组合顶部状态条、带自定义计数的分组卡片、`RuntimeFieldRow` 列表与精修底部粘性栏。

---

## 4. 兼容性与约束

- **所有既有测试与外部契约保持兼容**：
  - `labelFor` 对 `tui.notification_condition` 的短标签调整：检查 `SettingsRuntimeTab.test.tsx`，现有测试未断言 `仅窗口失焦时`，但 `VALUE_LABELS` 仍保留清晰中文（`unfocused: "仅失焦"`、`always: "总是"`，或在分段器专用短文案中缩短，不破坏 `labelFor` 既有断言）。为稳妥起见，`VALUE_LABELS["tui.notification_condition"]` 保持 `unfocused: "仅失焦"`（更简洁自然），并在单测中显式覆盖。
  - `startup.sandbox` 仍是 3 选项 `<select>`，`getByLabelText("默认沙箱档位")` 与首项 `未设置（默认 工作区可写）` 均保持原样。
  - 既有测试中 `screen.findByText("默认 200")`、`screen.findByText("已设为 500")`、`screen.findByText("默认 工作区可写")`、`screen.findByText("默认 —")`、`screen.queryByText(/（未保存）/)` 的文本断言：
    - `默认 xxx` 与 `已设为 xxx` 原样保留在状态元素中，确保文本语义清晰且测试无损。
    - 未保存徽章文案使用 `未保存`（同时检查测试第 437 行 `expect(screen.queryByText(/（未保存）/)).toBeNull()`，更新为同时覆盖 `未保存` 徽章的明确正反断言）。
    - 「恢复默认」按钮在未设置时不渲染、已设置时可点，点击发 `{ [field.key]: null }`，完全保留。
    - 「保存」按钮文案保持 `保存` / `保存中…`，「撤销改动」保持 `撤销改动`，匹配 `/^保存$/` 与 `/撤销改动/`。
- **不新增任何第三方依赖**（纯 Tailwind v4 + 内联 SVG）。
- **双主题对比度**：不硬编码深色专用色值（如 `text-amber-500` 在浅色白底上偏淡），统一使用 `index.css` 中已定义的语义 token（`text-fg`、`text-fg-muted`、`text-fg-subtle`、`text-trace-warning`、`bg-trace-success`、`bg-surface`、`bg-panel`、`bg-raised`、`border-line`、`border-line-strong`）。

---

## 5. 验证策略

1. **单元测试（Vitest + jsdom）**：
   - 运行 `cd desktop && npm test -- SettingsRuntimeTab` 与全量 `npm test`。
   - 新增测试用例覆盖：
     - 二值枚举（如 `power.prevent_idle_sleep`、`tui.notifications`）渲染为三段 `radiogroup`（默认 / 开 / 关），点击各段更新草稿、点「默认」回退为 `null` patch。
     - 三值枚举（`startup.sandbox`、`tui.notification_method`）仍渲染为 `<select>`。
     - `agent.system_prompt` 使用通栏上下布局与多行 `<textarea>`。
     - 分组标题旁在有自定义项时显示 `已自定义 N 项`，全默认时不显示。
     - 未保存改动时显示 `未保存` 徽章与底栏 `已改动 N 项`，撤销/保存后消失。
     - 宿主启动覆盖与环境变量以独立徽章展示。
2. **TypeScript 与构建验证**：
   - `cd desktop && npm run build`（`tsc && vite build`）通过，无类型或样式错误。
3. **浏览器真实截图验收（`ui-screenshot` skill）**：
   - 新增一个轻量 fixture（`desktop/scripts/browser/runtime-settings.html` + `runtime-settings.tsx` 并在 `shot.mjs` 注册 `runtime-settings`），覆盖全部 5 组 15 个字段、混合「默认 / 已自定义 / 未保存 / 宿主覆盖 / 降级提示」状态。
   - 用 `npm run shot -- --page runtime-settings --theme dark --viewport 900x900 --full-page` 与 `--theme light` 分别截图，并用 `view_image` 目视核对深浅双主题下的对齐、对比度、分段控件与通栏提示词观感；再截一张窄视口（`390x844`）核对手机端堆叠无溢出。
