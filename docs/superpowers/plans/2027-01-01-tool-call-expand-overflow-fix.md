# 会话主画面展开 ToolCall 内容超出视口边界修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复会话主画面中展开 `ToolCallCard` 时内容横向撑破主会话列（被右边界裁切）及大入参纵向无界撑长的问题，确保在宽屏、三栏窄主列、折叠区与平铺模式下均严格有界。

**Architecture:** 在主会话转录链路的三个层级补齐防御性宽度与高度约束：`TurnProcessFold` 外壳从无界 `self-start` 改为 `w-full min-w-0 max-w-full` 并约束 `[data-turn-process-body]`；`ChatView` 的 `ChatItem` 行包裹层增加 `min-w-0 max-w-full`；`ToolCallCard` 根容器与展开区补齐 `min-w-0 max-w-full overflow-hidden`，并将 `Input` / `Result` `<pre>` 统一为 `max-h-64 max-w-full overflow-x-auto overflow-y-auto break-words [overflow-wrap:anywhere]`。

**Tech Stack:** TypeScript, React, Tailwind CSS v4, Vitest, Testing Library (`@testing-library/react`), Headless Chrome (`npm run shot`).

## Global Constraints

- 不得改动 `[data-transcript-scroller]` 的块级滚动容器属性（保留 `ChatView.tsx:2510` 针对 macOS WKWebView `scrollbar-gutter` 的块级约束）。
- 不得改动 `ToolCallRow` 的 `memo` 比较契约及 `TurnProcessFold` 绝不输出 `data-item-id` / `data-item-index` / `data-transcript-region` 的属性契约。
- `TurnProcessFold` 外壳必须保留 `mt-6` 与 `mb-1` 上下外边距，且顶部触发按钮保持 `inline-flex max-w-full` 左对齐外观不变。
- `ToolCallCard` 的 `Input` 与 `Result` 两个 `<pre>` 均必须同时具备 `max-h-64`、`max-w-full`、`overflow-x-auto`、`overflow-y-auto`、`break-words`、`[overflow-wrap:anywhere]`。
- 不修改任何后端 Rust 代码与协议。
- 完成后必须通过 `cd desktop && npx tsc --noEmit && npm test`、headless Chrome 截图检查（`cd desktop && npm run shot -- --page turn-process-fold --viewport 900x900`）以及 `cd yi-agent-rs && just desktop-check && just ci-fast`。

---

### Task 1: 修复 `TurnProcessFold` 外壳与正文容器的宽度约束

**Files:**
- Modify: `desktop/src/components/TurnProcessFold.tsx:140-196`
- Test: `desktop/src/components/TurnProcessFold.test.tsx:431-460`

**Interfaces:**
- Consumes: `TurnProcessFoldProps`（无接口变更）
- Produces: `[data-turn-process-fold]` 具备 `w-full min-w-0 max-w-full`（移除 `self-start`），`[data-turn-process-body]` 具备 `min-w-0 max-w-full`

- [ ] **Step 1: 更新并补充 `TurnProcessFold.test.tsx` 的失败测试**

编辑 `desktop/src/components/TurnProcessFold.test.tsx` 第 431-460 行，将原先断言 `self-start` 的用例改为断言 `w-full` / `min-w-0` / `max-w-full` 且不含 `self-start`，并新增对 `[data-turn-process-body]` 宽度约束的断言：

```tsx
  it("adds a blank line of top spacing above the fold shell and constrains width within the transcript column", () => {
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
    expect(activeClasses).toContain("w-full");
    expect(activeClasses).toContain("min-w-0");
    expect(activeClasses).toContain("max-w-full");
    expect(activeClasses).not.toContain("self-start");
    expect(activeClasses).not.toContain("my-1");

    const body = container.querySelector<HTMLElement>("[data-turn-process-body]")!;
    const bodyClasses = body.className.split(/\s+/);
    expect(bodyClasses).toContain("min-w-0");
    expect(bodyClasses).toContain("max-w-full");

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
    expect(collapsedClasses).toContain("w-full");
    expect(collapsedClasses).toContain("min-w-0");
    expect(collapsedClasses).toContain("max-w-full");
    expect(collapsedClasses).not.toContain("self-start");
    expect(collapsedClasses).not.toContain("my-1");
  });
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npm test -- src/components/TurnProcessFold.test.tsx`
Expected: FAIL，提示 `activeClasses` 不包含 `w-full` / `min-w-0` / `max-w-full` 且仍包含 `self-start`。

- [ ] **Step 3: 修改 `TurnProcessFold.tsx` 宽度类**

在 `desktop/src/components/TurnProcessFold.tsx` 中更新两处 `className`：

1. 第 141-145 行：
```tsx
    <div
      data-turn-process-fold={groupKey}
      data-collapsed={expanded ? "false" : "true"}
      className="mt-6 mb-1 w-full min-w-0 max-w-full"
    >
```

2. 第 191-194 行：
```tsx
        <div
          data-turn-process-body=""
          className="mt-1 ml-2 min-w-0 max-w-full border-l border-line pl-2.5"
        >
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npm test -- src/components/TurnProcessFold.test.tsx`
Expected: PASS，全部用例通过。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/TurnProcessFold.tsx desktop/src/components/TurnProcessFold.test.tsx
git commit -m "fix(desktop): constrain TurnProcessFold width to transcript column"
```

---

### Task 2: 修复 `ToolCallCard` 宽度防御、`[overflow-wrap:anywhere]` 与 Input 高度上限

**Files:**
- Modify: `desktop/src/components/ToolCallCard.tsx:161-167,242-251,294-350`
- Test: `desktop/src/components/ToolCallCard.test.tsx:196-209`

**Interfaces:**
- Consumes: `ToolCallCard` props（无接口变更）
- Produces: `ToolCallCard` 根元素具备 `min-w-0 max-w-full overflow-hidden`；`Input` 与 `Result` `<pre>` 均具备 `max-h-64 max-w-full overflow-x-auto overflow-y-auto break-words [overflow-wrap:anywhere]`

- [ ] **Step 1: 在 `ToolCallCard.test.tsx` 编写失败测试**

在 `desktop/src/components/ToolCallCard.test.tsx` 的 `describe("ToolCallCard", ...)` 末尾（第 207 行之后）补充测试，覆盖卡片根容器、`Input <pre>`、`Result <pre>` 的横纵向边界约束：

```tsx
  it("constrains card shell and both input and result pre blocks against horizontal and vertical overflow", () => {
    const longToken = "https://example.com/" + "a".repeat(400);
    const { container } = render(
      <ToolCallCard
        item={bash(
          { command: longToken, content: "line\n".repeat(200) },
          { result: "r".repeat(400) },
        )}
      />,
    );
    fireEvent.click(screen.getByRole("button"));

    const cardRoot = container.firstElementChild as HTMLElement;
    expect(cardRoot.className).toContain("min-w-0");
    expect(cardRoot.className).toContain("max-w-full");
    expect(cardRoot.className).toContain("overflow-hidden");

    const pres = [...container.querySelectorAll("pre")];
    expect(pres).toHaveLength(2);
    for (const pre of pres) {
      expect(pre.className).toContain("max-h-64");
      expect(pre.className).toContain("max-w-full");
      expect(pre.className).toContain("overflow-x-auto");
      expect(pre.className).toContain("overflow-y-auto");
      expect(pre.className).toContain("break-words");
      expect(pre.className).toContain("[overflow-wrap:anywhere]");
    }
  });
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npm test -- src/components/ToolCallCard.test.tsx`
Expected: FAIL，提示 `cardRoot` 缺少 `min-w-0` / `max-w-full` / `overflow-hidden`，且 Input `<pre>` 缺少 `max-h-64` / `break-words` / `[overflow-wrap:anywhere]`。

- [ ] **Step 3: 修改 `ToolCallCard.tsx` 实现约束**

在 `desktop/src/components/ToolCallCard.tsx` 中更新以下位置：

1. `ToolImage` 错误提示（第 163 行）：
```tsx
      <div className="rounded border border-red-500/40 bg-red-500/10 px-2 py-1 text-xs break-words [overflow-wrap:anywhere] text-red-300">
        {t("tool.image.readFailed", { error })}
      </div>
```

2. 卡片根容器与头部按钮（第 243-250 行）：
```tsx
    <div className="my-1.5 min-w-0 max-w-full overflow-hidden rounded-lg border border-line/80 bg-panel/45 transition-colors hover:border-line-strong/80">
      <button
        type="button"
        onClick={toggle}
        aria-expanded={open}
        aria-controls={regionId}
        className="flex w-full min-w-0 items-center gap-2 px-2.5 py-1.5 text-left text-xs hover:bg-raised/40"
      >
```

3. 展开区与 `truncated` / `Input` / `Images` / `Result`（第 294-349 行）：
```tsx
      <div id={regionId} hidden={!open} className="min-w-0 space-y-2 border-t border-line px-3 py-2">
        {truncated && (
          <div className="min-w-0 break-words [overflow-wrap:anywhere] text-xs text-fg-subtle">
            {loadingFull && <span>{t("tool.loadingFull")}</span>}
            {!loadingFull && loadError !== null && (
              <span className="text-red-300">
                {t("tool.loadFullFailed", { error: loadError })}{" "}
                <button
                  type="button"
                  onClick={() => void triggerLoadFull()}
                  className="underline hover:text-fg"
                >
                  {t("common.retry")}
                </button>
              </span>
            )}
            {!loadingFull && loadError === null && (
              <span>
                {t("tool.truncated")}{" "}
                <button
                  type="button"
                  onClick={() => void triggerLoadFull()}
                  className="underline hover:text-fg"
                >
                  {t("tool.loadFull")}
                </button>
              </span>
            )}
          </div>
        )}
        <div className="min-w-0">
          <div className="mb-1 text-xs uppercase tracking-wide text-fg-subtle">
            {t("tool.inputLabel")}
          </div>
          <pre className="max-h-64 max-w-full overflow-x-auto overflow-y-auto break-words [overflow-wrap:anywhere] rounded bg-surface p-2 font-mono text-xs whitespace-pre-wrap text-fg-muted">
            {JSON.stringify(item.input, null, 2)}
          </pre>
        </div>
        {item.images && item.images.length > 0 && call && (
          <div className="min-w-0 space-y-2">
            {item.images.map((img) => (
              <ToolImage key={img.path} path={img.path} threadId={threadId} call={call} />
            ))}
          </div>
        )}
        {item.result !== undefined && (
          <div className="min-w-0">
            <div className="mb-1 text-xs uppercase tracking-wide text-fg-subtle">
              {t("tool.resultLabel")}
            </div>
            <pre className="max-h-64 max-w-full overflow-x-auto overflow-y-auto break-words [overflow-wrap:anywhere] rounded bg-surface p-2 font-mono text-xs whitespace-pre-wrap text-fg-muted">
              {item.result}
            </pre>
          </div>
        )}
      </div>
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npm test -- src/components/ToolCallCard.test.tsx`
Expected: PASS，全部用例通过。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ToolCallCard.tsx desktop/src/components/ToolCallCard.test.tsx
git commit -m "fix(desktop): bound expanded ToolCallCard input and result blocks"
```

---

### Task 3: 修复 `ChatItem` 行包裹层 `min-w-0 max-w-full` 并补齐浏览器回归验收

**Files:**
- Modify: `desktop/src/components/ChatView.tsx:347-356`
- Modify: `desktop/src/components/ChatView.test.tsx`
- Modify: `desktop/scripts/browser/turn-process-fold.tsx`

**Interfaces:**
- Consumes: `ChatItem`、`TurnProcessFold`、`ToolCallCard`
- Produces: 每个 `[data-item-id]` 转录行容器具备 `min-w-0 max-w-full`；`turn-process-fold` 浏览器 fixture 包含含超长内容的 `ToolCallCard` 便于截图核验。

- [ ] **Step 1: 在 `ChatView.test.tsx` 编写失败测试**

在 `desktop/src/components/ChatView.test.tsx` 末尾新增用例，验证 `ChatItem` 行容器具备 `min-w-0` 与 `max-w-full`：

```tsx
  it("constrains every transcript item row with min-w-0 and max-w-full so expanded tool cards cannot widen the column", () => {
    const items: Item[] = [
      {
        type: "toolCall",
        id: "tc-wide",
        call_id: "c-wide",
        name: "bash",
        input: { command: "echo " + "x".repeat(300) },
        result: "y".repeat(300),
        status: "completed",
      },
    ];
    const { container } = render(
      <ChatView items={items} threadId="t-wide" structuralVersion={1} />,
    );
    const row = container.querySelector<HTMLElement>('[data-item-id="tc-wide"]');
    expect(row).not.toBeNull();
    const classes = row!.className.split(/\s+/);
    expect(classes).toContain("min-w-0");
    expect(classes).toContain("max-w-full");
  });
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npm test -- src/components/ChatView.test.tsx -t "constrains every transcript item row"`
Expected: FAIL，提示 `row` 缺少 `min-w-0` 与 `max-w-full`。

- [ ] **Step 3: 修改 `ChatView.tsx` 中的 `ChatItem` 外壳**

在 `desktop/src/components/ChatView.tsx` 第 347-356 行修改为：

```tsx
    return (
      <div
        className="flex min-w-0 max-w-full shrink-0 flex-col"
        data-item-id={item.id}
        data-item-index={index}
        data-transcript-region={region}
      >
        {node}
      </div>
    );
```

- [ ] **Step 4: 更新 `desktop/scripts/browser/turn-process-fold.tsx` 加入含超长内容的 `ToolCallCard` 并截图验收**

在 `desktop/scripts/browser/turn-process-fold.tsx` 中引入 `ToolCallCard`，在 `turn-expanded` 的 `TurnProcessFold` 内加入一条包含超长命令行（有空格 + 无空格长 token）和大输出结果的 `ToolCallCard`，随后运行单元测试与 headless Chrome 截图：

```tsx
import { ToolCallCard } from "../../src/components/ToolCallCard";
```

在 `turn-expanded` 的 `<TurnProcessFold>` 子节点中加入：

```tsx
              <ToolCallCard
                item={{
                  type: "toolCall",
                  id: "tc-fixture-long",
                  call_id: "c-fixture-long",
                  name: "bash",
                  status: "completed",
                  input: {
                    command:
                      "curl -sS https://example.com/api/v1/very/long/unbreakable/endpoint/" +
                      "segment_".repeat(30) +
                      " --header 'Authorization: Bearer " +
                      "tok".repeat(40) +
                      "'",
                  },
                  result:
                    "LONG_OUTPUT_" + "0123456789abcdef".repeat(25) + "\n" + "line\n".repeat(40),
                }}
              />
```

Run:
1. `cd desktop && npm test -- src/components/ChatView.test.tsx src/components/TurnProcessFold.test.tsx src/components/ToolCallCard.test.tsx`
2. `cd desktop && npx tsc --noEmit && npm test`
3. `cd desktop && npm run shot -- --page turn-process-fold --viewport 900x900`（并用 `view_image` 检查 `.artifacts/shots/` 截图确认无横向溢出）
4. `cd yi-agent-rs && just desktop-check && just ci-fast`

Expected: 所有测试与门禁全绿，且截图中展开的 `ToolCallCard` 完整约束在主会话列内，无右侧裁切。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx desktop/scripts/browser/turn-process-fold.tsx
git commit -m "fix(desktop): prevent transcript item rows from overflowing horizontally"
```
