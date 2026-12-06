import {
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
} from "react";
import type { ThreadMode } from "../lib/threadPermissionMode";
import { useI18n, type TranslateFn } from "../lib/i18n";
import { Modal } from "../ui/Modal";
import { Popover } from "../ui/Popover";

/**
 * 模式名在两种语言下都是英文（`Normal` / `YOLO`）：它是产品里的既有权宜名，
 * 也是权限模式的协议词汇，翻译只会让用户对不上文档与既有测试。
 */
function modeLabel(mode: ThreadMode, t: TranslateFn): string {
  return mode === "yolo" ? t("ui.mode.yolo") : t("ui.mode.normal");
}
const OPTIONS = ["normal", "yolo"] as const;

/** Per-thread permission-mode chip. Selecting YOLO asks for confirmation first;
 *  going back to Normal applies immediately (relaxing is what needs a gate). */
export function ModeChip({
  mode,
  onChange,
  disabled,
}: {
  mode: ThreadMode | null;
  onChange: (mode: ThreadMode) => void;
  disabled?: boolean;
}) {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const headingId = useId();

  const triggerRef = useRef<HTMLButtonElement>(null);
  // Focus starts on the safe action so a reflexive Enter can't enable YOLO.
  const cancelRef = useRef<HTMLButtonElement>(null);
  const itemRefs = useRef<(HTMLButtonElement | null)[]>([]);

  const close = useCallback(() => {
    setOpen(false);
    setConfirming(false);
    // Single place that hands focus back once a surface is dismissed.
    triggerRef.current?.focus();
  }, []);

  // Move focus into whichever surface just opened.
  useEffect(() => {
    if (!open) return;
    const idx = mode === null ? 0 : OPTIONS.indexOf(mode);
    itemRefs.current[idx]?.focus();
  }, [open, mode]);

  useEffect(() => {
    if (confirming) cancelRef.current?.focus();
  }, [confirming]);

  const isYolo = mode === "yolo";
  // An unknown mode (no thread / failed lookup) must not masquerade as "Normal".
  const label = mode === null ? t("ui.mode.unknown") : modeLabel(mode, t);

  const choose = (next: ThreadMode) => {
    if (next === mode) {
      setOpen(false);
      return;
    }
    if (next === "yolo") {
      setOpen(false);
      setConfirming(true);
      return;
    }
    setOpen(false);
    onChange("normal");
  };

  const moveFocus = (dir: 1 | -1) => {
    const items = itemRefs.current.filter(
      (el): el is HTMLButtonElement => el != null,
    );
    if (items.length === 0) return;
    const current = items.findIndex((el) => el === document.activeElement);
    const base = current === -1 ? (dir === 1 ? -1 : 0) : current;
    const next = (base + dir + items.length) % items.length;
    items[next]?.focus();
  };

  const onMenuKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      moveFocus(1);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      moveFocus(-1);
    } else if (e.key === "Tab") {
      // Dismiss, then let focus move on naturally.
      close();
    }
  };

  return (
    <div className="relative inline-block">
      <button
        ref={triggerRef}
        type="button"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={t("ui.mode.aria", {
          mode: mode === null ? t("ui.mode.unknownValue") : modeLabel(mode, t),
        })}
        disabled={disabled}
        onClick={() => {
          if (!confirming) setOpen((v) => !v);
        }}
        className={`rounded-full border px-2 py-0.5 text-xs font-medium disabled:opacity-50 ${
          isYolo
            ? "border-red-600 bg-red-600 text-white hover:bg-red-500"
            : "border-line-strong text-fg-muted hover:bg-raised"
        }`}
      >
        {label}
      </button>

      {/* 下拉与确认弹层各自的 Escape 关闭都由原语负责（onClose=close 含回焦）。 */}
      <Popover open={open && !confirming} onClose={close}>
        <div
          role="menu"
          onKeyDown={onMenuKeyDown}
          className="absolute bottom-full left-0 z-20 mb-1 rounded-md border border-line-strong bg-raised py-1 shadow-xl"
        >
          {OPTIONS.map((m, i) => (
            <button
              key={m}
              ref={(el) => {
                itemRefs.current[i] = el;
              }}
              type="button"
              role="menuitemradio"
              aria-checked={m === mode}
              onClick={() => choose(m)}
              className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
            >
              <span className="w-3 text-fg-muted">{m === mode ? "✓" : ""}</span>
              {modeLabel(m, t)}
            </button>
          ))}
        </div>
      </Popover>

      <Modal
        open={confirming}
        onClose={close}
        overlayClassName="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
        panelClassName="w-full max-w-md rounded-lg border border-line-strong bg-panel p-4 shadow-xl"
        labelledBy={headingId}
      >
        <h2 id={headingId} className="mb-2 text-sm font-semibold text-fg">
          {t("ui.mode.confirmTitle")}
        </h2>
        <ul className="mb-4 list-disc space-y-1 pl-5 text-xs text-fg-muted">
          <li>{t("ui.mode.confirmSkip")}</li>
          <li>{t("ui.mode.confirmSandbox")}</li>
          <li>{t("ui.mode.confirmBlacklist")}</li>
        </ul>
        <div className="flex justify-end gap-2">
          <button
            ref={cancelRef}
            type="button"
            onClick={close}
            className="rounded-md border border-line-strong px-3 py-1.5 text-sm text-fg hover:bg-raised"
          >
            {t("ui.mode.cancel")}
          </button>
          <button
            type="button"
            onClick={() => {
              close();
              onChange("yolo");
            }}
            className="rounded-md bg-red-600 px-3 py-1.5 text-sm font-medium text-white hover:bg-red-500"
          >
            {t("ui.mode.confirm")}
          </button>
        </div>
      </Modal>
    </div>
  );
}
