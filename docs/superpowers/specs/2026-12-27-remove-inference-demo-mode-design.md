# 移除推理速度 Tab 的演示模式

**日期**：2026-12-27
**范围**：桌面前端（`desktop/`）推理速度 Tab 及相关文案、测试与截图 fixture

## 1. 背景与目标

右侧会话详情栏的「推理速度」Tab（`InferencePanel`）目前提供了一套独立的「演示模式」（`demoMode` / `inferenceDemoMode`）：点击顶栏的「演示模式」按钮后，将右侧详情栏临时扩宽到 `520px`、放大读数字号、加高波形图到 `120px`，并将右列读数从当前 Decode 速度切换为 `peakTokPerSec`。

该模式在实际使用中价值很低，却引入了跨 `App` → `MainLayout` → `ThreadDetailPanel` → `InferencePanel` 的状态透传、Tab 切换联动重置、临时宽度计算与拖拽退出演示逻辑，以及对应的文案和测试负担。

**目标**：彻底移除推理速度 Tab 的演示模式及相关死代码，保留推理速度遥测面板本身的所有日常功能（Prefill / Decode 双列实时读数、TTFT / 输出 tokens / 纯推理耗时元数据、吞吐波形、三段耗时占比条、代码/Token 瀑布）。

## 2. 边界与非目标

1. **不动实时演播台（`preview` Tab）的演示加宽**：`ThreadDetailPanel.tsx` 中的 `DEMO_PREVIEW_WIDTH = 640`、`previewDemoActive`、`viewportSafeWidth` 及拖拽时退出 `previewProps?.state.toggleDemoWide()` 属于实时预览台功能，**必须完整保留**。
2. **不动 CES Demo 模式**：`desktop/src/lib/cesDemo.ts` 与设置中的「CES Demo 模式」与本需求无关，**不得改动**。
3. **不动遥测数据结构 `ThreadTelemetrySnapshot`**：`desktop/src/lib/inferenceTelemetry.ts` 中的 `peakTokPerSec` 仍由遥测存储正常采集（`inferenceTelemetry.test.ts` 已覆盖其计算口径），本次仅清理 UI 层的演示模式逻辑与不再使用的 UI 文案 key，不改动遥测采集协议或 Rust 后端。
4. **不改 `desktop/` 之外的任何后端代码**。

## 3. 详细设计

### 3.1 `InferencePanel`（`desktop/src/components/InferencePanel.tsx`）

- 移除 `demoMode: boolean` 和 `onToggleDemoMode: () => void` 两个 props；组件签名收口为 `{ snapshot }: { snapshot: ThreadTelemetrySnapshot }`。
- 移除 `DEMO_CHART_HEIGHT = 120` 常量，波形高度固定使用 `CHART_HEIGHT`（`84`）。
- 移除顶栏右侧的演示模式切换按钮（`aria-pressed={demoMode}`）。
- 顶栏仅负责展示模型名：当 `snapshot.model != null` 时渲染模型图标 + 模型名与底部分割线；当 `snapshot.model == null`（如空态）时不渲染空白占位顶栏，避免留下无内容的分割线。
- 核心读数区固定为日常两列布局（`grid grid-cols-2 gap-2`、`text-2xl`）：
  - 左列：Prefill（`testId="inference-prefill-tokps"`，`rate={snapshot.prefillTokPerSec}`，`cardClass="min-w-0"`）
  - 右列：Decode（`testId="inference-tokps"`，`rate={snapshot.decodeTokPerSec}`，`cardClass="min-w-0 border-l border-line pl-3"`）
- 移除 `decodeRate` 基于 `demoMode` 切换 `peakTokPerSec` 的分支及对应注释。

### 3.2 `ThreadDetailPanel`（`desktop/src/components/ThreadDetailPanel.tsx`）

- 移除 `DEMO_PANEL_WIDTH = 520` 常量及注释。
- `inferenceProps` 类型收口为 `{ snapshot: ThreadTelemetrySnapshot }`（移除 `demoMode`、`onToggleDemoMode`）。
- 移除 `inferenceDemoActive` 计算；`demoWidth` 仅在 `previewDemoActive` 为真时生效：
  ```ts
  const demoWidth = previewDemoActive
    ? viewportSafeWidth(Math.max(width, DEMO_PREVIEW_WIDTH), viewportWidth)
    : null;
  ```
- 拖拽手柄 `onMove` 中移除 `else if (inferenceDemoActive)` 分支，仅保留 `if (previewDemoActive)` 逻辑。
- 更新相关注释，移除对推理演示模式的提及。

### 3.3 `App` 与 `MainLayout`（`desktop/src/App.tsx`、`desktop/src/components/MainLayout.tsx`）

- `App.tsx`：
  - 移除 `const [inferenceDemoMode, setInferenceDemoMode] = useState(false);` 及其注释。
  - `changeDetailTab` 中移除 `if (tab !== "inference") setInferenceDemoMode(false);` 及注释。
  - `onToggleInferenceTelemetry` 关闭分支中移除 `setInferenceDemoMode(false);`。
  - 传入 `MainLayout` 的 `model.inference` 对象移除 `demoMode` 与 `setDemoMode`，仅保留 `{ enabled: inferenceTelemetryEnabled, openInferenceTab }`。
- `MainLayout.tsx`：
  - `MainLayoutModel["inference"]` 类型移除 `demoMode` 与 `setDemoMode`，更新注释为 `/** 推理遥测开关与入口。 */`。
  - 解构 `model.inference` 时移除 `demoMode` 与 `setDemoMode`。
  - 传给 `ThreadDetailPanel` 的 `inferenceProps` 仅传 `{ snapshot: telemetrySnapshot ?? EMPTY_INFERENCE_SNAPSHOT }`，并更新上方注释。

### 3.4 国际化文案（`desktop/src/lib/i18n/messages/`）

- `zh/shell.ts` 与 `en/shell.ts`：
  - 移除 `"inference.demoMode"`、`"inference.exitDemoMode"`、`"inference.peakTokPerSec"`（全仓库已无任何引用，中英文需严格保持 key 集合一致）。
- `zh/settings.ts` 与 `en/settings.ts`：
  - 更新 `"settings.features.inferenceTelemetryHint"`，去掉“与演示模式 / and demo mode”的表述：
    - 中文：`"开启后实时采集 TTFT 与解码速率，在状态栏与右侧详情栏显示 tok/s 遥测仪。默认关闭。"`
    - 英文：`"Collects real-time TTFT and decode speed, showing a tok/s gauge in the status bar and right detail panel. Off by default."`

### 3.5 截图 Fixture（`desktop/scripts/browser/inference-panel.tsx`）

- 移除 `Mode = "restrained" | "demo"` 与 `520px` 演示模式逻辑，面板固定渲染常规宽度 `340px`、不再传 `demoMode` / `onToggleDemoMode`。
- `window.inferenceProbe` 移除 `select` 方法（仅保留 `theme`、`estimated`、`layout`）。
- 更新文件头注释，不再提及演示模式或 `demoMode`。

### 3.6 测试更新

- `desktop/src/components/InferencePanel.test.tsx`：
  - `renderPanel` 与内联 `<InferencePanel>` 调用移除 `demoMode`、`onToggleDemoMode` 参数。
  - 删除演示模式专属的 3 个测试用例：
    - `"shows Prefill and Peak Decode side by side in demo mode"`
    - `"toggles demo via onToggleDemoMode and renders the taller demo layout at demoMode"`
    - `"falls back from peak to the decoded rate in demo mode before the first settlement"`
  - 新增/确认断言：面板不渲染任何演示模式按钮，且波形高度固定为 `84`。
- `desktop/src/components/ThreadDetailPanel.test.tsx`：
  - `inferenceProps` 移除 `demoMode`、`onToggleDemoMode`。
  - 删除推理演示扩宽相关的 3 个测试用例：
    - `"widens temporarily in demo mode without persisting the width"`
    - `"does not widen once the user leaves the inference tab in demo mode"`
    - `"never widens on mobile, regardless of demo mode"`
  - 保留并验证「实时演播台 Tab」中 `DEMO_PREVIEW_WIDTH = 640` 的所有测试不受影响。
- `desktop/src/components/SettingsFeaturesTab.test.tsx`：
  - 更新中英文 `"settings.features.inferenceTelemetryHint"` 的断言文案。

## 4. 验收标准

1. `desktop/` 内不再存在 `inferenceDemoMode`、`DEMO_PANEL_WIDTH`、`DEMO_CHART_HEIGHT`、`onToggleDemoMode`、`inference.demoMode`、`inference.exitDemoMode`、`inference.peakTokPerSec`。
2. `cd desktop && npx tsc --noEmit` 通过。
3. `cd desktop && npx vitest run` 全部通过（含 `InferencePanel.test.tsx`、`ThreadDetailPanel.test.tsx`、`SettingsFeaturesTab.test.tsx`、`i18n.test.tsx`、`i18nCoverage.test.ts`、`App.test.tsx`）。
4. `cd yi-agent-rs && just ci-fast` 与合并前后的 `just ci` 全绿。
