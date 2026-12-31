import { useEffect, useMemo, useRef, useState } from "react";
import { useI18n } from "../lib/i18n";
import { HighlightText } from "./HighlightText";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import {
  PREVIEW_LINES,
  computeRevealStep,
  sliceHighlightTail,
  wrapReasoningLines,
  type WrappedLine,
} from "../lib/reasoningStream";
import { supportsWaapi } from "../lib/spinPhase";
import { useSpinPhase } from "../lib/useSpinPhase";

/** 满 3 行后新行折出时的整块上推时长（ms）。 */
const PUSH_DURATION_MS = 85;

/** 兜底落地超时（ms）：防隐藏标签页或 jsdom 不触发 `transitionend`。 */
const PUSH_FALLBACK_MS = PUSH_DURATION_MS + 50;

/** 仅顶部雾化渐隐，底部保持 100% 清晰，让当前正在写入的末行锐利可读。 */
const TOP_FOG_MASK =
  "linear-gradient(to bottom, transparent 0%, black 38%, black 100%)";

/**
 * 折叠态 CoT 思考块（三行逐字高速吐出 + 聚光前沿 + 字元微弹入）。
 *
 * - 全站统一「3 行预览 ↔ 展开全文」两态：
 *   - 思考进行中（`streaming === true`）：通过 `requestAnimationFrame` 弹性逐字吐出，
 *     末行叠加聚光前沿、75ms 微弹入（`.cot-char-pop`）与细竖光标；超过 3 行时触发
 *     4 行轨道 `translateY(-1lh)` 顺滑上推并开启顶部雾化遮罩。
 *   - 思考结束（`streaming === false`，含历史对话）：保留最后 3 行静态预览（`text-fg-faint`），
 *     零 `rAF`、零光标、零高度抖动；超过 3 行时保留顶部雾化作为折叠提示。
 *   - 展开态：隐藏 3 行预览窗，仅头部按钮负责收起，正文区可自由框选复制。
 */
export function ReasoningBlock({
  text,
  redacted = false,
  streaming = false,
  query = "",
  searchRevealKey = null,
}: {
  text: string;
  redacted?: boolean;
  streaming?: boolean;
  /** 会话内搜索关键词；非空时在静态预览与展开全文中高亮匹配片段。 */
  query?: string;
  /** 当前搜索命中落在本思考块时的唯一键；每次变化自动展开一次，不阻止用户随后收起。 */
  searchRevealKey?: string | null;
}) {
  const { t } = useI18n();
  const [expanded, setExpanded] = useState(false);
  const [lastRevealKey, setLastRevealKey] = useState<string | null>(null);
  if (searchRevealKey !== lastRevealKey) {
    setLastRevealKey(searchRevealKey);
    if (searchRevealKey && !expanded) setExpanded(true);
  }
  const reduced = prefersReducedMotion();

  const chars = useMemo(() => Array.from(text), [text]);
  const totalChars = chars.length;

  // 挂载时即同步到当前完整文本：历史块零 rAF；流式块从后续新 delta 开始逐字吐出。
  const [reveal, setReveal] = useState<{ count: number; freshFrom: number }>(() => ({
    count: totalChars,
    freshFrom: totalChars,
  }));

  // 追踪「思考刚结束的短暂冲刷」阶段：`streaming` 从 true 切到 false 且仍有未吐完
  // 的字符时，本帧就要继续逐字冲刷（否则会瞬间跳到全文并抹掉光标）。
  const [flushing, setFlushing] = useState(false);
  const [prevStreaming, setPrevStreaming] = useState(streaming);

  // 在渲染期同步感知 `streaming` 翻转（React 官方「props 变化时调整 state」模式）：
  // 同一次渲染内立即重算 `flushing`，避免出现「先 snap 成全量再回退」的一帧闪烁，
  // 也不会与后续 effect 抢跑。历史块首次挂载时 `prevStreaming === streaming`，
  // 不会进入此分支，因而不注册任何 rAF。
  if (prevStreaming !== streaming) {
    setPrevStreaming(streaming);
    if (streaming || reduced || expanded || redacted || reveal.count >= totalChars) {
      setFlushing(false);
    } else {
      setFlushing(true);
    }
  }

  // 降级模式、已展开或 redacted 时直接对齐末尾，不保留积压。
  // 用函数式更新并在已对齐时返回 `prev`，避免历史块每次挂载多渲染一帧。
  useEffect(() => {
    if (reduced || expanded || redacted || (!streaming && !flushing)) {
      setReveal((prev) =>
        prev.count === totalChars && prev.freshFrom === totalChars
          ? prev
          : { count: totalChars, freshFrom: totalChars },
      );
    }
  }, [reduced, expanded, redacted, streaming, flushing, totalChars]);

  // rAF 驱动的弹性逐字吐出：仅在流式/冲刷且存在积压时运行，零空闲开销。
  const targetCharsRef = useRef(totalChars);
  targetCharsRef.current = totalChars;
  const flushingRef = useRef(flushing);
  flushingRef.current = flushing;
  const revealRef = useRef(reveal);
  revealRef.current = reveal;

  const shouldAnimateChars =
    !reduced && !expanded && !redacted && (streaming || flushing);

  useEffect(() => {
    if (!shouldAnimateChars) return;
    if (reveal.count >= totalChars) {
      if (flushing) setFlushing(false);
      return;
    }

    const frameId = window.requestAnimationFrame(() => {
      // 在回调里直接读取最新游标并算出下一帧，避免把 setState 塞进 `setReveal`
      // 的更新函数（React 19 StrictMode 会把更新函数跑两遍，副作用不应发生其中）。
      const prev = revealRef.current;
      const target = targetCharsRef.current;
      const backlog = target - prev.count;
      if (backlog <= 0) {
        if (flushingRef.current) setFlushing(false);
        return;
      }
      const step = computeRevealStep(backlog, flushingRef.current);
      const nextCount = Math.min(target, prev.count + step);
      const next = { count: nextCount, freshFrom: prev.count };
      revealRef.current = next;
      setReveal(next);
      if (flushingRef.current && nextCount >= target) {
        setFlushing(false);
      }
    });

    return () => window.cancelAnimationFrame(frameId);
  }, [shouldAnimateChars, reveal.count, totalChars, flushing]);

  const effectiveCount = shouldAnimateChars
    ? Math.min(reveal.count, totalChars)
    : totalChars;

  const visibleText = useMemo(() => {
    if (redacted || expanded) return "";
    if (effectiveCount >= totalChars) return text;
    return chars.slice(0, effectiveCount).join("");
  }, [redacted, expanded, effectiveCount, totalChars, text, chars]);

  const lines = useMemo(
    () => (redacted || expanded ? [] : wrapReasoningLines(visibleText)),
    [redacted, expanded, visibleText],
  );

  const showPreview = !redacted && !expanded && lines.length > 0;
  const isActivelyAnimating =
    showPreview && !reduced && (streaming || flushing);

  // 4 行垂直上推轨道状态
  const [windowStart, setWindowStart] = useState(() =>
    Math.max(0, lines.length - PREVIEW_LINES),
  );
  const [scrollPhase, setScrollPhase] = useState<"idle" | "moving">("idle");
  const [nextWindowStart, setNextWindowStart] = useState(0);

  useEffect(() => {
    if (!showPreview) {
      setScrollPhase("idle");
      setWindowStart(0);
      return;
    }
    const maxStart = Math.max(0, lines.length - PREVIEW_LINES);
    if (!isActivelyAnimating) {
      setScrollPhase("idle");
      setWindowStart(maxStart);
      return;
    }
    setWindowStart((prev) => (prev > maxStart ? maxStart : prev));
  }, [showPreview, isActivelyAnimating, lines.length]);

  useEffect(() => {
    if (!showPreview || !isActivelyAnimating || scrollPhase !== "idle") return;
    const maxStart = Math.max(0, lines.length - PREVIEW_LINES);
    if (maxStart <= windowStart) return;
    setNextWindowStart(maxStart);
    setScrollPhase("moving");
  }, [showPreview, isActivelyAnimating, scrollPhase, windowStart, lines.length]);

  useEffect(() => {
    if (scrollPhase !== "moving") return;
    const timer = setTimeout(() => {
      setWindowStart(nextWindowStart);
      setScrollPhase("idle");
    }, PUSH_FALLBACK_MS);
    return () => clearTimeout(timer);
  }, [scrollPhase, nextWindowStart]);

  const finishPush = () => {
    if (scrollPhase !== "moving") return;
    setWindowStart(nextWindowStart);
    setScrollPhase("idle");
  };

  const spinnerRef = useRef<HTMLSpanElement>(null);
  useSpinPhase(spinnerRef, streaming && !reduced);

  const maxStart = Math.max(0, lines.length - PREVIEW_LINES);
  const safeStart = Math.min(windowStart, maxStart);
  const safeNextStart = Math.min(nextWindowStart, maxStart);

  // moving 阶段渲染 4 行：[旧顶行, 新第1行, 新第2行, 新第3行]；idle 阶段渲染当前可见 1–3 行
  const trackRows: WrappedLine[] = useMemo(() => {
    if (!showPreview) return [];
    if (scrollPhase === "moving") {
      const leaving = lines[safeStart];
      const incoming = lines.slice(safeNextStart, safeNextStart + PREVIEW_LINES);
      return leaving ? [leaving, ...incoming] : incoming;
    }
    return lines.slice(safeStart, safeStart + PREVIEW_LINES);
  }, [showPreview, scrollPhase, lines, safeStart, safeNextStart]);

  const hasHiddenLinesAbove =
    lines.length > PREVIEW_LINES || scrollPhase === "moving";

  const handleToggle = () => {
    const nextExpanded = !expanded;
    setExpanded(nextExpanded);
    if (!nextExpanded) {
      // 收起时直接同步到最新文本，避免重播已看过的历史
      setFlushing(false);
      setReveal((prev) =>
        prev.count === totalChars && prev.freshFrom === totalChars
          ? prev
          : { count: totalChars, freshFrom: totalChars },
      );
      const latestLines = redacted ? [] : wrapReasoningLines(text);
      setWindowStart(Math.max(0, latestLines.length - PREVIEW_LINES));
      setScrollPhase("idle");
    }
  };

  // 将全局码点 `freshFrom` 映射到规范化后的行坐标：用当前总规范化长度反推本帧新增量。
  const freshCount = Math.max(0, effectiveCount - reveal.freshFrom);
  const lastLine = lines[lines.length - 1];
  const freshFromNormalized = lastLine
    ? Math.max(0, lastLine.endChar - freshCount)
    : 0;

  const headerContent = (
    <span className="flex w-full max-w-full items-center gap-1.5 text-left font-medium hover:text-fg-muted">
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
    </span>
  );

  const previewViewport = showPreview ? (
    <span
      aria-hidden="true"
      data-reasoning-preview=""
      data-reasoning-masked={hasHiddenLinesAbove ? "true" : "false"}
      className="relative mt-1 block w-full overflow-hidden text-left font-normal text-fg-faint"
      style={{
        height: hasHiddenLinesAbove ? `${PREVIEW_LINES}lh` : undefined,
        maskImage: hasHiddenLinesAbove ? TOP_FOG_MASK : undefined,
        WebkitMaskImage: hasHiddenLinesAbove ? TOP_FOG_MASK : undefined,
      }}
    >
      <span
        data-reasoning-track=""
        className="block"
        style={{
          transform:
            scrollPhase === "moving" ? "translateY(-1lh)" : "translateY(0px)",
          transition:
            reduced || scrollPhase !== "moving"
              ? "none"
              : `transform ${PUSH_DURATION_MS}ms ease-out`,
        }}
        onTransitionEnd={scrollPhase === "moving" ? finishPush : undefined}
      >
        {trackRows.map((row, idx) => {
          const isLastActiveRow =
            isActivelyAnimating && idx === trackRows.length - 1;
          if (!isLastActiveRow) {
            return (
              <span
                key={row.startChar}
                className="block truncate whitespace-nowrap"
                style={{ height: "1lh" }}
              >
                <HighlightText text={row.text} query={query} />
              </span>
            );
          }

          const slices = sliceHighlightTail(row, freshFromNormalized);
          return (
            <span
              key={row.startChar}
              className="block truncate whitespace-nowrap"
              style={{ height: "1lh" }}
            >
              {slices.base}
              {slices.warm && (
                <span className="text-fg-subtle">{slices.warm}</span>
              )}
              {slices.bright && (
                <span className="text-fg-muted">{slices.bright}</span>
              )}
              {slices.fresh.map(({ ch, key }) =>
                ch === " " ? (
                  <span key={key}> </span>
                ) : (
                  <span
                    key={key}
                    data-reasoning-fresh=""
                    className="cot-char-pop text-fg"
                  >
                    {ch}
                  </span>
                ),
              )}
              <span
                aria-hidden="true"
                data-reasoning-cursor=""
                className="ml-px inline-block h-[0.95em] w-[1.5px] align-[-0.12em] bg-fg-muted/80"
              />
            </span>
          );
        })}
      </span>
    </span>
  ) : null;

  return (
    <div
      data-testid="reasoning-block"
      className="my-1 w-full max-w-[min(100%,38rem)] rounded-md border border-line px-2.5 py-1.5 text-xs text-fg-subtle"
    >
      <button
        type="button"
        aria-expanded={expanded}
        onClick={handleToggle}
        className="block w-full max-w-full text-left"
      >
        {headerContent}
        {previewViewport}
      </button>
      {expanded && (
        <div className="mt-1 whitespace-pre-wrap break-words [overflow-wrap:anywhere]">
          {redacted ? (
            t("tool.reasoning.redacted")
          ) : text !== "" ? (
            <HighlightText text={text} query={query} />
          ) : (
            t("tool.reasoning.empty")
          )}
        </div>
      )}
    </div>
  );
}
