# Composer ModeChip 下拉宽度收紧与输入框外边框柔和化 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 收紧会话输入框中 `ModeChip`（Normal/YOLO）下拉菜单的宽度与留白，并将输入框卡片的外围实线（常态与聚焦态）柔和化为更浅的灰色系语义 token。

**Architecture:** 仅修改桌面端两个现有 React 组件及其对应 Vitest 单测：`ModeChip.tsx` 移除 `min-w-[8rem]` 改为内容自适应宽度并收紧水平内边距；`MessageInput.tsx` 将 `composer-card` 的边框阶梯从 `border-line-strong` / `focus-within:border-fg-subtle` 整体下移一档至 `border-line` / `focus-within:border-line-strong`，零改动全局 CSS token，保持暗/亮双主题一致与无回归。

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest, Testing Library, Playwright/headless Chrome (`ui-screenshot`).

## Global Constraints

- 严禁在 `main` 分支上直接修改或提交，必须在独立 worktree / 分支内开发与提交。
- 不修改 `desktop/src/index.css` 中的全局 `--line`、`--line-strong`、`--fg-subtle` token 值，避免破坏 `themeContrast.test.ts` 或影响其他组件。
- 禁止使用 Tailwind 字面色阶（如 `border-neutral-*` / `border-gray-*`），必须使用语义 token（`border-line`、`focus-within:border-line-strong`）。
- 仅改动 `desktop/` 下的前端文件与测试，不涉及 Rust crate。
- 验证门禁：在 `desktop/` 下执行 `npx tsc --noEmit`、`npx vitest run`、`npm run test:browser:composer-alignment`，并通过 `ui-screenshot` 在 `dark` 与 `light` 主题下检查 `composer-alignment` 与 `home-page` 渲染效果。

---

## File Structure

- Modify: `desktop/src/components/ModeChip.tsx` — 移除下拉菜单 `min-w-[8rem]`，改为 `w-max`，收紧菜单项水平间距与内边距。
- Modify: `desktop/src/components/ModeChip.test.tsx` — 新增下拉菜单紧凑宽度与无 `min-w-[8rem]` 回归断言。
- Modify: `desktop/src/components/MessageInput.tsx` — 将 `composer-card` 外边框由 `border-line-strong focus-within:border-fg-subtle` 调整为 `border-line focus-within:border-line-strong`。
- Modify: `desktop/src/components/MessageInput.test.tsx` — 更新输入框卡片边框契约断言以匹配新的两档灰色语义 token。

---

### Task 1: 收紧 `ModeChip` 下拉菜单宽度与水平留白

**Files:**
- Modify: `desktop/src/components/ModeChip.tsx:155-178`
- Test: `desktop/src/components/ModeChip.test.tsx:94-110`

**Interfaces:**
- Consumes: 现有 `Popover` 原语、`OPTIONS`、`modeLabel` 与 `desktop/src/components/ModeChip.tsx` 的 props 接口（无签名变更）。
- Produces: `ModeChip` 下拉菜单 `role="menu"` 具备 `w-max` 且不含 `min-w-[8rem]`；每个 `role="menuitemradio"` 具备 `gap-1.5` 与 `px-2`。

- [ ] **Step 1: 在 `ModeChip.test.tsx` 中添加紧凑菜单宽度的失败测试**

在 `desktop/src/components/ModeChip.test.tsx` 现有的 `"uses elevated surface menu and soft highlight for the active option"` 测试（约第 94-109 行）末尾追加断言，或紧随其后新增一个用例：

```tsx
  it("sizes the dropdown menu tightly to its labels without excess trailing whitespace", () => {
    render(<ModeChip mode="normal" onChange={() => {}} />);
    fireEvent.click(trigger());
    const menu = screen.getByRole("menu");
    const menuClasses = menu.className.split(/\s+/);
    expect(menuClasses).not.toContain("min-w-[8rem]");
    expect(menuClasses).toContain("w-max");
    for (const item of [normalItem(), yoloItem()]) {
      const itemClasses = item.className.split(/\s+/);
      expect(itemClasses).toContain("gap-1.5");
      expect(itemClasses).toContain("px-2");
    }
  });
```

- [ ] **Step 2: 运行定向单测，确认新断言失败**

Run: `cd desktop && npx vitest run src/components/ModeChip.test.tsx`
Expected: FAIL（当前 `menu` 含 `min-w-[8rem]` 且不含 `w-max`，菜单项含 `gap-2`、`px-2.5`）。

- [ ] **Step 3: 修改 `ModeChip.tsx` 收紧下拉菜单宽度与内边距**

在 `desktop/src/components/ModeChip.tsx` 第 155-178 行，将下拉菜单容器与菜单项 class 修改为：

```tsx
      <Popover open={open && !confirming} onClose={close}>
        <div
          role="menu"
          onKeyDown={onMenuKeyDown}
          className="absolute bottom-full left-0 z-20 mb-1.5 w-max rounded-xl border border-line bg-surface p-1 shadow-[var(--popover-shadow)]"
        >
          {OPTIONS.map((m, i) => (
            <button
              key={m}
              ref={(el) => {
                itemRefs.current[i] = el;
              }}
              type="button"
              role="menuitemradio"
              aria-checked={m === mode}
              onClick={() => choose(m)}
              className={`flex w-full items-center gap-1.5 rounded-lg px-2 py-1.5 text-left text-xs whitespace-nowrap text-fg transition-colors hover:bg-raised/80 ${
                m === mode ? "bg-accent-soft font-medium" : ""
              }`}
            >
              <span className="w-3 text-fg-muted">{m === mode ? "✓" : ""}</span>
              {modeLabel(m, t)}
            </button>
          ))}
        </div>
      </Popover>
```

- [ ] **Step 4: 重新运行 `ModeChip.test.tsx` 验证通过**

Run: `cd desktop && npx vitest run src/components/ModeChip.test.tsx`
Expected: PASS（全部用例通过）。

- [ ] **Step 5: 提交 Task 1**

```bash
git add desktop/src/components/ModeChip.tsx desktop/src/components/ModeChip.test.tsx
git commit -m "style(desktop): tighten ModeChip dropdown menu width and spacing"
```

---

### Task 2: 柔和化输入框卡片外围实线（常态与聚焦态）

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx:1044-1052`
- Test: `desktop/src/components/MessageInput.test.tsx:206-265`

**Interfaces:**
- Consumes: `desktop/src/index.css` 中既有语义 token `--color-line`（`border-line`）与 `--color-line-strong`（`focus-within:border-line-strong`）。
- Produces: `[data-testid="composer-card"]` 的外边框常态为 `border-line`，聚焦态为 `focus-within:border-line-strong`。

- [ ] **Step 1: 更新 `MessageInput.test.tsx` 中的边框契约断言（先红）**

修改 `desktop/src/components/MessageInput.test.tsx` 两处用例：

1. `gives the composer a visible, theme-aware focus affordance`（约第 206-226 行）：

```tsx
  it("gives the composer a visible, theme-aware focus affordance", () => {
    renderInput();
    const textarea = screen.getByRole("textbox");
    const card = screen.getByTestId("composer-card");
    // jsdom 不编译 Tailwind，没有可断言的 CSS，因此这里只断类名契约：
    // 焦点指示落在**卡片**上（`focus-within` 让卡内任意控件获得焦点时整卡高亮，
    // 包括底部工具栏的按钮），基色 token 与焦点色 token 必须不同。
    const classes = card.className.split(/\s+/);
    const baseBorder = classes.find((c) =>
      /^border-(line|line-strong|fg|fg-muted|fg-subtle|fg-faint|surface|panel|raised)$/.test(c),
    );
    const focusBorder = classes.find((c) => c === "focus-within:border-line-strong");
    expect(baseBorder).toBe("border-line");
    expect(focusBorder).toBe("focus-within:border-line-strong");
    // 焦点态等于基色就等于没有焦点指示。
    expect(focusBorder).not.toBe(`focus-within:${baseBorder}`);
    // 不写字面色阶，否则两套主题里必有一套观感错。
    expect(card.className).not.toMatch(/focus-within:border-neutral-/);
    // 边框只有一处：textarea 不该再自画一个边框，否则卡内会出现"框里套框"。
    expect(textarea.className).not.toMatch(/(^|\s)focus:border-/);
  });
```

2. `draws one card around the composer, with a borderless textarea`（约第 254-265 行）：

```tsx
  it("draws one card around the composer, with a borderless textarea", () => {
    renderInput();
    const textarea = screen.getByRole("textbox");
    const card = screen.getByTestId("composer-card");
    // 边框搬到卡片上：整卡就是「输入框」的视觉边界，聚焦时整卡高亮。
    expect(card.className).toContain("rounded-2xl");
    expect(card.className).toContain("border-line");
    expect(card.className).toContain("bg-surface");
    expect(card.className).toContain("focus-within:border-line-strong");
    // textarea 自身不再是那个「带边框的盒子」。
    expect(textarea.className).not.toContain("border-line");
    expect(textarea.className).not.toContain("border-line-strong");
  });
```

- [ ] **Step 2: 运行定向单测，确认断言失败**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: FAIL（`gives the composer a visible, theme-aware focus affordance` 与 `draws one card around the composer, with a borderless textarea` 报错）。

- [ ] **Step 3: 修改 `MessageInput.tsx` 调整输入框卡片外边框**

在 `desktop/src/components/MessageInput.tsx` 第 1044-1052 行，将 `composer-card` 的边框类由 `border-line-strong` / `focus-within:border-fg-subtle` 改为 `border-line` / `focus-within:border-line-strong`：

```tsx
      <div
        ref={cardRef}
        data-drop-active={dropActive ? "" : undefined}
        className={
          `composer-card-surface rounded-2xl border border-line bg-surface transition-colors focus-within:border-line-strong` +
          (dropActive ? " ring-2 ring-blue-500" : "")
        }
        data-testid="composer-card"
      >
```

- [ ] **Step 4: 重新运行 `MessageInput.test.tsx` 与 `themeContrast.test.ts` 验证通过**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx src/themeContrast.test.ts`
Expected: PASS（全部用例通过）。

- [ ] **Step 5: 提交 Task 2**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "style(desktop): soften composer card border to muted gray tokens"
```

---

### Task 3: 全量桌面端验证与视觉截图核查

**Files:**
- Verify only (no code edits expected unless screenshot or test reveals a regression).

**Interfaces:**
- Consumes: Task 1 与 Task 2 的全部提交改动。
- Produces: 全绿的 TypeScript 类型检查、Vitest 单测、浏览器几何测试与双主题截图验收证据。

- [ ] **Step 1: 运行桌面端类型检查与全量 Vitest 单测**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run
```
Expected: 退出码 0，所有测试套件全部通过，无 TypeScript 错误。

- [ ] **Step 2: 运行浏览器几何回归测试**

Run:
```bash
cd desktop && npm run test:browser:composer-alignment
```
Expected: 退出码 0，composer 几何与对齐校验全绿。

- [ ] **Step 3: 捕获 `composer-alignment` 与 `home-page` 双主题截图做视觉验收**

Run:
```bash
cd desktop && npm run shot -- --page composer-alignment --theme dark && npm run shot -- --page composer-alignment --theme light && npm run shot -- --page home-page --theme dark && npm run shot -- --page home-page --theme light
```
Expected: 生成 4 张 PNG 截图至 `desktop/.artifacts/shots/`，使用 `view_image` 查看并确认：
- 输入框外围实线在暗色与亮色主题下均呈现柔和的浅灰边框，视觉边界清晰但不刺眼；
- `composer-card` 布局、圆角、阴影及工具栏（含 `ModeChip`）对齐无异常。
