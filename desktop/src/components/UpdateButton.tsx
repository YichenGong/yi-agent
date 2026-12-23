import { useId, useRef, useState } from "react";
import { summarizeReleaseNotes, type UpdaterState } from "../lib/appUpdater";
import { useI18n } from "../lib/i18n";
import { Modal } from "../ui/Modal";

export interface UpdateButtonProps {
  state: UpdaterState;
  runningCount: number;
  onInstall: () => void;
}

/**
 * 侧边栏右下角的自动更新按钮。
 *
 * 状态映射：`idle`/`checking` 不渲染；`available` 为高亮按钮；`downloading`/
 * `installing` 禁用并显示进度；`error` 可点击重试。运行中会话数 > 0 时先弹确认框。
 */
export function UpdateButton({ state, runningCount, onInstall }: UpdateButtonProps) {
  const { t } = useI18n();
  const [confirmOpen, setConfirmOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const titleId = useId();

  if (state.phase === "idle" || state.phase === "checking") {
    return null;
  }

  const busy = state.phase === "downloading" || state.phase === "installing";

  const handleClick = () => {
    if (busy) return;
    if (runningCount > 0) {
      setConfirmOpen(true);
      return;
    }
    onInstall();
  };

  const handleConfirm = () => {
    setConfirmOpen(false);
    onInstall();
  };

  let label: string;
  let title: string;
  let ariaLabel: string;
  let toneClass: string;

  if (state.phase === "available") {
    const notes = summarizeReleaseNotes(state.notes);
    label = t("updater.available");
    ariaLabel = t("updater.availableAria", { version: state.version });
    title = notes
      ? t("updater.availableTitleWithNotes", { version: state.version, notes })
      : t("updater.availableTitle", { version: state.version });
    toneClass =
      "border-accent-soft-border bg-accent-soft text-fg hover:bg-accent-soft-hover";
  } else if (state.phase === "downloading") {
    label =
      state.percent !== null
        ? t("updater.downloading", { percent: state.percent })
        : t("updater.downloadingUnknown");
    ariaLabel = t("updater.downloadingTitle", { version: state.version });
    title = ariaLabel;
    toneClass = "border-line-strong bg-raised/70 text-fg-muted cursor-wait";
  } else if (state.phase === "installing") {
    label = t("updater.installing");
    ariaLabel = t("updater.installingTitle", { version: state.version });
    title = ariaLabel;
    toneClass = "border-line-strong bg-raised/70 text-fg-muted cursor-wait";
  } else {
    label = t("updater.retry");
    title = t("updater.errorTitle", { version: state.version, error: state.message });
    ariaLabel = title;
    toneClass = "border-red-500/40 bg-red-500/10 text-red-400 hover:bg-red-500/20";
  }

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        data-update-button=""
        data-update-phase={state.phase}
        disabled={busy}
        aria-label={ariaLabel}
        title={title}
        onClick={handleClick}
        className={`inline-flex shrink-0 items-center gap-1 rounded-md border px-2 py-1 text-xs font-medium transition-colors ${toneClass}`}
      >
        {busy ? (
          <svg
            viewBox="0 0 16 16"
            className="size-3.5 shrink-0 animate-spin"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.75"
            aria-hidden="true"
          >
            <circle cx="8" cy="8" r="5.5" className="opacity-25" />
            <path d="M13.5 8a5.5 5.5 0 0 0-5.5-5.5" strokeLinecap="round" />
          </svg>
        ) : (
          <svg
            viewBox="0 0 16 16"
            className="size-3.5 shrink-0"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.75"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M8 2.5v7.5" />
            <path d="m4.75 7.25 3.25 3.25 3.25-3.25" />
            <path d="M3 13h10" />
          </svg>
        )}
        <span className="whitespace-nowrap">{label}</span>
      </button>

      <Modal
        open={confirmOpen}
        onClose={() => setConfirmOpen(false)}
        restoreFocusTo={triggerRef}
        labelledBy={titleId}
        overlayClassName="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
        panelClassName="w-full max-w-sm rounded-xl border border-line-strong bg-surface p-4 shadow-2xl"
      >
        <h2 id={titleId} className="text-sm font-semibold text-fg">
          {t("updater.confirmTitle")}
        </h2>
        <p className="mt-2 text-xs leading-relaxed text-fg-muted">
          {t("updater.confirmBody", { count: runningCount })}
        </p>
        <div className="mt-4 flex justify-end gap-2">
          <button
            type="button"
            onClick={() => setConfirmOpen(false)}
            className="rounded-md border border-line-strong px-3 py-1.5 text-xs text-fg-muted hover:bg-raised hover:text-fg"
          >
            {t("updater.confirmCancel")}
          </button>
          <button
            type="button"
            onClick={handleConfirm}
            className="rounded-md border border-accent-soft-border bg-accent-soft px-3 py-1.5 text-xs font-medium text-fg hover:bg-accent-soft-hover"
          >
            {t("updater.confirmProceed")}
          </button>
        </div>
      </Modal>
    </>
  );
}
