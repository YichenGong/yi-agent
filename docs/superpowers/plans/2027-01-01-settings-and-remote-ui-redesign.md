# Settings & Remote Access UI Redesign Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Redesign the desktop Settings dialog shell, the Remote Access experience (SSH servers, relay pairing, paired devices, and standalone pairing screen), and unify all remaining settings tabs onto a cohesive, semantic-token-driven visual design system.

**Architecture:** Introduce a focused primitives & icons layer (`desktop/src/components/settings/SettingsPrimitives.tsx` and `SettingsIcons.tsx`) built strictly on existing Tailwind CSS v4 semantic tokens, upgrade `SettingsDialog.tsx` into a modern spacious two-column shell with unified padding for the `remote` panel, rebuild `RemoteSettings.tsx`, `SettingsRemoteTab.tsx`, and `PairingScreen.tsx` with clear card hierarchy and button emphasis, and align the remaining settings tabs onto the same primitives and semantic status colors.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4 (`desktop/src/index.css` semantic tokens), Vitest + Testing Library (`cd desktop && npx vitest run ...`), Vite (`cd desktop && npm run build`).

## Global Constraints

- **Design tokens only:** Use semantic CSS tokens (`surface`, `panel`, `panel-top`, `raised`, `line`, `line-strong`, `fg`, `fg-muted`, `fg-subtle`, `fg-faint`, `accent-solid`, `trace-success`, `trace-warning`, `trace-danger`, `trace-info`) defined in `desktop/src/index.css`. Do NOT use literal Tailwind color scales (`text-red-*`, `bg-red-*`, `bg-emerald-*`, `text-emerald-*`, `text-amber-*`, `bg-amber-*`, `border-amber-*`) anywhere in modified settings/remote components (exception: `bg-white` quiet-zone frame around the QR code image).
- **Dual-theme contrast:** `desktop/src/themeContrast.test.ts` must continue to pass; both dark and light themes must maintain clear hierarchy and readability.
- **Zero new dependencies:** Do not add icon or UI packages to `desktop/package.json`; all icons are lightweight inline SVGs with `aria-hidden="true"`.
- **i18n discipline:** Do not hardcode user-facing English or Chinese strings; reuse existing i18n keys, and if any new key is introduced, add it to both `desktop/src/lib/i18n/messages/zh/` and `desktop/src/lib/i18n/messages/en/`.
- **Mobile hooks invariant:** Preserve `.settings-shell`, `.settings-nav`, `.settings-body`, `.settings-header`, `.settings-panel`, `.settings-categories`, `[data-settings-backdrop]`, and `[data-settings-category]` required by `[data-mobile="true"]` rules in `desktop/src/index.css`.
- **Accessibility & test contracts invariant:** Keep the exact order and IDs of all 11 settings tabs (`general`, `features`, `runtime`, `models`, `skills`, `mcp`, `websearch`, `remote`, `kanban`, `tags`, `flags`), `role="tablist"`, `aria-orientation`, `aria-controls`, `aria-labelledby`, `aria-selected`, `aria-pressed`, `aria-expanded`, `role="alert"`, `role="status"`, `data-settings-section="about"`, `data-settings-section="language"`, and all existing accessible button/tab names.

---

## File Structure

- Create: `desktop/src/components/settings/SettingsPrimitives.tsx` — shared button/input/select class tokens and `SettingsPageContainer`, `SettingsSection`, `SettingsRow`, `SettingsSegmentedControl`, `SettingsBanner`, `SettingsEmptyState`, `SettingsSwitch`.
- Create: `desktop/src/components/settings/SettingsIcons.tsx` — inline 15px/16px SVG icons for all 11 settings tabs plus `ServerIcon`, `DeviceIcon`, `QrPlaceholderIcon`, `CloseIcon`, `PlusIcon`, `LinkIcon`.
- Create: `desktop/src/components/settings/SettingsPrimitives.test.tsx` — unit tests for primitives and icons (`aria-hidden`, `aria-pressed`, `role="alert"`, `role="status"`, `role="switch"`).
- Modify: `desktop/src/components/SettingsDialog.tsx` — spacious dialog shell, header with active section title & SVG close button, icon-equipped sidebar with visible active state, unified `SettingsPageContainer` around `remote` tab content.
- Modify: `desktop/src/RemoteSettings.tsx` — SSH server card list, semantic `StatusPill`, tiered action bar, empty state, and card form.
- Modify: `desktop/src/components/SettingsRemoteTab.tsx` — 3 distinct `SettingsSection` cards (pairing with 2-column layout + white quiet-zone QR card, relay URL config, paired devices list).
- Modify: `desktop/src/components/PairingScreen.tsx` — refined centered pairing card, prominent 6-digit code input, primary/secondary button hierarchy, semantic alerts.
- Modify: `desktop/src/components/SettingsGeneralTab.tsx`, `SettingsFeaturesTab.tsx`, `SettingsKanbanTab.tsx`, `SettingsTagsTab.tsx`, `SettingsFlagsTab.tsx` — adopt shared primitives and semantic banners.
- Modify: `desktop/src/components/SettingsMcpTab.tsx`, `SettingsModelsTab.tsx`, `SettingsSkillsTab.tsx`, `SettingsWebSearchTab.tsx`, `SettingsRuntimeTab.tsx` — unify `p-6` page spacing and replace remaining literal color scales (`bg-emerald-500`, `amber-400/500`, `text-red-400`).

---

### Task 1: Create Shared Settings Primitives and Icons

**Files:**
- Create: `desktop/src/components/settings/SettingsPrimitives.tsx`
- Create: `desktop/src/components/settings/SettingsIcons.tsx`
- Test: `desktop/src/components/settings/SettingsPrimitives.test.tsx`

**Interfaces:**
- Consumes: React 19, semantic tokens in `desktop/src/index.css`.
- Produces:
  - From `desktop/src/components/settings/SettingsPrimitives.tsx`:
    - `SETTINGS_INPUT_CLASS: string`
    - `SETTINGS_SELECT_CLASS: string`
    - `SETTINGS_BTN_PRIMARY: string`
    - `SETTINGS_BTN_SECONDARY: string`
    - `SETTINGS_BTN_GHOST: string`
    - `SETTINGS_BTN_DANGER: string`
    - `SettingsPageContainer({ children, className?, dataPage? })`
    - `SettingsSection({ title, description?, action?, children, className?, bodyClassName?, dataSection?, ariaBusy? })`
    - `SettingsRow({ label, htmlFor?, description?, children, className? })`
    - `SettingsSegmentedControl<T extends string>({ value, options, onChange, ariaLabel?, isMobile? })`
    - `SettingsBanner({ tone, role?, children, className? })` where `tone: "danger" | "warning" | "info" | "success"`
    - `SettingsEmptyState({ icon?, title, description?, action?, className? })`
    - `SettingsSwitch({ checked, disabled?, label, onChange })`
  - From `desktop/src/components/settings/SettingsIcons.tsx`:
    - `SettingsTabIcon({ tabId, className? })` for tab IDs `"general" | "features" | "runtime" | "models" | "skills" | "mcp" | "websearch" | "remote" | "kanban" | "tags" | "flags"`
    - `CloseIcon({ className? })`, `PlusIcon({ className? })`, `ServerIcon({ className? })`, `DeviceIcon({ className? })`, `QrPlaceholderIcon({ className? })`, `LinkIcon({ className? })`

- [ ] **Step 1: Write the failing unit tests for primitives and icons**

Create `desktop/src/components/settings/SettingsPrimitives.test.tsx`:

```tsx
import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import {
  SettingsBanner,
  SettingsEmptyState,
  SettingsPageContainer,
  SettingsRow,
  SettingsSection,
  SettingsSegmentedControl,
  SettingsSwitch,
} from "./SettingsPrimitives";
import { CloseIcon, SettingsTabIcon } from "./SettingsIcons";

describe("SettingsPrimitives", () => {
  it("renders SettingsSection with data-settings-section and action slot", () => {
    const { container } = render(
      <SettingsPageContainer>
        <SettingsSection
          title="Appearance"
          description="Pick theme"
          dataSection="appearance"
          action={<button type="button">Reset</button>}
        >
          <SettingsRow label="Theme" description="Dark or light">
            <span>Control</span>
          </SettingsRow>
        </SettingsSection>
      </SettingsPageContainer>,
    );

    const section = container.querySelector('[data-settings-section="appearance"]');
    expect(section).toBeTruthy();
    expect(screen.getByText("Appearance")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reset" })).toBeTruthy();
    expect(screen.getByText("Theme")).toBeTruthy();
  });

  it("toggles aria-pressed and invokes onChange in SettingsSegmentedControl", () => {
    const onChange = vi.fn();
    render(
      <SettingsSegmentedControl
        value="dark"
        onChange={onChange}
        options={[
          { value: "dark", label: "Dark" },
          { value: "light", label: "Light" },
        ]}
      />,
    );

    const darkBtn = screen.getByRole("button", { name: "Dark" });
    const lightBtn = screen.getByRole("button", { name: "Light" });
    expect(darkBtn.getAttribute("aria-pressed")).toBe("true");
    expect(lightBtn.getAttribute("aria-pressed")).toBe("false");

    fireEvent.click(lightBtn);
    expect(onChange).toHaveBeenCalledWith("light");
  });

  it("renders SettingsBanner with semantic tone and explicit role", () => {
    render(
      <>
        <SettingsBanner tone="danger" role="alert">
          Connection failed
        </SettingsBanner>
        <SettingsBanner tone="success" role="status">
          Saved
        </SettingsBanner>
      </>,
    );

    expect(screen.getByRole("alert").textContent).toContain("Connection failed");
    expect(screen.getByRole("status").textContent).toContain("Saved");
  });

  it("renders SettingsSwitch with role=switch and toggles state", () => {
    const onChange = vi.fn();
    render(<SettingsSwitch label="Enable server" checked={false} onChange={onChange} />);
    const sw = screen.getByRole("switch", { name: "Enable server" });
    expect(sw.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(sw);
    expect(onChange).toHaveBeenCalledWith(true);
  });

  it("renders SettingsEmptyState and marks decorative icons aria-hidden", () => {
    const { container } = render(
      <>
        <SettingsEmptyState title="No devices" description="Generate a code to pair" />
        <SettingsTabIcon tabId="remote" />
        <CloseIcon />
      </>,
    );

    expect(screen.getByText("No devices")).toBeTruthy();
    const svgs = Array.from(container.querySelectorAll("svg"));
    expect(svgs.length).toBeGreaterThanOrEqual(2);
    for (const svg of svgs) {
      expect(svg.getAttribute("aria-hidden")).toBe("true");
    }
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/settings/SettingsPrimitives.test.tsx`
Expected: FAIL because `SettingsPrimitives.tsx` and `SettingsIcons.tsx` do not exist yet.

- [ ] **Step 3: Implement `SettingsPrimitives.tsx` and `SettingsIcons.tsx`**

Create `desktop/src/components/settings/SettingsPrimitives.tsx`:

```tsx
import type { ReactNode } from "react";

export const SETTINGS_INPUT_CLASS =
  "w-full rounded-lg border border-line bg-surface px-3 py-1.5 text-sm text-fg placeholder:text-fg-subtle transition-colors focus:border-line-strong focus:outline-none focus:ring-2 focus:ring-fg-muted/20 disabled:cursor-not-allowed disabled:opacity-50";

export const SETTINGS_SELECT_CLASS =
  "w-full rounded-lg border border-line bg-surface px-3 py-1.5 text-sm text-fg transition-colors focus:border-line-strong focus:outline-none focus:ring-2 focus:ring-fg-muted/20 disabled:cursor-not-allowed disabled:opacity-50";

export const SETTINGS_BTN_PRIMARY =
  "inline-flex items-center justify-center gap-1.5 rounded-lg bg-fg px-3.5 py-1.5 text-xs font-medium text-surface transition-opacity hover:opacity-90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 disabled:cursor-not-allowed disabled:opacity-45";

export const SETTINGS_BTN_SECONDARY =
  "inline-flex items-center justify-center gap-1.5 rounded-lg border border-line-strong bg-raised/70 px-3 py-1.5 text-xs font-medium text-fg transition-colors hover:bg-raised focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 disabled:cursor-not-allowed disabled:opacity-45";

export const SETTINGS_BTN_GHOST =
  "inline-flex items-center justify-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium text-fg-muted transition-colors hover:bg-raised/70 hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 disabled:cursor-not-allowed disabled:opacity-45";

export const SETTINGS_BTN_DANGER =
  "inline-flex items-center justify-center gap-1.5 rounded-lg border border-trace-danger/35 bg-trace-danger/5 px-3 py-1.5 text-xs font-medium text-trace-danger transition-colors hover:bg-trace-danger/15 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-trace-danger/40 disabled:cursor-not-allowed disabled:opacity-45";

export function SettingsPageContainer({
  children,
  className = "",
  dataPage,
}: {
  children: ReactNode;
  className?: string;
  dataPage?: string;
}) {
  return (
    <div
      data-settings-page={dataPage}
      className={`p-6 space-y-6 ${className}`.trim()}
    >
      {children}
    </div>
  );
}

export function SettingsSection({
  title,
  description,
  action,
  children,
  className = "",
  bodyClassName = "",
  dataSection,
  ariaBusy,
}: {
  title: ReactNode;
  description?: ReactNode;
  action?: ReactNode;
  children: ReactNode;
  className?: string;
  bodyClassName?: string;
  dataSection?: string;
  ariaBusy?: boolean;
}) {
  return (
    <section
      data-settings-section={dataSection}
      aria-busy={ariaBusy}
      className={`space-y-2.5 ${className}`.trim()}
    >
      <div className="flex flex-wrap items-center justify-between gap-2 px-0.5">
        <div className="min-w-0">
          <h3 className="text-xs font-semibold tracking-wide text-fg-muted">
            {title}
          </h3>
          {description && (
            <p className="mt-0.5 text-xs text-fg-subtle">{description}</p>
          )}
        </div>
        {action && <div className="shrink-0">{action}</div>}
      </div>
      <div
        className={`rounded-xl border border-line bg-surface/55 ${bodyClassName}`.trim()}
      >
        {children}
      </div>
    </section>
  );
}

export function SettingsRow({
  label,
  htmlFor,
  description,
  children,
  className = "",
}: {
  label: ReactNode;
  htmlFor?: string;
  description?: ReactNode;
  children: ReactNode;
  className?: string;
}) {
  return (
    <div
      className={`@container flex flex-col gap-2.5 px-4 py-3.5 @md:flex-row @md:items-center @md:justify-between @md:gap-6 ${className}`.trim()}
    >
      <div className="min-w-0 flex-1">
        {htmlFor ? (
          <label htmlFor={htmlFor} className="block text-sm font-medium text-fg">
            {label}
          </label>
        ) : (
          <div className="text-sm font-medium text-fg">{label}</div>
        )}
        {description && (
          <p className="mt-0.5 text-xs leading-relaxed text-fg-subtle">
            {description}
          </p>
        )}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

export function SettingsSegmentedControl<T extends string>({
  value,
  options,
  onChange,
  ariaLabel,
  isMobile = false,
}: {
  value: T;
  options: ReadonlyArray<{ value: T; label: string }>;
  onChange: (next: T) => void;
  ariaLabel?: string;
  isMobile?: boolean;
}) {
  return (
    <div
      role="group"
      aria-label={ariaLabel}
      className="inline-flex rounded-lg border border-line bg-panel p-0.5"
    >
      {options.map((opt) => {
        const active = opt.value === value;
        return (
          <button
            key={opt.value}
            type="button"
            aria-pressed={active}
            onClick={() => onChange(opt.value)}
            className={`rounded-md transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 ${
              isMobile ? "min-h-9 px-3 py-1.5 text-sm" : "px-3 py-1 text-xs"
            } ${
              active
                ? "bg-raised font-medium text-fg shadow-xs"
                : "text-fg-muted hover:text-fg"
            }`}
          >
            {opt.label}
          </button>
        );
      })}
    </div>
  );
}

const BANNER_TONE_CLASS = {
  danger: "border-trace-danger/35 bg-trace-danger/10 text-trace-danger",
  warning: "border-trace-warning/35 bg-trace-warning/10 text-trace-warning",
  info: "border-line bg-raised/60 text-fg-muted",
  success: "border-trace-success/35 bg-trace-success/10 text-trace-success",
} as const;

export function SettingsBanner({
  tone,
  role,
  children,
  className = "",
}: {
  tone: keyof typeof BANNER_TONE_CLASS;
  role?: "alert" | "status";
  children: ReactNode;
  className?: string;
}) {
  return (
    <div
      role={role}
      className={`rounded-lg border px-3 py-2 text-xs leading-relaxed ${BANNER_TONE_CLASS[tone]} ${className}`.trim()}
    >
      {children}
    </div>
  );
}

export function SettingsEmptyState({
  icon,
  title,
  description,
  action,
  className = "",
}: {
  icon?: ReactNode;
  title: ReactNode;
  description?: ReactNode;
  action?: ReactNode;
  className?: string;
}) {
  return (
    <div
      className={`flex flex-col items-center justify-center px-6 py-8 text-center ${className}`.trim()}
    >
      {icon && (
        <div className="mb-2.5 flex h-9 w-9 items-center justify-center rounded-lg border border-line bg-panel text-fg-subtle">
          {icon}
        </div>
      )}
      <p className="text-sm font-medium text-fg-muted">{title}</p>
      {description && (
        <p className="mt-1 max-w-sm text-xs text-fg-subtle">{description}</p>
      )}
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}

export function SettingsSwitch({
  checked,
  disabled = false,
  label,
  onChange,
}: {
  checked: boolean;
  disabled?: boolean;
  label: string;
  onChange: (next: boolean) => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 disabled:cursor-not-allowed disabled:opacity-50 ${
        checked
          ? "border-trace-success/40 bg-trace-success"
          : "border-line-strong bg-raised"
      }`}
    >
      <span
        aria-hidden="true"
        className={`inline-block h-3.5 w-3.5 rounded-full bg-surface shadow-xs transition-transform ${
          checked ? "translate-x-[18px]" : "translate-x-0.5"
        }`}
      />
    </button>
  );
}
```

Create `desktop/src/components/settings/SettingsIcons.tsx`:

```tsx
export type SettingsTabIconId =
  | "general"
  | "features"
  | "runtime"
  | "models"
  | "skills"
  | "mcp"
  | "websearch"
  | "remote"
  | "kanban"
  | "tags"
  | "flags";

const BASE = {
  viewBox: "0 0 16 16",
  fill: "none",
  stroke: "currentColor",
  strokeWidth: 1.4,
  strokeLinecap: "round" as const,
  strokeLinejoin: "round" as const,
  "aria-hidden": true as const,
};

export function SettingsTabIcon({
  tabId,
  className = "h-4 w-4 shrink-0",
}: {
  tabId: SettingsTabIconId;
  className?: string;
}) {
  switch (tabId) {
    case "general":
      return (
        <svg {...BASE} className={className}>
          <path d="M2.5 4.5h11M2.5 8h11M2.5 11.5h11" />
          <circle cx="5.5" cy="4.5" r="1.3" fill="currentColor" />
          <circle cx="10.5" cy="8" r="1.3" fill="currentColor" />
          <circle cx="6.5" cy="11.5" r="1.3" fill="currentColor" />
        </svg>
      );
    case "features":
      return (
        <svg {...BASE} className={className}>
          <path d="M8 2l1.6 3.7L13.5 7l-3.9 1.3L8 12l-1.6-3.7L2.5 7l3.9-1.3L8 2z" />
        </svg>
      );
    case "runtime":
      return (
        <svg {...BASE} className={className}>
          <rect x="2" y="2.5" width="12" height="11" rx="2" />
          <path d="M5 6.5l2 1.5-2 1.5M8.5 9.5h2.5" />
        </svg>
      );
    case "models":
      return (
        <svg {...BASE} className={className}>
          <rect x="4.5" y="4.5" width="7" height="7" rx="1.2" />
          <path d="M6.5 2v2.5M9.5 2v2.5M6.5 11.5V14M9.5 11.5V14M2 6.5h2.5M2 9.5h2.5M11.5 6.5H14M11.5 9.5H14" />
        </svg>
      );
    case "skills":
      return (
        <svg {...BASE} className={className}>
          <path d="M3 3.2A1.2 1.2 0 0 1 4.2 2H13v10.5H4.2A1.2 1.2 0 0 0 3 13.7V3.2z" />
          <path d="M3 12.5A1.2 1.2 0 0 1 4.2 11.3H13" />
          <path d="M6 5.5h4.5" />
        </svg>
      );
    case "mcp":
      return (
        <svg {...BASE} className={className}>
          <path d="M6 2.5v3M10 2.5v3M4.5 5.5h7v2a3.5 3.5 0 0 1-7 0v-2zM8 11v2.5" />
        </svg>
      );
    case "websearch":
      return (
        <svg {...BASE} className={className}>
          <circle cx="8" cy="8" r="5.5" />
          <path d="M2.8 8h10.4M8 2.5c1.6 1.5 2.4 3.4 2.4 5.5S9.6 12 8 13.5C6.4 12 5.6 10.1 5.6 8S6.4 4 8 2.5z" />
        </svg>
      );
    case "remote":
      return (
        <svg {...BASE} className={className}>
          <rect x="2.2" y="2.5" width="11.6" height="4.2" rx="1.2" />
          <rect x="2.2" y="9.3" width="11.6" height="4.2" rx="1.2" />
          <circle cx="4.8" cy="4.6" r="0.6" fill="currentColor" />
          <circle cx="4.8" cy="11.4" r="0.6" fill="currentColor" />
        </svg>
      );
    case "kanban":
      return (
        <svg {...BASE} className={className}>
          <rect x="2.2" y="2.5" width="3.2" height="11" rx="0.9" />
          <rect x="6.4" y="2.5" width="3.2" height="7.5" rx="0.9" />
          <rect x="10.6" y="2.5" width="3.2" height="9.2" rx="0.9" />
        </svg>
      );
    case "tags":
      return (
        <svg {...BASE} className={className}>
          <path d="M2.5 8.2V3.5a1 1 0 0 1 1-1h4.7l5.3 5.3a1 1 0 0 1 0 1.4l-4.3 4.3a1 1 0 0 1-1.4 0L2.5 8.2z" />
          <circle cx="5.6" cy="5.6" r="0.8" fill="currentColor" />
        </svg>
      );
    case "flags":
      return (
        <svg {...BASE} className={className}>
          <path d="M3.5 2.5v11M3.5 3h8.5l-1.5 2.8L12 8.5H3.5" />
        </svg>
      );
  }
}

export function CloseIcon({ className = "h-4 w-4" }: { className?: string }) {
  return (
    <svg {...BASE} className={className}>
      <path d="M4 4l8 8M12 4l-8 8" />
    </svg>
  );
}

export function PlusIcon({ className = "h-3.5 w-3.5" }: { className?: string }) {
  return (
    <svg {...BASE} className={className}>
      <path d="M8 3.2v9.6M3.2 8h9.6" />
    </svg>
  );
}

export function ServerIcon({ className = "h-4 w-4" }: { className?: string }) {
  return <SettingsTabIcon tabId="remote" className={className} />;
}

export function DeviceIcon({ className = "h-4 w-4" }: { className?: string }) {
  return (
    <svg {...BASE} className={className}>
      <rect x="4.5" y="2" width="7" height="12" rx="1.4" />
      <path d="M7.2 11.5h1.6" />
    </svg>
  );
}

export function QrPlaceholderIcon({ className = "h-7 w-7" }: { className?: string }) {
  return (
    <svg {...BASE} className={className}>
      <rect x="2.5" y="2.5" width="4.2" height="4.2" rx="0.6" />
      <rect x="9.3" y="2.5" width="4.2" height="4.2" rx="0.6" />
      <rect x="2.5" y="9.3" width="4.2" height="4.2" rx="0.6" />
      <path d="M9.5 9.5h1.5v1.5H9.5zM12 12h1.5v1.5H12zM12 9.5h1.5M9.5 12h1.5" />
    </svg>
  );
}

export function LinkIcon({ className = "h-5 w-5" }: { className?: string }) {
  return (
    <svg {...BASE} className={className}>
      <path d="M6.5 9.5l3-3M5.3 11.8l-1.1 1.1a2.2 2.2 0 1 1-3.1-3.1l1.8-1.8a2.2 2.2 0 0 1 3.1 0M10.7 4.2l1.1-1.1a2.2 2.2 0 1 1 3.1 3.1l-1.8 1.8a2.2 2.2 0 0 1-3.1 0" />
    </svg>
  );
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/settings/SettingsPrimitives.test.tsx`
Expected: PASS (all 5 tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/settings/SettingsPrimitives.tsx desktop/src/components/settings/SettingsIcons.tsx desktop/src/components/settings/SettingsPrimitives.test.tsx
git commit -m "feat(desktop): add shared settings UI primitives and icons"
```

---

### Task 2: Redesign SettingsDialog Shell and Unify Remote Panel Wrapper

**Files:**
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Test: `desktop/src/components/SettingsDialog.test.tsx`

**Interfaces:**
- Consumes: `SettingsPageContainer` from `./settings/SettingsPrimitives`, `CloseIcon` and `SettingsTabIcon` from `./settings/SettingsIcons`.
- Produces: Redesigned `SettingsDialog` shell keeping every existing prop, tab ID, ARIA wiring, mobile `.settings-*` hook, and wrapping `active === "remote"` in `<SettingsPageContainer dataPage="remote">`.

- [ ] **Step 1: Add regression tests to `desktop/src/components/SettingsDialog.test.tsx`**

Append a new `describe("SettingsDialog redesigned shell", ...)` block at the bottom of `desktop/src/components/SettingsDialog.test.tsx`:

```tsx
describe("SettingsDialog redesigned shell", () => {
  it("displays the active category title in the desktop header and wraps remote tab in unified container", () => {
    render(<SettingsDialog {...baseProps()} open initialTab="remote" />);

    const header = document.querySelector(".settings-header");
    expect(header?.textContent).toContain("远程访问");

    const remotePage = document.querySelector('[data-settings-page="remote"]');
    expect(remotePage).toBeTruthy();

    const remoteTab = screen.getByRole("tab", { name: "远程访问" });
    expect(remoteTab.getAttribute("aria-selected")).toBe("true");
    expect(remoteTab.querySelector("svg")?.getAttribute("aria-hidden")).toBe("true");
  });
});
```

- [ ] **Step 2: Run the new test to verify it fails**

Run: `cd desktop && npx vitest run src/components/SettingsDialog.test.tsx -t "displays the active category title"`
Expected: FAIL because the header does not yet show the active category title and `[data-settings-page="remote"]` does not exist.

- [ ] **Step 3: Update `desktop/src/components/SettingsDialog.tsx`**

1. Import `SettingsPageContainer` from `./settings/SettingsPrimitives` and `CloseIcon`, `SettingsTabIcon` from `./settings/SettingsIcons`.
2. Upgrade `.settings-shell` classes from `h-[70vh] w-[70vw] max-w-3xl ... rounded-lg` to:
   `h-[78vh] max-h-[760px] min-h-[520px] w-[86vw] max-w-4xl flex flex-col overflow-hidden rounded-xl border border-line bg-panel shadow-2xl` (keep `.settings-shell` class).
3. Upgrade `.settings-header`:
   - Padding & surface: `px-5 py-3.5 border-b border-line bg-panel-top/60`
   - On desktop (`!isMobile`), display the settings root title + separator + active tab label (e.g. `<span>{t("settings.title")}</span><span aria-hidden="true" className="text-fg-faint">/</span><span className="text-sm font-semibold text-fg">{activeTabLabel}</span>`). Keep mobile header title logic untouched.
   - Replace the plain `×` text inside the close button with `<CloseIcon className="h-4 w-4" />`, styling the button as `flex h-7 w-7 items-center justify-center rounded-md text-fg-muted transition-colors hover:bg-raised hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40` while keeping `aria-label={t("settings.close")}`.
4. Upgrade `.settings-nav`:
   - Width & surface: `w-52 shrink-0 overflow-y-auto border-r border-line bg-panel-top/35 p-2.5` (keep `.settings-nav` class and `role="tablist"` / `aria-orientation="vertical"`).
   - Each tab button renders `<SettingsTabIcon tabId={tab.id} className="h-4 w-4 shrink-0" />` followed by `<span className="truncate">{t(tab.labelKey)}</span>`, with classes:
     `flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-[13px] text-fg-muted transition-colors hover:bg-raised/60 hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 aria-selected:bg-raised aria-selected:font-medium aria-selected:text-fg aria-selected:shadow-xs`
5. In the `active === "remote"` panel branch, replace `<div className="flex flex-col gap-6">` with:
   ```tsx
   <SettingsPageContainer dataPage="remote">
     {onRemoteServersChange && (
       <RemoteSettings
         servers={remoteServers ?? []}
         onServersChange={onRemoteServersChange}
         onConnect={onConnectServer ?? (() => {})}
         onAddWorkspace={onAddRemoteWorkspace ?? (() => {})}
         onConfigureModels={
           onConnectServer ? (id) => handleConfigureRemoteModels(id) : undefined
         }
         serverStatuses={remoteServerStatuses ?? {}}
       />
     )}
     <SettingsRemoteTab
       client={client}
       onRevokeDevice={onRevokeDevice}
       initialRelayUrl={relayUrl}
       onRelayUrlChange={onRelayUrlChange}
     />
   </SettingsPageContainer>
   ```

- [ ] **Step 4: Run `SettingsDialog.test.tsx` to verify all tests pass**

Run: `cd desktop && npx vitest run src/components/SettingsDialog.test.tsx`
Expected: PASS (all existing + new tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SettingsDialog.tsx desktop/src/components/SettingsDialog.test.tsx
git commit -m "feat(desktop): redesign SettingsDialog shell and unify remote panel container"
```

---

### Task 3: Redesign SSH Remote Server Panel (`RemoteSettings.tsx`)

**Files:**
- Modify: `desktop/src/RemoteSettings.tsx`
- Test: `desktop/src/RemoteSettings.test.tsx`

**Interfaces:**
- Consumes: `SettingsSection`, `SettingsEmptyState`, `SettingsBanner`, `SETTINGS_INPUT_CLASS`, `SETTINGS_BTN_PRIMARY`, `SETTINGS_BTN_SECONDARY`, `SETTINGS_BTN_GHOST`, `SETTINGS_BTN_DANGER` from `./components/settings/SettingsPrimitives`; `PlusIcon`, `ServerIcon` from `./components/settings/SettingsIcons`.
- Produces: Redesigned `RemoteSettings` component preserving its exact `RemoteSettingsProps` interface and all existing accessible button/form labels.

- [ ] **Step 1: Add semantic color and card hierarchy test to `desktop/src/RemoteSettings.test.tsx`**

Append to `desktop/src/RemoteSettings.test.tsx`:

```tsx
it("uses semantic status tokens instead of literal red/emerald classes", () => {
  const { container } = render(
    <RemoteSettings
      servers={[
        { id: "s1", label: "Prod", host: "10.0.0.1", port: 22, user: "root", sshKeyPath: "" },
        { id: "s2", label: "Stage", host: "10.0.0.2", port: 22, user: "dev", sshKeyPath: "" },
      ]}
      onServersChange={() => {}}
      onConnect={() => {}}
      onAddWorkspace={() => {}}
      serverStatuses={{
        s1: { state: "connected" },
        s2: { state: "error", message: "auth failed" },
      }}
    />,
  );

  expect(container.innerHTML).not.toMatch(/(bg|text|border)-(emerald|red|amber)-/);
  expect(screen.getByText("auth failed")).toBeTruthy();
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/RemoteSettings.test.tsx -t "uses semantic status tokens"`
Expected: FAIL because `StatusPill` still contains `bg-emerald-500` and `bg-red-500`.

- [ ] **Step 3: Refactor `desktop/src/RemoteSettings.tsx`**

Update `desktop/src/RemoteSettings.tsx` with:
1. Semantic `StatusPill`:
   - `connected`: badge `border-trace-success/30 bg-trace-success/10 text-trace-success` with dot `bg-trace-success`
   - `connecting`: badge `border-trace-warning/30 bg-trace-warning/10 text-trace-warning` with dot `bg-trace-warning animate-pulse`
   - `error`: badge `border-trace-danger/30 bg-trace-danger/10 text-trace-danger` with dot `bg-trace-danger`
   - `disconnected` (default): badge `border-line bg-raised text-fg-subtle` with dot `bg-fg-subtle`
2. Outer container: `<SettingsSection title={t("settings.remote.title")} action={addButton}>` where `addButton` is `<button type="button" onClick={...} className={SETTINGS_BTN_PRIMARY}><PlusIcon />{t("settings.remote.addServer")}</button>` (hidden while form is open, matching existing behavior).
3. Empty state (when `servers.length === 0 && !formOpen`): `<SettingsEmptyState icon={<ServerIcon />} title={t("settings.remote.empty")} />`.
4. Server list (`divide-y divide-line`): each server item renders:
   - Top row: `<ServerIcon className="h-4 w-4 text-fg-subtle shrink-0" />`, bold server label (`text-sm font-medium text-fg`), `<StatusPill ... />`, and mono endpoint line (`text-xs font-mono text-fg-subtle`).
   - If `status?.state === "error" && status.message`, render `<SettingsBanner tone="danger" role="alert" className="mt-2.5">{status.message}</SettingsBanner>`.
   - Action footer (`mt-3 flex flex-wrap items-center justify-between gap-2 pt-2.5 border-t border-line/60`):
     - Left group (`flex flex-wrap items-center gap-2`):
       - Connect button: `SETTINGS_BTN_PRIMARY` when disconnected/error, `SETTINGS_BTN_SECONDARY` when connected/connecting (keep exact accessible name & disabled behavior).
       - Add Workspace button: `SETTINGS_BTN_SECONDARY`.
       - Configure Models button (when `onConfigureModels` provided): `SETTINGS_BTN_SECONDARY`.
     - Right group (`flex items-center gap-1.5`):
       - Edit button: `SETTINGS_BTN_GHOST`.
       - Delete button: `SETTINGS_BTN_DANGER`.
5. Add / Edit form card:
   - Render inside the section body (`border-t border-line bg-panel/45 p-4 space-y-3.5`) with a clean 2-column responsive grid (`grid grid-cols-1 gap-3 sm:grid-cols-2`) for label/host and user/port, full-width SSH key path input, all inputs using `SETTINGS_INPUT_CLASS`, validation error in `<SettingsBanner tone="danger" role="alert">`, and right-aligned Cancel (`SETTINGS_BTN_GHOST`) + Save (`SETTINGS_BTN_PRIMARY`).

- [ ] **Step 4: Run `RemoteSettings.test.tsx` to verify all tests pass**

Run: `cd desktop && npx vitest run src/RemoteSettings.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/RemoteSettings.tsx desktop/src/RemoteSettings.test.tsx
git commit -m "feat(desktop): redesign RemoteSettings SSH server cards and form"
```

---

### Task 4: Redesign Relay Pairing Tab (`SettingsRemoteTab.tsx`) and Standalone `PairingScreen.tsx`

**Files:**
- Modify: `desktop/src/components/SettingsRemoteTab.tsx`
- Modify: `desktop/src/components/PairingScreen.tsx`
- Test: `desktop/src/components/SettingsRemoteTab.test.tsx`
- Test: `desktop/src/components/PairingScreen.test.tsx`

**Interfaces:**
- Consumes: `SettingsSection`, `SettingsRow`, `SettingsBanner`, `SettingsEmptyState`, `SETTINGS_INPUT_CLASS`, `SETTINGS_BTN_PRIMARY`, `SETTINGS_BTN_SECONDARY`, `SETTINGS_BTN_GHOST`, `SETTINGS_BTN_DANGER` from `./settings/SettingsPrimitives`; `DeviceIcon`, `LinkIcon`, `QrPlaceholderIcon` from `./settings/SettingsIcons`.
- Produces: Redesigned `SettingsRemoteTab` (no outer `p-5`, composed of 3 `SettingsSection` cards) and `PairingScreen` (centered high-contrast pairing card).

- [ ] **Step 1: Add regression tests to `SettingsRemoteTab.test.tsx` and `PairingScreen.test.tsx`**

Append to `desktop/src/components/SettingsRemoteTab.test.tsx`:

```tsx
it("renders QR code inside a white quiet-zone container and uses semantic error classes", async () => {
  const { container } = render(
    <SettingsRemoteTab
      client={mockClientWithPairing({
        code: "123456",
        qr_svg: "<svg><rect /></svg>",
        expires_at: Math.floor(Date.now() / 1000) + 300,
      })}
      initialRelayUrl="https://relay.example.com"
    />,
  );

  fireEvent.click(screen.getByRole("button", { name: /生成配对码|Generate pairing code/i }));
  const qrImg = await screen.findByRole("img");
  expect(qrImg.parentElement?.className).toContain("bg-white");
  expect(container.innerHTML).not.toMatch(/(bg|text|border)-(emerald|red|amber)-/);
});
```

(Adjust `mockClientWithPairing` to use the exact client mock factory already present in `SettingsRemoteTab.test.tsx`.)

Append to `desktop/src/components/PairingScreen.test.tsx`:

```tsx
it("renders semantic alert tones with zero literal red/amber classes", () => {
  const { container } = render(
    <PairingScreen
      {...defaultProps()}
      error="Invalid code"
    />,
  );

  expect(screen.getByRole("alert").textContent).toContain("Invalid code");
  expect(container.innerHTML).not.toMatch(/(bg|text|border)-(red|amber|emerald)-/);
});
```

(Adjust `defaultProps()` to match the existing test helper in `PairingScreen.test.tsx`.)

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/SettingsRemoteTab.test.tsx src/components/PairingScreen.test.tsx`
Expected: FAIL on the new assertions (`bg-white` quiet-zone container missing, `text-red-400` still present).

- [ ] **Step 3: Redesign `desktop/src/components/SettingsRemoteTab.tsx`**

1. Remove the outer `p-5` wrapper; return `<div className="space-y-6">` containing 3 `SettingsSection` cards so they align flush with `RemoteSettings` inside `SettingsDialog`'s `SettingsPageContainer`:
   - **Card 1 — Pairing (`SettingsSection`)**:
     - Body uses `@container grid grid-cols-1 gap-5 p-4 @md:grid-cols-[1fr_auto] @md:items-center`.
     - Left column: description, prominent 6-digit code box (`rounded-lg border border-line bg-panel px-4 py-3 font-mono text-2xl font-semibold tracking-[0.28em] text-fg`) + expiry pill (`text-xs text-fg-subtle`) when a code exists, and Primary button (`SETTINGS_BTN_PRIMARY`) to generate a pairing code.
     - Right column: when QR data URL exists, wrap `<img className="h-40 w-40 block" ... />` in `<div className="inline-flex items-center justify-center rounded-xl border border-line bg-white p-3 shadow-sm">` (white quiet zone); otherwise render a subtle placeholder frame (`flex h-[184px] w-[184px] items-center justify-center rounded-xl border border-dashed border-line bg-panel/60 text-fg-faint`) containing `<QrPlaceholderIcon />`.
     - Errors rendered via `<SettingsBanner tone="danger" role="alert">`.
   - **Card 2 — Relay URL (`SettingsSection`)**:
     - Body (`p-4 space-y-3`): label + `<div className="flex flex-col gap-2 sm:flex-row sm:items-center">` with `<input className={SETTINGS_INPUT_CLASS} ... />` and Save button (`SETTINGS_BTN_PRIMARY` when dirty, `SETTINGS_BTN_SECONDARY` otherwise).
     - Status / error feedback rendered via `<SettingsBanner tone="success" role="status">` / `<SettingsBanner tone="danger" role="alert">`.
   - **Card 3 — Paired Devices (`SettingsSection`)**:
     - When empty: `<SettingsEmptyState icon={<DeviceIcon />} title={...} />`.
     - When populated (`divide-y divide-line`): each device row (`flex items-center justify-between gap-3 px-4 py-3`) shows `<DeviceIcon className="h-4 w-4 text-fg-subtle shrink-0" />`, device name (`text-sm font-medium text-fg`), metadata (`text-xs text-fg-subtle`), and right-aligned Revoke button (`SETTINGS_BTN_DANGER`).
2. Eliminate every `text-red-400` and `focus:outline-none` without ring.

- [ ] **Step 4: Redesign `desktop/src/components/PairingScreen.tsx`**

1. Upgrade outer card to `w-full max-w-md rounded-2xl border border-line bg-panel p-6 shadow-xl`.
2. Add a subtle icon badge at the top (`mb-4 flex h-10 w-10 items-center justify-center rounded-xl border border-line bg-surface text-fg`) with `<LinkIcon />`, followed by heading (`text-base font-semibold text-fg`) and subtitle (`mt-1 text-xs leading-relaxed text-fg-subtle`).
3. Style the 6-digit pairing code input with `${SETTINGS_INPUT_CLASS} py-2.5 text-center font-mono text-xl font-semibold tracking-[0.3em]`.
4. Style relay URL and device name inputs with `SETTINGS_INPUT_CLASS`.
5. Style the primary submit button with `${SETTINGS_BTN_PRIMARY} w-full py-2.5 text-sm`, and secondary/auxiliary buttons (QR scan, cancel, reconnect) with `SETTINGS_BTN_SECONDARY` / `SETTINGS_BTN_GHOST`.
6. Replace all `text-red-400` and `text-amber-400` error/offline messages with `<SettingsBanner tone="danger" role="alert">` and `<SettingsBanner tone="warning" role="status">`.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/SettingsRemoteTab.test.tsx src/components/PairingScreen.test.tsx`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/SettingsRemoteTab.tsx desktop/src/components/PairingScreen.tsx desktop/src/components/SettingsRemoteTab.test.tsx desktop/src/components/PairingScreen.test.tsx
git commit -m "feat(desktop): redesign relay pairing tab and standalone pairing screen"
```

---

### Task 5: Unify General, Features, Kanban, Tags, and Flags Settings Tabs

**Files:**
- Modify: `desktop/src/components/SettingsGeneralTab.tsx`
- Modify: `desktop/src/components/SettingsFeaturesTab.tsx`
- Modify: `desktop/src/components/SettingsKanbanTab.tsx`
- Modify: `desktop/src/components/SettingsTagsTab.tsx`
- Modify: `desktop/src/components/SettingsFlagsTab.tsx`
- Test: `desktop/src/components/SettingsGeneralTab.test.tsx`, `SettingsFeaturesTab.test.tsx`, `SettingsKanbanTab.test.tsx`, `SettingsTagsTab.test.tsx`, `SettingsFlagsTab.test.tsx`

**Interfaces:**
- Consumes: `SettingsPageContainer`, `SettingsSection`, `SettingsRow`, `SettingsSegmentedControl`, `SettingsBanner`, `SETTINGS_INPUT_CLASS`, `SETTINGS_BTN_PRIMARY`, `SETTINGS_BTN_SECONDARY`, `SETTINGS_BTN_DANGER` from `./settings/SettingsPrimitives`.
- Produces: Visually unified tabs preserving all `data-settings-section` hooks, ARIA semantics, and existing props.

- [ ] **Step 1: Add a semantic-token check to `SettingsFeaturesTab.test.tsx` and `SettingsKanbanTab.test.tsx`**

In `desktop/src/components/SettingsKanbanTab.test.tsx`, verify cards use `bg-surface` (contrast against `bg-panel`) and errors use `text-trace-danger`:

```tsx
it("renders cards with surface elevation and semantic error banner", async () => {
  // Reuse the file's existing failed-refresh test setup, then assert:
  expect(alert.className).toContain("text-trace-danger");
});
```

- [ ] **Step 2: Run the 5 tab test suites before changes to record baseline**

Run: `cd desktop && npx vitest run src/components/SettingsGeneralTab.test.tsx src/components/SettingsFeaturesTab.test.tsx src/components/SettingsKanbanTab.test.tsx src/components/SettingsTagsTab.test.tsx src/components/SettingsFlagsTab.test.tsx`
Expected: Existing tests pass; newly added `text-trace-danger` assertion fails.

- [ ] **Step 3: Refactor the 5 tabs onto shared primitives**

1. **`SettingsGeneralTab.tsx`**:
   - Wrap in `<SettingsPageContainer dataPage="general">`.
   - Use 3 `<SettingsSection>` blocks: Appearance, Language (`dataSection="language"`), and About (`dataSection="about"`).
   - Replace manual theme/language toggle buttons with `<SettingsSegmentedControl>` (preserving exact button labels and `aria-pressed`).
   - Present About metadata cleanly with `<SettingsRow>` inside the About card.
2. **`SettingsFeaturesTab.tsx`**:
   - Wrap in `<SettingsPageContainer dataPage="features">`.
   - Group feature toggles into `<SettingsSection bodyClassName="divide-y divide-line">` with `<SettingsRow>`.
   - Replace any `text-red-400` error display with `<SettingsBanner tone="danger" role="alert">`.
3. **`SettingsKanbanTab.tsx`**:
   - Wrap in `<SettingsPageContainer dataPage="kanban">`.
   - Replace `bg-panel` cards with `<SettingsSection>` (which uses `bg-surface/55`), creating clear contrast against the `bg-panel` modal.
   - Format live concurrency KPIs (`effective_limit`, `running_sessions`) as a clean 2-column metric grid inside the card body.
   - Replace all `<p role="alert" className="... text-fg">` error messages with `<SettingsBanner tone="danger" role="alert">`.
   - Apply `SETTINGS_INPUT_CLASS`, `SETTINGS_BTN_PRIMARY`, `SETTINGS_BTN_SECONDARY` to inputs and buttons.
4. **`SettingsTagsTab.tsx` & `SettingsFlagsTab.tsx`**:
   - Wrap in `<SettingsPageContainer>` + `<SettingsSection>`.
   - Apply `divide-y divide-line` to list items, `SETTINGS_INPUT_CLASS` to inputs, `SETTINGS_BTN_PRIMARY` / `SETTINGS_BTN_SECONDARY` / `SETTINGS_BTN_DANGER` to actions, and `<SettingsBanner tone="danger" role="alert">` for errors (removing all `text-red-400`).

- [ ] **Step 4: Run all 5 tab test suites + `SettingsDialog.test.tsx`**

Run: `cd desktop && npx vitest run src/components/SettingsGeneralTab.test.tsx src/components/SettingsFeaturesTab.test.tsx src/components/SettingsKanbanTab.test.tsx src/components/SettingsTagsTab.test.tsx src/components/SettingsFlagsTab.test.tsx src/components/SettingsDialog.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SettingsGeneralTab.tsx desktop/src/components/SettingsFeaturesTab.tsx desktop/src/components/SettingsKanbanTab.tsx desktop/src/components/SettingsTagsTab.tsx desktop/src/components/SettingsFlagsTab.tsx desktop/src/components/SettingsKanbanTab.test.tsx
git commit -m "feat(desktop): unify general, features, kanban, tags, and flags settings tabs"
```

---

### Task 6: Unify Remaining Settings Tabs & Full Verification

**Files:**
- Modify: `desktop/src/components/SettingsMcpTab.tsx`
- Modify: `desktop/src/components/SettingsModelsTab.tsx`
- Modify: `desktop/src/components/SettingsSkillsTab.tsx`
- Modify: `desktop/src/components/SettingsWebSearchTab.tsx`
- Modify: `desktop/src/components/SettingsRuntimeTab.tsx`
- Test: `desktop/src/components/SettingsMcpTab.test.tsx`, `SettingsModelsTab.test.tsx`, `SettingsSkillsTab.test.tsx`, `SettingsWebSearchTab.test.tsx`, `SettingsRuntimeTab.test.tsx`, `desktop/src/themeContrast.test.ts`

**Interfaces:**
- Consumes: `SettingsBanner`, `SettingsSwitch` from `./settings/SettingsPrimitives`.
- Produces: Zero literal Tailwind color scales across all settings & remote components, consistent `p-6` page padding, passing full test suite and production build.

- [ ] **Step 1: Audit remaining literal color scales and padding inconsistencies**

Run:
```bash
grep -rnE '(text|bg|border)-(red|emerald|amber|green|yellow)-' \
  desktop/src/RemoteSettings.tsx \
  desktop/src/components/PairingScreen.tsx \
  desktop/src/components/Settings*.tsx \
  desktop/src/components/settings/
```
Expected: Lists remaining matches in `SettingsMcpTab.tsx` (`bg-emerald-500`), `SettingsModelsTab.tsx` (`amber-400`/`amber-500`), and any lingering `text-red-400`.

- [ ] **Step 2: Replace remaining literal colors and align outer padding to `p-6`**

1. **`SettingsMcpTab.tsx`**:
   - Replace the local `Switch`'s `bg-emerald-500` with `SettingsSwitch` (or `bg-trace-success`).
   - Replace any `text-red-400` with `<SettingsBanner tone="danger" role="alert">`.
   - Align outer section padding to `p-6` (and server cards to `rounded-xl border border-line bg-surface/55`).
2. **`SettingsModelsTab.tsx`**:
   - Replace the no-default-model warning banner's `border-amber-500/40 bg-amber-500/10 text-amber-400` with `<SettingsBanner tone="warning" role="status" className="flex flex-wrap items-center justify-between gap-2">`.
   - Replace any `text-red-400` in `ALERT_ERROR_CLASS` with `text-trace-danger`.
   - Align outer container padding to `p-6`.
3. **`SettingsSkillsTab.tsx`, `SettingsWebSearchTab.tsx`, `SettingsRuntimeTab.tsx`**:
   - Align outer container padding to `p-6` so switching across all 11 tabs never shifts content margins horizontally.
   - Replace any remaining `text-red-400` / `bg-emerald-500` / `text-amber-400` with semantic tokens.

- [ ] **Step 3: Re-run static semantic-color audit**

Run:
```bash
grep -rnE '(text|bg|border)-(red|emerald|amber|green|yellow)-' \
  desktop/src/RemoteSettings.tsx \
  desktop/src/components/PairingScreen.tsx \
  desktop/src/components/Settings*.tsx \
  desktop/src/components/settings/
```
Expected: Exit code 1 (0 matches).

- [ ] **Step 4: Run full desktop test suite and production build**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: All Vitest suites (including `themeContrast.test.ts` and all settings/remote/pairing tests) PASS, and `tsc` + Vite production build succeed with 0 errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SettingsMcpTab.tsx desktop/src/components/SettingsModelsTab.tsx desktop/src/components/SettingsSkillsTab.tsx desktop/src/components/SettingsWebSearchTab.tsx desktop/src/components/SettingsRuntimeTab.tsx
git commit -m "feat(desktop): unify remaining settings tabs padding and semantic tokens"
```
