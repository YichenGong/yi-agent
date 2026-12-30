# 对话时间线浮窗视觉精简实施计划（Turn Milestone Popover Cleanup）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 隐藏对话时间线浮窗列表（`[data-turn-milestone-list]`）的原生纵向滚动条（保留滚轮/触控板与左侧刻度联动滚动能力），整颗移除浮窗标题栏右上角的「最新」跳转按钮及其死 i18n 键，并完成单测、构建与双主题截图验收。

**Architecture:** 改动集中在 `desktop/src/components/TurnMilestoneRail.tsx`（移除标题栏右上角按钮与冗余 `latest` 变量、给列表容器加 `[scrollbar-width:none]`）、`desktop/src/index.css`（为 `[data-turn-milestone-list]` 补齐跨引擎 `scrollbar-width: none` 与 `::-webkit-scrollbar { display: none; }` 规则）以及中英文 `shell.ts`（删除 `chat.milestones.jumpLatest` / `chat.milestones.jumpLatestAria`）。不改变左侧刻度轨道、列表自动滚动定位、悬停/焦点收起时序与列表最后一项行内的「最新」徽标。

**Tech Stack:** React 19、TypeScript、Tailwind CSS v4、Vitest + `@testing-library/react`、`ui-screenshot`（`turn-milestone-rail` fixture）。

## Global Constraints

- 必须保留 `[data-turn-milestone-list]` 的 `overflow-y-auto` 与 `max-h-[360px]`，确保滚轮、触控板及 `useLayoutEffect` 自动滚入视野继续工作。
- 隐藏滚动条必须同时提供 `scrollbar-width: none` 与 `[data-turn-milestone-list]::-webkit-scrollbar { display: none; }`，覆盖 macOS WKWebView、Chromium 与 Windows WebView2。
- 仅移除浮窗标题栏右上角的「最新」按钮（`chat.milestones.jumpLatest` / `chat.milestones.jumpLatestAria`）；列表最后一项行内的「最新」小徽标（`chat.milestones.latestBadge`）必须保持不变。
- 不得改动左侧刻度轨道（`[data-turn-milestone-track]` / `[data-turn-milestone-ticks]`）、`border-b border-line` 标题分隔线、`hasOlder` 提示文案与任何展开/收起交互。
- 中英文 `shell.ts` 必须同步删除相同的两个键，保持 i18n 键集合严格对齐。
- Commit message 使用 conventional commits，首行 ≤ 72 字符，不写 `Co-Authored-By`。
- 实施完成后在 `desktop/` 下执行 `npx vitest run src/components/TurnMilestoneRail.test.tsx src/lib/i18n`、`npx tsc --noEmit`、`npm run build` 以及 `turn-milestone-rail` 浅/深色截图验收。

---

### Task 1: 移除浮窗右上角「最新」按钮、隐藏列表滚动条并清理死 i18n 键

**Files:**
- Modify: `desktop/src/components/TurnMilestoneRail.tsx:435-445,538-566`
- Modify: `desktop/src/index.css:1080-1090`（末尾追加 `[data-turn-milestone-list]` 滚动条隐藏规则）
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts:448-457`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts:434-443`
- Test: `desktop/src/components/TurnMilestoneRail.test.tsx:292-317,598-618,725-743`

**Interfaces:**
- Consumes: `TurnMilestoneRailProps`（签名不变）、`t("chat.milestones.header")`、`t("chat.milestones.latestBadge")`、`useLayoutEffect` 内部 `listRef` 滚动定位逻辑。
- Produces: 浮窗标题栏不再包含右上角跳转按钮；`[data-turn-milestone-list]` 同时具备 `overflow-y-auto` 与跨引擎隐藏滚动条样式；`zh/shell.ts` 与 `en/shell.ts` 不再包含 `chat.milestones.jumpLatest` 和 `chat.milestones.jumpLatestAria`。

- [ ] **Step 1: 更新单测断言使其在改动前失败（TDD 红灯）**

在 `desktop/src/components/TurnMilestoneRail.test.tsx` 中更新三处测试：

1. 将 `:292-317` 的 `jumps to selected milestone or latest milestone and closes popover immediately` 改为断言点击列表项跳转并立即关闭，同时断言浮窗标题栏不再渲染右上角「最新」按钮：

```tsx
  it("jumps to selected milestone, closes popover immediately, and omits the header jump-latest button", () => {
    const scrollerRef = { current: null };
    const onJump = vi.fn();
    const milestones = makeMilestones(4);
    const { container } = render(
      <TurnMilestoneRail
        milestones={milestones}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={onJump}
        leftSlackOverride={100}
      />,
    );

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);

    // 浮窗右上角不再渲染「最新」跳转按钮；列表最后一项行内的「最新」徽标保持存在。
    expect(screen.queryByRole("button", { name: "跳转到上一次交互" })).toBeNull();
    expect(
      container.querySelector<HTMLElement>('[data-turn-milestone-item="user-t4"]')!.textContent,
    ).toContain("最新");

    fireEvent.click(screen.getByText("问题 2"));
    expect(onJump).toHaveBeenCalledWith(milestones[1]);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });
```

2. 在 `:602-606`（`scrolls the popover list to the active item without touching the transcript scroller`）补充对隐藏滚动条类名的断言：

```tsx
    const popover = container.querySelector<HTMLElement>("[data-turn-milestone-popover]")!;
    expect(popover.className).toContain("max-h-[360px]");
    const list = container.querySelector<HTMLElement>("[data-turn-milestone-list]")!;
    expect(list.className).toContain("overflow-y-auto");
    expect(list.className).toContain("[scrollbar-width:none]");
```

3. 在 `:725-743`（`uses the English i18n strings and duration format when locale is en`）将 `expect(screen.getByRole("button", { name: "Jump to latest interaction" })).toBeTruthy();` 替换为：

```tsx
    expect(screen.queryByRole("button", { name: "Jump to latest interaction" })).toBeNull();
```

- [ ] **Step 2: 运行测试确认失败**

Run:
```bash
cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx
```
Expected: FAIL——3 条用例失败（右上角按钮仍被渲染、`list.className` 尚不含 `[scrollbar-width:none]`）。

- [ ] **Step 3: 修改 `TurnMilestoneRail.tsx`、`index.css` 与双语 `shell.ts`**

1. 在 `desktop/src/components/TurnMilestoneRail.tsx`：
   - 删除第 439 行 `const latest = milestones[milestones.length - 1];`。
   - 将 `:539-551` 的浮窗标题栏替换为：

     ```tsx
            <div className="mb-1.5 flex items-center border-b border-line pb-1.5">
              <span className="truncate text-xs font-medium text-fg-muted">
                {t("chat.milestones.header", { count: milestones.length })}
              </span>
            </div>
     ```

   - 将 `:559-563` 的列表容器 `className` 改为：

     ```tsx
            <div
              ref={listRef}
              data-turn-milestone-list=""
              className="relative flex max-h-[360px] min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto [scrollbar-width:none]"
            >
     ```

2. 在 `desktop/src/index.css` 末尾追加：

```css
/* 对话时间线浮窗列表隐藏原生滚动条，保留滚轮/触控板与左侧刻度联动滚动能力。 */
[data-turn-milestone-list] {
  scrollbar-width: none;
}

[data-turn-milestone-list]::-webkit-scrollbar {
  display: none;
}
```

3. 在 `desktop/src/lib/i18n/messages/zh/shell.ts` 删除以下两行：

```ts
  "chat.milestones.jumpLatest": "最新",
  "chat.milestones.jumpLatestAria": "跳转到上一次交互",
```

4. 在 `desktop/src/lib/i18n/messages/en/shell.ts` 删除以下两行：

```ts
  "chat.milestones.jumpLatest": "Latest",
  "chat.milestones.jumpLatestAria": "Jump to latest interaction",
```

- [ ] **Step 4: 运行单测、类型检查与构建**

Run:
```bash
cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx src/lib/i18n && npx tsc --noEmit && npm run build
```
Expected: Vitest 全部通过（0 failed）；`tsc` 0 error；`npm run build` 成功。

- [ ] **Step 5: 浅色 / 深色截图验收**

Run:
```bash
cd desktop && npm run shot -- --page turn-milestone-rail --viewport 1200x760 --probe "window.railProbe.open()" --theme light
cd desktop && npm run shot -- --page turn-milestone-rail --viewport 1200x760 --probe "window.railProbe.open()" --theme dark
```
Expected: 命令打印 PNG 绝对路径；用 `view_image` 检查浅色与深色截图，确认：
1. 浮窗标题栏仅显示「对话时间线 · 共 N 轮」，右上角无「最新」文字与边框按钮；
2. 浮窗列表右侧无原生滚动条；
3. 列表最后一项行内的「最新」小徽标保持原样。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/components/TurnMilestoneRail.tsx desktop/src/components/TurnMilestoneRail.test.tsx desktop/src/index.css desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "fix(desktop): hide timeline popover scrollbar and remove header latest button"
```

### Task 2: 项目进度登记

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: Task 1 的代码位置、测试名与本次 spec/plan 文档路径。
- Produces: 新增一条顶层 `[x]` 清单条目并同步更新 `README.md` 中 `desktop` 行的完成计数与链接。

- [ ] **Step 1: 在 `docs/project-management/desktop.md` 末尾追加条目**

在 `docs/project-management/desktop.md` 末尾追加以下分节与 `[x]` 条目：

```markdown
## 对话时间线浮窗视觉精简（spec 2026-12-31-turn-milestone-popover-cleanup-design）

- [x] **隐藏对话时间线浮窗列表原生滚动条并移除标题栏右上角「最新」按钮** — `desktop/src/components/TurnMilestoneRail.tsx` 移除浮窗标题栏右上角「最新」跳转按钮及冗余 `latest` 常量，为 `[data-turn-milestone-list]` 保留 `overflow-y-auto` 并补充 `[scrollbar-width:none]`；`desktop/src/index.css` 追加 `[data-turn-milestone-list]` 的 `scrollbar-width: none` 与 `::-webkit-scrollbar { display: none; }` 跨引擎隐藏规则；`zh/shell.ts` 与 `en/shell.ts` 同步清理死键 `chat.milestones.jumpLatest` / `chat.milestones.jumpLatestAria`（列表最后一项行内「最新」徽标保持不变）。判据：`cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx src/lib/i18n`、`npx tsc --noEmit`、`npm run build`、`npm run shot -- --page turn-milestone-rail --viewport 1200x760 --probe "window.railProbe.open()"` 浅/深色验收。 — [spec](../superpowers/specs/2026-12-31-turn-milestone-popover-cleanup-design.md) · [plan](../superpowers/plans/2026-12-31-turn-milestone-popover-cleanup.md) Task 1
```

- [ ] **Step 2: 统计实际计数并更新 `docs/project-management/README.md`**

先在仓库根目录统计 `desktop.md` 的实际已完成数与总数：

```bash
grep -cE '^- \[x\]' docs/project-management/desktop.md && grep -cE '^- \[[x -]\]' docs/project-management/desktop.md
```

再把 `docs/project-management/README.md` 表格中 `desktop` 行的完成/总计数字更新为命令输出的最新值，并在该行 `[详情](./desktop.md) · ` 之后插入：

```markdown
[对话时间线浮窗视觉精简 spec](../superpowers/specs/2026-12-31-turn-milestone-popover-cleanup-design.md) · [plan](../superpowers/plans/2026-12-31-turn-milestone-popover-cleanup.md) · 
```

确认插入后表格列与 `·` 分隔符完整。

- [ ] **Step 3: 提交**

```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs(progress): record turn milestone popover cleanup"
```
