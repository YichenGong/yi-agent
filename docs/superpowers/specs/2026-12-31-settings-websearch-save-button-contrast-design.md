# 设置页「网页搜索」保存按钮文字不可见修复与语义色 Token 门禁设计

## 背景与现象

在桌面端打开 **设置 → 网页搜索**（`SettingsWebSearchTab`）时，底部的「保存」按钮在浅色主题下文字完全看不见（白字叠在透明/浅色背景上），在深色主题下也没有按钮底色、退化为无边框的悬浮白字。

## 根因分析

1. **直接根因（未定义的 Tailwind 语义色 token）**：
   - `desktop/src/components/SettingsWebSearchTab.tsx:225` 为保存按钮写了：
     ```tsx
     className="rounded bg-accent px-4 py-1.5 text-sm text-white disabled:opacity-50"
     ```
   - `desktop/src/index.css` 的 `@theme inline` 块中**不存在** `--color-accent`（只定义了 `--color-accent-soft`、`--color-accent-soft-hover`、`--color-accent-soft-border`、`--color-accent-tint`、`--color-accent-fg`、`--color-accent-border`、`--color-accent-solid`、`--color-accent-track`）。
   - Tailwind v4 对未声明的自定义颜色类 `bg-accent` 不生成任何 CSS 规则，因此按钮背景完全透明，而前景色被硬编码为 `text-white`（`#ffffff`）：
     - **浅色主题**（`[data-theme="light"]`，弹窗底色 `--panel: #f6f7f9` / `--surface: #ffffff`）：白字压浅灰/白底，对比度仅约 `1.07:1`，文字完全不可见。
     - **深色主题**（`:root`，底色 `--panel: #16191e`）：虽能勉强看到白字，但缺失按钮背景与轮廓，不再具备主操作按钮的视觉形态。

2. **同源缺陷扫描（全仓 `desktop/src/**/*.{ts,tsx}`）**：
   比对 `desktop/src/index.css` 的 `@theme inline` 与全仓 `.ts`/`.tsx` 源码中所有使用项目语义色前缀的工具类，共检出 **8 处**未定义语义色类（全部是真实失效类）：
   - `desktop/src/components/SettingsWebSearchTab.tsx:168`：`bg-base`（API Key 输入框）
   - `desktop/src/components/SettingsWebSearchTab.tsx:179`：`bg-base`（Base URL 输入框）
   - `desktop/src/components/SettingsWebSearchTab.tsx:193`：`bg-base`（结果条数输入框）
   - `desktop/src/components/SettingsWebSearchTab.tsx:204`：`bg-base`（时效范围下拉框）
   - `desktop/src/components/SettingsWebSearchTab.tsx:225`：`bg-accent`（保存按钮）
   - `desktop/src/components/SettingsWebSearchTab.tsx:242`：`text-accent`（操作成功提示文案）
   - `desktop/src/components/SettingsFlagsTab.tsx:168`：`bg-base`（组长自动交互上限输入框）
   - `desktop/src/components/WorkspaceBubble.tsx:128`：`text-accent`（已选中工作区勾选图标）

3. **为什么逃过了既有测试**：
   `desktop/src/themeContrast.test.ts` 检查了 `index.css` 中已声明 token 的对比度以及 `outline-*` 类名，但**没有**检查组件里使用的 `bg-*` / `text-*` / `border-*` 等自定义语义色类是否真的在 `@theme inline` 中定义。

## 设计方案

### 1. 不新增 `--color-accent` / `--color-base` 别名

项目已经建立了完整的双主题语义色体系并通过 `themeContrast.test.ts` 门禁。新增模糊别名不仅会制造冗余 token，而且无法解决 `text-white` 在浅色/深色主题下硬编码的问题。因此本次修复**不修改 `desktop/src/index.css` 的色表**，而是将组件统一对齐到仓库既有规范。

### 2. 修复 `SettingsWebSearchTab.tsx`

- **保存主按钮（第 225 行）**：对齐设置页其他标签（`SettingsModelForm.tsx:301`、`SettingsModelsTab.tsx:481`、`SettingsRuntimeTab.tsx:523`）的主按钮规范，使用反色高对比语义 token：
  ```tsx
  className="rounded-md bg-fg px-4 py-1.5 text-sm font-medium text-surface transition-opacity hover:opacity-90 disabled:opacity-50"
  ```
  - 深色主题：`--fg`（`#f3f5f8`）底 + `--surface`（`#0e1013`）字，对比度 `17.8:1`。
  - 浅色主题：`--fg`（`#121417`）底 + `--surface`（`#ffffff`）字，对比度 `18.5:1`。
- **测试连接次按钮（第 233 行）**：对齐设置页次按钮样式，显式声明边框与前景语义色：
  ```tsx
  className="rounded-md border border-line-strong px-4 py-1.5 text-sm text-fg hover:bg-raised disabled:opacity-50"
  ```
- **表单输入与下拉控件（第 168、179、193、204 行）**：将失效的 `bg-base` 替换为 `bg-surface text-fg placeholder:text-fg-faint`（与 `SettingsKanbanTab.tsx:637`、`SettingsRemoteTab.tsx:270` 一致）。
- **状态提示与缺 Key 警告（第 214、242 行）**：
  - 成功提示将失效的 `text-accent` 替换为 `text-accent-fg`（已在 `themeContrast.test.ts:372-383` 验证双主题在 `--surface` / `--panel` 上 >= 4.5:1）。
  - 警示文案将字面色 `text-amber-500` 替换为语义色 `text-trace-warning`（深色 `#fbbf24` / 浅色 `#b45309`，双主题对比度均 >= 4.5:1）。

### 3. 一并清理全仓同源未定义类

- `desktop/src/components/SettingsFlagsTab.tsx:168`：`bg-base` → `bg-surface`。
- `desktop/src/components/WorkspaceBubble.tsx:128`：`text-accent` → `text-accent-fg`。

### 4. 在 `themeContrast.test.ts` 增加静态门禁（防回归）

在 `desktop/src/themeContrast.test.ts` 新增一个测试套件 `semantic color utility classes exist in @theme inline`：
- 解析 `desktop/src/index.css` 的 `@theme inline { ... }` 块，收集所有已声明的 `--color-<name>` 集合。
- 扫描 `desktop/src/` 下全部非测试 `.ts` / `.tsx` 文件（排除 `*.test.ts` / `*.test.tsx`），匹配所有使用项目语义色前缀（`surface`、`panel`、`raised`、`accent`、`line`、`fg`、`trace`、`inference`、`yolo`、`stop`、`attach`、`incoming`、`quote`、`base`）的 Tailwind 颜色工具类（`bg-`、`text-`、`border-`、`ring-`、`outline-`、`fill-`、`stroke-`、`divide-`、`from-`、`to-`、`via-`）。
- 排除 Tailwind 内置字号类 `text-base`。
- 断言所有匹配到的 token 名称都存在于 `@theme inline` 声明集合中；若存在未定义类，错误信息直接列出 `文件路径:行号: 类名`。

### 5. 组件级单测回归

在 `desktop/src/components/SettingsWebSearchTab.test.tsx` 增加断言，验证：
- 保存按钮使用 `bg-fg` 与 `text-surface`，且不包含 `bg-accent` 或 `text-white`；
- 表单输入控件使用 `bg-surface`，不包含 `bg-base`；
- 保存成功后的状态提示使用 `text-accent-fg`，不包含 `text-accent`。

## 范围与约束

- **不改后端与 RPC 契约**：`websearch/get`、`websearch/set`、`websearch/test` 行为不变。
- **不改 `desktop/src/index.css` 色值**：复用既有语义 token。
- **不引入新依赖**。

## 验收标准

1. `cd desktop && npm test -- --run src/themeContrast.test.ts src/components/SettingsWebSearchTab.test.tsx src/components/SettingsFlagsTab.test.tsx` 全绿。
2. `cd desktop && npm run typecheck && npm run build` 通过。
3. 仓库完整门禁 `cd yi-agent-rs && just ci-fast`（合并前后 `just ci`）通过。
4. 浅色与深色主题下，设置页「网页搜索」的「保存」按钮底色、文字清晰可见且与其他设置页主按钮视觉一致。
