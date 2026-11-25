# 灵动岛运行中指示器：旋转圆环 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把灵动岛走马灯左侧那个静态的 `◐` 字符换成与侧栏一致的旋转圆环，且不因每秒重渲染 / 翻页重排而跳回起点。

**Architecture:** 圆环复用仓库已有的 `StatusBadge` 形态（`size-3 rounded-full border-2 border-line-strong border-t-fg`），旋转复用 `useSpinPhase`（WAAPI，相位锚定墙钟）而非 CSS `animate-spin`。仅 jsdom 等无 WAAPI 环境回退到 `motion-safe:animate-spin`。命中 `prefers-reduced-motion` 时圆环静止保留。

**Tech Stack:** React 19 + TypeScript，Tailwind CSS 4，vitest + @testing-library/react（jsdom，**无** `@testing-library/jest-dom`），Web Animations API。

**Spec:** [2026-11-25-island-spinner-design.md](../specs/2026-11-25-island-spinner-design.md)

## Global Constraints

- 圆环尺寸固定 `size-3`（12px），与 `ThreadSidebar.tsx` 的 `StatusBadge` / `ActiveSessionCount` 完全一致。
- 旋转必须用 `useSpinPhase`（`desktop/src/lib/useSpinPhase.ts`），**不得**用裸 CSS `animate-spin` 作为主驱动。
- 兜底类名必须是 `motion-safe:animate-spin`，**不得**是裸 `animate-spin` —— 既有测试 `does not animate unconditionally` 会扫出裸类名并失败。
- 减少动态效果判断必须用 `prefersReducedMotion()`（`desktop/src/lib/prefersReducedMotion.ts`），不得复制第五份实现。
- 命中减少动态效果时圆环**仍渲染**（静止），不隐藏、不换图标。
- 岛宽仍为 472px；不得改变 `gap-2` / `px-3` / `py-1` 等既有布局类。
- 不得修改 `ThreadSidebar.tsx`、翻页状态机（`marquee.ts` / `index` / `phase` / 定时器）。
- 本工作区**没有** `@testing-library/jest-dom`：断言只能用 `toBeTruthy` / `toBeNull` / `toBe` / `toContain` / `toEqual`，禁止 `toBeInTheDocument`。
- jsdom 环境实测：`window.matchMedia` 为 `undefined`，`Element.prototype.animate` 为 `undefined`（因此 `supportsWaapi()` 为 false、`prefersReducedMotion()` 为 false）。测试若需要命中减少动态效果，必须 `vi.stubGlobal("matchMedia", ...)`。
- 提交前在 `desktop/` 跑 `npx tsc --noEmit`；收尾跑 `npx vitest run`。
- 不得在 `main` 上直接改代码。

---

### Task 1: 圆环替换静态字符 + 旋转接线

**Files:**
- Modify: `desktop/src/components/RunningMarquee.tsx`（导入两行、加 ref、换图标节点）
- Test: `desktop/src/components/DynamicIsland.test.tsx`（在 `describe("RunningMarquee 翻页")` 之后新增一个 `describe`）

**Interfaces:**
- Consumes: `useSpinPhase(ref, active)` ← `desktop/src/lib/useSpinPhase.ts`（已存在，签名 `(ref: { readonly current: Element | null }, active: boolean) => void`）；`supportsWaapi()` ← `desktop/src/lib/spinPhase.ts`（已存在）；`prefersReducedMotion()` ← `desktop/src/lib/prefersReducedMotion.ts`（已存在，组件当前已导入）。
- Produces: DOM 标记 `data-island-spinner=""`（供测试与后续定位）；组件对外签名不变 `RunningMarquee({ items, onOpen, intervalMs })`。

- [ ] **Step 1: 写失败的测试**

在 `desktop/src/components/DynamicIsland.test.tsx` **文件末尾**（即 `describe("RunningMarquee 翻页")` 那个块闭合之后）追加：

```tsx
describe("RunningMarquee 运行指示器", () => {
  const two: IslandRunning[] = [
    { threadId: "r1", title: "重构登录模块" },
    { threadId: "r2", title: "修复打包脚本" },
  ];

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  const spinnerOf = (container: HTMLElement) =>
    container.querySelector("[data-island-spinner]") as HTMLElement | null;

  it("renders a ring matching the sidebar indicator", () => {
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} />);
    const spinner = spinnerOf(container);
    expect(spinner).toBeTruthy();
    // 与 ThreadSidebar.tsx 的 StatusBadge 同一形态、同一尺寸（spec §3）。
    const className = spinner!.className;
    expect(className).toContain("size-3");
    expect(className).toContain("rounded-full");
    expect(className).toContain("border-2");
    expect(className).toContain("border-t-fg");
  });

  it("no longer renders the static half-circle character", () => {
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} />);
    // 防止只改了一半：字符留着、圆环也加上了。
    expect(container.textContent ?? "").not.toContain("◐");
  });

  it("falls back to a motion-safe CSS spin where WAAPI is unavailable", () => {
    // jsdom 没有 element.animate，supportsWaapi() 为 false，必须走兜底；
    // 且兜底类名要带 motion-safe: 前缀（既有测试禁止裸 animate-*）。
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} />);
    expect(spinnerOf(container)!.className).toContain("motion-safe:animate-spin");
  });

  it("keeps the ring but does not spin under prefers-reduced-motion", () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query.includes("prefers-reduced-motion"),
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} />);
    const spinner = spinnerOf(container);
    // 静止保留：不隐藏、不换图标（spec §5）。
    expect(spinner).toBeTruthy();
    expect(spinner!.className).not.toContain("animate-spin");
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/components/DynamicIsland.test.tsx`
Expected: FAIL —— 新增 4 例全部失败（`spinnerOf` 返回 null，读 `.className` 抛 `TypeError: Cannot read properties of null`；`toContain("◐")` 那条也会失败，因为此刻字符还在）。既有用例保持通过。

- [ ] **Step 3: 改 import 与 hook 接线**

在 `desktop/src/components/RunningMarquee.tsx` 顶部 import 区，把现有三行：

```tsx
import { useEffect, useState } from "react";
import { marqueeRows, nextMarqueeIndex, safeMarqueeIndex, type MarqueePhase } from "../lib/island/marquee";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import type { IslandRunning } from "../lib/island/model";
```

改为（新增 `useRef`、`supportsWaapi`、`useSpinPhase` 三处导入）：

```tsx
import { useEffect, useRef, useState } from "react";
import { marqueeRows, nextMarqueeIndex, safeMarqueeIndex, type MarqueePhase } from "../lib/island/marquee";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import { supportsWaapi } from "../lib/spinPhase";
import { useSpinPhase } from "../lib/useSpinPhase";
import type { IslandRunning } from "../lib/island/model";
```

在组件体开头（`const [paused, setPaused] = useState(false);` 之后、`const rowsKey = ...` 之前）插入：

```tsx
  // 旋转指示器（spec §4）。必须用 WAAPI 而不是 CSS 动画：这个组件每秒因 `now`
  // 重渲染一次，翻页落地时还会重排 DOM，CSS 动画在两种情形下都会从头重放
  // （圆环跳回 12 点）。useSpinPhase 把相位锚到墙钟，两种情形下都连续。
  const spinnerRef = useRef<HTMLSpanElement>(null);
  const motionReduced = prefersReducedMotion();
  useSpinPhase(spinnerRef, !motionReduced);
```

**命名注意**：这里用 `motionReduced` 而不是 `reduced`，因为组件下方（`if (items.length === 0) return null;` 之后）已经有一个 `const reduced = prefersReducedMotion();` 供轨道的 `transition: none` 使用。**不要删除那一行**，也不要在此处用同名变量 —— 两者取同一函数、同一时刻的同一答案，重复调用无副作用（`matchMedia` 是纯读）。用不同名字是为了让 Step 6 之后无需改动任何既有行。

- [ ] **Step 4: 换掉图标节点**

把组件 return 里的旧节点：

```tsx
      <span aria-hidden="true" className="shrink-0 text-fg-muted motion-safe:animate-pulse">
        ◐
      </span>
```

替换为：

```tsx
      <span
        ref={spinnerRef}
        aria-hidden="true"
        data-island-spinner=""
        // 与 ThreadSidebar 的 StatusBadge 同一形态：四边 line-strong、顶边 fg，
        // 形成 12 点方向的缺口，转起来就是「缺口在跑」。
        // 兜底只给 CSS 类名、且必须带 motion-safe:（既有测试禁止裸 animate-*）。
        className={[
          "shrink-0 rounded-full border-2 border-line-strong border-t-fg size-3",
          !motionReduced && !supportsWaapi() ? "motion-safe:animate-spin" : "",
        ]
          .filter(Boolean)
          .join(" ")}
      />
```

- [ ] **Step 5: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/components/DynamicIsland.test.tsx`
Expected: PASS —— 新增 4 例通过，既有全部用例（含 `does not animate unconditionally`）仍通过。

- [ ] **Step 6: 跑翻转与纯函数回归，确认没碰坏翻页**

Run: `cd desktop && npx vitest run src/lib/island/ src/lib/spinPhase.test.ts`
Expected: PASS（全部）。

- [ ] **Step 7: 类型检查**

Run: `cd desktop && npx tsc --noEmit`
Expected: 无输出。

- [ ] **Step 8: 提交**

```bash
git add desktop/src/components/RunningMarquee.tsx desktop/src/components/DynamicIsland.test.tsx
git commit -m "feat(island): 运行中指示器改为与侧栏一致的旋转圆环"
```

---

### Task 2: 截图确认 + 文档同步 + 全量回归

**Files:**
- Modify: `docs/project-management/desktop.md`（灵动岛小节追加一条）
- Modify: `docs/superpowers/specs/2026-11-24-dynamic-island-design.md`（§8.4 视觉约定补一句运行中指示器）

**Interfaces:**
- Consumes: Task 1 的产出。
- Produces: 无（文档 + 验证）。

- [ ] **Step 1: 截图确认圆环与宽度**

```bash
cd desktop && npm run shot -- --page island-running --viewport 720x400 --probe "islandProbe.running()" --settle 400
```

用 `view_image` 看产物（路径会打印在输出里），确认：

- 左侧是**有缺口的圆环**，不是 `◐`，也不是实心点；
- 圆环在 24px 行高里垂直居中，不把胶囊撑高；
- 胶囊宽度与改动前一致（内容宽 472）。

若圆环与标题基线明显错位，停下报告，不要自行调参。

- [ ] **Step 2: 更新设计文档 §8.4**

在 `docs/superpowers/specs/2026-11-24-dynamic-island-design.md` 的 §8.4「视觉约定」列表末尾追加一条：

```markdown
- 运行中指示器：与侧栏同款的 12px 旋转圆环（`size-3 rounded-full border-2 border-line-strong border-t-fg`），旋转走 `useSpinPhase`（WAAPI，相位锚定墙钟）；`prefers-reduced-motion` 时静止保留。见 [运行中指示器设计](./2026-11-25-island-spinner-design.md)。
```

- [ ] **Step 3: 更新项目进度文档**

在 `docs/project-management/desktop.md` 的灵动岛小节末尾（上一条「走马灯改向上翻页」之后）追加：

```markdown
- [x] 灵动岛运行中指示器改用旋转圆环 — 把走马灯左侧静态的 `◐` 字符（`motion-safe:animate-pulse` 呼吸，半码宽字符上几乎看不出动）换成与 `ThreadSidebar` 的 `StatusBadge` 完全一致的 12px 圆环（`size-3 rounded-full border-2 border-line-strong border-t-fg`），缺口朝上、绕圈旋转。旋转复用 `useSpinPhase`（WAAPI，`currentTime` 锚到墙钟相位）而非 CSS `animate-spin`：该组件每秒因 `now` 重渲染、翻页落地还会重排 DOM，CSS 动画在这两种情形下都会把 `currentTime` 归零（圆环跳回 12 点），WAAPI 不会。无 WAAPI 环境（jsdom / 极老 webview）回退到 `motion-safe:animate-spin`（不是裸 `animate-spin`，既有测试 `does not animate unconditionally` 禁止裸类名）。`prefers-reduced-motion: reduce` 时圆环静止保留，不隐藏不换图标。判据：`cd desktop && npx vitest run src/components/DynamicIsland.test.tsx`（新增 4 例：圆环形态/字符已移除/WAAPI 兜底类名/reduce 下静止保留）；`npx vitest run` 全量；`npx tsc --noEmit`。设计见 [spec](../superpowers/specs/2026-11-25-island-spinner-design.md)。
```

- [ ] **Step 4: 跑前端全量**

Run: `cd desktop && npx vitest run && npx tsc --noEmit && npx vite build`
Expected: 全部 PASS，tsc 无输出，vite 打出 `built in ...`。

- [ ] **Step 5: 提交**

```bash
git add docs/project-management/desktop.md docs/superpowers/specs/2026-11-24-dynamic-island-design.md
git commit -m "docs(island): 同步运行中指示器改为旋转圆环"
```

---

## 自审记录

**1. Spec 覆盖对照**

| Spec 章节 | 落在哪个任务 |
|---|---|
| §3 用 12px 圆环（形态/否决其他方案） | Task 1 Step 4 |
| §4 用 `useSpinPhase` 而非 CSS 动画（附两条根因） | Task 1 Step 3 + Step 4 |
| §4.1 回退必须 `motion-safe:` | Task 1 Step 4 + 测试第 3 例 |
| §5 减少动态效果静止保留、不隐藏不换图标 | Task 1 Step 4 + 测试第 4 例 |
| §6 不改翻页状态机 / 不动岛宽 / 不改 ThreadSidebar | Global Constraints + Task 1 Step 6 回归 |
| §7.1 四条组件测试 | Task 1 Step 1 |
| §7.2 截图人工确认 | Task 2 Step 1 |
| §7.3 回归 | Task 2 Step 4 |
| §8 风险（侧栏未处理 reduce，本轮不改） | Global Constraints 明令不改 `ThreadSidebar.tsx` |
| §9 不做（不加 role/aria-label、不动结果图标） | Task 1 Step 4 的圆环只挂 `aria-hidden` |

无遗漏。

**2. 占位符扫描**

无 `TBD` / `TODO` / 「类似 Task N」。每个代码步骤给了可直接粘贴的实现；两条测试命令都写了预期失败/通过的具体形态。

**3. 类型/命名一致性**

- `useSpinPhase(ref, active)` 在 Task 1 的 InterFaces 与 Step 3 调用一致（第二参为 `!reduced`）。
- `supportsWaapi()` 无参、返回 `boolean`，Step 4 用 `!supportsWaapi()` 取反，与 `spinPhase.ts` 实际签名一致。
- `data-island-spinner` 在 Step 4 的实现与 Step 1 的 `spinnerOf` 选择器里拼写一致。
- 指示器用 `motionReduced`、轨道沿用既有的 `reduced`，两者不同名，故无需删除任何既有行，也不会 `cannot redeclare`。

**4. 实跑核对过的环境事实**

- `desktop/src/lib/useSpinPhase.ts` 导出 `useSpinPhase`，签名 `(ref, active)`：已读原文确认。
- `desktop/src/lib/spinPhase.ts` 导出 `supportsWaapi`：已读原文确认。
- jsdom 下 `window.matchMedia === undefined`、`Element.prototype.animate === undefined`：在 worktree 里写探针实测确认，因此「兜底类名」与「reduce 需 stub」两条断言成立。
- `RunningMarquee` 现有 `const reduced = prefersReducedMotion();` 在 `RunningMarquee.tsx:78`，位于 `return (` 之前、`rows` 之后：已读原文确认；计划改为新变量名 `motionReduced`，避开重复声明，既有行零改动。
