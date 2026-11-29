# 设置界面「模型」页 UI/UX 优化 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Refactor the desktop Settings → Models tab (`SettingsModelsTab`) into a clean, grouped list view with concise model rows and a dedicated add/edit subview while preserving every existing RPC, security, capability-probing, and mobile-accessibility invariant.

**Architecture:** Split the 930-line `SettingsModelsTab.tsx` into three focused components in `desktop/src/components/`: `SettingsModelList.tsx` (concise rows, status badges, effort summary, desktop/mobile action buttons), `SettingsModelForm.tsx` (dedicated add/edit subview with grouped fields, full-width URL input, masked key status hint, collapsible advanced section, and bottom test/save bar), and `SettingsModelsTab.tsx` (RPC state container switching between list view and form subview, plus top header, status alerts, `.env` fallback card, and grouped default-assignment selectors).

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (semantic tokens in `desktop/src/index.css`), Vitest + `@testing-library/react` (jsdom).

## Global Constraints

- Only modify frontend UI components and tests under `desktop/`; do not touch backend `model/*` JSON-RPC methods, schemas, or Rust code.
- Only use existing semantic color tokens from `desktop/src/index.css` (`bg-panel`, `bg-surface`, `bg-raised`, `border-line`, `border-line-strong`, `text-fg`, `text-fg-muted`, `text-fg-subtle`) and standard alert accents (`red-400`/`red-500`, `amber-400`/`amber-500`, `green-400`).
- Preserve all data and security invariants:
  - Write-then-reload (no optimistic UI updates): call `model/list` after successful upsert/delete/setDefault/setSubagent/importEnv; on failure keep draft/UI and show `role="alert"`.
  - Never pre-fill the API key input (neither raw key nor mask); only send `api_key` in `model/upsert` when `keyEdited === true`.
  - Subscribe to `onModelCapabilitiesChanged`, disable the probing row's button with `探测中…`, reload catalog on notification, and clear probing state.
  - Keep `draftEffortTiers` filtering by current draft `provider` + `api_style` and preserve unsupported stored tiers with `（该模型不支持）`.
  - Keep `model/test` key resolution: send `name` when editing without changing the key, otherwise send `api_key`.
- Mobile (`isMobile === true`) action buttons must retain ~44px touch targets (`px-3 py-2 text-sm`) and zero horizontal overflow; keep `data-model-card` on list items when `isMobile` is true so mobile layout wiring remains directly testable.
- Never commit directly to `main`; all implementation happens on a feature branch / worktree. Verify with `cd desktop && npm test && npm run build`.

---

### Task 1: Extract and Build `SettingsModelList` Component

**Files:**
- Create: `desktop/src/components/SettingsModelList.tsx`
- Create: `desktop/src/components/SettingsModelList.test.tsx`

**Interfaces:**
- Consumes: `ModelEntryView` and `looksMissingV1` from `../lib/models`; `supportedEffortsOf` from `../lib/modelPicker`.
- Produces:
  ```ts
  export type SettingsModelListProps = {
    models: ModelEntryView[];
    defaultModel: string | null;
    subagentModel: string | null;
    probing: ReadonlySet<string>;
    isMobile: boolean;
    onEdit: (entry: ModelEntryView) => void;
    onReprobe: (name: string) => void;
    onDelete: (name: string) => void;
  };
  export function SettingsModelList(props: SettingsModelListProps): JSX.Element;
  ```

- [ ] **Step 1: Write the failing test**

Create `desktop/src/components/SettingsModelList.test.tsx`:

```tsx
/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SettingsModelList } from "./SettingsModelList";
import type { ModelEntryView } from "../lib/models";

afterEach(cleanup);

function makeEntry(overrides: Partial<ModelEntryView> = {}): ModelEntryView {
  return {
    name: "Claude",
    provider: "anthropic",
    api_url: "https://api.anthropic.com",
    model: "claude-sonnet-4-5",
    has_key: true,
    api_key_masked: "••••1234",
    ...overrides,
  };
}

describe("SettingsModelList", () => {
  it("renders concise rows with badges and omits raw URL and key mask", () => {
    const models = [
      makeEntry({
        name: "Primary",
        model: "claude-sonnet-4-5",
        provider: "anthropic",
        api_url: "https://secret-gateway.example/anthropic",
        api_key_masked: "••••9876",
        reasoning_capabilities: {
          anthropic: { supported: ["low", "medium", "high", "max"], probed_at: 1 },
        },
      }),
      makeEntry({
        name: "Worker",
        model: "gpt-4.1-mini",
        provider: "openai",
        api_url: "https://gateway.example",
        has_key: false,
        api_key_masked: "",
      }),
    ];

    const { container } = render(
      <SettingsModelList
        models={models}
        defaultModel="Primary"
        subagentModel="Worker"
        probing={new Set()}
        isMobile={false}
        onEdit={vi.fn()}
        onReprobe={vi.fn()}
        onDelete={vi.fn()}
      />,
    );

    expect(container.querySelector("table")).toBeNull();
    expect(container.querySelectorAll("[data-model-row]")).toHaveLength(2);

    // Status badges
    expect(screen.getByText("默认")).toBeTruthy();
    expect(screen.getByText("子代理")).toBeTruthy();
    expect(screen.getByText("缺 /v1?")).toBeTruthy();
    expect(screen.getByText("未设密钥")).toBeTruthy();

    // Effort summary capped at 3 chips + +1
    expect(screen.getByText("low")).toBeTruthy();
    expect(screen.getByText("medium")).toBeTruthy();
    expect(screen.getByText("high")).toBeTruthy();
    expect(screen.getByText("+1")).toBeTruthy();
    expect(screen.getByText("未探测")).toBeTruthy();

    // URL and masked key are intentionally hidden from the main list
    expect(screen.queryByText(/secret-gateway\.example/)).toBeNull();
    expect(screen.queryByText("••••9876")).toBeNull();
  });

  it("wires edit, reprobe, delete callbacks and disables reprobe while probing", () => {
    const onEdit = vi.fn();
    const onReprobe = vi.fn();
    const onDelete = vi.fn();
    const entry = makeEntry({ name: "A" });

    const { rerender } = render(
      <SettingsModelList
        models={[entry]}
        defaultModel={null}
        subagentModel={null}
        probing={new Set()}
        isMobile={false}
        onEdit={onEdit}
        onReprobe={onReprobe}
        onDelete={onDelete}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    expect(onEdit).toHaveBeenCalledWith(entry);

    fireEvent.click(screen.getByRole("button", { name: "重新探测 A" }));
    expect(onReprobe).toHaveBeenCalledWith("A");

    fireEvent.click(screen.getByRole("button", { name: "删除 A" }));
    expect(onDelete).toHaveBeenCalledWith("A");

    rerender(
      <SettingsModelList
        models={[entry]}
        defaultModel={null}
        subagentModel={null}
        probing={new Set(["A"])}
        isMobile={false}
        onEdit={onEdit}
        onReprobe={onReprobe}
        onDelete={onDelete}
      />,
    );

    const probeBtn = screen.getByRole("button", { name: "重新探测 A" }) as HTMLButtonElement;
    expect(probeBtn.disabled).toBe(true);
    expect(probeBtn.textContent).toBe("探测中…");
  });

  it("uses mobile card markers and 44px-friendly buttons when isMobile is true", () => {
    const { container } = render(
      <SettingsModelList
        models={[makeEntry({ name: "A" })]}
        defaultModel={null}
        subagentModel={null}
        probing={new Set()}
        isMobile
        onEdit={vi.fn()}
        onReprobe={vi.fn()}
        onDelete={vi.fn()}
      />,
    );

    expect(container.querySelector("[data-model-card]")).toBeTruthy();
    const probeBtn = screen.getByRole("button", { name: "重新探测 A" });
    expect(probeBtn.textContent).toBe("重新探测");
    expect(probeBtn.className).toContain("py-2");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/SettingsModelList.test.tsx`
Expected: FAIL with module not found for `./SettingsModelList`.

- [ ] **Step 3: Write `desktop/src/components/SettingsModelList.tsx`**

```tsx
import { looksMissingV1, type ModelEntryView } from "../lib/models";
import { supportedEffortsOf } from "../lib/modelPicker";

export type SettingsModelListProps = {
  models: ModelEntryView[];
  defaultModel: string | null;
  subagentModel: string | null;
  probing: ReadonlySet<string>;
  isMobile: boolean;
  onEdit: (entry: ModelEntryView) => void;
  onReprobe: (name: string) => void;
  onDelete: (name: string) => void;
};

function EffortSummary({ entry }: { entry: ModelEntryView }) {
  const supported = supportedEffortsOf(entry);
  if (supported === null) {
    const caps = entry.reasoning_capabilities;
    const attempted = caps
      ? (["chat", "responses", "anthropic"] as const).some((ch) => caps[ch] != null)
      : false;
    return (
      <span className="text-xs text-fg-subtle">
        {attempted ? "未探测成功" : "未探测"}
      </span>
    );
  }
  if (supported.length === 0) {
    return <span className="text-xs text-fg-subtle">不支持显式档位</span>;
  }
  const visible = supported.slice(0, 3);
  const hidden = supported.length - visible.length;
  return (
    <span
      className="inline-flex flex-wrap items-center gap-1"
      title={`支持：${supported.join(" · ")}`}
    >
      {visible.map((tier) => (
        <span
          key={tier}
          className="whitespace-nowrap rounded border border-line bg-raised px-1.5 py-0.5 font-mono text-[0.6875rem] leading-tight text-fg-muted"
        >
          {tier}
        </span>
      ))}
      {hidden > 0 && (
        <span className="whitespace-nowrap px-0.5 font-mono text-[0.6875rem] leading-tight text-fg-subtle">
          +{hidden}
        </span>
      )}
    </span>
  );
}

/**
 * 精简模型列表：桌面与手机共用一套分组圆角容器与两行信息结构。
 *
 * 完整 API URL 与密钥掩码不铺在列表里，收进编辑子视图，保持列表整洁可扫读。
 */
export function SettingsModelList({
  models,
  defaultModel,
  subagentModel,
  probing,
  isMobile,
  onEdit,
  onReprobe,
  onDelete,
}: SettingsModelListProps) {
  return (
    <ul className="mt-2 divide-y divide-line rounded-md border border-line">
      {models.map((entry) => {
        const isDefault = defaultModel === entry.name;
        const isSubagent = subagentModel === entry.name;
        const missingV1 = looksMissingV1(entry.provider, entry.api_url);
        const isProbing = probing.has(entry.name);

        return (
          <li
            key={entry.name}
            data-model-row
            data-model-card={isMobile ? "" : undefined}
            className={`px-3.5 py-3 ${
              isMobile
                ? "flex flex-col gap-3"
                : "flex items-start justify-between gap-4"
            }`}
          >
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-1.5">
                <span
                  className="max-w-full truncate text-sm font-medium text-fg"
                  title={entry.name}
                >
                  {entry.name}
                </span>
                {isDefault && (
                  <span className="rounded border border-line-strong bg-raised px-1.5 py-0.5 text-[0.6875rem] leading-tight text-fg">
                    默认
                  </span>
                )}
                {isSubagent && (
                  <span className="rounded border border-line bg-raised/60 px-1.5 py-0.5 text-[0.6875rem] leading-tight text-fg-muted">
                    子代理
                  </span>
                )}
                {missingV1 && (
                  <span
                    className="rounded border border-amber-500/40 bg-amber-500/10 px-1.5 py-0.5 text-[0.6875rem] leading-tight text-amber-400"
                    title="OpenAI 兼容接口地址通常以 /v1 结尾，请确认"
                  >
                    缺 /v1?
                  </span>
                )}
                {!entry.has_key && (
                  <span className="rounded border border-amber-500/40 bg-amber-500/10 px-1.5 py-0.5 text-[0.6875rem] leading-tight text-amber-400">
                    未设密钥
                  </span>
                )}
              </div>

              <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-fg-subtle">
                <span
                  className="max-w-[16rem] truncate font-mono text-fg-muted"
                  title={entry.model}
                >
                  {entry.model}
                </span>
                <span aria-hidden="true">·</span>
                <span>{entry.provider}</span>
                <span aria-hidden="true">·</span>
                <EffortSummary entry={entry} />
              </div>
            </div>

            {isMobile ? (
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => onEdit(entry)}
                  className="rounded border border-line-strong px-3 py-2 text-sm text-fg-muted hover:text-fg"
                >
                  编辑
                </button>
                <button
                  type="button"
                  aria-label={`重新探测 ${entry.name}`}
                  onClick={() => onReprobe(entry.name)}
                  disabled={isProbing}
                  className="rounded border border-line-strong px-3 py-2 text-sm text-fg-muted hover:text-fg disabled:opacity-50"
                >
                  {isProbing ? "探测中…" : "重新探测"}
                </button>
                <button
                  type="button"
                  aria-label={`删除 ${entry.name}`}
                  onClick={() => onDelete(entry.name)}
                  className="rounded border border-line-strong px-3 py-2 text-sm text-fg-muted hover:text-red-400"
                >
                  删除
                </button>
              </div>
            ) : (
              <div className="flex shrink-0 items-center gap-1 whitespace-nowrap">
                <button
                  type="button"
                  onClick={() => onEdit(entry)}
                  className="rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised/60 hover:text-fg"
                >
                  编辑
                </button>
                <button
                  type="button"
                  aria-label={`重新探测 ${entry.name}`}
                  onClick={() => onReprobe(entry.name)}
                  disabled={isProbing}
                  className="rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised/60 hover:text-fg disabled:opacity-50"
                >
                  {isProbing ? "探测中…" : "重测"}
                </button>
                <button
                  type="button"
                  aria-label={`删除 ${entry.name}`}
                  onClick={() => onDelete(entry.name)}
                  className="rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised/60 hover:text-red-400"
                >
                  删除
                </button>
              </div>
            )}
          </li>
        );
      })}
    </ul>
  );
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/SettingsModelList.test.tsx`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SettingsModelList.tsx desktop/src/components/SettingsModelList.test.tsx
git commit -m "feat(desktop): add SettingsModelList component for concise model rows"
```

---

### Task 2: Extract and Build `SettingsModelForm` Subview Component

**Files:**
- Create: `desktop/src/components/SettingsModelForm.tsx`
- Create: `desktop/src/components/SettingsModelForm.test.tsx`

**Interfaces:**
- Consumes: `looksMissingV1`, `type ModelEntryView` from `../lib/models`.
- Produces:
  ```ts
  export type ModelDraft = {
    original: string | null;
    name: string;
    provider: "anthropic" | "openai";
    api_url: string;
    model: string;
    api_key: string;
    keyEdited: boolean;
    api_style: string;
    reasoning_effort: string;
  };

  export type SettingsModelFormProps = {
    draft: ModelDraft;
    existingEntry?: ModelEntryView;
    effortTiers: readonly string[];
    advancedOpen: boolean;
    busy: boolean;
    testing: boolean;
    disabled: boolean;
    actionError: string | null;
    testResult: { ok: boolean; reason: string | null } | null;
    isMobile: boolean;
    onPatch: (fields: Partial<ModelDraft>) => void;
    onToggleAdvanced: () => void;
    onTest: () => void;
    onSave: () => void;
    onCancel: () => void;
  };
  export function SettingsModelForm(props: SettingsModelFormProps): JSX.Element;
  ```

- [ ] **Step 1: Write the failing test**

Create `desktop/src/components/SettingsModelForm.test.tsx`:

```tsx
/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SettingsModelForm, type ModelDraft } from "./SettingsModelForm";
import type { ModelEntryView } from "../lib/models";

afterEach(cleanup);

function makeDraft(overrides: Partial<ModelDraft> = {}): ModelDraft {
  return {
    original: "Claude",
    name: "Claude",
    provider: "anthropic",
    api_url: "https://api.anthropic.com",
    model: "claude-sonnet-4-5",
    api_key: "",
    keyEdited: false,
    api_style: "",
    reasoning_effort: "",
    ...overrides,
  };
}

const EXISTING: ModelEntryView = {
  name: "Claude",
  provider: "anthropic",
  api_url: "https://api.anthropic.com",
  model: "claude-sonnet-4-5",
  has_key: true,
  api_key_masked: "••••1234",
};

describe("SettingsModelForm", () => {
  it("shows masked key status in edit mode without pre-filling the password input", () => {
    render(
      <SettingsModelForm
        draft={makeDraft()}
        existingEntry={EXISTING}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError={null}
        testResult={null}
        isMobile={false}
        onPatch={vi.fn()}
        onToggleAdvanced={vi.fn()}
        onTest={vi.fn()}
        onSave={vi.fn()}
        onCancel={vi.fn()}
      />,
    );

    expect(screen.getByText("编辑 Claude")).toBeTruthy();
    expect(screen.getByText("已保存 ••••1234")).toBeTruthy();
    const keyInput = screen.getByLabelText("API 密钥") as HTMLInputElement;
    expect(keyInput.value).toBe("");
    expect(keyInput.placeholder).toBe("留空则保留原密钥");
  });

  it("shows a /v1 hint when openai api_url looks like it is missing /v1", () => {
    render(
      <SettingsModelForm
        draft={makeDraft({
          original: null,
          name: "GW",
          provider: "openai",
          api_url: "https://gateway.example",
        })}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError={null}
        testResult={null}
        isMobile={false}
        onPatch={vi.fn()}
        onToggleAdvanced={vi.fn()}
        onTest={vi.fn()}
        onSave={vi.fn()}
        onCancel={vi.fn()}
      />,
    );

    expect(screen.getByText("新增模型")).toBeTruthy();
    expect(screen.getByText(/以 \/v1 结尾/)).toBeTruthy();
  });

  it("wires back/cancel, test, save, advanced toggle, and keyEdited patch", () => {
    const onPatch = vi.fn();
    const onToggleAdvanced = vi.fn();
    const onTest = vi.fn();
    const onSave = vi.fn();
    const onCancel = vi.fn();

    render(
      <SettingsModelForm
        draft={makeDraft()}
        existingEntry={EXISTING}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError="保存出错"
        testResult={{ ok: true, reason: null }}
        isMobile={false}
        onPatch={onPatch}
        onToggleAdvanced={onToggleAdvanced}
        onTest={onTest}
        onSave={onSave}
        onCancel={onCancel}
      />,
    );

    expect(screen.getByRole("alert").textContent).toBe("保存出错");
    expect(screen.getByText("连接成功")).toBeTruthy();

    fireEvent.change(screen.getByLabelText("API 密钥"), { target: { value: "sk-new" } });
    expect(onPatch).toHaveBeenCalledWith({ api_key: "sk-new", keyEdited: true });

    fireEvent.click(screen.getByRole("button", { name: /高级/ }));
    expect(onToggleAdvanced).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "测试" }));
    expect(onTest).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    expect(onSave).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: /返回/ }));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/SettingsModelForm.test.tsx`
Expected: FAIL with module not found for `./SettingsModelForm`.

- [ ] **Step 3: Write `desktop/src/components/SettingsModelForm.tsx`**

```tsx
import { looksMissingV1, type ModelEntryView } from "../lib/models";

/** 「未设置」哨兵值：空串不可能是合法档位 / 通道，故安全。 */
export const UNSET = "";

/** 编辑中的草稿。`original === null` 表示新增，否则是「编辑旧名 original」。 */
export type ModelDraft = {
  original: string | null;
  name: string;
  provider: "anthropic" | "openai";
  api_url: string;
  model: string;
  api_key: string;
  /** 用户是否真的动过 key 框——没动就绝不发送 `api_key`（= 保留宿主里的旧 key）。 */
  keyEdited: boolean;
  /** 「高级」区里的 `api_style`：`""` = 未选择（不发送，保留宿主既有声明）。 */
  api_style: string;
  /** 推理档位：`""` = 未设置（不发送，保留宿主既有声明），否则七档之一。 */
  reasoning_effort: string;
};

export type SettingsModelFormProps = {
  draft: ModelDraft;
  existingEntry?: ModelEntryView;
  effortTiers: readonly string[];
  advancedOpen: boolean;
  busy: boolean;
  testing: boolean;
  disabled: boolean;
  actionError: string | null;
  testResult: { ok: boolean; reason: string | null } | null;
  isMobile: boolean;
  onPatch: (fields: Partial<ModelDraft>) => void;
  onToggleAdvanced: () => void;
  onTest: () => void;
  onSave: () => void;
  onCancel: () => void;
};

const CONTROL_CLASS =
  "w-full rounded border border-line-strong bg-raised px-2.5 py-1.5 text-sm text-fg outline-none focus:border-fg-subtle disabled:opacity-50";

/**
 * 新增 / 编辑模型子视图。
 *
 * 与列表页互斥渲染，让表单有充足空间按「基础信息 / 连接配置 / 推理与高级」分组排布，
 * 长 URL 不再被 2 列网格裁短。
 */
export function SettingsModelForm({
  draft,
  existingEntry,
  effortTiers,
  advancedOpen,
  busy,
  testing,
  disabled,
  actionError,
  testResult,
  isMobile,
  onPatch,
  onToggleAdvanced,
  onTest,
  onSave,
  onCancel,
}: SettingsModelFormProps) {
  const showMissingV1Hint = looksMissingV1(draft.provider, draft.api_url);
  const buttonPad = isMobile ? "px-3.5 py-2 text-sm" : "px-3 py-1.5 text-sm";

  return (
    <section className="space-y-5 p-5">
      <div className="flex items-center gap-2 border-b border-line pb-3">
        <button
          type="button"
          onClick={onCancel}
          className="rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised/60 hover:text-fg"
        >
          ← 返回
        </button>
        <h2 className="min-w-0 truncate text-sm font-medium text-fg">
          {draft.original === null ? "新增模型" : `编辑 ${draft.original}`}
        </h2>
      </div>

      {actionError !== null && (
        <p
          role="alert"
          className="rounded-md border border-red-500/40 bg-red-500/10 px-3 py-2 text-xs text-red-400"
        >
          {actionError}
        </p>
      )}

      {/* 分组 1：基础信息 */}
      <div className="space-y-3">
        <h3 className="text-xs font-medium text-fg-muted">基础信息</h3>
        <div className={`grid gap-3 ${isMobile ? "grid-cols-1" : "grid-cols-2"}`}>
          <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
            名称
            <input
              value={draft.name}
              onChange={(e) => onPatch({ name: e.target.value })}
              className={CONTROL_CLASS}
            />
          </label>
          <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
            模型标识
            <input
              value={draft.model}
              onChange={(e) => onPatch({ model: e.target.value })}
              className={`${CONTROL_CLASS} font-mono`}
            />
          </label>
        </div>
      </div>

      {/* 分组 2：连接配置 */}
      <div className="space-y-3 border-t border-line pt-4">
        <h3 className="text-xs font-medium text-fg-muted">连接配置</h3>
        <div className="space-y-3">
          <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
            API 格式
            <select
              value={draft.provider}
              onChange={(e) => onPatch({ provider: e.target.value as ModelDraft["provider"] })}
              className={`${CONTROL_CLASS} ${isMobile ? "" : "max-w-[14rem]"}`}
            >
              <option value="anthropic">anthropic</option>
              <option value="openai">openai</option>
            </select>
          </label>

          <div className="flex flex-col gap-1.5">
            <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
              API 地址
              <input
                value={draft.api_url}
                onChange={(e) => onPatch({ api_url: e.target.value })}
                className={`${CONTROL_CLASS} font-mono`}
              />
            </label>
            {showMissingV1Hint && (
              <p className="text-xs text-amber-400">
                OpenAI 兼容接口地址通常以 /v1 结尾，请确认
              </p>
            )}
          </div>

          <div className="flex flex-col gap-1.5">
            <div className="flex items-center justify-between gap-2 text-xs">
              <label htmlFor="model-form-api-key" className="text-fg-muted">
                API 密钥
              </label>
              {draft.original !== null && existingEntry && (
                <span className="font-mono text-fg-subtle">
                  {existingEntry.has_key
                    ? `已保存 ${existingEntry.api_key_masked}`
                    : "当前未设置"}
                </span>
              )}
            </div>
            <input
              id="model-form-api-key"
              type="password"
              value={draft.api_key}
              placeholder={draft.original === null ? "请输入 API 密钥" : "留空则保留原密钥"}
              onChange={(e) => onPatch({ api_key: e.target.value, keyEdited: true })}
              className={CONTROL_CLASS}
            />
          </div>
        </div>
      </div>

      {/* 分组 3：推理与高级 */}
      <div className="space-y-3 border-t border-line pt-4">
        <h3 className="text-xs font-medium text-fg-muted">推理与高级</h3>
        <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
          推理档位
          <select
            value={draft.reasoning_effort}
            onChange={(e) => onPatch({ reasoning_effort: e.target.value })}
            className={`${CONTROL_CLASS} ${isMobile ? "" : "max-w-[14rem]"}`}
          >
            <option value={UNSET}>未设置</option>
            {effortTiers.map((tier) => (
              <option key={tier} value={tier}>
                {tier}
              </option>
            ))}
            {draft.reasoning_effort !== UNSET &&
              !effortTiers.includes(draft.reasoning_effort) && (
                <option value={draft.reasoning_effort}>
                  {draft.reasoning_effort}（该模型不支持）
                </option>
              )}
          </select>
        </label>

        <div>
          <button
            type="button"
            aria-expanded={advancedOpen}
            onClick={onToggleAdvanced}
            className="text-xs text-fg-subtle hover:text-fg-muted"
          >
            {advancedOpen ? "▾" : "▸"} 高级
          </button>
          {advancedOpen && (
            <label className="mt-2 flex flex-col gap-1.5 text-xs text-fg-muted">
              API 通道
              <select
                value={draft.api_style}
                onChange={(e) => onPatch({ api_style: e.target.value })}
                className={`${CONTROL_CLASS} ${isMobile ? "" : "max-w-[14rem]"}`}
              >
                <option value={UNSET}>自动</option>
                <option value="responses">responses</option>
                <option value="chat">chat</option>
              </select>
            </label>
          )}
        </div>
      </div>

      {testResult !== null && (
        <p
          role="status"
          className={`rounded-md border px-3 py-2 text-xs ${
            testResult.ok
              ? "border-emerald-500/40 bg-emerald-500/10 text-green-400"
              : "border-red-500/40 bg-red-500/10 text-red-400"
          }`}
        >
          {testResult.ok ? "连接成功" : (testResult.reason ?? "连接失败")}
        </p>
      )}

      <div className="flex items-center justify-between gap-2 border-t border-line pt-4">
        <button
          type="button"
          onClick={onTest}
          disabled={testing || disabled}
          className={`rounded-md border border-line-strong text-fg-muted hover:text-fg disabled:opacity-50 ${buttonPad}`}
        >
          {testing ? "测试中…" : "测试"}
        </button>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={onCancel}
            className={`rounded-md text-fg-subtle hover:text-fg ${buttonPad}`}
          >
            取消
          </button>
          <button
            type="button"
            onClick={onSave}
            disabled={busy || disabled}
            className={`rounded-md bg-fg font-medium text-surface hover:opacity-90 disabled:opacity-50 ${buttonPad}`}
          >
            保存
          </button>
        </div>
      </div>
    </section>
  );
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/SettingsModelForm.test.tsx`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SettingsModelForm.tsx desktop/src/components/SettingsModelForm.test.tsx
git commit -m "feat(desktop): add SettingsModelForm subview component"
```

---

### Task 3: Refactor `SettingsModelsTab` and Update Integration Tests

**Files:**
- Modify: `desktop/src/components/SettingsModelsTab.tsx`
- Modify: `desktop/src/components/SettingsModelsTab.test.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx:348-382`

**Interfaces:**
- Consumes: `SettingsModelList` from `./SettingsModelList`; `SettingsModelForm`, `UNSET`, `type ModelDraft` from `./SettingsModelForm`.
- Produces: Existing public export `SettingsModelsTab` and `type ModelsCall` with identical prop signature (`{ call?: ModelsCall; isMobile?: boolean }`).

- [ ] **Step 1: Update `SettingsModelsTab.test.tsx` and `SettingsDialog.test.tsx` for the new layout & subview**

Update `desktop/src/components/SettingsDialog.test.tsx` lines 348-382 so it waits for the model entry (not `••••1234`, which is no longer rendered in the main list) and verifies `[data-model-card]` + no `<table>`:

```tsx
    // 手机端没有 tablist，改从分类列表进入「模型」。
    fireEvent.click(
      document.querySelector('[data-settings-category="models"]') as HTMLElement,
    );
    await screen.findByText("m");
    expect(container.querySelector("[data-model-card]")).toBeTruthy();
    expect(container.querySelector("table")).toBeNull();
```

In `desktop/src/components/SettingsModelsTab.test.tsx`, update the tests that previously relied on the 4-column `<table>` or on `••••1234` being visible in the list:
- Replace `await screen.findByText("••••1234")` wait lines with `await screen.findByText("m")` (or `await waitFor(() => expect(container.querySelector("[data-model-row]")).toBeTruthy())`).
- Update `"lists entries with a masked key and never echoes the raw key"` to verify the concise list hides the masked key and entering `"编辑"` reveals `已保存 ••••1234` while keeping the password input empty.
- Update `'labels the provider field as "API 格式" in the form and shows the value in the row'` to assert `anthropic` appears in the row (without `columnheader` / `table`), `"提供方"` and `"API 格式"` do not appear in the list, and clicking `"编辑"` opens the form with `getByLabelText("API 格式")`.
- Update `"hints when an openai url does not end with /v1"` to wait for `container.querySelector("[data-model-row]")` instead of `selector: "td span"`, and assert the single `"缺 /v1?"` badge with its title.
- Update the `"SettingsModelsTab phone layout"` block:
  - Keep `"renders cards instead of a table on the phone"` (wait for `"m"`, assert `table` is null and `[data-model-card]` exists).
  - Replace `"keeps the desktop row compact — four columns..."` and `"keeps the table on the desktop"` with tests asserting:
    1. Desktop renders concise `[data-model-row]` items (no `<table>`), displays `"默认"` / `"子代理"` badges, hides URL and masked key from the list, and keeps action buttons on one line (`whitespace-nowrap`).
    2. Clicking `"编辑"` switches to the form subview (hiding the list) and clicking `"← 返回"` returns to the list view.
    3. Catalog-effective state does not render the old redundant `"当前生效："` footer text, while `.env` fallback renders the `.env` card with `"导入当前配置"`.
  - Update `"keeps the card actionable — same labels, same callback names"` to assert `[data-model-card]` contains `"m"`, `"anthropic"`, `"编辑"`, `"重新探测"`, and `"删除 A"`.

- [ ] **Step 2: Run tests to verify they fail against the old `SettingsModelsTab.tsx`**

Run: `cd desktop && npx vitest run src/components/SettingsModelsTab.test.tsx src/components/SettingsDialog.test.tsx`
Expected: FAIL because `SettingsModelsTab.tsx` still renders the old 4-column table and inline bottom form.

- [ ] **Step 3: Refactor `desktop/src/components/SettingsModelsTab.tsx`**

Replace `desktop/src/components/SettingsModelsTab.tsx` with the streamlined container:

```tsx
import { useEffect, useState } from "react";
import {
  deleteModel,
  importEnvModel,
  isModelNotFound,
  listModels,
  setDefaultModel,
  setSubagentModel,
  probeModel,
  testModel,
  upsertModel,
  type EffectiveModel,
  type ModelEntryView,
  type ModelList,
  type ModelRpc,
  type ModelUpsertInput,
} from "../lib/models";
import { REASONING_EFFORTS, supportedEffortsOf } from "../lib/modelPicker";
import { onModelCapabilitiesChanged } from "../lib/modelCapabilitiesBus";
import { SettingsModelList } from "./SettingsModelList";
import { SettingsModelForm, UNSET, type ModelDraft } from "./SettingsModelForm";

/**
 * 宿主注入的模型 RPC 接缝。
 *
 * 非泛型签名（与 SettingsDialog 的 `modelCall` 同形）：宿主传进来的与测试里手写的
 * 普通函数都能直接赋值；运行时形状与 `ModelRpc` 一致，组件内一处断言补回泛型。
 */
export type ModelsCall = (method: string, params: unknown) => Promise<unknown>;

const EMPTY: ModelList = {
  models: [],
  default_model: null,
  subagent_model: null,
  effective: null,
};

/** 「跟随全局默认」哨兵值：模型名不可能是空串（宿主拒绝空名），故 `""` 安全。 */
const FOLLOW_GLOBAL = "";

const SELECT_CLASS =
  "w-full rounded border border-line-strong bg-raised px-2.5 py-1.5 text-xs text-fg outline-none focus:border-fg-subtle disabled:opacity-50";

/** 把写失败翻成一句给人看的话；「模型不存在」单列，因为它对应的是「被删了」。 */
function saveErrorText(error: unknown): string {
  if (isModelNotFound(error)) return "模型不存在，可能已被删除";
  const message = (error as { message?: unknown } | null)?.message;
  if (typeof message === "string" && message.length > 0) return message;
  return error instanceof Error ? error.message : String(error);
}

/** 生效来源的密钥指示：只说「有没有」和掩码，原文从不经过桌面端。 */
function effectiveKeyLabel(effective: EffectiveModel): string {
  return effective.has_key ? `密钥 ${effective.api_key_masked}` : "未设置密钥";
}

/**
 * 桌面「模型」设置页。
 *
 * 机器级模型清单（`~/.yi-agent/models.json`）的增删改，外加两个全局引用
 * （默认模型 / 子代理模型）。所有 RPC 都走注入的 `call` 接缝，组件不碰全局。
 *
 * 两条硬规则：
 * - **写成功后重读**（无乐观更新）：以宿主回包的清单为准，本地草稿一律丢弃；
 *   失败则内联报错并**保留用户输入**，让他改一改再存。
 * - **key 默认不动**：key 框不回填（掩码也不回填），只有用户真的改过才发送
 *   `api_key`；留空即「保留旧 key」。
 */
export function SettingsModelsTab({
  call,
  isMobile = false,
}: {
  call?: ModelsCall;
  isMobile?: boolean;
}) {
  const rpc = call as ModelRpc | undefined;

  const [catalog, setCatalog] = useState<ModelList>(EMPTY);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [draft, setDraft] = useState<ModelDraft | null>(null);
  const [busy, setBusy] = useState(false);
  const [testResult, setTestResult] = useState<
    { ok: boolean; reason: string | null } | null
  >(null);
  const [testing, setTesting] = useState(false);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [probing, setProbing] = useState<ReadonlySet<string>>(() => new Set());

  useEffect(() => {
    if (!rpc) {
      setCatalog(EMPTY);
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    void (async () => {
      try {
        const next = await listModels(rpc);
        if (!cancelled) {
          setCatalog(next);
          setLoadError(null);
        }
      } catch {
        if (!cancelled) setLoadError("无法读取模型清单");
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [rpc]);

  const reload = async () => {
    if (!rpc) return;
    try {
      setCatalog(await listModels(rpc));
      setLoadError(null);
    } catch {
      setLoadError("无法读取模型清单");
    }
  };

  useEffect(() => {
    if (!rpc) return;
    let cancelled = false;
    const off = onModelCapabilitiesChanged((change) => {
      setProbing((current) => {
        if (!current.has(change.name)) return current;
        const next = new Set(current);
        next.delete(change.name);
        return next;
      });
      void (async () => {
        try {
          const next = await listModels(rpc);
          if (!cancelled) {
            setCatalog(next);
            setLoadError(null);
          }
        } catch {
          // 读失败保留现状：下一次手动操作还会重读。
        }
      })();
    });
    return () => {
      cancelled = true;
      off();
    };
  }, [rpc]);

  const patch = (fields: Partial<ModelDraft>) =>
    setDraft((current) => (current ? { ...current, ...fields } : current));

  const startAdd = () => {
    setActionError(null);
    setDraft({
      original: null,
      name: "",
      provider: "anthropic",
      api_url: "",
      model: "",
      api_key: "",
      keyEdited: false,
      api_style: UNSET,
      reasoning_effort: UNSET,
    });
    setAdvancedOpen(false);
    setTestResult(null);
  };

  const startEdit = (entry: ModelEntryView) => {
    setActionError(null);
    setDraft({
      original: entry.name,
      name: entry.name,
      provider: entry.provider,
      api_url: entry.api_url,
      model: entry.model,
      api_key: "",
      keyEdited: false,
      api_style: entry.api_style ?? UNSET,
      reasoning_effort: entry.reasoning_effort ?? UNSET,
    });
    setAdvancedOpen(false);
    setTestResult(null);
  };

  const cancelDraft = () => {
    setDraft(null);
    setActionError(null);
    setTestResult(null);
  };

  const saveDraft = async () => {
    if (!rpc || !draft) return;
    setBusy(true);
    setActionError(null);
    try {
      const input: ModelUpsertInput = {
        name: draft.name,
        provider: draft.provider,
        api_url: draft.api_url,
        model: draft.model,
      };
      if (draft.keyEdited) input.api_key = draft.api_key;
      if (draft.api_style !== UNSET) input.api_style = draft.api_style;
      if (draft.reasoning_effort !== UNSET) input.reasoning_effort = draft.reasoning_effort;
      await upsertModel(rpc, input);
      setDraft(null);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error));
    } finally {
      setBusy(false);
    }
  };

  const runTest = async () => {
    if (!rpc || !draft) return;
    setTesting(true);
    setTestResult(null);
    setActionError(null);
    try {
      const result = await testModel(rpc, {
        provider: draft.provider,
        model: draft.model,
        api_url: draft.api_url,
        ...(draft.keyEdited
          ? { api_key: draft.api_key }
          : draft.original !== null
            ? { name: draft.original }
            : { api_key: draft.api_key }),
      });
      setTestResult(result);
    } catch (error) {
      setTestResult({ ok: false, reason: saveErrorText(error) });
    } finally {
      setTesting(false);
    }
  };

  const reprobe = async (name: string) => {
    if (!rpc) return;
    setActionError(null);
    setProbing((current) => new Set(current).add(name));
    try {
      await probeModel(rpc, name);
    } catch (error) {
      setProbing((current) => {
        const next = new Set(current);
        next.delete(name);
        return next;
      });
      setActionError(saveErrorText(error));
    }
  };

  const remove = async (name: string) => {
    if (!rpc) return;
    setBusy(true);
    setActionError(null);
    try {
      await deleteModel(rpc, name);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error));
    } finally {
      setBusy(false);
    }
  };

  const changeDefault = async (value: string) => {
    if (!rpc) return;
    setBusy(true);
    setActionError(null);
    try {
      await setDefaultModel(rpc, value === FOLLOW_GLOBAL ? null : value);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error));
    } finally {
      setBusy(false);
    }
  };

  const changeSubagent = async (value: string) => {
    if (!rpc) return;
    setBusy(true);
    setActionError(null);
    try {
      await setSubagentModel(rpc, value === FOLLOW_GLOBAL ? null : value);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error));
    } finally {
      setBusy(false);
    }
  };

  const importCurrent = async () => {
    if (!rpc) return;
    setBusy(true);
    setActionError(null);
    try {
      await importEnvModel(rpc);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error));
    } finally {
      setBusy(false);
    }
  };

  const existingEntry =
    draft && draft.original !== null
      ? catalog.models.find((m) => m.name === draft.original)
      : undefined;

  const draftEffortTiers: readonly string[] = (() => {
    if (!draft || !existingEntry) return REASONING_EFFORTS;
    const supported = supportedEffortsOf({
      ...existingEntry,
      provider: draft.provider,
      api_style: draft.api_style === UNSET ? null : draft.api_style,
    });
    return supported ?? REASONING_EFFORTS;
  })();

  if (draft !== null) {
    return (
      <SettingsModelForm
        draft={draft}
        existingEntry={existingEntry}
        effortTiers={draftEffortTiers}
        advancedOpen={advancedOpen}
        busy={busy}
        testing={testing}
        disabled={!rpc}
        actionError={actionError}
        testResult={testResult}
        isMobile={isMobile}
        onPatch={patch}
        onToggleAdvanced={() => setAdvancedOpen((v) => !v)}
        onTest={() => void runTest()}
        onSave={() => void saveDraft()}
        onCancel={cancelDraft}
      />
    );
  }

  return (
    <section className="space-y-6 p-5">
      {/* 顶栏 */}
      <div className="flex items-start justify-between gap-4">
        <div className="min-w-0">
          <h2 className="text-sm font-medium text-fg">模型</h2>
          <p className="mt-1 text-xs text-fg-subtle">
            管理本机全局模型清单及默认分配。
          </p>
        </div>
        <button
          type="button"
          onClick={startAdd}
          disabled={!rpc}
          className={`shrink-0 rounded-md bg-fg font-medium text-surface hover:opacity-90 disabled:opacity-50 ${
            isMobile ? "px-3.5 py-2 text-sm" : "px-3 py-1.5 text-xs"
          }`}
        >
          添加模型
        </button>
      </div>

      {/* 全局提示区 */}
      {actionError !== null && (
        <p
          role="alert"
          className="rounded-md border border-red-500/40 bg-red-500/10 px-3 py-2 text-xs text-red-400"
        >
          {actionError}
        </p>
      )}

      {!rpc ? (
        <p className="text-xs text-fg-subtle">未连接到桌面服务</p>
      ) : loading ? (
        <p className="text-xs text-fg-subtle">正在读取模型…</p>
      ) : loadError !== null ? (
        <p
          role="alert"
          className="rounded-md border border-red-500/40 bg-red-500/10 px-3 py-2 text-xs text-red-400"
        >
          {loadError}
        </p>
      ) : (
        <>
          {catalog.models.length > 0 && catalog.default_model === null && (
            <div
              role="status"
              className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-400"
            >
              <span>还没有设置默认模型：新建会话会提示「未配置模型」。</span>
              <button
                type="button"
                onClick={() => void changeDefault(catalog.models[0].name)}
                className="shrink-0 underline"
              >
                把「{catalog.models[0].name}」设为默认
              </button>
            </div>
          )}

          {catalog.effective?.source === "env" && (
            <div className="flex flex-wrap items-center justify-between gap-3 rounded-md border border-line bg-raised/40 px-3.5 py-3">
              <div className="min-w-0 flex-1 text-xs">
                <p className="text-fg">
                  当前实际在用{" "}
                  <span className="font-mono">{catalog.effective.model}</span>
                  （来自 .env，尚未纳入清单）
                </p>
                <p className="mt-1 truncate text-fg-subtle">
                  {catalog.effective.provider}
                  {" · "}
                  <span className="font-mono">{catalog.effective.api_url}</span>
                  {" · "}
                  {effectiveKeyLabel(catalog.effective)}
                </p>
              </div>
              <button
                type="button"
                onClick={() => void importCurrent()}
                disabled={!rpc || busy}
                className={`shrink-0 rounded-md border border-line-strong text-fg-muted hover:text-fg disabled:opacity-50 ${
                  isMobile ? "px-3 py-2 text-sm" : "px-2.5 py-1 text-xs"
                }`}
              >
                导入当前配置
              </button>
            </div>
          )}

          {/* 区块 1：默认分配 */}
          <div>
            <h3 className="text-xs font-medium text-fg-muted">默认分配</h3>
            <div className="@container mt-2 divide-y divide-line rounded-md border border-line">
              <div className="flex flex-col gap-2 px-3.5 py-2.5 @md:flex-row @md:items-center @md:justify-between @md:gap-6">
                <div className="min-w-0">
                  <label htmlFor="models-default-select" className="block text-sm text-fg">
                    全局默认模型
                  </label>
                  <p className="mt-0.5 text-xs text-fg-subtle">用于普通对话</p>
                </div>
                <div className="shrink-0 @md:w-52">
                  <select
                    id="models-default-select"
                    value={catalog.default_model ?? FOLLOW_GLOBAL}
                    onChange={(e) => void changeDefault(e.target.value)}
                    disabled={!rpc}
                    className={SELECT_CLASS}
                  >
                    <option value={FOLLOW_GLOBAL}>跟随全局默认</option>
                    {catalog.models.map((entry) => (
                      <option key={entry.name} value={entry.name}>
                        {entry.name}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              <div className="flex flex-col gap-2 px-3.5 py-2.5 @md:flex-row @md:items-center @md:justify-between @md:gap-6">
                <div className="min-w-0">
                  <label htmlFor="models-subagent-select" className="block text-sm text-fg">
                    子 agent 模型
                  </label>
                  <p className="mt-0.5 text-xs text-fg-subtle">
                    用于后台子任务，默认跟随全局
                  </p>
                </div>
                <div className="shrink-0 @md:w-52">
                  <select
                    id="models-subagent-select"
                    value={catalog.subagent_model ?? FOLLOW_GLOBAL}
                    onChange={(e) => void changeSubagent(e.target.value)}
                    disabled={!rpc}
                    className={SELECT_CLASS}
                  >
                    <option value={FOLLOW_GLOBAL}>跟随全局默认</option>
                    {catalog.models.map((entry) => (
                      <option key={entry.name} value={entry.name}>
                        {entry.name}
                      </option>
                    ))}
                  </select>
                </div>
              </div>
            </div>
          </div>

          {/* 区块 2：模型清单 */}
          <div>
            <h3 className="text-xs font-medium text-fg-muted">
              模型清单{catalog.models.length > 0 ? `（${catalog.models.length}）` : ""}
            </h3>
            {catalog.models.length === 0 ? (
              <p className="mt-2 rounded-md border border-line px-3.5 py-6 text-center text-sm text-fg-muted">
                {catalog.effective?.source === "env"
                  ? "清单里还没有条目"
                  : "还没有配置任何模型"}
              </p>
            ) : (
              <SettingsModelList
                models={catalog.models}
                defaultModel={catalog.default_model}
                subagentModel={catalog.subagent_model}
                probing={probing}
                isMobile={isMobile}
                onEdit={startEdit}
                onReprobe={(name) => void reprobe(name)}
                onDelete={(name) => void remove(name)}
              />
            )}
          </div>
        </>
      )}
    </section>
  );
}
```

- [ ] **Step 4: Run all desktop tests and build**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: All Vitest suites pass (including `SettingsModelsTab.test.tsx`, `SettingsModelsTab.capabilities.test.tsx`, `SettingsModelList.test.tsx`, `SettingsModelForm.test.tsx`, `SettingsDialog.test.tsx`) and `tsc && vite build` exits 0.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SettingsModelsTab.tsx desktop/src/components/SettingsModelsTab.test.tsx desktop/src/components/SettingsDialog.test.tsx
git commit -m "feat(desktop): redesign SettingsModelsTab with concise list and form subview"
```
