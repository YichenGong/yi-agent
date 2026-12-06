import { useEffect, useMemo, useRef, useState } from "react";
import { useI18n } from "../lib/i18n";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import {
  pickNextMarqueeCursor,
  splitReasoningLines,
} from "../lib/reasoningMarquee";
import { supportsWaapi } from "../lib/spinPhase";
import { useSpinPhase } from "../lib/useSpinPhase";

/** 单次向上翻页时长（ms）：干脆紧凑，形成「字跳得很快」的节奏感。 */
const FLIP_DURATION_MS = 110;

/** 兜底落地超时（ms）：防隐藏标签页或跳帧导致 `transitionend` 不触发。 */
const FLIP_FALLBACK_MS = FLIP_DURATION_MS + 50;

/** 上下边缘渐隐遮罩：让顶出顶部与滑入底部的文字自然淡入淡出。 */
const MARQUEE_MASK =
  "linear-gradient(to bottom, transparent 0%, black 18%, black 82%, transparent 100%)";

/**
 * 折叠态 CoT 思考块。
 *
 * - 思考进行中（`streaming === true`）且默认折叠时：单行内联展示 10px 细环旋转标 +
 *   「思考」 + 竖分隔 + 单行纵向快翻走马灯（`1lh` 高，上下渐隐遮罩）。
 * - 思考结束（`streaming === false`）且折叠时：静默收拢回极简 `▸ 思考`，单行高度不变，
 *   零垂直布局抖动。
 * - 点击整条头部随时展开/收起完整思考正文；展开时隐藏单行快翻窗，避免内容重复。
 */
export function ReasoningBlock({
  text,
  redacted = false,
  streaming = false,
}: {
  text: string;
  redacted?: boolean;
  streaming?: boolean;
}) {
  const { t } = useI18n();
  const [expanded, setExpanded] = useState(false);

  const lines = useMemo(
    () => (streaming && !redacted && !expanded ? splitReasoningLines(text) : []),
    [streaming, redacted, expanded, text],
  );
  const showMarquee = streaming && !redacted && !expanded && lines.length > 0;

  const [cursor, setCursor] = useState(() => Math.max(0, lines.length - 1));
  const [phase, setPhase] = useState<"idle" | "moving">("idle");
  const [nextIndex, setNextIndex] = useState(0);

  const spinnerRef = useRef<HTMLSpanElement>(null);
  const reduced = prefersReducedMotion();
  useSpinPhase(spinnerRef, streaming && !reduced);

  // 走马灯隐藏（收拢或展开）时复位阶段，避免下次再显示时卡在半截 moving。
  useEffect(() => {
    if (!showMarquee) {
      setPhase("idle");
      return;
    }
    setCursor((prev) => {
      if (lines.length === 0) return 0;
      return prev >= lines.length ? lines.length - 1 : prev;
    });
  }, [showMarquee, lines.length]);

  // 有新行顶出来时启动一次 110ms 上滑翻页（reduced-motion 直接跳到最新行）。
  useEffect(() => {
    if (!showMarquee || phase !== "idle") return;
    const last = lines.length - 1;
    if (last <= cursor) return;
    if (prefersReducedMotion()) {
      setCursor(last);
      return;
    }
    setNextIndex(pickNextMarqueeCursor(cursor, lines.length));
    setPhase("moving");
  }, [showMarquee, phase, cursor, lines.length]);

  // 兜底定时器：确保隐藏 tab / jsdom 等不触发 transitionend 的环境也能正常落地。
  useEffect(() => {
    if (phase !== "moving") return;
    const timer = setTimeout(() => {
      setCursor(nextIndex);
      setPhase("idle");
    }, FLIP_FALLBACK_MS);
    return () => clearTimeout(timer);
  }, [phase, nextIndex]);

  const finishFlip = () => {
    if (phase !== "moving") return;
    setCursor(nextIndex);
    setPhase("idle");
  };

  const safeCursor = lines.length > 0 ? Math.min(cursor, lines.length - 1) : 0;
  const safeNext = lines.length > 0 ? Math.min(nextIndex, lines.length - 1) : 0;
  const trackRows =
    phase === "moving" ? [lines[safeCursor], lines[safeNext]] : [lines[safeCursor] ?? ""];

  return (
    <div
      data-testid="reasoning-block"
      className={
        showMarquee
          ? "my-1 max-w-[min(100%,34rem)] self-start rounded-md border border-line px-2 py-1 text-xs text-fg-subtle"
          : "my-1 self-start rounded-md border border-line px-2 py-1 text-xs text-fg-subtle"
      }
    >
      <button
        type="button"
        aria-expanded={expanded}
        onClick={() => {
          setExpanded((wasExpanded) => {
            const nextExpanded = !wasExpanded;
            // 从展开切回折叠时直接定位到最新行，避免从第 0 行重播。
            if (!nextExpanded && streaming && !redacted) {
              const currentLines = splitReasoningLines(text);
              setCursor(Math.max(0, currentLines.length - 1));
              setPhase("idle");
            }
            return nextExpanded;
          });
        }}
        className="flex w-full max-w-full items-center gap-1.5 text-left font-medium hover:text-fg-muted"
      >
        <span aria-hidden="true" className="shrink-0">
          {expanded ? "▾" : "▸"}
        </span>
        {streaming && (
          <span
            ref={spinnerRef}
            aria-hidden="true"
            data-reasoning-spinner=""
            className={[
              "size-2.5 shrink-0 rounded-full border-[1.5px] border-line-strong border-t-fg-muted",
              !reduced && !supportsWaapi() ? "motion-safe:animate-spin" : "",
            ]
              .filter(Boolean)
              .join(" ")}
          />
        )}
        <span className="shrink-0">{t("tool.reasoning.label")}</span>
        {showMarquee && (
          <>
            <span
              aria-hidden="true"
              className="h-[0.85em] w-px shrink-0 bg-line-strong/60"
            />
            <span
              aria-hidden="true"
              data-reasoning-marquee=""
              className="relative min-w-0 flex-1 overflow-hidden font-normal text-fg-faint"
              style={{
                height: "1lh",
                maskImage: MARQUEE_MASK,
                WebkitMaskImage: MARQUEE_MASK,
              }}
            >
              <span
                data-reasoning-track=""
                className="block"
                style={{
                  transform: phase === "moving" ? "translateY(-1lh)" : "translateY(0px)",
                  transition:
                    reduced || phase !== "moving"
                      ? "none"
                      : `transform ${FLIP_DURATION_MS}ms ease-out`,
                }}
                onTransitionEnd={phase === "moving" ? finishFlip : undefined}
              >
                {trackRows.map((row, idx) => (
                  <span
                    key={`${safeCursor}-${idx}`}
                    className="block truncate whitespace-nowrap"
                    style={{ height: "1lh" }}
                  >
                    {row}
                  </span>
                ))}
              </span>
            </span>
          </>
        )}
      </button>
      {expanded && (
        <div className="mt-1 whitespace-pre-wrap">
          {redacted
            ? t("tool.reasoning.redacted")
            : text !== ""
              ? text
              : t("tool.reasoning.empty")}
        </div>
      )}
    </div>
  );
}
