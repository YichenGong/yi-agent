# 停止按钮方块图标微调为 10px 实施计划（Stop Square Icon 10px）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在保持停止按钮 32×32 外圈与 16×16 SVG 盒子不变的前提下，把主输入框与旁支输入框的停止方块实体边长从 12px 缩小 2px 至 10px（`x="3" y="3" width="10" height="10" rx="2"`），并同步更新单测与项目进度文档。

**Architecture:** 仅修改两处独立的静止态停止方块 `<rect>` 属性：`desktop/src/components/MessageInput.tsx` 的 `stopIcon` 与 `desktop/src/components/SideChatPanel.tsx` 的停止按钮 SVG。外圈 `<button>`（`h-8 w-8`）、SVG 盒子（`viewBox="0 0 16 16"`、`h-4 w-4`）以及 `stopping` 转圈图标均保持不变；同步更新两份 Vitest 单测断言，并以 `composer-alignment` 浏览器几何校验与浅/深色截图完成验收。

**Tech Stack:** React 19、TypeScript、Tailwind CSS v4、Vitest + `@testing-library/react`、headless Chrome 检查脚本（`desktop/scripts/browser/composer-alignment-check.mjs`）与 `ui-screenshot` 截图 CLI。

## Global Constraints

- 外圈停止按钮保持 `h-8 w-8`（32×32px）圆形容器，不得修改尺寸或工具栏布局。
- 静止态方块 SVG 统一为：`<svg viewBox="0 0 16 16" aria-hidden="true" className="h-4 w-4 shrink-0">` + `<rect x="3" y="3" width="10" height="10" rx="2" fill="currentColor" />`。
- `MessageInput.tsx` 中 `stopping` 态的环形加载 SVG（`h-4 w-4 shrink-0 animate-spin`）保持不变。
- 不得修改发送按钮、附加文件按钮、Mode / 模型控件、`TraceComposer` 文字型「停止任务」按钮、`ProcessDetail` 结束进程按钮。
- 不得修改颜色 token（`--stop-bg` / `--stop-hover` / `--stop-fg`）、i18n 文案（`input.stop` / `input.stopping`）、`aria-label` / `title` / `aria-busy` 契约，不得修改 Stop 显示条件、`stopping` 禁用逻辑或点击回调。
- Commit message 使用 conventional commits，首行 ≤ 72 字符，不写 `Co-Authored-By`。
- 实施完成后在 `desktop/` 下执行 `npx tsc --noEmit`、`npx vitest run src/components/MessageInput.test.tsx src/components/SideChatPanel.test.tsx`、`npm run build`、`npm run test:browser:composer-alignment` 与浅/深色截图验收。

---

### Task 1: 主输入框停止方块缩小至 10px（`MessageInput`）

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx:1055-1059`（`stopIcon` 静止方块）与 `:1106-1110`（`stopButton` 注释）
- Test: `desktop/src/components/MessageInput.test.tsx:419-453`（桌面端与手机端 Stop 方块尺寸断言）
- Verify: `desktop/scripts/browser/composer-alignment.tsx`（仅经截图/几何脚本验收，不改代码）

**Interfaces:**
- Consumes: `MessageInput` 既有 `stopping` prop、`t("input.stop")` / `t("input.stopping")` 与 `onInterrupt` 回调（均不变）。
- Produces: 主输入框静止态停止方块为 10×10px（`viewBox="0 0 16 16"`、`h-4 w-4`、`rect x="3" y="3" width="10" height="10" rx="2"`）；`stopping` 态转圈图标仍为 `h-4 w-4`；外圈按钮仍为 `h-8 w-8`。

- [ ] **Step 1: 更新单测断言使其在改动前失败（TDD 红灯）**

在 `desktop/src/components/MessageInput.test.tsx:419-453`，将两条 `square icon` 测试更新为断言 10×10px 居中方块：

```tsx
    it("renders the Stop button as a 10px square icon on desktop", () => {
      renderInput({ turnActive: true, value: "" });
      const stop = screen.getByRole("button", { name: /^stop$/i });
      expect(stop.textContent).toBe("");
      expect(stop.getAttribute("aria-label")).toBe("Stop");
      expect(stop.getAttribute("title")).toBe("Stop");
      // 外圈仍是 32×32 圆形容器，内部方块为 10×10 居中。
      expect(stop.className).toContain("h-8");
      expect(stop.className).toContain("w-8");
      const svg = stop.querySelector("svg");
      expect(svg).not.toBeNull();
      expect(svg?.getAttribute("viewBox")).toBe("0 0 16 16");
      expect(svg?.getAttribute("class")).toContain("h-4");
      expect(svg?.getAttribute("class")).toContain("w-4");
      const rect = stop.querySelector("svg rect");
      expect(rect).not.toBeNull();
      expect(rect?.getAttribute("x")).toBe("3");
      expect(rect?.getAttribute("y")).toBe("3");
      expect(rect?.getAttribute("width")).toBe("10");
      expect(rect?.getAttribute("height")).toBe("10");
      expect(rect?.getAttribute("rx")).toBe("2");
      expect(rect?.getAttribute("fill")).toBe("currentColor");
    });

    it("renders the same 10px square icon on mobile", () => {
      renderInput({ isMobile: true, turnActive: true, value: "" });
      const stop = screen.getByRole("button", { name: /^stop$/i });
      expect(stop.textContent).toBe("");
      const svg = stop.querySelector("svg");
      expect(svg?.getAttribute("viewBox")).toBe("0 0 16 16");
      expect(svg?.getAttribute("class")).toContain("h-4");
      expect(svg?.getAttribute("class")).toContain("w-4");
      const rect = stop.querySelector("svg rect");
      expect(rect?.getAttribute("x")).toBe("3");
      expect(rect?.getAttribute("y")).toBe("3");
      expect(rect?.getAttribute("width")).toBe("10");
      expect(rect?.getAttribute("height")).toBe("10");
      expect(rect?.getAttribute("rx")).toBe("2");
    });
```

两条 `stopping` 态测试（`:455-488`）保持不动。

- [ ] **Step 2: 运行测试确认失败**

Run:
```bash
cd desktop && npx vitest run src/components/MessageInput.test.tsx -t "10px square icon"
```
Expected: FAIL——当前 `rect` 的 `x`/`y` 为 `"2"`、`width`/`height` 为 `"12"`，与预期 `"3"` / `"10"` 不符。

- [ ] **Step 3: 修改 `MessageInput.tsx` 的静止方块 `<rect>` 与注释**

在 `desktop/src/components/MessageInput.tsx:1055-1059`，将静止态方块 SVG 改为：

```tsx
    <svg viewBox="0 0 16 16" aria-hidden="true" className="h-4 w-4 shrink-0">
      <rect x="3" y="3" width="10" height="10" rx="2" fill="currentColor" />
    </svg>
```

同时更新 `desktop/src/components/MessageInput.tsx:1106-1108` 的注释：把 `方块 12px（viewBox 16 内 12×12、圆角 2）` 改为 `方块 10px（viewBox 16 内 10×10、居中偏移 3、圆角 2）`。

- [ ] **Step 4: 运行测试确认通过**

Run:
```bash
cd desktop && npx vitest run src/components/MessageInput.test.tsx
```
Expected: PASS，0 failed。

- [ ] **Step 5: 浅色 / 深色截图验收**

Run:
```bash
cd desktop && npm run shot -- --page composer-alignment --probe "probe.setDesktopSqueeze({ turnActive: true })" --theme light
cd desktop && npm run shot -- --page composer-alignment --probe "probe.setDesktopSqueeze({ turnActive: true })" --theme dark
```
Expected: 命令打印 PNG 绝对路径；用 `view_image` 检查浅色与深色截图，确认停止按钮内的方块居中且相比 12px 更克制，工具栏其余控件无偏移。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "fix(desktop): shrink stop button square icon to 10px"
```

### Task 2: 旁支输入框停止方块同步缩小至 10px（`SideChatPanel`）

**Files:**
- Modify: `desktop/src/components/SideChatPanel.tsx:324-326`（停止按钮内方块 SVG）
- Test: `desktop/src/components/SideChatPanel.test.tsx:199-216`（旁支停止按钮图标尺寸断言）

**Interfaces:**
- Consumes: `SideChatPanel` 既有 `running` / `stopping` 状态、`t("input.stop")` / `t("input.stopping")` 与 `onStop` 回调（均不变）。
- Produces: 旁支停止按钮内的方块图标与 `MessageInput` 完全一致（`viewBox="0 0 16 16"`、`h-4 w-4`、`rect x="3" y="3" width="10" height="10" rx="2"`）；外圈按钮仍为 `h-8 w-8`。

- [ ] **Step 1: 更新单测断言使其在改动前失败（TDD 红灯）**

在 `desktop/src/components/SideChatPanel.test.tsx:199-216`，将停止按钮图标尺寸测试更新为：

```tsx
  it("renders the side Stop button with the shared 10px square icon inside a 32px circle", () => {
    renderPanel({ side: makeSide({ running: true, status: "running" }) });
    const stop = screen.getByRole("button", { name: /^stop$/i });
    // 外圈槽位不变。
    expect(stop.className).toContain("h-8");
    expect(stop.className).toContain("w-8");
    const svg = stop.querySelector("svg");
    expect(svg).not.toBeNull();
    expect(svg?.getAttribute("viewBox")).toBe("0 0 16 16");
    expect(svg?.getAttribute("class")).toContain("h-4");
    expect(svg?.getAttribute("class")).toContain("w-4");
    const rect = stop.querySelector("svg rect");
    expect(rect).not.toBeNull();
    expect(rect?.getAttribute("x")).toBe("3");
    expect(rect?.getAttribute("y")).toBe("3");
    expect(rect?.getAttribute("width")).toBe("10");
    expect(rect?.getAttribute("height")).toBe("10");
    expect(rect?.getAttribute("rx")).toBe("2");
    expect(rect?.getAttribute("fill")).toBe("currentColor");
  });
```

- [ ] **Step 2: 运行测试确认失败**

Run:
```bash
cd desktop && npx vitest run src/components/SideChatPanel.test.tsx -t "shared 10px square icon"
```
Expected: FAIL——当前 `rect` 的 `x`/`y` 为 `"2"`、`width`/`height` 为 `"12"`。

- [ ] **Step 3: 修改 `SideChatPanel.tsx` 的方块 `<rect>`**

在 `desktop/src/components/SideChatPanel.tsx:324-326`，将方块 SVG 改为：

```tsx
                <svg viewBox="0 0 16 16" aria-hidden="true" className="h-4 w-4 shrink-0">
                  <rect x="3" y="3" width="10" height="10" rx="2" fill="currentColor" />
                </svg>
```

外圈 `<button>` 的 `className`、`disabled`、`aria-*`、`onClick` 一律不动。

- [ ] **Step 4: 运行两处单测确认通过**

Run:
```bash
cd desktop && npx vitest run src/components/SideChatPanel.test.tsx src/components/MessageInput.test.tsx
```
Expected: PASS，0 failed。

- [ ] **Step 5: 类型检查、构建与几何门禁**

Run:
```bash
cd desktop && npx tsc --noEmit && npm run build && npm run test:browser:composer-alignment
```
Expected: `tsc` 0 error；`build` 成功；`composer-alignment` 检查脚本通过并以 exit 0 结束。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/components/SideChatPanel.tsx desktop/src/components/SideChatPanel.test.tsx
git commit -m "fix(desktop): match side chat stop square icon to 10px"
```

### Task 3: 项目进度登记

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: Task 1 与 Task 2 的代码位置、测试名与本次 spec/plan 文档路径。
- Produces: 新增一条顶层 `[x]` 清单条目并同步更新 `README.md` 中 `desktop` 行的完成计数与链接。

- [ ] **Step 1: 在 `docs/project-management/desktop.md` 末尾追加条目**

在 `docs/project-management/desktop.md` 末尾追加以下分节与 `[x]` 条目：

```markdown
## 停止按钮方块图标微调为 10px（spec 2026-12-30-stop-button-square-icon-10px-design）

- [x] **主输入框与旁支输入框的停止方块图标缩小 2px 至 10px** — `desktop/src/components/MessageInput.tsx` 的 `stopIcon` 静止态方块与 `desktop/src/components/SideChatPanel.tsx` 停止按钮内方块 SVG 统一改为 `viewBox 0 0 16 16` + `h-4 w-4` + `rect x="3" y="3" width="10" height="10" rx="2"`；外圈按钮保持 `h-8 w-8`（32×32）与 `stopping` 转圈图标 `h-4 w-4` 不变。判据：`cd desktop && npx vitest run src/components/MessageInput.test.tsx src/components/SideChatPanel.test.tsx`（含 `renders the Stop button as a 10px square icon on desktop` / `renders the same 10px square icon on mobile` / `renders the side Stop button with the shared 10px square icon inside a 32px circle`）、`npx tsc --noEmit`、`npm run build`、`npm run test:browser:composer-alignment`。 — [spec](../superpowers/specs/2026-12-30-stop-button-square-icon-10px-design.md) · [plan](../superpowers/plans/2026-12-30-stop-button-square-icon-10px.md) Task 1–2
```

- [ ] **Step 2: 统计实际计数并更新 `docs/project-management/README.md`**

先在仓库根目录统计 `desktop.md` 的实际已完成数与总数：

```bash
grep -cE '^- \[x\]' docs/project-management/desktop.md && grep -cE '^- \[[x -]\]' docs/project-management/desktop.md
```

再把 `docs/project-management/README.md` 表格中 `desktop` 行的完成/总计数字更新为命令输出的最新值（当前基线 `447 / 479` → 预期 `448 / 480`），并在该行 `[详情](./desktop.md) · ` 之后插入：

```markdown
[停止按钮方块图标微调为 10px spec](../superpowers/specs/2026-12-30-stop-button-square-icon-10px-design.md) · [plan](../superpowers/plans/2026-12-30-stop-button-square-icon-10px.md) · 
```

确认插入后表格列与 `·` 分隔符完整。

- [ ] **Step 3: 提交**

```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs(progress): record stop square icon 10px adjustment"
```
