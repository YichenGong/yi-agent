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
  dataSettingKey,
  ariaBusy,
}: {
  title: ReactNode;
  description?: ReactNode;
  action?: ReactNode;
  children: ReactNode;
  className?: string;
  bodyClassName?: string;
  dataSection?: string;
  /**
   * 设置搜索的跳转锚点（`settingsSearchIndex.ts` 里的 `settingKey`）。挂在整张
   * 卡片上时，搜索结果激活后由 `SettingsDialog` 滚到这里并做一次高亮脉冲。
   */
  dataSettingKey?: string;
  ariaBusy?: boolean;
}) {
  return (
    <section
      data-settings-section={dataSection}
      data-setting-key={dataSettingKey}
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
      {/* `overflow-hidden`：卡片里的满宽子块（如 RemoteSettings 的表单）自带底色，
          不裁溢出就会把圆角填成直角，并且让卡片的描边和子块的 border-t 叠成双线。 */}
      <div
        className={`overflow-hidden rounded-xl border border-line bg-surface/55 ${bodyClassName}`.trim()}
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
  dataSettingKey,
}: {
  label: ReactNode;
  htmlFor?: string;
  description?: ReactNode;
  children: ReactNode;
  className?: string;
  /** 单行级别的搜索跳转锚点（同一张卡片里有多个可搜项时用它定位到那一行）。 */
  dataSettingKey?: string;
}) {
  return (
    <div className={`@container ${className}`.trim()} data-setting-key={dataSettingKey}>
      <div className="flex flex-col gap-2.5 px-4 py-3.5 @md:flex-row @md:items-center @md:justify-between @md:gap-6">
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
