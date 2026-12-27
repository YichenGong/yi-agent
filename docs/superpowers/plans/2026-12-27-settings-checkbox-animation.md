# Settings Checkbox Animation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为桌面端与移动端设置界面中的所有 checkbox 提供统一的「描边绘勾 + 轻弹反馈」自定义组件（高对比极简黑白双主题配色），替换 4 个设置标签页里的原生 `<input type="checkbox">`。

**Architecture:** 在 `desktop/src/index.css` 中定义语义化动效关键帧、SVG 描边过渡与 `prefers-reduced-motion` 降级规则；新建无障碍原生的 `desktop/src/ui/Checkbox.tsx` 基础组件（内部包裹 `sr-only peer` 的真实 `<input type="checkbox">` 与自定义 SVG 视觉方框，支持移动端 `44px` 触控热区且首屏已勾选不误播弹跳动画）；最后替换 4 个设置标签页中的原生 checkbox 并完成全量测试与构建验证。

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest, Testing Library (jsdom)

## Global Constraints

- 颜色只引用 `desktop/src/index.css` 已有的语义 token（`surface`、`fg`、`fg-subtle`、`line-strong`），禁止硬编码十六进制色值。
- 必须保留真实原生 `<input type="checkbox">`（`role="checkbox"`），确保现有 `getByRole("checkbox")` 测试零改动通过。
- 必须在 `@media (prefers-reduced-motion: reduce)` 下关闭所有 checkbox 动画与过渡。
- 不改动 `SettingsMcpTab.tsx` 的 `role="switch"` 开关及设置界面之外的 `RemoteDirPicker.tsx`。
- Commit message 使用 conventional commits，首行 <= 72 字符，不写 `Co-Authored-By`。

---

### Task 1: 在 `desktop/src/index.css` 中添加 Checkbox 动效样式与 CSS 静态测试

**Files:**
- Modify: `desktop/src/index.css:841-846`
- Create: `desktop/src/checkboxCss.test.ts`

**Interfaces:**
- Produces: CSS 类 `.ui-checkbox-box`、`.ui-checkbox-pop`、`.ui-checkbox-check`（及 `[data-checked="true"]` 属性选择器）与 `@keyframes ui-checkbox-pop`，在 `prefers-reduced-motion: reduce` 下全部禁用动画和过渡。

- [ ] **Step 1: Write the failing CSS contract test**

Create `desktop/src/checkboxCss.test.ts`:

```ts
/** @vitest-environment node */
import { describe, expect, it } from "vitest";
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { readFileSync } from "node:fs";

const dir = String((import.meta as unknown as { dirname: string }).dirname);
const rawCss = () =>
  readFileSync(`${dir}/index.css`, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");

function reducedMotionBlocks(css: string): string {
  const blocks: string[] = [];
  const regex = /@media\s*\(\s*prefers-reduced-motion\s*:\s*reduce\s*\)\s*\{/g;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(css)) !== null) {
    let depth = 1;
    let i = match.index + match[0].length;
    const start = i;
    while (i < css.length && depth > 0) {
      if (css[i] === "{") depth += 1;
      else if (css[i] === "}") depth -= 1;
      i += 1;
    }
    blocks.push(css.slice(start, i - 1));
  }
  return blocks.join("\n");
}

describe("settings checkbox animation CSS", () => {
  it("defines spring pop keyframes and box/check transition rules", () => {
    const css = rawCss();
    expect(css).toMatch(/@keyframes\s+ui-checkbox-pop\s*\{/);
    expect(css).toMatch(/\.ui-checkbox-box\s*\{/);
    expect(css).toMatch(/\.ui-checkbox-pop\s*\{[^}]*animation:\s*ui-checkbox-pop\b/);
    expect(css).toMatch(/\.ui-checkbox-check\s*\{[^}]*stroke-dasharray:\s*1\b/);
    expect(css).toMatch(/\.ui-checkbox-check\s*\{[^}]*stroke-dashoffset:\s*1\b/);
    expect(css).toMatch(
      /\.ui-checkbox-check\[data-checked="true"\]\s*\{[^}]*stroke-dashoffset:\s*0\b/,
    );
  });

  it("disables checkbox animations and transitions under prefers-reduced-motion", () => {
    const reduced = reducedMotionBlocks(rawCss());
    expect(reduced).toContain(".ui-checkbox-box");
    expect(reduced).toContain(".ui-checkbox-pop");
    expect(reduced).toContain(".ui-checkbox-check");
    expect(reduced).toMatch(/animation:\s*none\s*;/);
    expect(reduced).toMatch(/transition:\s*none\s*;/);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/checkboxCss.test.ts`
Expected: FAIL — `index.css` 中尚未定义 `@keyframes ui-checkbox-pop` 与 `.ui-checkbox-*` 规则。

- [ ] **Step 3: Add checkbox animation rules to `desktop/src/index.css`**

In `desktop/src/index.css`, right before `@media (prefers-reduced-motion: reduce)` (around line 841), add the checkbox animation keyframes and classes, and extend the `@media (prefers-reduced-motion: reduce)` block:

```css
/* 设置界面 Checkbox：勾选轻弹（spring pop）+ SVG 路径描边绘勾。 */
@keyframes ui-checkbox-pop {
  0% {
    transform: scale(1);
  }
  30% {
    transform: scale(0.88);
  }
  65% {
    transform: scale(1.08);
  }
  100% {
    transform: scale(1);
  }
}

.ui-checkbox-box {
  transition:
    background-color 160ms ease-out,
    border-color 160ms ease-out,
    transform 100ms ease-out;
}

.ui-checkbox-pop {
  animation: ui-checkbox-pop 240ms cubic-bezier(0.34, 1.56, 0.64, 1);
}

.ui-checkbox-check {
  stroke-dasharray: 1;
  stroke-dashoffset: 1;
  transition: stroke-dashoffset 120ms ease-out;
}

.ui-checkbox-check[data-checked="true"] {
  stroke-dashoffset: 0;
  transition: stroke-dashoffset 220ms cubic-bezier(0.65, 0, 0.35, 1) 40ms;
}

@media (prefers-reduced-motion: reduce) {
  .cot-char-pop {
    animation: none;
  }

  .ui-checkbox-box,
  .ui-checkbox-pop,
  .ui-checkbox-check,
  .ui-checkbox-check[data-checked="true"] {
    animation: none;
    transition: none;
  }
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/checkboxCss.test.ts`
Expected: PASS (2 tests passed).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/index.css desktop/src/checkboxCss.test.ts
git commit -m "feat(desktop): add checkbox stroke-draw and spring-pop animation styles"
```

---

### Task 2: 实现通用 `Checkbox` 基础组件及单元测试

**Files:**
- Create: `desktop/src/ui/Checkbox.tsx`
- Create: `desktop/src/ui/Checkbox.test.tsx`

**Interfaces:**
- Consumes: Task 1 的 CSS 类 `.ui-checkbox-box`、`.ui-checkbox-pop`、`.ui-checkbox-check` 与 `data-checked`。
- Produces: `export interface CheckboxProps` 与 `export function Checkbox(props: CheckboxProps)`（位于 `desktop/src/ui/Checkbox.tsx`）。

- [ ] **Step 1: Write the failing component tests**

Create `desktop/src/ui/Checkbox.test.tsx`:

```tsx
/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, fireEvent, cleanup, screen } from "@testing-library/react";
import { Checkbox } from "./Checkbox";

afterEach(cleanup);

describe("Checkbox", () => {
  it("renders a native checkbox with accessible attributes and reflects checked state", () => {
    render(
      <Checkbox
        id="demo-cb"
        aria-label="演示开关"
        checked={true}
        onChange={() => {}}
      />,
    );
    const input = screen.getByRole("checkbox", { name: "演示开关" }) as HTMLInputElement;
    expect(input.id).toBe("demo-cb");
    expect(input.checked).toBe(true);
    expect(input.disabled).toBe(false);
  });

  it("calls onChange with the next boolean state on click and ignores clicks when disabled", () => {
    const onChange = vi.fn();
    const { rerender } = render(
      <Checkbox aria-label="测试项" checked={false} onChange={onChange} />,
    );
    const input = screen.getByRole("checkbox", { name: "测试项" });
    fireEvent.click(input);
    expect(onChange).toHaveBeenCalledWith(true);

    onChange.mockClear();
    rerender(
      <Checkbox aria-label="测试项" checked={false} disabled onChange={onChange} />,
    );
    fireEvent.click(input);
    expect(onChange).not.toHaveBeenCalled();
  });

  it("does not play spring pop on initial checked mount, but plays when toggled from false to true", () => {
    const { container, rerender } = render(
      <Checkbox aria-label="首屏已选" checked={true} onChange={() => {}} />,
    );
    const visualBox = () => container.querySelector(".ui-checkbox-box") as HTMLElement;
    const checkPath = () => container.querySelector(".ui-checkbox-check") as SVGPathElement;

    expect(visualBox().classList.contains("ui-checkbox-pop")).toBe(false);
    expect(checkPath().getAttribute("data-checked")).toBe("true");

    rerender(<Checkbox aria-label="首屏已选" checked={false} onChange={() => {}} />);
    expect(visualBox().classList.contains("ui-checkbox-pop")).toBe(false);
    expect(checkPath().getAttribute("data-checked")).toBe("false");

    rerender(<Checkbox aria-label="首屏已选" checked={true} onChange={() => {}} />);
    expect(visualBox().classList.contains("ui-checkbox-pop")).toBe(true);
    expect(checkPath().getAttribute("data-checked")).toBe("true");
  });

  it("expands touch target to 44px while keeping visual box 16px when touchTarget is true", () => {
    const { container } = render(
      <Checkbox aria-label="移动端全天" checked={false} touchTarget onChange={() => {}} />,
    );
    const wrapper = container.firstElementChild as HTMLElement;
    const visualBox = container.querySelector(".ui-checkbox-box") as HTMLElement;
    expect(wrapper.className).toContain("size-11");
    expect(visualBox.className).toContain("size-4");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/ui/Checkbox.test.tsx`
Expected: FAIL — `Cannot find module './Checkbox'`.

- [ ] **Step 3: Implement `desktop/src/ui/Checkbox.tsx`**

Create `desktop/src/ui/Checkbox.tsx`:

```tsx
import { useEffect, useRef, useState } from "react";

export interface CheckboxProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  "aria-label"?: string;
  id?: string;
  disabled?: boolean;
  /** 移动端将点击热区扩充到 44x44px，视觉方框仍保持 16x16px。 */
  touchTarget?: boolean;
  className?: string;
}

/**
 * 统一的自定义 Checkbox：保留真实原生 `<input type="checkbox">` 的无障碍语义与
 * 键盘行为，视觉层使用语义 token（极简高对比黑白）搭配「描边绘勾 + 轻弹反馈」动效。
 *
 * 首次挂载时若 `checked` 已为 `true`，直接静态呈现完成态，不触发入场弹跳；
 * 仅在挂载后由 `false -> true` 切换时播放轻弹动画。
 */
export function Checkbox({
  checked,
  onChange,
  "aria-label": ariaLabel,
  id,
  disabled = false,
  touchTarget = false,
  className,
}: CheckboxProps) {
  const prevCheckedRef = useRef(checked);
  const [animatePop, setAnimatePop] = useState(false);

  useEffect(() => {
    if (!prevCheckedRef.current && checked) {
      setAnimatePop(true);
    } else if (!checked) {
      setAnimatePop(false);
    }
    prevCheckedRef.current = checked;
  }, [checked]);

  const wrapperSize = touchTarget ? "size-11" : "size-4";

  return (
    <span
      className={`group/cb relative inline-flex shrink-0 items-center justify-center ${wrapperSize} ${
        disabled ? "cursor-not-allowed opacity-50" : "cursor-pointer"
      } ${className ?? ""}`}
    >
      <input
        id={id}
        type="checkbox"
        aria-label={ariaLabel}
        checked={checked}
        disabled={disabled}
        onChange={(event) => onChange(event.target.checked)}
        className="peer sr-only"
      />
      <span
        aria-hidden="true"
        className={`ui-checkbox-box inline-flex size-4 items-center justify-center rounded-[4px] border-[1.5px] peer-focus-visible:ring-2 peer-focus-visible:ring-fg-subtle/50 peer-focus-visible:ring-offset-1 peer-focus-visible:ring-offset-surface ${
          disabled ? "" : "group-active/cb:scale-[0.92]"
        } ${
          checked
            ? "border-fg bg-fg text-surface"
            : "border-line-strong bg-surface text-surface group-hover/cb:border-fg-subtle"
        } ${animatePop ? "ui-checkbox-pop" : ""}`}
      >
        <svg viewBox="0 0 16 16" fill="none" className="size-3">
          <path
            d="M3.5 8.5L6.5 11.5L12.5 4.5"
            pathLength={1}
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
            data-checked={checked ? "true" : "false"}
            className="ui-checkbox-check"
          />
        </svg>
      </span>
    </span>
  );
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/ui/Checkbox.test.tsx`
Expected: PASS (4 tests passed).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/ui/Checkbox.tsx desktop/src/ui/Checkbox.test.tsx
git commit -m "feat(desktop): add animated accessible Checkbox component"
```

---

### Task 3: 将 4 个设置标签页中的原生 checkbox 替换为 `<Checkbox>`

**Files:**
- Modify: `desktop/src/components/SettingsFeaturesTab.tsx:74-138`
- Modify: `desktop/src/components/SettingsFlagsTab.tsx:194-202`
- Modify: `desktop/src/components/SettingsWebSearchTab.tsx:140-150`
- Modify: `desktop/src/components/SettingsKanbanTab.tsx:405-416`

**Interfaces:**
- Consumes: `Checkbox` from `../ui/Checkbox`（Task 2 产出）。
- Produces: 4 个设置标签页全部使用 `<Checkbox>`，保持原有 `aria-label`、回调签名与移动端触控热区行为。

- [ ] **Step 1: Replace native checkboxes in `SettingsFeaturesTab.tsx`**

Import `Checkbox` at the top of `desktop/src/components/SettingsFeaturesTab.tsx`:

```tsx
import { Checkbox } from "../ui/Checkbox";
```

Replace the 4 `<label>` / `<input type="checkbox">` blocks (lines 74–138) so each uses `<Checkbox>` and adds `cursor-pointer select-none` on `<label>`:

```tsx
      {showIsland && (
        <div>
          <label className="flex cursor-pointer select-none items-center gap-3 text-sm">
            <Checkbox
              aria-label={t("settings.features.dynamicIslandToggle")}
              checked={dynamicIslandEnabled}
              onChange={onToggleDynamicIsland}
            />
            <span>{t("settings.features.dynamicIsland")}</span>
          </label>
          <p className="mt-1 text-xs text-fg-subtle">
            {t("settings.features.dynamicIslandHint")}
          </p>
        </div>
      )}
      {showInference && (
        <div>
          <label className="flex cursor-pointer select-none items-center gap-3 text-sm">
            <Checkbox
              aria-label={t("settings.features.inferenceTelemetryToggle")}
              checked={inferenceTelemetryEnabled}
              onChange={onToggleInferenceTelemetry}
            />
            <span>{t("settings.features.inferenceTelemetry")}</span>
          </label>
          <p className="mt-1 text-xs text-fg-subtle">
            {t("settings.features.inferenceTelemetryHint")}
          </p>
        </div>
      )}
      {showLiveStage && (
        <div>
          <label className="flex cursor-pointer select-none items-center gap-3 text-sm">
            <Checkbox
              aria-label={t("settings.features.liveStageToggle")}
              checked={liveStageEnabled}
              onChange={onToggleLiveStage}
            />
            <span>{t("settings.features.liveStage")}</span>
          </label>
          <p className="mt-1 text-xs text-fg-subtle">
            {t("settings.features.liveStageHint")}
          </p>
        </div>
      )}
      {showCesDemo && (
        <div>
          <label className="flex cursor-pointer select-none items-center gap-3 text-sm">
            <Checkbox
              aria-label={t("settings.features.cesDemoToggle")}
              checked={cesDemoEnabled}
              onChange={onToggleCesDemo}
            />
            <span>{t("settings.features.cesDemo")}</span>
          </label>
          <p className="mt-1 text-xs text-fg-subtle">
            {t("settings.features.cesDemoHint")}
          </p>
        </div>
      )}
```

- [ ] **Step 2: Replace native checkbox in `SettingsFlagsTab.tsx`**

Import `Checkbox` at the top of `desktop/src/components/SettingsFlagsTab.tsx`:

```tsx
import { Checkbox } from "../ui/Checkbox";
```

Replace the `<input type="checkbox">` around lines 195–200:

```tsx
          <label className="inline-flex shrink-0 cursor-pointer items-center">
            <Checkbox
              aria-label={t("settings.flags.switchAria", { name: row.name })}
              checked={row.enabled}
              onChange={(next) => void toggle(row, next)}
            />
          </label>
```

- [ ] **Step 3: Replace native checkbox in `SettingsWebSearchTab.tsx`**

Import `Checkbox` at the top of `desktop/src/components/SettingsWebSearchTab.tsx`:

```tsx
import { Checkbox } from "../ui/Checkbox";
```

Replace the `<label>` / `<input type="checkbox">` around lines 141–149:

```tsx
      <label className="flex cursor-pointer select-none items-center gap-3 text-sm">
        <Checkbox
          aria-label={t("settings.webSearch.enable")}
          checked={enabled}
          onChange={setEnabled}
        />
        <span>{t("settings.webSearch.enable")}</span>
      </label>
```

- [ ] **Step 4: Replace native checkbox in `SettingsKanbanTab.tsx`**

Import `Checkbox` at the top of `desktop/src/components/SettingsKanbanTab.tsx`:

```tsx
import { Checkbox } from "../ui/Checkbox";
```

Replace the `<label>` / `<input type="checkbox">` around lines 406–415:

```tsx
                <label className="flex cursor-pointer select-none items-center gap-2 text-xs text-fg-muted">
                  <Checkbox
                    aria-label={tr("settings.kanban.window.allDayAria", { n })}
                    checked={window.all_day}
                    touchTarget={isMobile}
                    onChange={(next) => updateWindow(index, { all_day: next })}
                  />
                  {tr("settings.kanban.allDay")}
                </label>
```

- [ ] **Step 5: Run targeted settings tests**

Run:
```bash
cd desktop && npx vitest run \
  src/components/SettingsFeaturesTab.test.tsx \
  src/components/SettingsFlagsTab.test.tsx \
  src/components/SettingsWebSearchTab.test.tsx \
  src/components/SettingsKanbanTab.test.tsx \
  src/components/SettingsDialog.test.tsx
```
Expected: All 5 test files PASS with zero failures.

- [ ] **Step 6: Run full desktop test suite and TypeScript/Vite build**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: All unit tests PASS and `tsc && vite build` succeeds with zero errors.

- [ ] **Step 7: Commit**

```bash
git add \
  desktop/src/components/SettingsFeaturesTab.tsx \
  desktop/src/components/SettingsFlagsTab.tsx \
  desktop/src/components/SettingsWebSearchTab.tsx \
  desktop/src/components/SettingsKanbanTab.tsx
git commit -m "feat(desktop): use animated Checkbox across settings tabs"
```
