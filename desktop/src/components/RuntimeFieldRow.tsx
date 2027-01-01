import type { RuntimeField } from "../lib/runtimeSettings";
import { useI18n } from "../lib/i18n";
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
  const { t } = useI18n();
  const isUnset = field.value === null;
  const fullWidth = isFullWidthField(field);
  const binarySelect = isBinarySelectField(field);
  const inputId = `runtime-${field.key}`;
  const labelId = `runtime-label-${field.key}`;

  const hostBadgeText =
    field.host_source === "override"
      ? t("settings.runtime.field.hostOverride", { value: String(field.host_value ?? "") })
      : field.host_source === "environment"
        ? t("settings.runtime.field.hostEnvironment", { value: String(field.host_value ?? "") })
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
            {t("settings.runtime.field.defaultValue", { value: labelFor(field.key, field.default) })}
          </span>
        ) : (
          <span className="rounded bg-raised px-1.5 py-0.5 text-[11px] text-fg-muted">
            {t("settings.runtime.field.isSet", { value: labelFor(field.key, String(field.value)) })}
          </span>
        )}

        {isDirty ? (
          <span className="rounded bg-trace-warning/15 px-1.5 py-0.5 text-[11px] font-medium text-trace-warning">
            {t("settings.runtime.field.unsaved")}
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
            {t("settings.runtime.field.restore")}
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
        data-setting-key={field.key}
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
      data-setting-key={field.key}
      className="flex flex-col gap-2.5 px-4 py-3.5 transition-colors hover:bg-raised/25 @lg:flex-row @lg:items-center @lg:justify-between @lg:gap-6"
    >
      {headerAndMeta}
      <div className="shrink-0">{control}</div>
    </div>
  );
}
