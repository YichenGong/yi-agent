# LiveStage 与左侧会话栏 UI 视觉升级 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 按参考视觉稿升级左侧会话栏底色与青蓝选中态、右侧详情栏下划线 Tab，以及 LiveStage 控制栏、定制时间轴、状态变化气泡与圆角矩形预览画布。

**Architecture:** 先在 `desktop/src/index.css` 统一浅色侧栏表面 token 并引入 Light/Dark 同构的青蓝强调色组（`--accent-tint` / `--accent-fg` / `--accent-border` / `--accent-solid` / `--accent-track`），经 `themeContrast.test.ts` 锁死 WCAG 4.5:1 对比度；再依次更新 `ThreadSidebar`、`ThreadDetailPanel` 与 `LivePreviewPanel` 展示层，完整保留所有既有 `data-testid` 和业务状态流，不改动任何 hook 或后端协议。

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`@theme inline`), Vitest + Testing Library, `ui-screenshot` skill.

## Global Constraints

- 所有颜色必须通过 `desktop/src/index.css` 的语义 CSS token 与 Tailwind `@theme inline` 工具类引用，组件 JSX 中禁止硬编码 hex/rgb 色值。
- Light 与 Dark 两套主题同步成立；所有正文/次级文字与新增 `--accent-fg` 必须满足 `desktop/src/themeContrast.test.ts` 的 WCAG AA `>= 4.5:1` 门禁。
- 不新增任何第三方依赖（所有图标使用内联轻量 SVG）。
- 保留 `LivePreviewPanel`、`ThreadSidebar`、`ThreadDetailPanel` 的全部既有 `data-testid`、ARIA 语义与回调签名。
- 严禁在 `main` 分支直接修改或提交，所有工作在 worktree 内完成，合入前跑完桌面单测、类型检查和 `just ci`。

---

### Task 1: 语义色 Token 升级与对比度门禁

**Files:**
- Modify: `desktop/src/index.css:12-205`
- Modify: `desktop/src/themeContrast.test.ts:117-302`

**Interfaces:**
- Produces: Tailwind 语义颜色类 `bg-accent-tint`、`text-accent-fg`、`border-accent-border`、`ring-accent-border`、`bg-accent-solid`、`border-accent-solid`、`bg-accent-track`，以及更新后的浅色表面色（`--surface: #ffffff`、`--panel: #f6f7f9`、`--panel-top: #f6f7f9`、`--accent-soft: #ffffff`、`--accent-soft-border: #e2e6ec`）。

- [ ] **Step 1: 在 `desktop/src/themeContrast.test.ts` 中新增青蓝强调色门禁并更新浅色侧栏卡片断言**

打开 `desktop/src/themeContrast.test.ts`，在文件末尾更新 `new thread button surface hierarchy` 并新增 `accent semantic contrast` 测试块：

```ts
describe("new thread button surface hierarchy", () => {
  it("keeps --accent-soft lighter than --panel-top in both themes", () => {
    expect(luminance(light["--accent-soft"])).toBeGreaterThan(luminance(light["--panel-top"]));
    expect(luminance(dark["--accent-soft"])).toBeGreaterThan(luminance(dark["--panel-top"]));
    expect(light["--accent-soft"]).toBe("#ffffff");
    expect(light["--accent-soft-border"]).toBe("#e2e6ec");
  });
});

describe("accent semantic contrast", () => {
  const ACCENT_TOKENS = [
    "--accent-tint",
    "--accent-fg",
    "--accent-border",
    "--accent-solid",
    "--accent-track",
  ];

  for (const theme of themes) {
    it(`${theme.name}: defines all accent hex tokens and --accent-fg reaches ${FLOOR}:1 on tint/surface/panel`, () => {
      for (const token of ACCENT_TOKENS) {
        expect(theme.tokens[token], `${theme.name} missing ${token}`).toMatch(/^#[0-9a-f]{6}$/);
      }
      const fg = theme.tokens["--accent-fg"];
      for (const bg of ["--accent-tint", "--surface", "--panel"]) {
        const value = contrast(fg, theme.tokens[bg]);
        expect(
          value,
          `${theme.name} --accent-fg=${fg} on ${bg}=${theme.tokens[bg]}`,
        ).toBeGreaterThanOrEqual(FLOOR);
      }
    });
  }
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts`
Expected: FAIL（`--accent-tint` 等 token 尚未定义，且 `--accent-soft` 仍为 `#eff1f3`）。

- [ ] **Step 3: 更新 `desktop/src/index.css` 的 `:root`、`[data-theme="light"]` 和 `@theme inline`**

1. 在 `:root` 中 `--accent-soft-border` 之后添加：

```css
  /* 青蓝主强调色（侧栏选中态、Tab 激活线、LiveStage 交互激活态） */
  --accent-tint: #12333b;
  --accent-fg: #67e8f9;
  --accent-border: #1f5a67;
  --accent-solid: #22d3ee;
  --accent-track: #0e7490;
```

2. 在 `[data-theme="light"]` 中将表面与分隔线 token 更新为参考图的清爽浅色体系，并添加浅色青蓝 token：

```css
  --surface: #ffffff;
  --panel: #f6f7f9;
  --panel-top: #f6f7f9;
  --raised: #eceff3;
  --accent-soft: #ffffff;
  --accent-soft-hover: #f9fafb;
  --accent-soft-border: #e2e6ec;
  --accent-tint: #dff3f6;
  --accent-fg: #0b6b7d;
  --accent-border: #8cd0dc;
  --accent-solid: #0d94a8;
  --accent-track: #74c7d5;
  --line: #e6e9ef;
  --line-strong: #d3d9e2;
```

3. 在 `@theme inline` 中导出 5 个新 token：

```css
  --color-accent-tint: var(--accent-tint);
  --color-accent-fg: var(--accent-fg);
  --color-accent-border: var(--accent-border);
  --color-accent-solid: var(--accent-solid);
  --color-accent-track: var(--accent-track);
```

- [ ] **Step 4: 运行对比度测试验证全绿**

Run: `cd desktop && npx vitest run src/themeContrast.test.ts`
Expected: PASS（所有 Light / Dark 对比度、焦点环与强调色测试全部通过）。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/index.css desktop/src/themeContrast.test.ts
git commit -m "style(desktop): refresh light surface tokens and add teal-cyan accent tokens"
```

---

### Task 2: 左侧会话栏青蓝选中态与顶栏轻量化

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:1600-1615,1705-1715,2670-2680`
- Modify: `desktop/src/components/ThreadSidebar.test.tsx:3700-3715`

**Interfaces:**
- Consumes: Task 1 提供的 `bg-accent-tint`、`text-accent-fg`、`ring-accent-border`。
- Produces: 激活会话行呈淡青蓝圆角底 + 青蓝标题与时间戳；多选非激活行呈半透明青蓝底 + 青蓝内描边。

- [ ] **Step 1: 更新 `desktop/src/components/ThreadSidebar.test.tsx` 中激活行选中态断言**

查看 `desktop/src/components/ThreadSidebar.test.tsx` 第 3704 行附近的激活行测试，将 `expect(activeRow.className).toContain("bg-raised")` 更新为断言青蓝选中态：

```ts
expect(activeRow.className).toContain("bg-accent-tint");
expect(activeRow.className).toContain("text-accent-fg");
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "selected"`
Expected: FAIL（当前激活行仍使用 `bg-raised`）。

- [ ] **Step 3: 更新 `desktop/src/components/ThreadSidebar.tsx` 的选中行、时间戳与顶栏分隔线**

1. 修改约 1604-1610 行的会话行 `className`：

```tsx
        className={`group relative mx-1 flex items-center justify-between gap-1 rounded-lg ${indent} pr-2 py-2 text-[13px] transition-colors ${
          dragId === thread.thread_id ? "opacity-50" : ""
        } ${
          dropOverThread === thread.thread_id ? "ring-1 ring-amber-400 ring-inset" : ""
        } ${
          active
            ? "bg-accent-tint font-medium text-accent-fg"
            : isSelected(thread.thread_id)
              ? "bg-accent-tint/70 text-fg ring-1 ring-accent-border ring-inset"
              : "text-fg-muted hover:bg-raised/60"
        } cursor-pointer`}
```

2. 修改约 1710 行的相对时间戳，使激活行内时间戳同步青蓝配色：

```tsx
              <div className={`text-xs ${active ? "text-accent-fg/80" : "text-fg-faint"}`}>
                {sidebarAge(thread)}
              </div>
```

3. 修改约 2674 行顶栏容器的分隔线为 `border-b border-line/70`（保留 `data-sidebar-top=""` 和 `bg-panel-top`）。

- [ ] **Step 4: 运行侧边栏全量单测**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "style(desktop): apply teal-cyan active selection and unified sidebar tone"
```

---

### Task 3: 右侧详情栏顶栏 Tab 青蓝下划线风格

**Files:**
- Modify: `desktop/src/components/ThreadDetailPanel.tsx:240-290`
- Modify: `desktop/src/components/ThreadDetailPanel.test.tsx`

**Interfaces:**
- Consumes: Task 1 提供的 `text-accent-fg`、`border-accent-solid`。
- Produces: 详情栏顶栏带底部分隔线，激活 Tab 使用青蓝文字与 2px 底部青蓝下划线。

- [ ] **Step 1: 在 `desktop/src/components/ThreadDetailPanel.test.tsx` 中新增激活 Tab 样式断言**

在 `ThreadDetailPanel.test.tsx` 的 `preview` 或顶栏 Tab 测试块中补充：

```ts
it("highlights the active tab with accent text and bottom indicator border", () => {
  render(
    <ThreadDetailPanel
      {...baseProps}
      tab="preview"
      livePreviewEnabled
      previewProps={{ ...previewProps, threadId: "t1" }}
    />,
  );
  const previewTab = screen.getByRole("tab", { name: "实时演播台" });
  const diffTab = screen.getByRole("tab", { name: "Git Diff" });
  expect(previewTab.className).toContain("text-accent-fg");
  expect(previewTab.className).toContain("border-accent-solid");
  expect(diffTab.className).toContain("border-transparent");
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx`
Expected: FAIL（当前激活 Tab 使用 `bg-panel text-fg`）。

- [ ] **Step 3: 更新 `desktop/src/components/ThreadDetailPanel.tsx` 的 `tabClass` 与顶栏容器**

1. 修改第 240-243 行 `tabClass`：

```tsx
  const tabClass = (t: Tab) =>
    `shrink-0 whitespace-nowrap border-b-2 px-1.5 py-2 text-xs transition-colors focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle ${
      tab === t
        ? "border-accent-solid font-medium text-accent-fg"
        : "border-transparent text-fg-muted hover:text-fg"
    }`;
```

2. 修改第 274 行顶栏容器，增加 `border-b border-line` 并贴合下划线：

```tsx
      <div className="flex items-center justify-between gap-1 border-b border-line px-2.5">
```

- [ ] **Step 4: 运行详情栏单测验证通过**

Run: `cd desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadDetailPanel.tsx desktop/src/components/ThreadDetailPanel.test.tsx
git commit -m "style(desktop): use accent underline tabs in ThreadDetailPanel"
```

---

### Task 4: LiveStage 控制区、定制时间轴、状态气泡与圆角矩形画布重构

**Files:**
- Modify: `desktop/src/components/LivePreviewPanel.tsx`
- Modify: `desktop/src/components/LivePreviewPanel.test.tsx`

**Interfaces:**
- Consumes: Task 1 提供的 `bg-accent-tint`、`text-accent-fg`、`border-accent-border`、`bg-accent-solid`、`border-accent-solid`、`bg-accent-track`。
- Produces: 重构后的 `LivePreviewPanel`，保留全部既有 `data-testid`，并新增画布右上角展开按钮 `data-testid="preview-canvas-expand"` 与带节点的时间轴轨道。

- [ ] **Step 1: 在 `desktop/src/components/LivePreviewPanel.test.tsx` 中补充新 UI 行为与结构测试**

在 `LivePreviewPanel.test.tsx` 末尾补充：

```ts
  it("renders a rounded preview viewport frame and lets the canvas expand button toggle demo width", () => {
    const state = makeState({ demoWide: false });
    renderPanel(state);
    const stage = screen.getByTestId("preview-stage");
    expect(stage.className).toContain("rounded-2xl");
    expect(stage.className).toContain("overflow-hidden");

    const expandBtn = screen.getByTestId("preview-canvas-expand");
    fireEvent.click(expandBtn);
    expect(state.toggleDemoWide).toHaveBeenCalledTimes(1);
  });

  it("renders auto-reload as a toggle switch and step capsules with accent styling on the active step", () => {
    const state = makeState({
      autoReload: true,
      steps: [step(1, ["a.ts"]), step(2, ["b.ts"])],
      checkoutStep: 2,
    });
    renderPanel(state);

    const toggle = screen.getByTestId("preview-auto-reload");
    expect(toggle.getAttribute("role")).toBe("switch");
    expect(toggle.getAttribute("aria-checked")).toBe("true");

    const activeCapsule = screen.getByTestId("preview-capsule-2").parentElement!;
    expect(activeCapsule.className).toContain("bg-accent-tint");
    expect(activeCapsule.className).toContain("border-accent-border");
  });
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/LivePreviewPanel.test.tsx`
Expected: FAIL（`preview-canvas-expand` 不存在、`preview-stage` 未带 `rounded-2xl`、`preview-auto-reload` 无 `role="switch"`）。

- [ ] **Step 3: 重构 `desktop/src/components/LivePreviewPanel.tsx`**

在 `desktop/src/components/LivePreviewPanel.tsx` 中按 spec §3.4 实现：
1. 定义轻量内联 SVG 图标辅助函数（不引入第三方库）：刷新、外部打开、自适应视口、桌面/平板/手机图标、演示加宽/还原图标、播放/暂停图标、问号图标。
2. **第 1 区（顶部服务与视口控制区，`border-b border-line px-3.5 py-2.5 flex flex-col gap-2.5`）**：
   - 第 1 行：状态圆点（`data-testid="preview-status"`）+ 状态文案 + 圆角胶囊地址栏（`rounded-xl border border-line bg-surface px-2.5 py-1.5`；内部 `<input data-testid="preview-url-input">` + 当 `detectedUrls.length > 0` 时右侧内嵌紧凑 `<select data-testid="preview-detected-select">`）+ 刷新与外部打开图标按钮。
   - URL 错误提示（`data-testid="preview-url-error"`）。
   - 第 2 行：圆角分段视口器（`auto` 带图标与文案，`desktop`/`tablet`/`mobile` 用图标按钮且 `aria-label`/`title` 保持 i18n 文案，选中项 `bg-accent-tint text-accent-fg`）+ `preview-scale-badge` + `Auto reload` 真实拨动开关（`role="switch"` `aria-checked={state.autoReload}` `aria-pressed={state.autoReload}`，轨道 `bg-accent-track` / `bg-line-strong`）+ `Demo width` 圆角描边按钮 + `?` 使用说明图标按钮（`preview-guide-toggle`）。
3. **第 2 区（播控、定制时间轴与步骤胶囊区，`px-3.5 pt-2.5 pb-2 flex flex-col gap-2.5`）**：
   - 第 1 行：`preview-play` 青蓝柔和胶囊按钮（`bg-accent-tint text-accent-fg border-accent-border/50`）+ `preview-speed` 圆角描边下拉 + 右侧步数读数 + `preview-back-to-live` 翠绿圆点白底描边胶囊。
   - 第 2 行：定制时间轴（计算 `progressPct = lastStep > firstStep ? ((currentStep ?? lastStep) - firstStep) / (lastStep - firstStep) * 100 : 100`），底层灰线 + 青蓝已播放段 + 每个步骤的节点圆点 + 居中圆角方形青蓝描边滑块 + 顶层透明 `<input data-testid="preview-progress" type="range" ...>` 保持全部无障碍与交互语义。
   - 第 3 行：横向可滚动步骤胶囊（两位补零序号 `String(s.step).padStart(2, "0")` + 截断摘要 + `×`/`○` 跳过按钮；选中项 `border-accent-border bg-accent-tint text-accent-fg`，未选中 `border-line bg-panel/60 text-fg-muted`）+ 当前步改动文件芯片。
4. **第 3 区（圆角矩形可视画面 & 状态变化气泡）**：
   - `preview-canvas`：`relative flex min-h-0 flex-1 flex-col overflow-auto bg-surface p-3.5`。
   - 有 `liveUrl` 时：`preview-stage` 带 `rounded-2xl overflow-hidden border border-line bg-surface shadow-sm`；右上角悬浮 `data-testid="preview-canvas-expand"` 圆角白底按钮（点击 `state.toggleDemoWide()`）；左上角渲染 `data-testid="preview-hot-reload"` 翠绿圆点柔和白底状态气泡。
   - 空态 `preview-empty`：包裹在 `rounded-2xl border border-dashed border-line bg-panel/40 p-5` 中。

- [ ] **Step 4: 运行 LivePreviewPanel 与全量桌面测试**

Run: `cd desktop && npx vitest run src/components/LivePreviewPanel.test.tsx && npm run typecheck`
Expected: PASS，零 TypeScript 错误。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/LivePreviewPanel.tsx desktop/src/components/LivePreviewPanel.test.tsx
git commit -m "feat(desktop): redesign LiveStage controls, timeline, status pill, and rounded canvas"
```

---

### Task 5: 视觉截图验收与全量桌面验证

**Files:**
- Verify only (no production code edits expected unless screenshot review reveals polish issues)

- [ ] **Step 1: 运行完整桌面测试与类型检查**

Run: `cd desktop && npm run typecheck && npm run test`
Expected: PASS，全部桌面单测全绿。

- [ ] **Step 2: 使用 `ui-screenshot` skill 截取 Light 与 Dark 主题视觉验收图**

加载项目级 `ui-screenshot` skill，截取包含左侧会话栏与右侧 LiveStage 的桌面 fixture（Light 与 Dark 主题），使用 `view_image` 逐项核对：
1. 左侧栏浅色底色统一清爽，选中会话呈淡青蓝圆角胶囊 + 青蓝文字；
2. 右侧详情栏激活 Tab 呈青蓝文字 + 2px 底部下划线；
3. LiveStage 地址栏、视口分段器、Auto reload 拨动开关、播控区、节点时间轴、步骤胶囊、状态气泡与 `rounded-2xl` 圆角矩形画布无裁切、无重叠、两套主题均清晰可读。

- [ ] **Step 3: 如有视觉细节微调，修正后复跑单测与截图并提交**

```bash
git status -sb
```
Expected: 工作树干净，全部变更已按 conventional commits 提交。
