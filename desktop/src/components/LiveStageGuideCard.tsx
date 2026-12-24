import { useEffect, useRef, useState } from "react";
import { useI18n, type MessageKey } from "../lib/i18n";

export interface LiveStageGuideCardProps {
  onDismiss: () => void;
}

const STEPS: Array<{ num: number; titleKey: MessageKey; bodyKey: MessageKey }> = [
  {
    num: 1,
    titleKey: "app.preview.guide.step1Title",
    bodyKey: "app.preview.guide.step1Body",
  },
  {
    num: 2,
    titleKey: "app.preview.guide.step2Title",
    bodyKey: "app.preview.guide.step2Body",
  },
  {
    num: 3,
    titleKey: "app.preview.guide.step3Title",
    bodyKey: "app.preview.guide.step3Body",
  },
];

export function LiveStageGuideCard({ onDismiss }: LiveStageGuideCardProps) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        clearTimeout(timerRef.current);
      }
    };
  }, []);

  const promptText = t("app.preview.guide.promptText");

  const handleCopy = () => {
    const clipboard = typeof navigator !== "undefined" ? navigator.clipboard : undefined;
    if (!clipboard?.writeText) return;
    void clipboard
      .writeText(promptText)
      .then(() => {
        setCopied(true);
        if (timerRef.current !== null) clearTimeout(timerRef.current);
        timerRef.current = setTimeout(() => {
          setCopied(false);
          timerRef.current = null;
        }, 1500);
      })
      .catch(() => {});
  };

  return (
    <section
      data-testid="live-stage-guide-card"
      role="region"
      aria-label={t("app.preview.guide.title")}
      className="border-b border-line bg-surface px-2.5 py-2 text-xs text-fg"
    >
      <div className="flex flex-col gap-2 rounded-lg border border-line bg-raised/60 p-2.5">
        <div className="flex items-center justify-between gap-2">
          <span className="font-medium text-fg">{t("app.preview.guide.title")}</span>
          <button
            type="button"
            data-testid="live-stage-guide-close"
            aria-label={t("app.preview.guide.close")}
            title={t("app.preview.guide.close")}
            onClick={onDismiss}
            className="shrink-0 rounded px-1 py-0.5 text-[11px] text-fg-subtle hover:bg-panel hover:text-fg"
          >
            <span aria-hidden="true">✕</span>
          </button>
        </div>

        <ol className="flex flex-col gap-1.5">
          {STEPS.map((step) => (
            <li key={step.num} className="flex items-start gap-2">
              <span
                aria-hidden="true"
                className="mt-0.5 flex size-4 shrink-0 items-center justify-center rounded-full border border-line bg-panel font-mono text-[10px] text-fg-muted"
              >
                {step.num}
              </span>
              <div className="min-w-0 flex-1 leading-relaxed">
                <div className="text-[11px] font-medium text-fg">{t(step.titleKey)}</div>
                <div className="text-[10px] text-fg-subtle">{t(step.bodyKey)}</div>
              </div>
            </li>
          ))}
        </ol>

        <div className="rounded border border-line bg-panel p-2">
          <div className="mb-1 flex items-center justify-between gap-2">
            <span className="text-[10px] text-fg-subtle">
              {t("app.preview.guide.promptLabel")}
            </span>
            <button
              type="button"
              data-testid="live-stage-guide-copy"
              onClick={handleCopy}
              className="shrink-0 rounded border border-line bg-surface px-1.5 py-0.5 text-[10px] text-fg-muted hover:text-fg"
            >
              {copied ? t("app.preview.guide.copied") : t("app.preview.guide.copy")}
            </button>
          </div>
          <p
            data-testid="live-stage-guide-prompt"
            className="select-all text-[11px] leading-relaxed text-fg-muted"
          >
            {promptText}
          </p>
        </div>

        <div className="flex justify-end">
          <button
            type="button"
            data-testid="live-stage-guide-dismiss"
            onClick={onDismiss}
            className="rounded border border-line-strong bg-panel px-2.5 py-1 text-[11px] font-medium text-fg hover:bg-surface"
          >
            {t("app.preview.guide.gotIt")}
          </button>
        </div>
      </div>
    </section>
  );
}
