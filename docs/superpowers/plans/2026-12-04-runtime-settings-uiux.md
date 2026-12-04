# 设置界面「运行参数」页 UI/UX 精修 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 对桌面端设置弹窗的「运行参数」Tab（`SettingsRuntimeTab`）进行视觉与排版精修，拆出字段控件与行组件，二值枚举升级为三段式分段控件、系统提示词改为通栏多行框、状态徽章与恢复默认归位至左栏、优化分组卡片与底部粘性栏，并通过单测与深浅双主题浏览器截图验收。

**Architecture:** 保持 `desktop/src/lib/runtimeSettings.ts` 与 `runtimeSettingsDrafts.ts` 的三态草稿与并发状态机完全不变，只在 React 展示层拆分为 `RuntimeFieldControl.tsx`（控件分发：三段式分段器 / 精修 `<select>` / `<input>` / `<textarea>`）、`RuntimeFieldRow.tsx`（单行左右分区与通栏布局、状态徽章与恢复默认按钮）和 `SettingsRuntimeTab.tsx`（分组卡片、顶部消息卡与粘性底栏）。最后新增 `runtime-settings` 浏览器 fixture 用于深浅主题与窄屏的真实渲染截图验证。

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (semantic CSS tokens in `desktop/src/index.css`), Vitest + `@testing-library/react`, `desktop/scripts/browser/shot.mjs` (headless Chrome CDP).

## Global Constraints

- 不改动任何后端 Rust 代码、`settings/read` / `settings/write` RPC 协议，以及 `desktop/src/lib/runtimeSettings*.ts` 状态机。
- 严格保留「三态」语义：`value === null` 为未设置，绝不把 `null` 归一为默认值；未设置时不渲染「恢复默认」按钮。
- 不新增任何 npm 依赖；图标用轻量内联 SVG。
- 所有颜色使用 `desktop/src/index.css` 中定义的语义 token（`bg-surface`、`bg-panel`、`bg-raised`、`border-line`、`border-line-strong`、`text-fg`、`text-fg-muted`、`text-fg-subtle`、`text-trace-warning`、`bg-trace-success`），禁止引入在浅色主题下失读的硬编码色值（如 `text-amber-500`）。
- 保留 `SettingsRuntimeTab.tsx` 既有导出：`GROUP_LABELS`、`GROUP_HINTS`、`GROUP_ORDER`、`DESKTOP_ONLY_GROUPS`、`labelFor`、`SettingsRuntimeTab`。
- 移动端兼容：不破坏 `index.css` 中 `[data-mobile="true"] .settings-panel input/select/textarea { font-size: 16px; }`，窄容器下无横向溢出。
- 提交前必须保证 `cd desktop && npm test` 与 `cd desktop && npm run build` 全绿，且不违反 `just ci`。

---

### Task 1: 新建 `RuntimeFieldControl.tsx`（四类精修控件与三段式分段器）

**Files:**
- Create: `desktop/src/components/RuntimeFieldControl.tsx`
- Create: `desktop/src/components/RuntimeFieldControl.test.tsx`

**Interfaces:**
- Consumes: `RuntimeField` from `../lib/runtimeSettings`
- Produces:
  - `export function isBinarySelectField(field: RuntimeField): boolean`
  - `export function isFullWidthField(field: RuntimeField): boolean`
  - `export function RuntimeFieldControl(props: RuntimeFieldControlProps): JSX.Element`
  - `export interface RuntimeFieldControlProps { field: RuntimeField; value: string; inputId: string; labelId: string; disabled: boolean; onChange: (next: string) => void; labelFor: (key: string, raw: string) => string; }`

- [ ] **Step 1: Write the failing tests for `RuntimeFieldControl`**

Create `desktop/src/components/RuntimeFieldControl.test.tsx`:

```tsx
/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { RuntimeField } from "../lib/runtimeSettings";
import {
  RuntimeFieldControl,
  isBinarySelectField,
  isFullWidthField,
} from "./RuntimeFieldControl";

afterEach(cleanup);

const makeField = (over: Partial<RuntimeField> = {}): RuntimeField => ({
  key: "agent.max_turns",
  group: "agent",
  label: "最大轮次",
  type: "number",
  value: null,
  default: "5000",
  description: "一次对话里 agent 最多执行的轮数",
  options: [],
  min: 1,
  max: 100000,
  ...over,
});

const labelFor = (key: string, raw: string) => {
  if (raw === "") return "—";
  if (key === "power.prevent_idle_sleep") {
    return raw === "true" ? "开" : raw === "false" ? "关" : raw;
  }
  if (key === "startup.sandbox") {
    const map: Record<string, string> = {
      "read-only": "只读",
      "workspace-write": "工作区可写",
      "danger-full-access": "完全访问",
    };
    return map[raw] ?? raw;
  }
  return raw;
};

describe("RuntimeFieldControl helpers", () => {
  it("classifies 2-option select as binary segmented control and 3-option select as dropdown", () => {
    expect(
      isBinarySelectField(
        makeField({
          key: "power.prevent_idle_sleep",
          type: "select",
          options: ["true", "false"],
          default: "true",
        }),
      ),
    ).toBe(true);
    expect(
      isBinarySelectField(
        makeField({
          key: "startup.sandbox",
          type: "select",
          options: ["read-only", "workspace-write", "danger-full-access"],
          default: "workspace-write",
        }),
      ),
    ).toBe(false);
    expect(isBinarySelectField(makeField({ type: "number" }))).toBe(false);
  });

  it("marks agent.system_prompt as full-width field", () => {
    expect(isFullWidthField(makeField({ key: "agent.system_prompt", type: "text" }))).toBe(true);
    expect(isFullWidthField(makeField({ key: "agent.max_turns", type: "number" }))).toBe(false);
  });
});

describe("RuntimeFieldControl rendering & interaction", () => {
  it("renders a 3-segment radiogroup for 2-option select and emits raw option values or empty string", () => {
    const onChange = vi.fn();
    const powerField = makeField({
      key: "power.prevent_idle_sleep",
      group: "power",
      label: "干活期间防止休眠",
      type: "select",
      options: ["true", "false"],
      default: "true",
    });

    render(
      <>
        <span id="lbl-power">{powerField.label}</span>
        <RuntimeFieldControl
          field={powerField}
          value=""
          inputId="runtime-power.prevent_idle_sleep"
          labelId="lbl-power"
          disabled={false}
          onChange={onChange}
          labelFor={labelFor}
        />
      </>,
    );

    const group = screen.getByRole("radiogroup", { name: "干活期间防止休眠" });
    expect(group).toBeTruthy();

    const defaultRadio = screen.getByRole("radio", { name: "默认（开）" });
    const onRadio = screen.getByRole("radio", { name: "开" });
    const offRadio = screen.getByRole("radio", { name: "关" });

    expect(defaultRadio.getAttribute("aria-checked")).toBe("true");
    expect(onRadio.getAttribute("aria-checked")).toBe("false");
    expect(offRadio.getAttribute("aria-checked")).toBe("false");

    fireEvent.click(offRadio);
    expect(onChange).toHaveBeenCalledWith("false");

    fireEvent.click(defaultRadio);
    expect(onChange).toHaveBeenCalledWith("");
  });

  it("renders a styled native select for 3-option enum with Chinese labels", () => {
    const onChange = vi.fn();
    const sandboxField = makeField({
      key: "startup.sandbox",
      group: "startup",
      label: "默认沙箱档位",
      type: "select",
      options: ["read-only", "workspace-write", "danger-full-access"],
      default: "workspace-write",
    });

    render(
      <>
        <label htmlFor="runtime-startup.sandbox">{sandboxField.label}</label>
        <RuntimeFieldControl
          field={sandboxField}
          value=""
          inputId="runtime-startup.sandbox"
          labelId="lbl-sandbox"
          disabled={false}
          onChange={onChange}
          labelFor={labelFor}
        />
      </>,
    );

    const select = screen.getByLabelText("默认沙箱档位") as HTMLSelectElement;
    expect(select.tagName).toBe("SELECT");
    expect(select.options[0].textContent).toBe("未设置（默认 工作区可写）");
    fireEvent.change(select, { target: { value: "read-only" } });
    expect(onChange).toHaveBeenCalledWith("read-only");
  });

  it("renders number input with default placeholder and tabular-nums", () => {
    const onChange = vi.fn();
    const turnsField = makeField();
    render(
      <>
        <label htmlFor="runtime-agent.max_turns">{turnsField.label}</label>
        <RuntimeFieldControl
          field={turnsField}
          value=""
          inputId="runtime-agent.max_turns"
          labelId="lbl-turns"
          disabled={false}
          onChange={onChange}
          labelFor={labelFor}
        />
      </>,
    );

    const input = screen.getByLabelText("最大轮次") as HTMLInputElement;
    expect(input.type).toBe("number");
    expect(input.placeholder).toBe("默认 5000");
    fireEvent.change(input, { target: { value: "300" } });
    expect(onChange).toHaveBeenCalledWith("300");
  });

  it("renders full-width textarea for agent.system_prompt", () => {
    const onChange = vi.fn();
    const promptField = makeField({
      key: "agent.system_prompt",
      label: "系统提示词",
      type: "text",
      default: "",
    });
    render(
      <>
        <label htmlFor="runtime-agent.system_prompt">{promptField.label}</label>
        <RuntimeFieldControl
          field={promptField}
          value=""
          inputId="runtime-agent.system_prompt"
          labelId="lbl-prompt"
          disabled={false}
          onChange={onChange}
          labelFor={labelFor}
        />
      </>,
    );

    const box = screen.getByLabelText("系统提示词") as HTMLTextAreaElement;
    expect(box.tagName).toBe("TEXTAREA");
    expect(box.placeholder).toBe("留空表示使用默认系统提示词");
    fireEvent.change(box, { target: { value: "你是助手" } });
    expect(onChange).toHaveBeenCalledWith("你是助手");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/RuntimeFieldControl.test.tsx`
Expected: FAIL because `./RuntimeFieldControl` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/components/RuntimeFieldControl.tsx`**

Create `desktop/src/components/RuntimeFieldControl.tsx`:

```tsx
import type { RuntimeField } from "../lib/runtimeSettings";

const INPUT_BASE_CLASS =
  "rounded-md border border-line-strong bg-raised px-2.5 text-sm text-fg outline-none transition-colors placeholder:text-fg-subtle/70 focus:border-fg-subtle focus:ring-1 focus:ring-fg-subtle/30 disabled:opacity-50";

/** 二值枚举字段用三段式分段控件，减少下拉打开成本并直觉表达「未设置 = 跟随默认」。 */
export function isBinarySelectField(field: RuntimeField): boolean {
  return field.type === "select" && field.options.length === 2;
}

/** 系统提示词是多行长文本，独占整行通栏展示，不再挤在右侧窄栏里。 */
export function isFullWidthField(field: RuntimeField): boolean {
  return field.key === "agent.system_prompt";
}

export interface RuntimeFieldControlProps {
  field: RuntimeField;
  value: string;
  inputId: string;
  labelId: string;
  disabled: boolean;
  onChange: (next: string) => void;
  labelFor: (key: string, raw: string) => string;
}

export function RuntimeFieldControl({
  field,
  value,
  inputId,
  labelId,
  disabled,
  onChange,
  labelFor,
}: RuntimeFieldControlProps) {
  if (isBinarySelectField(field)) {
    const segments: Array<{ raw: string; label: string }> = [
      { raw: "", label: `默认（${labelFor(field.key, field.default)}）` },
      ...field.options.map((opt) => ({
        raw: opt,
        label: labelFor(field.key, opt),
      })),
    ];

    return (
      <div
        role="radiogroup"
        aria-labelledby={labelId}
        className="inline-flex max-w-full flex-wrap rounded-md border border-line-strong bg-panel p-0.5"
      >
        {segments.map((seg) => {
          const active = value === seg.raw;
          return (
            <button
              key={seg.raw || "__default__"}
              type="button"
              role="radio"
              aria-checked={active}
              disabled={disabled}
              onClick={() => onChange(seg.raw)}
              className={`rounded px-2.5 py-1 text-xs whitespace-nowrap transition-colors disabled:opacity-50 ${
                active
                  ? "bg-raised font-medium text-fg shadow-xs"
                  : "text-fg-subtle hover:text-fg"
              }`}
            >
              {seg.label}
            </button>
          );
        })}
      </div>
    );
  }

  if (field.type === "select") {
    const isUnsetDraft = value === "";
    return (
      <div className="relative w-full @lg:w-48">
        <select
          id={inputId}
          disabled={disabled}
          value={value}
          onChange={(event) => onChange(event.target.value)}
          className={`${INPUT_BASE_CLASS} h-8 w-full appearance-none pr-8 ${
            isUnsetDraft ? "text-fg-muted" : "text-fg"
          }`}
        >
          <option value="">
            未设置（默认 {labelFor(field.key, field.default)}）
          </option>
          {field.options.map((option) => (
            <option key={option} value={option}>
              {labelFor(field.key, option)}
            </option>
          ))}
        </select>
        <svg
          aria-hidden="true"
          viewBox="0 0 16 16"
          fill="none"
          className="pointer-events-none absolute right-2.5 top-1/2 size-3.5 -translate-y-1/2 text-fg-subtle"
        >
          <path
            d="M4 6l4 4 4-4"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      </div>
    );
  }

  if (isFullWidthField(field)) {
    return (
      <textarea
        id={inputId}
        rows={4}
        disabled={disabled}
        value={value}
        placeholder="留空表示使用默认系统提示词"
        onChange={(event) => onChange(event.target.value)}
        className={`${INPUT_BASE_CLASS} min-h-24 w-full resize-y py-2 leading-relaxed`}
      />
    );
  }

  const placeholder = field.default !== "" ? `默认 ${labelFor(field.key, field.default)}` : undefined;
  return (
    <input
      id={inputId}
      type={field.type === "number" ? "number" : "text"}
      min={field.min ?? undefined}
      max={field.max ?? undefined}
      disabled={disabled}
      value={value}
      placeholder={placeholder}
      onChange={(event) => onChange(event.target.value)}
      className={`${INPUT_BASE_CLASS} h-8 w-full ${
        field.type === "number" ? "@lg:w-36 tabular-nums" : "@lg:w-48"
      }`}
    />
  );
}
```

- [ ] **Step 4: Run tests to verify pass**

Run: `cd desktop && npx vitest run src/components/RuntimeFieldControl.test.tsx`
Expected: PASS (all 6 tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/RuntimeFieldControl.tsx desktop/src/components/RuntimeFieldControl.test.tsx
git commit -m "feat(desktop): add RuntimeFieldControl with segmented control and styled inputs"
```

---

### Task 2: 新建 `RuntimeFieldRow.tsx`（左栏信息与状态徽章 + 右栏/通栏布局）

**Files:**
- Create: `desktop/src/components/RuntimeFieldRow.tsx`
- Create: `desktop/src/components/RuntimeFieldRow.test.tsx`

**Interfaces:**
- Consumes:
  - `RuntimeField` from `../lib/runtimeSettings`
  - `RuntimeFieldControl`, `isBinarySelectField`, `isFullWidthField` from `./RuntimeFieldControl`
- Produces:
  - `export function RuntimeFieldRow(props: RuntimeFieldRowProps): JSX.Element`
  - `export interface RuntimeFieldRowProps { field: RuntimeField; value: string; isDirty: boolean; saving: boolean; onChange: (next: string) => void; onRestore: () => void; labelFor: (key: string, raw: string) => string; }`

- [ ] **Step 1: Write the failing tests for `RuntimeFieldRow`**

Create `desktop/src/components/RuntimeFieldRow.test.tsx`:

```tsx
/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { RuntimeField } from "../lib/runtimeSettings";
import { RuntimeFieldRow } from "./RuntimeFieldRow";

afterEach(cleanup);

const makeField = (over: Partial<RuntimeField> = {}): RuntimeField => ({
  key: "agent.max_turns",
  group: "agent",
  label: "最大轮次",
  type: "number",
  value: null,
  default: "5000",
  description: "一次对话里 agent 最多执行的轮数",
  options: [],
  min: 1,
  max: null,
  ...over,
});

const labelFor = (_key: string, raw: string) => (raw === "" ? "—" : raw);

describe("RuntimeFieldRow", () => {
  it("shows default text and omits restore button when field value is null", () => {
    render(
      <RuntimeFieldRow
        field={makeField({ value: null, default: "200" })}
        value=""
        isDirty={false}
        saving={false}
        onChange={vi.fn()}
        onRestore={vi.fn()}
        labelFor={labelFor}
      />,
    );

    expect(screen.getByText("默认 200")).toBeTruthy();
    expect(screen.queryByText(/已设为/)).toBeNull();
    expect(screen.queryByRole("button", { name: "恢复默认" })).toBeNull();
  });

  it("shows customised badge, dirty badge, host override badge and restore button", () => {
    const onRestore = vi.fn();
    render(
      <RuntimeFieldRow
        field={makeField({
          value: 500,
          host_source: "override",
          host_value: 999,
        })}
        value="600"
        isDirty={true}
        saving={false}
        onChange={vi.fn()}
        onRestore={onRestore}
        labelFor={labelFor}
      />,
    );

    expect(screen.getByText("已设为 500")).toBeTruthy();
    expect(screen.getByText("未保存")).toBeTruthy();
    expect(screen.getByText("宿主启动覆盖：999")).toBeTruthy();

    const restoreBtn = screen.getByRole("button", { name: "恢复默认" });
    fireEvent.click(restoreBtn);
    expect(onRestore).toHaveBeenCalledTimes(1);
  });

  it("shows environment badge when host_source is environment", () => {
    render(
      <RuntimeFieldRow
        field={makeField({
          value: null,
          host_source: "environment",
          host_value: 120,
        })}
        value=""
        isDirty={false}
        saving={false}
        onChange={vi.fn()}
        onRestore={vi.fn()}
        labelFor={labelFor}
      />,
    );

    expect(screen.getByText("宿主环境变量：120")).toBeTruthy();
  });

  it("renders full-width vertical layout for agent.system_prompt", () => {
    const { container } = render(
      <RuntimeFieldRow
        field={makeField({
          key: "agent.system_prompt",
          label: "系统提示词",
          type: "text",
          default: "",
        })}
        value=""
        isDirty={false}
        saving={false}
        onChange={vi.fn()}
        onRestore={vi.fn()}
        labelFor={labelFor}
      />,
    );

    const row = container.firstElementChild as HTMLElement;
    expect(row.getAttribute("data-layout")).toBe("full-width");
    expect(screen.getByLabelText("系统提示词").tagName).toBe("TEXTAREA");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/RuntimeFieldRow.test.tsx`
Expected: FAIL because `./RuntimeFieldRow` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/components/RuntimeFieldRow.tsx`**

Create `desktop/src/components/RuntimeFieldRow.tsx`:

```tsx
import type { RuntimeField } from "../lib/runtimeSettings";
import {
  RuntimeFieldControl,
  isBinarySelectField,
  isFullWidthField,
} from "./RuntimeFieldControl";

export interface RuntimeFieldRowProps {
  field: RuntimeField;
  value: string;
  isDirty: boolean;
  saving: boolean;
  onChange: (next: string) => void;
  onRestore: () => void;
  labelFor: (key: string, raw: string) => string;
}

export function RuntimeFieldRow({
  field,
  value,
  isDirty,
  saving,
  onChange,
  onRestore,
  labelFor,
}: RuntimeFieldRowProps) {
  const isUnset = field.value === null;
  const fullWidth = isFullWidthField(field);
  const binarySelect = isBinarySelectField(field);
  const inputId = `runtime-${field.key}`;
  const labelId = `runtime-label-${field.key}`;

  const hostBadgeText =
    field.host_source === "override"
      ? `宿主启动覆盖：${String(field.host_value ?? "")}`
      : field.host_source === "environment"
        ? `宿主环境变量：${String(field.host_value ?? "")}`
        : null;

  const headerAndMeta = (
    <div className={fullWidth ? "min-w-0" : "min-w-0 @lg:flex-1"}>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        {binarySelect ? (
          <span id={labelId} className="text-sm font-medium text-fg">
            {field.label}
          </span>
        ) : (
          <label id={labelId} htmlFor={inputId} className="text-sm font-medium text-fg">
            {field.label}
          </label>
        )}

        {isUnset ? (
          <span className="text-xs text-fg-subtle">
            默认 {labelFor(field.key, field.default)}
          </span>
        ) : (
          <span className="rounded bg-raised px-1.5 py-0.5 text-[11px] text-fg-muted">
            已设为 {labelFor(field.key, String(field.value))}
          </span>
        )}

        {isDirty ? (
          <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-[11px] font-medium text-trace-warning">
            未保存
          </span>
        ) : null}

        {hostBadgeText ? (
          <span className="rounded border border-line bg-panel px-1.5 py-0.5 text-[11px] text-fg-subtle">
            {hostBadgeText}
          </span>
        ) : null}

        {isUnset ? null : (
          <button
            type="button"
            disabled={saving}
            onClick={onRestore}
            className="text-xs text-fg-subtle underline-offset-2 transition-colors hover:text-fg hover:underline disabled:opacity-50"
          >
            恢复默认
          </button>
        )}
      </div>

      {field.description ? (
        <p className="mt-1 text-xs leading-relaxed text-fg-subtle">
          {field.description}
        </p>
      ) : null}
    </div>
  );

  const control = (
    <RuntimeFieldControl
      field={field}
      value={value}
      inputId={inputId}
      labelId={labelId}
      disabled={saving}
      onChange={onChange}
      labelFor={labelFor}
    />
  );

  if (fullWidth) {
    return (
      <div
        data-layout="full-width"
        className="flex flex-col gap-2.5 px-4 py-3.5 transition-colors hover:bg-raised/25"
      >
        {headerAndMeta}
        <div>{control}</div>
      </div>
    );
  }

  return (
    <div
      data-layout="split"
      className="flex flex-col gap-2.5 px-4 py-3.5 transition-colors hover:bg-raised/25 @lg:flex-row @lg:items-center @lg:justify-between @lg:gap-6"
    >
      {headerAndMeta}
      <div className="shrink-0">{control}</div>
    </div>
  );
}
```

- [ ] **Step 4: Run tests to verify pass**

Run: `cd desktop && npx vitest run src/components/RuntimeFieldRow.test.tsx`
Expected: PASS (all 4 tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/RuntimeFieldRow.tsx desktop/src/components/RuntimeFieldRow.test.tsx
git commit -m "feat(desktop): add RuntimeFieldRow with status badges and full-width layout"
```

---

### Task 3: 重构 `SettingsRuntimeTab.tsx` 接入新行组件、分组卡片与粘性底栏

**Files:**
- Modify: `desktop/src/components/SettingsRuntimeTab.tsx`
- Modify: `desktop/src/components/SettingsRuntimeTab.test.tsx`

**Interfaces:**
- Consumes: `RuntimeFieldRow` from `./RuntimeFieldRow`
- Produces: 保持 `GROUP_LABELS`、`GROUP_HINTS`、`GROUP_ORDER`、`DESKTOP_ONLY_GROUPS`、`labelFor`、`SettingsRuntimeTab` 全部导出签名不变。

- [ ] **Step 1: Update & expand `SettingsRuntimeTab.test.tsx` with new UI/UX expectations**

In `desktop/src/components/SettingsRuntimeTab.test.tsx`:
1. Line 437: update `expect(screen.queryByText(/（未保存）/)).toBeNull();` to `expect(screen.queryByText("未保存")).toBeNull();` (since the dirty indicator is now an independent `未保存` badge).
2. Add a new `describe("SettingsRuntimeTab visual polish", ...)` block at the end of the file testing:
   - Group header renders `已自定义 N 项` only when at least one field in the group has `value !== null`.
   - Binary select field (`power.prevent_idle_sleep`) renders as a 3-segment radiogroup and clicking `关` marks dirty, shows `已改动 1 项` in footer, and submits `{ "power.prevent_idle_sleep": "false" }`.
   - Clicking `默认（开）` on a customised binary field submits `{ "power.prevent_idle_sleep": null }`.

```tsx
describe("SettingsRuntimeTab visual polish", () => {
  it("shows customised count pill on group header only when fields are customised", async () => {
    const fields = [
      field({ key: "agent.max_turns", value: 300 }),
      field({ key: "agent.max_direct_children", label: "直接子 agent 上限", value: null }),
      field({ key: "compact.ratio", group: "compact", label: "压缩触发占比（%）", value: null }),
    ];
    render(<SettingsRuntimeTab call={callWith(fields)} />);

    expect(await screen.findByText("已自定义 1 项")).toBeTruthy();
    expect(screen.queryByText("已自定义 0 项")).toBeNull();
  });

  it("supports 3-state segmented control for binary select and shows pending count in footer", async () => {
    const power = field({
      key: "power.prevent_idle_sleep",
      group: "power",
      label: "干活期间防止休眠",
      type: "select",
      value: null,
      default: "true",
      options: ["true", "false"],
      min: null,
    });
    const call = callWith([power]);
    render(<SettingsRuntimeTab call={call} />);

    const offBtn = await screen.findByRole("radio", { name: "关" });
    fireEvent.click(offBtn);

    expect(screen.getByText("未保存")).toBeTruthy();
    expect(screen.getByText("已改动 1 项")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));
    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("settings/write", {
        patch: { "power.prevent_idle_sleep": "false" },
      });
    });
  });

  it("submits null when switching a customised binary select back to default segment", async () => {
    const power = field({
      key: "power.prevent_idle_sleep",
      group: "power",
      label: "干活期间防止休眠",
      type: "select",
      value: "false",
      default: "true",
      options: ["true", "false"],
      min: null,
    });
    const call = callWith([power]);
    render(<SettingsRuntimeTab call={call} />);

    const defaultBtn = await screen.findByRole("radio", { name: "默认（开）" });
    fireEvent.click(defaultBtn);
    fireEvent.click(screen.getByRole("button", { name: /^保存$/ }));

    await waitFor(() => {
      expect(call).toHaveBeenCalledWith("settings/write", {
        patch: { "power.prevent_idle_sleep": null },
      });
    });
  });
});
```

- [ ] **Step 2: Run test to verify new tests fail against old `SettingsRuntimeTab.tsx`**

Run: `cd desktop && npx vitest run src/components/SettingsRuntimeTab.test.tsx`
Expected: FAIL on the 3 new visual polish tests (`已自定义 1 项` not found, `radio` role not found).

- [ ] **Step 3: Refactor `desktop/src/components/SettingsRuntimeTab.tsx`**

Update `desktop/src/components/SettingsRuntimeTab.tsx`:
1. Import `RuntimeFieldRow` from `./RuntimeFieldRow`.
2. Remove the now-unused `CONTROL_CLASS` constant.
3. Update `VALUE_LABELS["tui.notification_condition"]` from `{ unfocused: "仅窗口失焦时", always: "总是" }` to `{ unfocused: "仅失焦", always: "总是" }` so the segmented control stays compact.
4. Compute `const dirtyCount = Object.keys(patch).length;` and `const dirty = dirtyCount > 0;`.
5. Replace the inline alert/status banners with unified `rounded-lg` cards using `text-trace-warning` and `bg-trace-success` semantic tokens:
   ```tsx
   {notice ? (
     <div
       role={notice.ok ? "status" : "alert"}
       className={`flex items-start gap-2 rounded-lg border px-3.5 py-2.5 text-xs leading-relaxed ${
         notice.ok
           ? "border-line bg-raised/60 text-fg-muted"
           : "border-trace-warning/35 bg-amber-500/10 text-trace-warning"
       }`}
     >
       <span
         aria-hidden="true"
         className={`mt-1.5 size-1.5 shrink-0 rounded-full ${
           notice.ok ? "bg-trace-success" : "bg-trace-warning"
         }`}
       />
       <span>{notice.text}</span>
     </div>
   ) : null}
   ```
   Apply the same warning card styling (`rounded-lg border border-trace-warning/35 bg-amber-500/10 px-3.5 py-2.5 text-xs leading-relaxed text-trace-warning`) to the `degraded` and `conflicts` banners.
6. Render each group section with the customised-count pill and `RuntimeFieldRow`:
   ```tsx
   {grouped.map(({ group, fields: rows }) => {
     const customCount = rows.filter((f) => f.value !== null).length;
     return (
       <section key={group}>
         <div className="flex items-center gap-2">
           <h3 className="text-sm font-semibold text-fg">
             {GROUP_LABELS[group] ?? group}
           </h3>
           {customCount > 0 ? (
             <span className="rounded-full bg-raised px-2 py-0.5 text-[11px] font-normal text-fg-subtle">
               已自定义 {customCount} 项
             </span>
           ) : null}
         </div>
         {GROUP_HINTS[group] ? (
           <p className="mt-1 text-xs text-fg-subtle">{GROUP_HINTS[group]}</p>
         ) : null}
         <div className="@container mt-2.5 overflow-hidden rounded-lg border border-line bg-surface/40 divide-y divide-line">
           {rows.map((field) => (
             <RuntimeFieldRow
               key={field.key}
               field={field}
               value={values[field.key] ?? ""}
               isDirty={dirtyFieldKeys.has(field.key)}
               saving={saving}
               onChange={(next) =>
                 setDraftState((state) => editRuntimeDraft(state, field.key, next))
               }
               onRestore={() => void save({ [field.key]: null })}
               labelFor={labelFor}
             />
           ))}
         </div>
       </section>
     );
   })}
   ```
7. Upgrade the sticky footer bar:
   ```tsx
   <div className="sticky bottom-0 flex flex-wrap items-center justify-between gap-3 border-t border-line bg-panel/95 px-5 py-3 backdrop-blur-xs">
     <span
       className="min-w-0 flex-1 truncate font-mono text-[11px] text-fg-subtle"
       title={path}
     >
       settings.json · {path}
     </span>
     <div className="flex shrink-0 items-center gap-2.5">
       {dirty ? (
         <span className="text-xs text-trace-warning">已改动 {dirtyCount} 项</span>
       ) : null}
       <button
         type="button"
         disabled={saving || !dirty}
         onClick={() => resetDrafts()}
         className="rounded-md border border-line-strong px-3 py-1.5 text-xs font-medium text-fg-muted transition-colors hover:bg-raised hover:text-fg disabled:opacity-40"
       >
         撤销改动
       </button>
       <button
         type="button"
         disabled={saving || !dirty}
         onClick={() => void save(patch)}
         className="rounded-md bg-fg px-3.5 py-1.5 text-xs font-medium text-surface transition-opacity hover:opacity-90 disabled:opacity-40"
       >
         {saving ? "保存中…" : "保存"}
       </button>
     </div>
   </div>
   ```

- [ ] **Step 4: Run full desktop tests and typecheck/build**

Run: `cd desktop && npm test && npm run build`
Expected: All Vitest suites pass and `tsc && vite build` succeeds with 0 errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SettingsRuntimeTab.tsx desktop/src/components/SettingsRuntimeTab.test.tsx
git commit -m "feat(desktop): refine SettingsRuntimeTab visual hierarchy and layout"
```

---

### Task 4: 新增浏览器截图 fixture 并完成深浅双主题与窄屏验收

**Files:**
- Create: `desktop/scripts/browser/runtime-settings.html`
- Create: `desktop/scripts/browser/runtime-settings.tsx`
- Modify: `desktop/scripts/browser/shot.mjs:20-33`

**Interfaces:**
- Consumes: `SettingsRuntimeTab` from `../../src/components/SettingsRuntimeTab`
- Produces: `--page runtime-settings` target for `cd desktop && npm run shot`

- [ ] **Step 1: Create `desktop/scripts/browser/runtime-settings.html`**

```html
<!doctype html>
<html lang="zh-CN">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>runtime-settings fixture</title>
  </head>
  <body class="bg-surface text-fg">
    <div id="root"></div>
    <script type="module" src="./runtime-settings.tsx"></script>
  </body>
</html>
```

- [ ] **Step 2: Create `desktop/scripts/browser/runtime-settings.tsx`**

Include realistic mock data matching all 5 groups and 15 fields from `yi-agent-rs/crates/yi-agent-runtime/src/settings.rs`, with a mix of default values, customised values, and a host environment override so all visual states render at once:

```tsx
import "../../src/index.css";
import { createRoot } from "react-dom/client";
import { SettingsRuntimeTab } from "../../src/components/SettingsRuntimeTab";
import type { RuntimeSettingsCall } from "../../src/lib/runtimeSettings";

const MOCK_FIELDS = [
  {
    key: "agent.max_turns",
    group: "agent",
    label: "最大轮次",
    type: "number",
    value: 800,
    default: "5000",
    description: "一次对话里 agent 最多执行的轮数",
    options: [],
    min: 1,
    max: 4294967295,
  },
  {
    key: "agent.max_direct_children",
    group: "agent",
    label: "直接子 agent 上限",
    type: "number",
    value: null,
    default: "8",
    description: "一个 agent 可同时拥有的未终止直接子 agent 数",
    options: [],
    min: 1,
    max: 65535,
  },
  {
    key: "agent.max_resident_subagents",
    group: "agent",
    label: "常驻子 agent 容量",
    type: "number",
    value: null,
    default: "64",
    description: "本 daemon 可常驻的子 agent 数；根 agent 不占额度",
    options: [],
    min: 1,
    max: 65535,
  },
  {
    key: "agent.system_prompt",
    group: "agent",
    label: "系统提示词",
    type: "text",
    value: "回复保持简洁，优先给出可执行命令与验证结果。",
    default: "",
    description: "覆盖默认系统提示词；留空表示用默认",
    options: [],
    min: null,
    max: null,
  },
  {
    key: "agent.skills_catalog_budget",
    group: "agent",
    label: "技能目录预算（字节）",
    type: "number",
    value: null,
    default: "8192",
    description: "注入系统提示词的技能目录上限；超出时按策略截断或询问",
    options: [],
    min: 1,
    max: 4294967295,
  },
  {
    key: "compact.ratio",
    group: "compact",
    label: "压缩触发占比（%）",
    type: "number",
    value: 75,
    default: "80",
    description: "上下文占用达到这个百分比时触发自动压缩",
    options: [],
    min: 1,
    max: 100,
    host_source: "environment",
    host_value: 70,
  },
  {
    key: "compact.user_budget_tokens",
    group: "compact",
    label: "压缩保留用户 token",
    type: "number",
    value: null,
    default: "20000",
    description: "压缩时保留的真实用户输入 token 数",
    options: [],
    min: 1,
    max: 4294967295,
  },
  {
    key: "compact.tool_budget_tokens",
    group: "compact",
    label: "压缩保留工具 token",
    type: "number",
    value: null,
    default: "12000",
    description: "压缩时保留的完整工具交互 token 数",
    options: [],
    min: 1,
    max: 4294967295,
  },
  {
    key: "tui.notifications",
    group: "tui",
    label: "终端通知",
    type: "select",
    value: "true",
    default: "true",
    description: "回合完成或等待批准时发送终端通知；空表示用默认（开）",
    options: ["true", "false"],
    min: null,
    max: null,
  },
  {
    key: "tui.terminal_title",
    group: "tui",
    label: "终端标题",
    type: "select",
    value: null,
    default: "true",
    description: "在终端标签页标题里显示项目名与运行状态；空表示用默认（开）",
    options: ["true", "false"],
    min: null,
    max: null,
  },
  {
    key: "tui.notification_method",
    group: "tui",
    label: "通知协议",
    type: "select",
    value: "osc9",
    default: "auto",
    description: "auto 按终端自动选择；osc9 带正文，bel 只响铃",
    options: ["auto", "osc9", "bel"],
    min: null,
    max: null,
  },
  {
    key: "tui.notification_condition",
    group: "tui",
    label: "通知触发条件",
    type: "select",
    value: null,
    default: "unfocused",
    description: "unfocused 只在窗口失焦时发；always 总是发",
    options: ["unfocused", "always"],
    min: null,
    max: null,
  },
  {
    key: "startup.sandbox",
    group: "startup",
    label: "默认沙箱档位",
    type: "select",
    value: null,
    default: "workspace-write",
    description: "启动时的文件写入沙箱；空表示用默认档位",
    options: ["read-only", "workspace-write", "danger-full-access"],
    min: null,
    max: null,
  },
  {
    key: "power.prevent_idle_sleep",
    group: "power",
    label: "干活期间防止休眠",
    type: "select",
    value: null,
    default: "true",
    description:
      "有网且（插电 或 有活在跑）时阻止系统空闲休眠；条件消失后按「保活窗口」再等一段时间",
    options: ["true", "false"],
    min: null,
    max: null,
  },
  {
    key: "power.idle_grace_minutes",
    group: "power",
    label: "条件消失后再保活多久（分钟）",
    type: "number",
    value: null,
    default: "15",
    description:
      "有网且（插电 或 有活在跑）的条件消失后，继续阻止休眠这么久；范围 1–120",
    options: [],
    min: 1,
    max: 120,
  },
  {
    key: "power.remote_touch_minutes",
    group: "power",
    label: "远端交互有效窗口（分钟）",
    type: "number",
    value: null,
    default: "5",
    description:
      "手机等远端客户端最近一次请求在这么久之内，仍算作有活在跑；不得大于上面的保活窗口。范围 1–60",
    options: [],
    min: 1,
    max: 60,
  },
];

const mockCall: RuntimeSettingsCall = async (method) => {
  if (method === "settings/read") {
    return {
      live_apply_version: 1,
      path: "/Users/demo/.yi-agent/settings.json",
      fields: MOCK_FIELDS,
    };
  }
  return { ok: true, live_apply_version: 1, changed_keys: [] };
};

createRoot(document.getElementById("root")!).render(
  <div className="mx-auto min-h-screen max-w-2xl bg-panel text-fg">
    <SettingsRuntimeTab call={mockCall} />
  </div>,
);
```

- [ ] **Step 3: Register `runtime-settings` in `desktop/scripts/browser/shot.mjs`**

Add `"runtime-settings": "/scripts/browser/runtime-settings.html",` inside `const PAGES = { ... }` in `desktop/scripts/browser/shot.mjs`.

- [ ] **Step 4: Capture dark, light, and mobile screenshots and visually inspect with `view_image`**

Run:
```bash
cd desktop
npm run shot -- --page runtime-settings --theme dark --viewport 760x900 --full-page
npm run shot -- --page runtime-settings --theme light --viewport 760x900 --full-page
npm run shot -- --page runtime-settings --theme dark --viewport 390x844 --full-page
```
Inspect all three PNGs using `view_image`. Verify:
1. Dark & light themes have clear card depth (`panel` / `surface/40` / `raised`) and readable badge contrast.
2. Right-column controls align cleanly; segmented controls do not wrap awkwardly.
3. `agent.system_prompt` spans full width cleanly.
4. Mobile 390px viewport stacks vertically with zero horizontal overflow.

- [ ] **Step 5: Run `npm run shot:check`, `npm test`, and `npm run build`**

Run: `cd desktop && npm run shot:check && npm test && npm run build`
Expected: All pass.

- [ ] **Step 6: Commit**

```bash
git add desktop/scripts/browser/runtime-settings.html desktop/scripts/browser/runtime-settings.tsx desktop/scripts/browser/shot.mjs
git commit -m "test(desktop): add runtime-settings browser fixture for visual verification"
```
