import { useEffect, useRef, useState } from "react";
import { normalizeHttpUrl } from "../lib/inlineLinks";
import { useI18n } from "../lib/i18n";

export interface LinkPopoverProps {
  mode: "create" | "edit";
  initialUrl: string;
  label: string;
  onConfirm: (url: string) => void;
  onUnlink?: () => void;
  onOpen?: (url: string) => void;
  onCancel: () => void;
}

/**
 * The small URL editor shown above the composer for `Cmd+K` and for clicking
 * an existing `@XXX` token.
 *
 * Presentational: the parent owns the draft state and applies the result. The
 * input takes focus on mount so the user can paste/type a URL and press Enter
 * without reaching for the mouse; Escape cancels and returns focus to the
 * textarea (the parent restores the selection).
 */
export function LinkPopover({
  mode,
  initialUrl,
  label,
  onConfirm,
  onUnlink,
  onOpen,
  onCancel,
}: LinkPopoverProps) {
  const { t } = useI18n();
  const [value, setValue] = useState(initialUrl);
  const [error, setError] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    el.focus();
    el.select();
  }, []);

  const submit = () => {
    const normalized = normalizeHttpUrl(value, true);
    if (normalized === null) {
      setError(t("input.link.invalidUrl"));
      return;
    }
    setError(null);
    onConfirm(normalized);
  };

  const openLink = () => {
    const normalized = normalizeHttpUrl(value, true);
    if (normalized === null) {
      setError(t("input.link.invalidUrl"));
      return;
    }
    setError(null);
    onOpen?.(normalized);
  };

  return (
    <div
      data-testid="link-popover"
      role="dialog"
      aria-label={mode === "create" ? t("input.link.titleCreate") : t("input.link.titleEdit")}
      className="absolute bottom-full left-0 z-20 mb-1 w-80 max-w-full rounded-md border border-line-strong bg-raised p-2 shadow-xl"
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          onCancel();
        }
      }}
    >
      <div className="mb-1 px-1 text-xs text-fg-muted">
        {mode === "create" ? t("input.link.titleCreate") : t("input.link.titleEdit")}
        {label ? <span className="ml-1 font-mono text-fg">@{label}</span> : null}
      </div>
      <input
        ref={inputRef}
        data-testid="link-url-input"
        type="text"
        value={value}
        placeholder={t("input.link.placeholder")}
        aria-label={t("input.link.placeholder")}
        aria-invalid={error !== null}
        onChange={(e) => {
          setValue(e.target.value);
          if (error !== null) setError(null);
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            e.stopPropagation();
            submit();
          }
        }}
        className="w-full rounded border border-line-strong bg-panel px-2 py-1 text-sm text-fg placeholder:text-fg-faint/60 focus:border-fg-subtle focus:outline-none"
      />
      {error !== null && (
        <p role="alert" className="mt-1 px-1 text-xs text-amber-600">
          {error}
        </p>
      )}
      <div className="mt-2 flex flex-wrap items-center gap-2">
        <button
          type="button"
          onClick={submit}
          className="rounded-md bg-blue-600 px-2 py-1 text-xs font-medium text-white hover:bg-blue-500"
        >
          {t("input.link.save")}
        </button>
        {mode === "edit" && onOpen !== undefined && (
          <button
            type="button"
            onClick={openLink}
            className="rounded-md border border-line-strong px-2 py-1 text-xs text-fg hover:bg-raised"
          >
            {t("input.link.open")}
          </button>
        )}
        {mode === "edit" && onUnlink !== undefined && (
          <button
            type="button"
            onClick={onUnlink}
            className="rounded-md border border-line-strong px-2 py-1 text-xs text-fg hover:bg-raised"
          >
            {t("input.link.unlink")}
          </button>
        )}
        <button
          type="button"
          onClick={onCancel}
          className="ml-auto rounded-md border border-line-strong px-2 py-1 text-xs text-fg-muted hover:bg-raised hover:text-fg"
        >
          {t("input.link.cancel")}
        </button>
      </div>
    </div>
  );
}
