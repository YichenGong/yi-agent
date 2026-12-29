# 停止按钮方块图标放大实施计划（Stop Square Icon Size）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在不改变停止按钮 32×32 外圈尺寸的前提下，把主输入框与旁支输入框里的停止方块图标从 8px 放大到 12px，并同步放大「停止中…」转圈图标到 16px，使停止符号在圆内更醒目、与发送按钮图标同尺度。

**Architecture:** 只改两处已经独立存在的停止按钮图标 JSX：`MessageInput.tsx` 的 `stopIcon`（静止方块 + stopping 转圈）与 `SideChatPanel.tsx` 停止按钮内的方块 SVG。外圈 `<button>` 类名（`h-8 w-8 ... rounded-full bg-stop-bg`）保持不变，因此不牵动工具栏几何与任何交互逻辑；测试补上尺寸断言，并用 `composer-alignment` 浏览器夹具与截图做几何与视觉验收。

**Tech Stack:** React 19、TypeScript、Tailwind CSS v4、Vitest + `@testing-library/react`、headless Chrome 检查脚本（`desktop/scripts/browser/composer-alignment-check.mjs`）与 `ui-screenshot` 截图 CLI。

## Global Constraints

- 外圈停止按钮保持 `h-8 w-8`（32×32）圆形容器，不得改成更大的尺寸（方案 C 已否决）。
- 不得修改发送按钮、附加文件按钮、Mode / 模型控件的尺寸或位置。
- 不得修改 `TraceComposer` 的文字型「停止任务」按钮与 `ProcessDetail` 的结束进程按钮。
- 不得修改任何 i18n 文案（`input.stop` / `input.stopping`）、颜色 token（`--stop-bg` / `--stop-hover` / `--stop-fg`），不得修改 `aria-label` / `title` / `aria-busy` 属性赋值。
- 不得修改 Stop 的显示条件、`stopping` 禁用逻辑或点击回调。
- 方块图标统一为：`<svg viewBox="0 0 16 16" aria-hidden="true" className="h-4 w-4 shrink-0">` + `<rect x="2" y="2" width="12" height="12" rx="2" fill="currentColor" />`。
- 「停止中…」转圈 SVG 的类名统一为 `h-4 w-4 shrink-0 animate-spin`。
- 提交信息用 conventional commits，首行 ≤ 72 字符，不写 `Co-Authored-By`。
- 完成后在 `desktop/` 下跑 `npx tsc --noEmit`、`npx vitest run src/components/MessageInput.test.tsx src/components/SideChatPanel.test.tsx`、`npm run test:browser:composer-alignment`。

---

### Task 1: 主输入框停止图标放大（`MessageInput`）

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx:1042-1061`（`stopIcon` 定义）
- Test: `desktop/src/components/MessageInput.test.tsx:419-463`（`square-icon` 三处断言所在块）
- Verify: `desktop/scripts/browser/composer-alignment.tsx`（仅经截图/几何脚本使用，不改代码）

**Interfaces:**
- Consumes: `MessageInput` 现有 `stopping` prop 与 `t("input.stop")` / `t("input.stopping")` 文案（均不变）。
- Produces: 静止态方块图标 12px（`h-4 w-4` 盒子、`viewBox 0 0 16 16`、`rect 12×12 rx=2`）；`stopping` 态转圈图标 `h-4 w-4`；外圈按钮仍为 `h-8 w-8`。

- [ ] **Step 1: 写失败测试——钉住方块尺寸、盒子尺寸与外圈尺寸**

在 `desktop/src/components/MessageInput.test.tsx` 中，把现有的两个 `square-icon` 测试替换为下面的版本（同一 `describe` 块内原位置），并更新 `stopping` 两条测试的类名断言：

```tsx
    it("renders the Stop button as a larger square icon on desktop", () => {
      renderInput({ turnActive: true, value: "" });
      const stop = screen.getByRole("button", { name: /^stop$/i });
      expect(stop.textContent).toBe("");
      expect(stop.getAttribute("aria-label")).toBe("Stop");
      expect(stop.getAttribute("title")).toBe("Stop");
      // 外圈仍是 32×32 圆形容器，只有内部图标变大。
      expect(stop.className).toContain("h-8");
      expect(stop.className).toContain("w-8");
      const svg = stop.querySelector("svg");
      expect(svg).not.toBeNull();
      expect(svg?.getAttribute("viewBox")).toBe("0 0 16 16");
      expect(svg?.getAttribute("class")).toContain("h-4");
      expect(svg?.getAttribute("class")).toContain("w-4");
      const rect = stop.querySelector("svg rect");
      expect(rect).not.toBeNull();
      expect(rect?.getAttribute("width")).toBe("12");
      expect(rect?.getAttribute("height")).toBe("12");
      expect(rect?.getAttribute("rx")).toBe("2");
      expect(rect?.getAttribute("fill")).toBe("currentColor");
    });

    it("renders the same larger square icon on mobile", () => {
      renderInput({ isMobile: true, turnActive: true, value: "" });
      const stop = screen.getByRole("button", { name: /^stop$/i });
      expect(stop.textContent).toBe("");
      const svg = stop.querySelector("svg");
      expect(svg?.getAttribute("viewBox")).toBe("0 0 16 16");
      expect(svg?.getAttribute("class")).toContain("h-4");
      expect(svg?.getAttribute("class")).toContain("w-4");
      const rect = stop.querySelector("svg rect");
      expect(rect?.getAttribute("width")).toBe("12");
      expect(rect?.getAttribute("height")).toBe("12");
      expect(rect?.getAttribute("rx")).toBe("2");
    });
```

再把这两条 `stopping` 测试里对图标类名的断言改为放大后的尺寸：

```tsx
      expect(stop.querySelector("svg")?.getAttribute("class")).toContain("h-4");
      expect(stop.querySelector("svg")?.getAttribute("class")).toContain("w-4");
      expect(stop.querySelector("svg")?.getAttribute("class")).toContain("animate-spin");
```

（原断言是 `toContain("animate-spin")`；两条 `stopping` 测试都要补上 `h-4` 与 `w-4` 两条断言，保留 `animate-spin`。）

- [ ] **Step 2: 运行测试确认失败**

Run:
```bash
cd desktop && npx vitest run src/components/MessageInput.test.tsx -t "square icon"
```
Expected: FAIL——`viewBox` 实际为 `"0 0 12 12"`、`class` 含 `h-3`/`w-3` 不含 `h-4`/`w-4`、`rect width` 实际为 `"8"`。

- [ ] **Step 3: 修改 `stopIcon` 实现**

在 `desktop/src/components/MessageInput.tsx` 中，把 `stopIcon` 的两段 SVG 改为：

```tsx
  const stopIcon = stopping ? (
    <svg
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={2}
      aria-hidden="true"
      className="h-4 w-4 shrink-0 animate-spin"
    >
      <circle cx="8" cy="8" r="5.5" className="opacity-30" />
      <path d="M13.5 8a5.5 5.5 0 0 0-5.5-5.5" strokeLinecap="round" />
    </svg>
  ) : (
    <svg viewBox="0 0 16 16" aria-hidden="true" className="h-4 w-4 shrink-0">
      <rect x="2" y="2" width="12" height="12" rx="2" fill="currentColor" />
    </svg>
  );
```

同时更新紧邻的注释块（`MessageInput.tsx:1106` 附近）中对槽位与方块的说明：外圈仍是 32×32 圆形槽位；方块改为 12px（`viewBox 16` 内 12×12、圆角 2），与发送按钮图标同尺度。

- [ ] **Step 4: 运行测试确认通过**

Run:
```bash
cd desktop && npx vitest run src/components/MessageInput.test.tsx
```
Expected: PASS（含新增的 `square icon` 断言与两条 `stopping` 断言），0 failed。

- [ ] **Step 5: 视觉与几何验收**

Run:
```bash
cd desktop && npm run shot -- --page composer-alignment --probe "probe.setDesktopSqueeze({ turnActive: true })" --theme light
cd desktop && npm run shot -- --page composer-alignment --probe "probe.setDesktopSqueeze({ turnActive: true })" --theme dark
```
Expected: 命令打印 PNG 绝对路径；查看图片确认停止按钮方块明显大于改前、在圆内居中，工具栏其余按钮位置不变。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "feat(desktop): enlarge stop button square icon to 12px"
```

### Task 2: 旁支输入框停止图标同步放大（`SideChatPanel`）

**Files:**
- Modify: `desktop/src/components/SideChatPanel.tsx:346-351`（停止按钮内方块 SVG）
- Test: `desktop/src/components/SideChatPanel.test.tsx:160-165`（`shows only Stop while the side turn is running...` 用例）

**Interfaces:**
- Consumes: `SideChatPanel` 现有 `running` / `stopping` 状态与 `t("input.stop")` / `t("input.stopping")` 文案（均不变）。
- Produces: 旁支停止按钮内的方块图标与 `MessageInput` 完全一致（`h-4 w-4` 盒子、`viewBox 0 0 16 16`、`rect 12×12 rx=2`）；外圈按钮仍为 `h-8 w-8`。

- [ ] **Step 1: 写失败测试——旁支停止按钮图标尺寸**

在 `desktop/src/components/SideChatPanel.test.tsx` 中，紧接 `"shows only Stop while the side turn is running and calls onStop"` 用例之后新增：

```tsx
  it("renders the side Stop button with the shared 12px square icon inside a 32px circle", () => {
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
    expect(rect?.getAttribute("width")).toBe("12");
    expect(rect?.getAttribute("height")).toBe("12");
    expect(rect?.getAttribute("rx")).toBe("2");
    expect(rect?.getAttribute("fill")).toBe("currentColor");
  });
```

- [ ] **Step 2: 运行测试确认失败**

Run:
```bash
cd desktop && npx vitest run src/components/SideChatPanel.test.tsx -t "shared 12px square icon"
```
Expected: FAIL——当前 `viewBox` 为 `"0 0 12 12"`、类名含 `h-3`/`w-3`、`rect width` 为 `"8"`。

- [ ] **Step 3: 修改 `SideChatPanel` 的方块 SVG**

在 `desktop/src/components/SideChatPanel.tsx` 停止按钮中，把方块 SVG 改为：

```tsx
                <svg viewBox="0 0 16 16" aria-hidden="true" className="h-4 w-4 shrink-0">
                  <rect x="2" y="2" width="12" height="12" rx="2" fill="currentColor" />
                </svg>
```

外圈 `<button>` 的 `className`、`disabled`、`aria-*`、`onClick` 一律不动。

- [ ] **Step 4: 运行两处测试确认通过**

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
Expected: tsc 0 error；build 成功；`composer-alignment` 检查脚本打印 PASS 行并以 exit 0 结束。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/components/SideChatPanel.tsx desktop/src/components/SideChatPanel.test.tsx
git commit -m "feat(desktop): match side chat stop icon size to composer"
```

### Task 3: 项目进度登记

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: Task 1 与 Task 2 的代码位置、测试名与设计/计划文档路径。
- Produces: 新增一条顶层 `[x]` 清单条目与索引计数更新。

- [ ] **Step 1: 在 `docs/project-management/desktop.md` 追加条目**

在 `desktop.md` 末尾（或最近的 UI 精修分节之后）追加一个分节与一条 `[x]` 顶层条目，格式与既有条目一致：

```markdown
## 停止按钮方块图标放大（spec 2026-12-30-stop-button-square-icon-size-design）

- [x] **主输入框与旁支输入框的停止方块图标放大到 12px** — `desktop/src/components/MessageInput.tsx` 的 `stopIcon`（静止态 `viewBox 0 0 16 16` + `h-4 w-4` + `rect 12×12 rx=2`；`stopping` 转圈图标 `h-4 w-4`）与 `desktop/src/components/SideChatPanel.tsx` 停止按钮内方块 SVG 同步放大；外圈按钮保持 `h-8 w-8`（32×32）不变。判据：`cd desktop && npx vitest run src/components/MessageInput.test.tsx src/components/SideChatPanel.test.tsx`（含 `renders the Stop button as a larger square icon on desktop` / `... on mobile` / `renders the side Stop button with the shared 12px square icon inside a 32px circle`）、`npx tsc --noEmit`、`npm run test:browser:composer-alignment`。 — [spec](../superpowers/specs/2026-12-30-stop-button-square-icon-size-design.md) · [plan](../superpowers/plans/2026-12-30-stop-button-square-icon-size.md) Task 1–2
```

- [ ] **Step 2: 更新 `docs/project-management/README.md` 的 desktop 计数与索引链接**

把 desktop 行的计数 `414 / 446` 改为 `415 / 447`（新增 1 条 `[x]` 顶层条目），并在该行链接列表最前面插入：

```markdown
[停止按钮方块图标放大 spec](../superpowers/specs/2026-12-30-stop-button-square-icon-size-design.md) · [plan](../superpowers/plans/2026-12-30-stop-button-square-icon-size.md) · 
```

（插入后确认链接前后仍以 `·` 分隔且 Markdown 表格列未被破坏。）

- [ ] **Step 3: 校验计数**

Run:
```bash
cd .. && grep -cE '^- \[x\]' docs/project-management/desktop.md && grep -cE '^- \[[x -]\]' docs/project-management/desktop.md
```
Expected: 已完成数 415，总计 447（与 README 表格一致）。若实际统计口径有出入，以命令输出为准回填 README 的两个数字。

- [ ] **Step 4: 提交**

```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs(progress): record stop square icon size change"
```
