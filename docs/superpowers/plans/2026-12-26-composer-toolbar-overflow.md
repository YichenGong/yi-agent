# Composer Toolbar Desktop Narrow-Column Overflow Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prevent toolbar buttons inside `MessageInput` (`[data-testid="composer-card"]`) from overflowing the card when the desktop right sidebar (`ThreadDetailPanel`) is opened and dragged wide to squeeze the main session column.

**Architecture:** Enable unconditional flex wrapping and width shrinking (`flex-wrap`, `min-w-0`, `max-w-full`, and `min(..., 100%)` max-width caps) on the composer toolbar, its right-side control group, and `ModelPicker` triggers, while preserving existing wide-desktop single-row alignment and mobile (`max-md:`) two-row layout contracts. Verify with unit tests and real headless Chrome bounding-box assertions.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest, Testing Library, Headless Chrome CDP (`scripts/browser/`).

## Global Constraints

- Do not restrict `ThreadDetailPanel` drag width (Option A only, per spec §2).
- Do not add `overflow: hidden` to `[data-testid="composer-card"]` (dropdown popovers inside `ModeChip` and `ModelPicker` must not be clipped).
- Preserve all existing mobile (`max-md:`) class contracts asserted by `MessageInput.test.tsx` and `ModelPicker.test.tsx`.
- Do not touch any Rust code, RPC schemas, or wire protocols.

---

### Task 1: Constrain and Wrap `ModelPicker` Triggers for Narrow Desktop Cards

**Files:**
- Modify: `desktop/src/components/ModelPicker.tsx:230-325`
- Test: `desktop/src/components/ModelPicker.test.tsx:254-266`

**Interfaces:**
- Consumes: Existing `ModelPicker` props and Tailwind utility classes.
- Produces: `ModelPicker` root container with `min-w-0 max-w-full flex-wrap`, trigger wrappers with `min-w-0 max-w-full`, and triggers capped with `max-w-[min(16rem,100%)]` (model) and `max-w-[min(10rem,100%)]` (effort) while keeping `max-md:max-w-[8rem]`.

- [ ] **Step 1: Write the failing unit test in `desktop/src/components/ModelPicker.test.tsx`**

Insert the following test right after `"caps the model label width on the phone so it shares one line with Send"` (around line 264):

```tsx
  it("shrinks and wraps inside a narrow desktop composer card without overflowing", async () => {
    // 桌面端右侧边栏拖宽时，输入卡片可能窄于 256px（16rem），而视口仍 ≥ 768px。
    // 外层容器与两个触发器都必须允许收缩并受限于父容器宽，防止模型名/档位按钮撑出卡片。
    const { call } = seam();
    const { container } = render(
      <ModelPicker
        call={call}
        threadId="t1"
        currentRef={null}
        currentModel="very-long-model-identifier-name"
        onChanged={vi.fn()}
      />,
    );
    const root = container.firstElementChild as HTMLElement;
    const rootClasses = root.className.split(/\s+/);
    expect(rootClasses).toContain("min-w-0");
    expect(rootClasses).toContain("max-w-full");
    expect(rootClasses).toContain("flex-wrap");

    const modelTrigger = await screen.findByRole("button", { name: /模型/ });
    const effortTrigger = await screen.findByRole("button", { name: /推理/ });
    expect(modelTrigger.parentElement?.className.split(/\s+/)).toContain("min-w-0");
    expect(modelTrigger.parentElement?.className.split(/\s+/)).toContain("max-w-full");
    expect(effortTrigger.parentElement?.className.split(/\s+/)).toContain("min-w-0");
    expect(effortTrigger.parentElement?.className.split(/\s+/)).toContain("max-w-full");
    expect(modelTrigger.className).toContain("max-w-[min(16rem,100%)]");
    expect(effortTrigger.className).toContain("max-w-[min(10rem,100%)]");
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ModelPicker.test.tsx`
Expected: FAIL on `"shrinks and wraps inside a narrow desktop composer card without overflowing"` (`expected [ 'flex', 'items-center', 'gap-1' ] to include 'min-w-0'`).

- [ ] **Step 3: Update `desktop/src/components/ModelPicker.tsx`**

Update the root container (line 231), model trigger wrapper & button (lines 232 & 241), and effort trigger wrapper & button (lines 300 & 309):

```tsx
  return (
    <div className="flex min-w-0 max-w-full flex-wrap items-center gap-1">
    <div className="relative inline-block min-w-0 max-w-full">
      <button
        ref={triggerRef}
        type="button"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={t("input.modelAria", { label: current.label })}
        disabled={!rpc || !threadId}
        onClick={() => setOpen((v) => !v)}
        className="inline-flex max-w-[min(16rem,100%)] max-md:max-w-[8rem] items-center gap-1 rounded-lg px-2 py-1 text-xs font-medium text-fg-muted hover:bg-raised/70 hover:text-fg disabled:opacity-50"
      >
```

And for the effort control:

```tsx
    <div className="relative inline-block min-w-0 max-w-full">
      <button
        ref={effortTriggerRef}
        type="button"
        aria-haspopup="menu"
        aria-expanded={effortOpen}
        aria-label={t("input.effortAria", { label: currentEffortOption.label })}
        disabled={!rpc || !threadId}
        onClick={() => setEffortOpen((v) => !v)}
        className="inline-flex max-w-[min(10rem,100%)] max-md:max-w-[8rem] items-center gap-1 rounded-lg px-2 py-1 text-xs font-medium text-fg-muted hover:bg-raised/70 hover:text-fg disabled:opacity-50"
      >
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/ModelPicker.test.tsx`
Expected: PASS (all tests in `ModelPicker.test.tsx`).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ModelPicker.tsx desktop/src/components/ModelPicker.test.tsx
git commit -m "fix(desktop): constrain ModelPicker triggers in narrow composer cards"
```

---

### Task 2: Enable Wrapping and Width Constraints on `MessageInput` Toolbar

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx:1328-1440`
- Test: `desktop/src/components/MessageInput.test.tsx:325-335`

**Interfaces:**
- Consumes: `ModelPicker` (passed as `modelPicker` ReactNode prop).
- Produces: `[data-composer-toolbar]` with `flex min-w-0 flex-wrap items-center justify-between gap-2 max-md:flex-wrap max-md:justify-start`, attach button with `shrink-0`, right control group with `flex min-w-0 max-w-full flex-wrap items-center justify-end gap-2 ml-auto max-md:ml-0 max-md:justify-start max-md:flex-wrap max-md:min-w-0 max-md:basis-full`, and desktop Stop button with `shrink-0 whitespace-nowrap`.

- [ ] **Step 1: Write the failing unit test in `desktop/src/components/MessageInput.test.tsx`**

Insert the following test right after `"pins Send to the phone line's right edge, leaving Mode and the model on the left"` (around line 332):

```tsx
  it("wraps and constrains the toolbar at desktop viewports when the main column is squeezed", () => {
    // 桌面端打开右侧详情栏并拖拽变宽时，视口宽度仍 ≥ 768px（`max-md:` 不生效），
    // 但中间主会话列会被挤得很窄。工具栏及右组必须无条件支持 `flex-wrap` 与 `min-w-0` /
    // `max-w-full`，否则右侧按钮会冲出输入卡片边界。
    renderInput({ turnActive: true });
    const toolbar = document.querySelector("[data-composer-toolbar]") as HTMLElement;
    const toolbarClasses = toolbar.className.split(/\s+/);
    expect(toolbarClasses).toContain("flex-wrap");
    expect(toolbarClasses).toContain("min-w-0");

    const group = toolbar.querySelector(":scope > div") as HTMLElement;
    const groupClasses = group.className.split(/\s+/);
    expect(groupClasses).toContain("flex-wrap");
    expect(groupClasses).toContain("min-w-0");
    expect(groupClasses).toContain("max-w-full");

    const attach = toolbar.querySelector("button") as HTMLElement;
    expect(attach.className.split(/\s+/)).toContain("shrink-0");

    const stop = screen.getByRole("button", { name: /stop/i });
    expect(stop.className.split(/\s+/)).toContain("shrink-0");
    expect(stop.className.split(/\s+/)).toContain("whitespace-nowrap");
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: FAIL on `"wraps and constrains the toolbar at desktop viewports when the main column is squeezed"`.

- [ ] **Step 3: Update `desktop/src/components/MessageInput.tsx`**

Update `[data-composer-toolbar]`, the attach button, the right control group, and the desktop Stop button (around lines 1328-1438):

```tsx
          <div
            data-composer-toolbar
            className={`flex min-w-0 flex-wrap items-center justify-between gap-2 max-md:flex-wrap max-md:justify-start ${
              isHome ? "px-3.5 pb-3" : "px-3 pb-2.5"
            }`}
          >
            <button
              type="button"
              aria-label={t("input.attach")}
              title={t("input.attach")}
              className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-fg-subtle hover:bg-raised/70 hover:text-fg disabled:opacity-50"
              onClick={onPickAttachments}
              disabled={disabled}
            >
```

And the right control group (line 1363):

```tsx
            <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center justify-end gap-2 max-md:ml-0 max-md:basis-full max-md:min-w-0 max-md:flex-wrap max-md:justify-start">
```

And the desktop Stop button (line 1421):

```tsx
                    <button
                      type="button"
                      onClick={onInterrupt}
                      disabled={stopDisabled}
                      className="inline-flex shrink-0 whitespace-nowrap items-center gap-1.5 rounded-lg border border-stop-border bg-stop-bg px-3 py-1.5 text-xs font-medium text-stop-fg hover:brightness-95 disabled:opacity-50 max-md:ml-auto"
                    >
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx`
Expected: PASS (all tests in `MessageInput.test.tsx`).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "fix(desktop): wrap and constrain composer toolbar in narrow main column"
```

---

### Task 3: Add Real-Browser Geometry Verification for Squeezed Desktop Composer

**Files:**
- Modify: `desktop/scripts/browser/composer-alignment.tsx`
- Modify: `desktop/scripts/browser/composer-alignment-check.mjs`

**Interfaces:**
- Consumes: `MessageInput` and `ModelPicker` components rendered in `composer-alignment.tsx`.
- Produces: Probe method `window.probe.setDesktopSqueeze({ rightPanelWidth, turnActive, showModelPicker })` in `composer-alignment.tsx` and automated bounding-box containment assertions in `composer-alignment-check.mjs`.

- [ ] **Step 1: Extend `desktop/scripts/browser/composer-alignment.tsx` with a right-sidebar squeeze probe**

Add optional state in `Fixture` (`rightPanelWidth`, `leftSidebarWidth`, `turnActive`, `showModelPicker`) defaulting to `0 / 0 / false / false` so all existing alignment checks remain unchanged, and expose `setDesktopSqueeze` on `window.probe`:

```tsx
import { ModelPicker } from "../../src/components/ModelPicker";
```

Inside `Fixture`:

```tsx
  const [leftSidebarWidth, setLeftSidebarWidth] = useState(0);
  const [rightPanelWidth, setRightPanelWidth] = useState(0);
  const [turnActive, setTurnActive] = useState(false);
  const [showModelPicker, setShowModelPicker] = useState(false);
```

Provide an inert `modelCall` returning a catalog with a long model name (`"claude-sonnet-4-5-20250929-thinking-long-name"`):

```tsx
const inertModelCall = async (method: string) => {
  if (method === "model/list") {
    return {
      models: [
        {
          name: "claude-sonnet-4-5-20250929-thinking-long-name",
          provider: "anthropic",
          api_url: "https://api.example.invalid",
          model: "claude-sonnet-4-5-20250929-thinking-long-name",
          has_key: true,
          api_key_masked: "••••",
        },
      ],
      default_model: "claude-sonnet-4-5-20250929-thinking-long-name",
      subagent_model: null,
      effective: "claude-sonnet-4-5-20250929-thinking-long-name",
    };
  }
  return {};
};
```

Extend `window.probe`:

```tsx
      setDesktopSqueeze(opts: {
        leftSidebarWidth?: number;
        rightPanelWidth?: number;
        turnActive?: boolean;
        showModelPicker?: boolean;
      }): void {
        flushSync(() => {
          setLeftSidebarWidth(opts.leftSidebarWidth ?? 0);
          setRightPanelWidth(opts.rightPanelWidth ?? 0);
          setTurnActive(opts.turnActive ?? false);
          setShowModelPicker(opts.showModelPicker ?? false);
        });
      },
```

Render optional left/right fixed-width sibling `aside` panels around `.app-main` when `leftSidebarWidth > 0` / `rightPanelWidth > 0`, and pass `turnActive={turnActive}` and `modelPicker={showModelPicker ? <ModelPicker call={inertModelCall} threadId="alignment-fixture" currentRef={null} currentModel="claude-sonnet-4-5-20250929-thinking-long-name" onChanged={noop} /> : undefined}` to `MessageInput`.

- [ ] **Step 2: Add desktop-squeeze toolbar containment assertions to `desktop/scripts/browser/composer-alignment-check.mjs`**

After the existing `VIEWPORTS` loop, add a 1280x800 desktop check testing multiple squeezed main-column widths (e.g. `leftSidebarWidth: 256` with `rightPanelWidth: 660` leaving 364px main column, and `rightPanelWidth: 720` leaving 304px main column) with `turnActive: true` and `showModelPicker: true`:

```js
  const SQUEEZE_CASES = [
    { name: "desktop-squeezed-364", leftSidebarWidth: 256, rightPanelWidth: 660 },
    { name: "desktop-squeezed-304", leftSidebarWidth: 256, rightPanelWidth: 720 },
  ];

  await cdp.call("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 800,
    deviceScaleFactor: 1,
    mobile: false,
  });

  for (const sc of SQUEEZE_CASES) {
    await cdp.evaluate(
      `window.probe.setDesktopSqueeze({ leftSidebarWidth: ${sc.leftSidebarWidth}, rightPanelWidth: ${sc.rightPanelWidth}, turnActive: true, showModelPicker: true })`,
    );
    await delay(150);

    const bounds = await cdp.evaluate(`(() => {
      const card = document.querySelector("[data-testid='composer-card']");
      const toolbar = document.querySelector("[data-composer-toolbar]");
      if (!card || !toolbar) return null;
      const cr = card.getBoundingClientRect();
      const buttons = [...toolbar.querySelectorAll("button")].map((b) => {
        const r = b.getBoundingClientRect();
        return {
          label: b.getAttribute("aria-label") || b.textContent?.trim() || "",
          left: Math.round(r.left),
          right: Math.round(r.right),
          top: Math.round(r.top),
          bottom: Math.round(r.bottom),
        };
      });
      return {
        card: {
          left: Math.round(cr.left),
          right: Math.round(cr.right),
          top: Math.round(cr.top),
          bottom: Math.round(cr.bottom),
        },
        buttons,
      };
    })()`);

    assert.ok(bounds !== null, `${sc.name}: card and toolbar must exist`);
    assert.ok(bounds.buttons.length >= 4, `${sc.name}: expected at least 4 toolbar buttons, got ${bounds.buttons.length}`);
    for (const btn of bounds.buttons) {
      assert.ok(
        btn.left >= bounds.card.left,
        `${sc.name}: button "${btn.label}" left (${btn.left}) overflowed card left (${bounds.card.left})`,
      );
      assert.ok(
        btn.right <= bounds.card.right,
        `${sc.name}: button "${btn.label}" right (${btn.right}) overflowed card right (${bounds.card.right})`,
      );
      assert.ok(
        btn.bottom <= bounds.card.bottom,
        `${sc.name}: button "${btn.label}" bottom (${btn.bottom}) overflowed card bottom (${bounds.card.bottom})`,
      );
    }
    console.log(`PASS ${sc.name}: all ${bounds.buttons.length} toolbar buttons stay inside composer card`);
  }
```

- [ ] **Step 3: Run the real-browser geometry check**

Run: `cd desktop && npm run test:browser:composer-alignment`
Expected: All existing viewport checks and both `desktop-squeezed-*` checks print `PASS` and exit 0.

- [ ] **Step 4: Run full frontend test suite, build, and workspace CI**

Run:
```bash
cd desktop && npm test && npm run build
cd ../yi-agent-rs && just ci
```
Expected: All tests, TypeScript/Vite build, and `just ci` pass cleanly.

- [ ] **Step 5: Commit**

```bash
git add desktop/scripts/browser/composer-alignment.tsx desktop/scripts/browser/composer-alignment-check.mjs
git commit -m "test(desktop): verify composer toolbar stays within card under desktop squeeze"
```
