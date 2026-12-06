import type { RuntimeField } from "../lib/runtimeSettings";
import { useI18n } from "../lib/i18n";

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
  const { t } = useI18n();
  if (isBinarySelectField(field)) {
    const segments: Array<{ raw: string; label: string }> = [
      { raw: "", label: t("settings.runtime.control.defaultOption", { value: labelFor(field.key, field.default) }) },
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
              className={`rounded px-2.5 py-1.5 @lg:py-1 text-xs whitespace-nowrap transition-colors disabled:opacity-50 ${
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
      // `@lg:w-64`（256px）是量出来的下限：首项「未设置（默认 工作区可写）」+ 右
      // 侧 8px 箭头留白，`w-48`（192px）会把文案截在箭头后面。
      <div className="relative w-full @lg:w-64">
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
            {t("settings.runtime.control.unsetOption", { value: labelFor(field.key, field.default) })}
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
        placeholder={t("settings.runtime.control.systemPromptPlaceholder")}
        onChange={(event) => onChange(event.target.value)}
        className={`${INPUT_BASE_CLASS} min-h-24 w-full resize-y py-2 leading-relaxed`}
      />
    );
  }

  const placeholder =
    field.default !== ""
      ? t("settings.runtime.control.defaultPlaceholder", {
          value: labelFor(field.key, field.default),
        })
      : undefined;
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
