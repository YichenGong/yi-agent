# TurnProcessFold 上方留白实施计划（TurnProcessFold Top Spacing）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 `TurnProcessFold` 折叠容器上方增加一行空白（`mt-6`，24px），使其与上方用户消息气泡之间保持 28px 视觉间距（与普通 `AgentMessage` 首段上方的视觉间距一致），同时保持下方间距（`mb-1`）不变。

**Architecture:** 仅修改 `desktop/src/components/TurnProcessFold.tsx` 根外壳的 Tailwind margin 类名（`my-1 self-start` → `mt-6 mb-1 self-start`），不改动 `ChatView.tsx`、用户气泡组件或分组逻辑。同步在 `TurnProcessFold.test.tsx` 增加外壳间距回归测试，并在浏览器截图夹具 `desktop/scripts/browser/turn-process-fold.tsx` 补充用户气泡以便在浅色/深色主题下直观验收。

**Tech Stack:** React 19、TypeScript、Tailwind CSS v4、Vitest + `@testing-library/react`、headless Chrome 截图脚本（`desktop/scripts/browser/shot.mjs`）。

## Global Constraints

- 只调整 `TurnProcessFold` 外壳上边距（`my-1 self-start` → `mt-6 mb-1 self-start`），不得修改 `userMessage` / `IncomingSessionBubble` / `AgentMessage` 的边距。
- 保持 `TurnProcessFold` 下边距为 `mb-1`，不改变折叠条与下方最终答复之间的间距。
- 不得修改任何 i18n 文案（`chat.turnProcess.*`）、字号、颜色、左侧竖线（`mt-1 ml-2 border-l border-line pl-2.5`）或底部收起按钮样式。
- 完整保留现有 DOM 与无障碍契约：`data-turn-process-fold`、`data-collapsed`、`data-turn-process-top-toggle`、`data-turn-process-spinner`、`data-turn-process-steps`、`data-turn-process-body`、`data-turn-process-bottom-toggle`、`aria-expanded`，且外壳与内部绝不输出 `data-item-id` / `data-item-index` / `data-transcript-region`。
- 提交信息使用 conventional commits，首行 ≤ 72 字符，不写 `Co-Authored-By`。
- 完成后在 `desktop/` 下跑 `npx vitest run src/components/TurnProcessFold.test.tsx src/components/ChatView.test.tsx`、`npx tsc --noEmit`、`npm run build`，并生成 `turn-process-fold` 浅色/深色截图确认。

---

### Task 1: 为 `TurnProcessFold` 外壳增加一行上方留白与单测

**Files:**
- Modify: `desktop/src/components/TurnProcessFold.tsx:140-146`
- Test: `desktop/src/components/TurnProcessFold.test.tsx:349-383`

**Interfaces:**
- Consumes: `TurnProcessFoldProps`（无变更）。
- Produces: `[data-turn-process-fold]` 根节点类名改为 `mt-6 mb-1 self-start`（保持其余 props、DOM 属性与子结构完全不变）。

- [x] **Step 1: 写失败测试——断言外壳保留一行上方留白且下边距不变**

在 `desktop/src/components/TurnProcessFold.test.tsx` 的 `describe("TurnProcessFold", ...)` 末尾（最后一个 `it(...)` 之后、`});` 之前）追加：

```tsx
  it("adds a blank line of top spacing above the fold shell while preserving bottom margin", () => {
    const { container, rerender, props } = renderFold({
      isActive: true,
      expanded: true,
      timing: { turnId: "t1", startedAt: 1_700_000_000_000 },
      stepCount: 3,
      toolCallCount: 2,
    });

    const activeClasses = shell(container).className.split(/\s+/);
    expect(activeClasses).toContain("mt-6");
    expect(activeClasses).toContain("mb-1");
    expect(activeClasses).toContain("self-start");
    expect(activeClasses).not.toContain("my-1");

    rerender(
      <TurnProcessFold
        {...props}
        isActive={false}
        expanded={false}
        timing={{ turnId: "t1", startedAt: 1_000, durationMs: 66_000 }}
      />,
    );

    const collapsedClasses = shell(container).className.split(/\s+/);
    expect(collapsedClasses).toContain("mt-6");
    expect(collapsedClasses).toContain("mb-1");
    expect(collapsedClasses).not.toContain("my-1");
  });
```

- [x] **Step 2: 运行单测确认失败**

Run:
```bash
cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx -t "adds a blank line of top spacing"
```
Expected: FAIL——`activeClasses` 含 `"my-1"`、不含 `"mt-6"` 与 `"mb-1"`。

- [x] **Step 3: 修改 `TurnProcessFold` 外壳类名**

在 `desktop/src/components/TurnProcessFold.tsx` 第 140-145 行，将：

```tsx
    <div
      data-turn-process-fold={groupKey}
      data-collapsed={expanded ? "false" : "true"}
      className="my-1 self-start"
    >
```

改为：

```tsx
    <div
      data-turn-process-fold={groupKey}
      data-collapsed={expanded ? "false" : "true"}
      className="mt-6 mb-1 self-start"
    >
```

- [x] **Step 4: 运行单测与类型检查确认通过**

Run:
```bash
cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx src/components/ChatView.test.tsx && npx tsc --noEmit
```
Expected: 全部测试 PASS，`tsc --noEmit` 退出码 0。

- [x] **Step 5: 提交 Task 1**

```bash
git add desktop/src/components/TurnProcessFold.tsx desktop/src/components/TurnProcessFold.test.tsx
git commit -m "fix(desktop): add blank line spacing above TurnProcessFold"
```

---

### Task 2: 更新截图夹具、视觉验收与项目进度登记

**Files:**
- Modify: `desktop/scripts/browser/turn-process-fold.tsx:19-63`
- Modify: `docs/project-management/desktop.md`（新增已完成项）
- Modify: `docs/project-management/README.md`（同步 desktop 计数）

**Interfaces:**
- Consumes: `TurnProcessFold`、`AgentMessage` 与 `shot.mjs` 中已注册的 `"turn-process-fold"` 夹具入口。
- Produces: 带用户消息气泡上下文的 `turn-process-fold` 浏览器截图夹具，以及浅色/深色主题截图验收证据。

- [x] **Step 1: 在 `turn-process-fold.tsx` 三个演示回合上方补入用户消息气泡**

将 `desktop/scripts/browser/turn-process-fold.tsx` 的三个 `<section>` 更新为如下结构（保留原有状态与文案，在每个 `<TurnProcessFold>` 前加入与 `ChatView.tsx` 一致的用户气泡）：

```tsx
          <section className="flex flex-col">
            <div className="my-1 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap text-white">
              帮我定位一下折叠条的样式定义
            </div>
            <TurnProcessFold
              groupKey="turn-collapsed"
              isActive={false}
              expanded={collapsedTurnExpanded}
              onToggle={() => setCollapsedTurnExpanded((v) => !v)}
              timing={{ turnId: "t1", startedAt: NOW - 66_000, durationMs: 66_000 }}
              stepCount={4}
              toolCallCount={2}
            >
              <AgentMessage text="已查阅相关配置文件并定位到目标组件。" />
            </TurnProcessFold>
            <AgentMessage text="这是一个紧跟在折叠行下方的正文段落，用来直观核对字号、左对齐与视觉层次是否协调。" />
          </section>

          <section className="flex flex-col">
            <div className="my-1 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap text-white">
              展开态和下方正文的层次也一起检查一下
            </div>
            <TurnProcessFold
              groupKey="turn-expanded"
              isActive={false}
              expanded={expandedTurnExpanded}
              onToggle={() => setExpandedTurnExpanded((v) => !v)}
              timing={{ turnId: "t2", startedAt: NOW - 154_000, durationMs: 154_000 }}
              stepCount={6}
              toolCallCount={3}
            >
              <AgentMessage text="我会先查一下组件和主题 token 定义，再对比正文排版和 hover 交互。" />
              <div className="my-1 text-sm text-fg-faint">已读取 desktop/src/index.css</div>
            </TurnProcessFold>
            <AgentMessage text="展开状态下保留左侧细竖线与底部无框收起按钮，确保长执行过程易于收起且与最终答复边界清晰。" />
          </section>

          <section className="flex flex-col">
            <div className="my-1 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap text-white">
              跑一下完整测试并确认桌面端渲染效果
            </div>
            <TurnProcessFold
              groupKey="turn-active"
              isActive={true}
              expanded={activeTurnExpanded}
              onToggle={() => setActiveTurnExpanded((v) => !v)}
              timing={{ turnId: "t3", startedAt: NOW - 12_000 }}
              stepCount={2}
              toolCallCount={1}
            >
              <AgentMessage text="正在运行单元测试并检查桌面端渲染效果。" />
            </TurnProcessFold>
          </section>
```

- [x] **Step 2: 运行构建与浅色/深色截图验收**

Run:
```bash
cd desktop && npm run build && npm run shot -- --page turn-process-fold --theme light && npm run shot -- --page turn-process-fold --theme dark
```
Expected: `npm run build` 退出码 0；两张 PNG 截图生成于 `.artifacts/shots/`。用 `view_image` 检查两张截图，确认：
1. 三个回合中，用户蓝色气泡与下方 `TurnProcessFold` 之间均有清晰的一行空白（约 28px）；
2. `TurnProcessFold` 与下方 `AgentMessage` 间距无异常；
3. 浅色与深色主题均可读、无裁切。

- [x] **Step 3: 同步更新项目进度文档**

在 `docs/project-management/desktop.md` 对应分组新增一条 `[x]` 记录（附判据 `desktop/src/components/TurnProcessFold.tsx`、`desktop/src/components/TurnProcessFold.test.tsx`），并在 `docs/project-management/README.md` 同步更新 `desktop` 模块的已完成/总计计数。

- [x] **Step 4: 提交 Task 2**

```bash
git add desktop/scripts/browser/turn-process-fold.tsx docs/project-management/desktop.md docs/project-management/README.md
git commit -m "chore(desktop): update turn-process-fold fixture and track progress"
```
