# 移除推理速度 Tab 演示模式 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 彻底移除桌面端「推理速度」Tab 的演示模式（UI 按钮、临时加宽、状态透传、文案与 fixture），保留日常推理速度遥测功能及实时演播台的演示加宽。

**Architecture:** 仅涉及桌面前端（`desktop/`）的数据流裁剪：先从叶子组件 `InferencePanel` 与 i18n 文案移除演示模式，再向上收口 `ThreadDetailPanel`、`MainLayout`、`App` 与浏览器截图 fixture，每步配齐 vitest 单测与 TypeScript 类型检查。

**Tech Stack:** TypeScript, React 18, Tailwind CSS, Vitest, Testing Library

## Global Constraints

- 不得改动实时演播台（`preview` Tab）的 `DEMO_PREVIEW_WIDTH = 640`、`previewDemoActive`、`viewportSafeWidth` 及拖拽退出演示逻辑。
- 不得改动 `desktop/src/lib/cesDemo.ts`（CES Demo 模式）。
- 不得改动 `desktop/src/lib/inferenceTelemetry.ts` 中的 `peakTokPerSec` 字段及采集逻辑。
- 不得改动 Rust 后端代码。
- 中英文 i18n key 集合必须严格一致（`enShell` 类型为 `Record<keyof typeof zhShell, string>`）。
- 禁止在 `main` 分支直接修改或提交；遵循项目 worktree 与 `just ci-fast` / `just ci` 规范。

---

### Task 1: 清理 `InferencePanel` 及 i18n 文案中的演示模式

**Files:**
- Modify: `desktop/src/components/InferencePanel.tsx`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts`
- Test: `desktop/src/components/InferencePanel.test.tsx`
- Test: `desktop/src/components/SettingsFeaturesTab.test.tsx`
- Test: `desktop/src/lib/i18n/i18n.test.tsx`

**Interfaces:**
- Consumes: `ThreadTelemetrySnapshot` from `desktop/src/lib/inferenceTelemetry.ts`
- Produces: `export function InferencePanel({ snapshot }: { snapshot: ThreadTelemetrySnapshot }): JSX.Element`

- [ ] **Step 1: 更新 `InferencePanel.test.tsx` 移除 `demoMode` 用例并新增无演示按钮断言**

编辑 `desktop/src/components/InferencePanel.test.tsx`：
1. 将 `renderPanel` 简化为仅接受 `snapshot: ThreadTelemetrySnapshot`：
```tsx
function renderPanel(snapshot: ThreadTelemetrySnapshot) {
  return render(
    <I18nProvider language="en">
      <InferencePanel snapshot={snapshot} />
    </I18nProvider>,
  );
}
```
2. 删除以下 3 个演示模式测试：
   - `"shows Prefill and Peak Decode side by side in demo mode"`
   - `"toggles demo via onToggleDemoMode and renders the taller demo layout at demoMode"`
   - `"falls back from peak to the decoded rate in demo mode before the first settlement"`
3. 在 `"shows Prefill and Decode speeds side by side without a switching phase badge"` 中补充断言（确认没有演示模式按钮且波形高度为 `84`）：
```tsx
expect(screen.queryByRole("button", { name: /demo/i })).toBeNull();
expect(screen.getByTestId("inference-wave").getAttribute("height")).toBe("84");
```
4. 移除文件末尾滚动测试中所有内联 `<InferencePanel ... />` 上的 `demoMode={false}` 和 `onToggleDemoMode={() => {}}` props。

- [ ] **Step 2: 更新 `SettingsFeaturesTab.test.tsx` 的中英文提示文案断言**

在 `desktop/src/components/SettingsFeaturesTab.test.tsx` 中将两处提示文案断言更新为：
- 中文：`"开启后实时采集 TTFT 与解码速率，在状态栏与右侧详情栏显示 tok/s 遥测仪。默认关闭。"`
- 英文：`"Collects real-time TTFT and decode speed, showing a tok/s gauge in the status bar and right detail panel. Off by default."`

- [ ] **Step 3: 运行测试确认失败（红色阶段）**

Run: `cd desktop && npx vitest run src/components/InferencePanel.test.tsx src/components/SettingsFeaturesTab.test.tsx`
Expected: FAIL（`InferencePanel` 仍渲染演示按钮，且 `SettingsFeaturesTab` 仍显示旧提示文案）

- [ ] **Step 4: 修改 `InferencePanel.tsx` 移除演示模式**

编辑 `desktop/src/components/InferencePanel.tsx`：
1. 更新文件头注释与 `RateColumn` 注释，删除对演示态的提及；删除 `DEMO_CHART_HEIGHT = 120` 常量。
2. 更新 `InferencePanel` 签名与渲染逻辑：
```tsx
export function InferencePanel({
  snapshot,
}: {
  snapshot: ThreadTelemetrySnapshot;
}) {
  const { t } = useI18n();

  // 「有没有东西可展示」按会话累计的读数判定：只要本会话测出过速率、有模型名、
  // 或已有波形/瀑布，就不再是空态。与具体回合无关——新回合等待期间仍显示上次读数。
  const hasData =
    snapshot.model != null ||
    snapshot.prefillTokPerSec != null ||
    snapshot.decodeTokPerSec != null ||
    snapshot.liveTokPerSec != null ||
    snapshot.turnAvgTokPerSec != null ||
    snapshot.waterfall.length > 0;

  const activePhase = snapshot.phase !== "idle";

  return (
    <div
      data-testid="inference-panel"
      aria-label={t("inference.chartAria")}
      className="flex h-full min-h-0 flex-col gap-3 overflow-hidden p-3 text-xs text-fg-muted"
    >
      {/* 顶栏：仅在有模型名时显示。不渲染 BOX 徽章 / 主题切换。 */}
      {snapshot.model != null && (
        <div className="flex items-center gap-1.5 border-b border-line pb-2">
          <svg
            aria-hidden="true"
            viewBox="0 0 16 16"
            className="size-3.5 shrink-0 fill-none stroke-current text-fg-subtle"
            strokeWidth={1.5}
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <rect x="4.5" y="4.5" width="7" height="7" rx="1" />
            <path d="M6.5 4.5V2.5M9.5 4.5V2.5M6.5 13.5v-2M9.5 13.5v-2M4.5 6.5h-2M4.5 9.5h-2M13.5 6.5h-2M13.5 9.5h-2" />
          </svg>
          <span
            data-testid="inference-model"
            className="truncate text-xs font-semibold text-fg"
          >
            {snapshot.model}
          </span>
        </div>
      )}

      {/* 核心读数区：Prefill 与 Decode 固定两列并列。 */}
      {hasData ? (
        <div className="space-y-2">
          <div className="grid grid-cols-2 gap-2">
            <RateColumn
              label={t("inference.prefill")}
              testId="inference-prefill-tokps"
              rate={snapshot.prefillTokPerSec}
              usageKey={snapshot.model}
              sizeClass="text-2xl"
              unitClass="text-xs"
              colorClass="text-fg"
              cardClass="min-w-0"
            />
            <RateColumn
              label={t("inference.decode")}
              testId="inference-tokps"
              rate={snapshot.decodeTokPerSec}
              usageKey={snapshot.model}
              sizeClass="text-2xl"
              unitClass="text-xs"
              colorClass="text-inference-accent"
              cardClass="min-w-0 border-l border-line pl-3"
            />
          </div>
          <MetaRow snapshot={snapshot} />
        </div>
      ) : (
        <div className="flex flex-1 flex-col items-center justify-center gap-1 text-center">
          <div data-testid="inference-empty-hint" className="text-[11px] text-fg-faint">
            {t("inference.emptyHint")}
          </div>
        </div>
      )}

      {hasData && (
        <>
          {/* 波形 */}
          <div className="rounded-md bg-raised/40 p-1">
            <ThroughputWave samples={snapshot.samples} height={CHART_HEIGHT} />
          </div>

          {/* 三段占比 */}
          <ProportionBar
            prefillMs={snapshot.prefillMs}
            decodeMs={snapshot.decodeMs}
            toolMs={snapshot.toolMs}
          />

          {/* 瀑布 */}
          <WaterfallStream waterfall={snapshot.waterfall} active={activePhase} />
        </>
      )}
    </div>
  );
}
```

- [ ] **Step 5: 清理中英文 i18n 文案**

1. 在 `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `desktop/src/lib/i18n/messages/en/shell.ts` 中删除以下 3 个 key：
   - `"inference.peakTokPerSec"`
   - `"inference.demoMode"`
   - `"inference.exitDemoMode"`
2. 在 `desktop/src/lib/i18n/messages/zh/settings.ts` 中更新：
```ts
  "settings.features.inferenceTelemetryHint":
    "开启后实时采集 TTFT 与解码速率，在状态栏与右侧详情栏显示 tok/s 遥测仪。默认关闭。",
```
3. 在 `desktop/src/lib/i18n/messages/en/settings.ts` 中更新：
```ts
  "settings.features.inferenceTelemetryHint":
    "Collects real-time TTFT and decode speed, showing a tok/s gauge in the status bar and right detail panel. Off by default.",
```

- [ ] **Step 6: 运行定向测试确认通过**

Run: `cd desktop && npx vitest run src/components/InferencePanel.test.tsx src/components/SettingsFeaturesTab.test.tsx src/lib/i18n/i18n.test.tsx`
Expected: PASS

- [ ] **Step 7: Commit**

```bash
git add desktop/src/components/InferencePanel.tsx \
  desktop/src/components/InferencePanel.test.tsx \
  desktop/src/components/SettingsFeaturesTab.test.tsx \
  desktop/src/lib/i18n/messages/zh/shell.ts \
  desktop/src/lib/i18n/messages/en/shell.ts \
  desktop/src/lib/i18n/messages/zh/settings.ts \
  desktop/src/lib/i18n/messages/en/settings.ts
git commit -m "refactor(desktop): remove demo mode from InferencePanel and i18n"
```

---

### Task 2: 清理 `ThreadDetailPanel`、`MainLayout`、`App` 与截图 Fixture

**Files:**
- Modify: `desktop/src/components/ThreadDetailPanel.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/scripts/browser/inference-panel.tsx`
- Test: `desktop/src/components/ThreadDetailPanel.test.tsx`

**Interfaces:**
- Consumes: `InferencePanel` from `desktop/src/components/InferencePanel.tsx` (`{ snapshot: ThreadTelemetrySnapshot }`)
- Produces:
  - `ThreadDetailPanel` prop `inferenceProps?: { snapshot: ThreadTelemetrySnapshot }`
  - `MainLayoutModel["inference"]`: `{ enabled: boolean; openInferenceTab: () => void }`

- [ ] **Step 1: 更新 `ThreadDetailPanel.test.tsx` 移除推理演示模式测试**

编辑 `desktop/src/components/ThreadDetailPanel.test.tsx`：
1. 将 `inferenceProps` 简化为 `{ snapshot }`（删除 `demoMode: false`、`onToggleDemoMode: () => {}`）。
2. 删除以下 3 个推理演示模式测试（保留「实时演播台 Tab」里的 `640px` 演示宽测试）：
   - `"widens temporarily in demo mode without persisting the width"`
   - `"does not widen once the user leaves the inference tab in demo mode"`
   - `"never widens on mobile, regardless of demo mode"`

- [ ] **Step 2: 修改 `ThreadDetailPanel.tsx` 移除推理演示扩宽**

编辑 `desktop/src/components/ThreadDetailPanel.tsx`：
1. 删除 `DEMO_PANEL_WIDTH = 520` 常量及其注释；更新 `DEMO_PREVIEW_WIDTH` 注释，去掉“与推理演示同一机制”表述。
2. 将 `inferenceProps` 类型收口为：
```ts
  /** 「推理速度」Tab 的面板 props；缺省时该 Tab 渲染空态而不是崩掉。 */
  inferenceProps?: {
    snapshot: ThreadTelemetrySnapshot;
  };
```
3. 移除 `inferenceDemoActive`，简化 `demoWidth`：
```ts
  const previewDemoActive =
    !isMobile && tab === "preview" && previewProps?.state.demoWide === true;

  const demoWidth = previewDemoActive
    ? viewportSafeWidth(Math.max(width, DEMO_PREVIEW_WIDTH), viewportWidth)
    : null;
  const effectiveWidth = demoWidth ?? width;
```
4. 在拖拽手柄 `onMove` 中移除 `else if (inferenceDemoActive)` 分支：
```ts
      if (!exitedDemo && previewDemoActive) {
        exitedDemo = true;
        previewProps?.state.toggleDemoWide();
      }
```
5. 更新下方第 253 行附近注释，仅保留对 `previewDemoActive` 的说明。

- [ ] **Step 3: 修改 `MainLayout.tsx` 与 `App.tsx` 移除 `inferenceDemoMode` 状态透传**

1. 编辑 `desktop/src/components/MainLayout.tsx`：
   - `MainLayoutModel["inference"]` 改为：
   ```ts
   /** 推理遥测开关与入口。 */
   inference: {
     enabled: boolean;
     openInferenceTab: () => void;
   };
   ```
   - 解构改为：
   ```ts
   const {
     enabled: inferenceTelemetryEnabled,
     openInferenceTab,
   } = model.inference;
   ```
   - 传给 `ThreadDetailPanel` 的 `inferenceProps` 改为：
   ```tsx
              // 开关与快照都在这里一次性交给面板：面板本身不持有开关，
              // 也不决定何时可用——门控只有一个来源。
              inferenceTelemetryEnabled={inferenceTelemetryEnabled}
              inferenceProps={
                inferenceTelemetryEnabled && activeSide === null
                  ? {
                      // 旁支没有自己的遥测：快照是主会话的，旁支视图下同样
                      // 不给（与状态栏徽章同一判据，两处不能各说一套）。
                      // `telemetrySnapshot` 在开关刚开、快照还没到时可能为
                      // null：空快照让面板渲染空态，而不是崩溃。
                      snapshot: telemetrySnapshot ?? EMPTY_INFERENCE_SNAPSHOT,
                    }
                  : undefined
              }
   ```
2. 编辑 `desktop/src/App.tsx`：
   - 删除 `const [inferenceDemoMode, setInferenceDemoMode] = useState(false);` 及其注释。
   - 在 `changeDetailTab` 中删除 `if (tab !== "inference") setInferenceDemoMode(false);` 及注释。
   - 在 `onToggleInferenceTelemetry` 中删除 `setInferenceDemoMode(false);`。
   - 传给 `MainLayout` 的 `inference` 对象改为：
   ```ts
    inference: {
      enabled: inferenceTelemetryEnabled,
      openInferenceTab,
    },
   ```

- [ ] **Step 4: 更新截图 Fixture `desktop/scripts/browser/inference-panel.tsx`**

编辑 `desktop/scripts/browser/inference-panel.tsx`：
1. 删除 `type Mode = "restrained" | "demo";`、`mode` state 与 `window.inferenceProbe.select`。
2. `Panel` 固定宽度 `340`，渲染 `<InferencePanel snapshot={snapshot} />`（不再传 `demoMode` / `onToggleDemoMode`），`data-inference-fixture="default"`。
3. 更新文件头注释，删除对演示模式和 `demoMode` 的描述。

- [ ] **Step 5: 全量类型检查、单测与残留检查**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run src/components/ThreadDetailPanel.test.tsx src/components/InferencePanel.test.tsx src/components/SettingsFeaturesTab.test.tsx src/lib/i18n/i18n.test.tsx src/lib/i18n/i18nCoverage.test.ts src/App.test.tsx
```
Expected: 全部 PASS，无 TypeScript 错误。

再检查全仓残留：
```bash
rg "inferenceDemoMode|DEMO_PANEL_WIDTH|DEMO_CHART_HEIGHT|onToggleDemoMode|inference\.(demoMode|exitDemoMode|peakTokPerSec)" desktop/
```
Expected: 无任何匹配（退出码 1）。

- [ ] **Step 6: 运行完整前端测试与 CI 门禁**

Run:
```bash
cd desktop && npx vitest run
cd ../yi-agent-rs && just ci-fast
```
Expected: 全部 PASS。

- [ ] **Step 7: Commit**

```bash
git add desktop/src/components/ThreadDetailPanel.tsx \
  desktop/src/components/ThreadDetailPanel.test.tsx \
  desktop/src/components/MainLayout.tsx \
  desktop/src/App.tsx \
  desktop/scripts/browser/inference-panel.tsx
git commit -m "refactor(desktop): remove inference demo mode wiring and fixture"
```
