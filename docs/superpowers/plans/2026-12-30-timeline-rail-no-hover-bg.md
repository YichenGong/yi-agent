# 对话时间线磁力条去除悬浮背景实施计划（Timeline Rail No Hover Background）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 移除对话时间线磁力条 `[data-turn-milestone-track]` 在鼠标悬浮时的背景色（`hover:bg-raised/60` 与冗余的 `transition-colors`），保留既有磁力吸附动效、热区内边距与右侧浮层交互。

**Architecture:** 仅修改 `desktop/src/components/TurnMilestoneRail.tsx` 中 `[data-turn-milestone-track]` 容器的 Tailwind 类名，不触碰 `railProximity.ts`、刻度横条样式、右侧浮层样式及滚动/跳转逻辑。同步在 `TurnMilestoneRail.test.tsx` 中补充回归单测，使用现有 `turn-milestone-rail` 浏览器夹具进行浅色/深色截图核对，并更新项目进度文档。

**Tech Stack:** React 19、TypeScript、Tailwind CSS v4、Vitest + `@testing-library/react`、headless Chrome 截图脚本（`desktop/scripts/browser/shot.mjs`）。

## Global Constraints

- 只移除 `[data-turn-milestone-track]` 上的 `transition-colors` 与 `hover:bg-raised/60`，保留 `cursor-pointer rounded-full px-1.5 py-2`。
- 不得改动刻度横条（`[data-turn-milestone-tick] > span`）的磁力宽度计算（`railProximity.ts`）、颜色高亮（`colorClass`）、过渡类（`transitionClass`）及 `prefers-reduced-motion` 行为。
- 不得改动右侧浮层 `[data-turn-milestone-popover]` 的背景（`bg-panel/95`）及浮层列表项的 `hover:bg-raised/60`。
- 完整保留既有 DOM 与无障碍契约属性（`data-turn-milestone-rail`、`data-turn-milestone-track`、`data-turn-milestone-ticks`、`data-turn-milestone-tick`、`data-turn-milestone-nearest`、`data-turn-milestone-popover`、`data-turn-milestone-list`、`data-turn-milestone-item`、`data-turn-milestone-previewed`、`aria-label`、`aria-current`）。
- 提交信息使用 conventional commits，首行 <= 72 字符，不写 `Co-Authored-By`。
- 完成后在 `desktop/` 下跑 `npx vitest run src/components/TurnMilestoneRail.test.tsx`、`npx tsc --noEmit`、`npm run build`，并用 `turn-milestone-rail` 夹具在 1280x800 视口下生成浅色/深色截图确认。

---

### Task 1: 移除磁力条轨道悬浮背景并补充回归单测

**Files:**
- Modify: `desktop/src/components/TurnMilestoneRail.tsx:456-462`
- Test: `desktop/src/components/TurnMilestoneRail.test.tsx:861-883`

**Interfaces:**
- Consumes: `TurnMilestoneRailProps`（无变更）。
- Produces: `[data-turn-milestone-track]` 节点类名调整为 `cursor-pointer rounded-full px-1.5 py-2`（无 `bg-*` / `hover:bg-*` / `transition-colors`），其余 props、事件处理、DOM 属性与子结构保持完全不变。

- [ ] **Step 1: 写失败测试——断言磁力条轨道不含背景色或悬浮背景色类且保留命中热区类**

在 `desktop/src/components/TurnMilestoneRail.test.tsx` 的 `describe("TurnMilestoneRail", ...)` 末尾（第 882 行 `});` 之前）追加：

```tsx
  it("renders the magnetic track without any hover background fill while keeping hit padding", () => {
    const { container } = render(
      <RailHarness milestones={makeMilestones(4)} leftSlackOverride={100} />,
    );
    const track = container.querySelector<HTMLElement>("[data-turn-milestone-track]")!;
    const classes = track.className.split(/\s+/).filter(Boolean);

    expect(classes).toContain("cursor-pointer");
    expect(classes).toContain("px-1.5");
    expect(classes).toContain("py-2");
    expect(classes).not.toContain("transition-colors");
    expect(classes.some((cls) => cls.startsWith("hover:bg-") || cls.startsWith("bg-"))).toBe(
      false,
    );
  });
```

- [ ] **Step 2: 运行单测确认失败**

Run:
```bash
cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx -t "without any hover background fill"
```
Expected: FAIL——当前 `track.className` 包含 `transition-colors` 与 `hover:bg-raised/60`。

- [ ] **Step 3: 修改 `TurnMilestoneRail.tsx` 轨道容器类名**

在 `desktop/src/components/TurnMilestoneRail.tsx` 第 456–462 行，将：

```tsx
        <div
          data-turn-milestone-track=""
          onMouseMove={handleTrackMouseMove}
          onMouseLeave={handleTrackMouseLeave}
          onClick={handleTrackClick}
          className="cursor-pointer rounded-full px-1.5 py-2 transition-colors hover:bg-raised/60"
        >
```

改为：

```tsx
        <div
          data-turn-milestone-track=""
          onMouseMove={handleTrackMouseMove}
          onMouseLeave={handleTrackMouseLeave}
          onClick={handleTrackClick}
          className="cursor-pointer rounded-full px-1.5 py-2"
        >
```

- [ ] **Step 4: 运行单测、类型检查与构建确认通过**

Run:
```bash
cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx && npx tsc --noEmit && npm run build
```
Expected: 全部测试 PASS，`tsc --noEmit` 与 `npm run build` 退出码均为 0。

- [ ] **Step 5: 提交 Task 1**

```bash
git add desktop/src/components/TurnMilestoneRail.tsx desktop/src/components/TurnMilestoneRail.test.tsx
git commit -m "fix(desktop): remove hover background on timeline magnetic rail track"
```

---

### Task 2: 视觉截图核对与项目进度登记

**Files:**
- Modify: `docs/project-management/desktop.md`（在对应分组新增已完成项）
- Modify: `docs/project-management/README.md`（同步 desktop 模块已完成/总计计数）

**Interfaces:**
- Consumes: 现有浏览器截图夹具 `desktop/scripts/browser/turn-milestone-rail.tsx`（通过 `npm run shot -- --page turn-milestone-rail` 调用）。
- Produces: 浅色/深色主题截图验收记录与同步更新后的项目进度文档。

- [ ] **Step 1: 生成浅色与深色主题截图并目视检查**

Run:
```bash
cd desktop && npm run shot -- --page turn-milestone-rail --viewport 1280x800 --theme light && npm run shot -- --page turn-milestone-rail --viewport 1280x800 --theme dark
```
Expected: 两张 PNG 截图生成于 `.artifacts/shots/`。用 `view_image` 检查两张截图，确认：
1. 浅色与深色主题下，左侧时间线磁力条渲染清晰、无冗余底色块；
2. 轨道位置、刻度间距与正文列布局无偏移或裁切。

- [ ] **Step 2: 同步更新项目进度文档**

在 `docs/project-management/desktop.md` 对应分组新增一条 `[x]` 记录（附可验证判据 `desktop/src/components/TurnMilestoneRail.tsx` 与 `desktop/src/components/TurnMilestoneRail.test.tsx`），并在 `docs/project-management/README.md` 同步更新 `desktop` 模块的已完成/总计计数。

- [ ] **Step 3: 提交 Task 2**

```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs(desktop): track timeline rail hover background removal"
```
