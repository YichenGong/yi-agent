# 通用 Checkbox 独立可点击热区修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复通用 `Checkbox` 组件脱离 `<label>` 时无法点击视觉方框的 Bug，根治「设置 → 特色功能」页 4 个复选框点击无响应问题，并补齐组件与页面回归测试。

**Architecture:** 将 `desktop/src/ui/Checkbox.tsx` 中的原生 `<input type="checkbox">` 从 `peer sr-only`（1px×1px）改为透明满铺热区（`peer absolute inset-0 z-10 m-0 size-full appearance-none opacity-0`），同时给视觉方框 `.ui-checkbox-box` 添加 `pointer-events-none`，保留 `<input>` 在 `.ui-checkbox-box` 之前的 DOM 顺序以维持 `peer-focus-visible` 与 `group-hover/cb`、`group-active/cb` 交互，且不引入嵌套 `<label>` 冲突。

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest 3, Testing Library (`@testing-library/react`), jsdom.

## Global Constraints

- 不修改 `CheckboxProps` 对外类型签名，不破坏现有 8 处调用方。
- 严禁将 `Checkbox` 根元素 `<span>` 改为 `<label>`（会与 WebSearch / Kanban / Flags 4 处外层 `<label>` 产生非法嵌套）。
- 通用 UI Bug 修复，不加 `ces_demo_enabled` 等模式门控。
- 不新增任何第三方依赖。
- 必须在独立 git worktree 中开发与提交；禁止使用 `Co-Authored-By`。

---

### Task 1: 修复 `Checkbox` 独立点击热区并补充组件单元测试

**Files:**
- Modify: `desktop/src/ui/Checkbox.tsx:44-86`
- Modify: `desktop/src/ui/Checkbox.test.tsx:1-59`

**Interfaces:**
- Consumes: `CheckboxProps`（保持不变：`checked`, `onChange`, `"aria-label"`, `id`, `disabled`, `touchTarget`, `className`）。
- Produces: 可独立点击（无需外层 `<label>`）且兼容外层 `<label>` 的 `Checkbox` 组件。

- [ ] **Step 1: 在 `desktop/src/ui/Checkbox.test.tsx` 中编写失败测试**

在 `desktop/src/ui/Checkbox.test.tsx` 的 `describe("Checkbox", ...)` 末尾追加以下 3 个用例，覆盖独立热区定位类、`pointer-events-none`、DOM 顺序、`touchTarget` 以及外层包裹 `<label>` 不双触发：

```tsx
  it("covers the full wrapper hit target with the native input instead of sr-only", () => {
    const { container, rerender } = render(
      <Checkbox aria-label="独立热区" checked={false} onChange={() => {}} />,
    );
    const input = screen.getByRole("checkbox", { name: "独立热区" }) as HTMLInputElement;
    const visualBox = container.querySelector(".ui-checkbox-box") as HTMLElement;
    const wrapper = input.parentElement as HTMLElement;

    // input 不应再被 sr-only 裁成 1x1，而是铺满整个容器热区
    expect(input.classList.contains("sr-only")).toBe(false);
    expect(input.classList.contains("peer")).toBe(true);
    expect(input.classList.contains("absolute")).toBe(true);
    expect(input.classList.contains("inset-0")).toBe(true);
    expect(input.classList.contains("size-full")).toBe(true);
    expect(input.classList.contains("z-10")).toBe(true);
    expect(input.classList.contains("opacity-0")).toBe(true);
    expect(input.classList.contains("cursor-pointer")).toBe(true);

    // 视觉方框必须忽略指针事件，且在 DOM 中位于 input 之后（保障 peer-focus-visible）
    expect(visualBox.classList.contains("pointer-events-none")).toBe(true);
    expect(
      input.compareDocumentPosition(visualBox) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    // touchTarget 开启时根容器扩充至 size-11，input 依靠 size-full 同步铺满 44x44
    rerender(
      <Checkbox
        aria-label="独立热区"
        checked={false}
        disabled
        touchTarget
        onChange={() => {}}
      />,
    );
    expect(wrapper.classList.contains("size-11")).toBe(true);
    expect(input.classList.contains("size-full")).toBe(true);
    expect(input.classList.contains("cursor-not-allowed")).toBe(true);
  });

  it("triggers onChange exactly once when wrapped in an outer label", () => {
    const onChange = vi.fn();
    render(
      <label className="flex items-center gap-2">
        <Checkbox aria-label="外层标签项" checked={false} onChange={onChange} />
        <span>启用选项</span>
      </label>,
    );

    const input = screen.getByRole("checkbox", { name: "外层标签项" });
    fireEvent.click(input);
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledWith(true);

    onChange.mockClear();
    fireEvent.click(screen.getByText("启用选项"));
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledWith(true);
  });
```

- [ ] **Step 2: 运行单测确认新用例按预期失败**

Run: `cd desktop && npx vitest run src/ui/Checkbox.test.tsx`
Expected: FAIL（`expected true to be false` on `input.classList.contains("sr-only")`）

- [ ] **Step 3: 修改 `desktop/src/ui/Checkbox.tsx` 实现透明满铺热区**

将 `desktop/src/ui/Checkbox.tsx` 第 50-71 行更新为：

```tsx
      <input
        id={id}
        type="checkbox"
        aria-label={ariaLabel}
        checked={checked}
        disabled={disabled}
        onChange={(event) => {
          if (disabled) return;
          onChange(event.target.checked);
        }}
        className={`peer absolute inset-0 z-10 m-0 size-full appearance-none opacity-0 ${
          disabled ? "cursor-not-allowed" : "cursor-pointer"
        }`}
      />
      <span
        aria-hidden="true"
        className={`ui-checkbox-box pointer-events-none inline-flex size-4 items-center justify-center rounded-[4px] border-[1.5px] peer-focus-visible:ring-2 peer-focus-visible:ring-fg-subtle/50 peer-focus-visible:ring-offset-1 peer-focus-visible:ring-offset-surface ${
          disabled ? "" : "group-active/cb:scale-[0.92]"
        } ${
          checked
            ? "border-fg bg-fg text-surface"
            : "border-line-strong bg-surface text-surface group-hover/cb:border-fg-subtle"
        } ${animatePop ? "ui-checkbox-pop" : ""}`}
      >
```

- [ ] **Step 4: 重新运行 `Checkbox.test.tsx` 验证全绿**

Run: `cd desktop && npx vitest run src/ui/Checkbox.test.tsx`
Expected: PASS（全部 5 个用例通过）

- [ ] **Step 5: 提交 Task 1**

```bash
git add desktop/src/ui/Checkbox.tsx desktop/src/ui/Checkbox.test.tsx
git commit -m "fix(desktop): make Checkbox hit target clickable without outer label"
```

---

### Task 2: 为「设置 → 特色功能」页补充回归测试并完成前端全量验证

**Files:**
- Modify: `desktop/src/components/SettingsFeaturesTab.test.tsx`

**Interfaces:**
- Consumes: Task 1 修复后的 `Checkbox` 组件与 `SettingsFeaturesTab`。
- Produces: 覆盖全部 4 个特色功能开关（`dynamicIsland` / `inferenceTelemetry` / `liveStage` / `cesDemo`）独立点击热区与 `<label htmlFor>` 点击行为的回归测试。

- [ ] **Step 1: 在 `desktop/src/components/SettingsFeaturesTab.test.tsx` 新增回归测试用例**

在 `describe("SettingsFeaturesTab (desktop)", ...)` 末尾追加以下测试用例：

```tsx
  it("keeps all four feature checkboxes independently clickable without outer label wrapping", () => {
    const onToggleIsland = vi.fn();
    const onToggleInference = vi.fn();
    const onToggleLiveStage = vi.fn();
    const onToggleCesDemo = vi.fn();

    const { container } = render(
      <SettingsFeaturesTab
        dynamicIslandEnabled={false}
        onToggleDynamicIsland={onToggleIsland}
        inferenceTelemetryEnabled={false}
        onToggleInferenceTelemetry={onToggleInference}
        liveStageEnabled={false}
        onToggleLiveStage={onToggleLiveStage}
        cesDemoEnabled={false}
        onToggleCesDemo={onToggleCesDemo}
      />,
    );

    const rows: Array<{
      title: string;
      ariaLabel: string;
      onToggle: ReturnType<typeof vi.fn>;
    }> = [
      { title: "灵动岛", ariaLabel: "灵动岛开关", onToggle: onToggleIsland },
      {
        title: "推理速度可视化",
        ariaLabel: "推理速度可视化开关",
        onToggle: onToggleInference,
      },
      { title: "实时演播台", ariaLabel: "实时演播台开关", onToggle: onToggleLiveStage },
      { title: "CES Demo 模式", ariaLabel: "CES Demo 模式开关", onToggle: onToggleCesDemo },
    ];

    const visualBoxes = container.querySelectorAll(".ui-checkbox-box");
    expect(visualBoxes.length).toBe(4);
    visualBoxes.forEach((box) => {
      expect(box.classList.contains("pointer-events-none")).toBe(true);
    });

    for (const { title, ariaLabel, onToggle } of rows) {
      const input = screen.getByRole("checkbox", { name: ariaLabel });
      // 未被外层 <label> 包裹，但原生 input 自身铺满热区而非 sr-only
      expect(input.closest("label")).toBeNull();
      expect(input.classList.contains("sr-only")).toBe(false);
      expect(input.classList.contains("size-full")).toBe(true);

      // 直接点击 checkbox 控件触发一次
      fireEvent.click(input);
      expect(onToggle).toHaveBeenCalledTimes(1);
      expect(onToggle).toHaveBeenCalledWith(true);

      // 点击左侧 <label htmlFor> 同样触发一次
      onToggle.mockClear();
      fireEvent.click(screen.getByText(title));
      expect(onToggle).toHaveBeenCalledTimes(1);
      expect(onToggle).toHaveBeenCalledWith(true);
    }
  });
```

- [ ] **Step 2: 运行 `SettingsFeaturesTab.test.tsx` 与全部相关设置页单测**

Run:
```bash
cd desktop && npx vitest run \
  src/ui/Checkbox.test.tsx \
  src/components/SettingsFeaturesTab.test.tsx \
  src/components/settings/SettingsPrimitives.test.tsx
```
Expected: PASS

- [ ] **Step 3: 运行前端全量测试与构建检查**

Run:
```bash
cd desktop && npm test && npm run build
```
并在 `yi-agent-rs/` 下执行局部前端门禁：
```bash
cd yi-agent-rs && just desktop-check
```
Expected: 全部测试与 TypeScript / Vite 构建通过，0 报错。

- [ ] **Step 4: 提交 Task 2**

```bash
git add desktop/src/components/SettingsFeaturesTab.test.tsx
git commit -m "test(desktop): add regression tests for standalone Checkbox clicks in SettingsFeaturesTab"
```
