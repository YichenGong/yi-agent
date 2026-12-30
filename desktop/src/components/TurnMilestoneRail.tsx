import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type FocusEvent,
  type KeyboardEvent,
  type MouseEvent,
  type ReactElement,
  type RefObject,
} from "react";
import { formatWorkDuration } from "../lib/formatDuration";
import { useI18n } from "../lib/i18n";
import {
  RAIL_TICK_STRIDE_PX,
  computeTickWaveWeight,
  computeTickWidthPx,
  findNearestTickIndex,
} from "../lib/railProximity";
import { sampleRailIndices, type TurnMilestone } from "../lib/turnMilestones";

export const MIN_RAIL_SLACK_PX = 48;
export const MAX_RAIL_TICKS = 32;
const HOVER_CLOSE_DELAY_MS = 140;
/** 视口上沿往下 24px 内的行视为「刚滚出视口」，不参与活跃轮次判定。 */
const VISIBLE_EDGE_PX = 24;
/** ref 晚挂载时最多轮询的帧数（约 0.5s），避免无限 rAF 循环。 */
const MAX_SCROLLER_ATTACH_RETRIES = 30;

export interface TurnMilestoneRailProps {
  milestones: ReadonlyArray<TurnMilestone>;
  scrollerRef: RefObject<HTMLDivElement | null>;
  isMobile: boolean;
  hasOlder?: boolean;
  onJump: (milestone: TurnMilestone) => void;
  /** 仅单测覆盖实测左侧空白宽度；生产环境由 ResizeObserver 实时测量 */
  leftSlackOverride?: number;
}

function formatClockTime(epochMs: number): string {
  const date = new Date(epochMs);
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

/**
 * 找出当前视口对应的轮次 id（spec §3.4）：
 * - 取第一个 `bottom > scrollerTop + 24` 的 `[data-item-index]` 行作为 `visibleIndex`；
 * - 在 `milestones` 中二分找 `index <= visibleIndex` 的最后一条；
 * - 找不到可见行，或所有里程碑都排在可见行之后时，回退第一条 milestone。
 */
function findActiveMilestoneId(
  scroller: HTMLDivElement,
  milestones: ReadonlyArray<TurnMilestone>,
): string | null {
  if (milestones.length === 0) return null;
  const scrollerTop = scroller.getBoundingClientRect().top;
  const rows = scroller.querySelectorAll<HTMLElement>("[data-item-index]");
  let visibleIndex: number | null = null;
  for (const row of Array.from(rows)) {
    const rect = row.getBoundingClientRect();
    if (rect.bottom > scrollerTop + VISIBLE_EDGE_PX) {
      const parsed = Number(row.getAttribute("data-item-index"));
      if (Number.isFinite(parsed)) {
        visibleIndex = parsed;
        break;
      }
    }
  }
  // 找不到可见行（如滚在第一条用户消息之前）：回退第一条（spec §3.4）。
  if (visibleIndex === null) return milestones[0].id;

  let lo = 0;
  let hi = milestones.length - 1;
  let found = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (milestones[mid].index <= visibleIndex) {
      found = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  return found >= 0 ? milestones[found].id : milestones[0].id;
}

/** 优先用实测刻度列表高度推导步长，测不到布局时回退到设计步长。 */
function resolveStridePx(ticksEl: HTMLDivElement | null, tickCount: number): number {
  if (ticksEl !== null && tickCount > 0) {
    const height = ticksEl.getBoundingClientRect().height;
    if (height > 0) return height / tickCount;
  }
  return RAIL_TICK_STRIDE_PX;
}

/** 订阅 `prefers-reduced-motion: reduce`；环境不支持 matchMedia 时按未开启处理。 */
function usePrefersReducedMotion(): boolean {
  const [reduced, setReduced] = useState<boolean>(() =>
    typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-reduced-motion: reduce)").matches
      : false,
  );
  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const mq = window.matchMedia("(prefers-reduced-motion: reduce)");
    setReduced(mq.matches);
    const onChange = (e: MediaQueryListEvent) => setReduced(e.matches);
    mq.addEventListener?.("change", onChange);
    return () => mq.removeEventListener?.("change", onChange);
  }, []);
  return reduced;
}

/** 按属性值逐个比对，避免 id 里的引号/反斜杠破坏选择器（jsdom 也没有 CSS.escape）。 */
function findByMilestoneAttr(
  root: ParentNode,
  attr: string,
  id: string,
): HTMLElement | undefined {
  return Array.from(root.querySelectorAll<HTMLElement>(`[${attr}]`)).find(
    (el) => el.getAttribute(attr) === id,
  );
}

/**
 * 解析 `scrollerRef.current`：挂载时 ref 尚为空（DOM 节点晚挂载）时用有界 rAF 轮询等待
 * 节点出现；命中后触发一次重渲染，让依赖 scroller 的测量 / 滚动追踪副作用重跑。
 * 轮询在卸载或依赖变化时取消，最多 `MAX_SCROLLER_ATTACH_RETRIES` 帧。
 */
function useScrollerElement(scrollerRef: RefObject<HTMLDivElement | null>): HTMLDivElement | null {
  const attached = scrollerRef.current;
  const [resolved, setResolved] = useState<HTMLDivElement | null>(attached);

  useEffect(() => {
    const current = scrollerRef.current;
    if (current !== null) {
      if (current !== resolved) setResolved(current);
      return;
    }
    let cancelled = false;
    let frameId: number | null = null;
    let attempts = 0;
    const poll = () => {
      frameId = null;
      if (cancelled) return;
      const el = scrollerRef.current;
      if (el !== null) {
        setResolved(el);
        return;
      }
      if (attempts < MAX_SCROLLER_ATTACH_RETRIES) {
        attempts += 1;
        frameId = window.requestAnimationFrame(poll);
      }
    };
    frameId = window.requestAnimationFrame(poll);
    return () => {
      cancelled = true;
      if (frameId !== null) window.cancelAnimationFrame(frameId);
    };
  }, [scrollerRef, attached, resolved]);

  return attached ?? resolved;
}

export function TurnMilestoneRail({
  milestones,
  scrollerRef,
  isMobile,
  hasOlder = false,
  onJump,
  leftSlackOverride,
}: TurnMilestoneRailProps): ReactElement | null {
  const { t, locale } = useI18n();
  const [measuredSlack, setMeasuredSlack] = useState<number>(0);
  const [open, setOpen] = useState(false);
  const [activeId, setActiveId] = useState<string | null>(null);
  const closeTimerRef = useRef<number | null>(null);
  const navRef = useRef<HTMLElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const ticksRef = useRef<HTMLDivElement | null>(null);
  const seenIdsRef = useRef<ReadonlySet<string>>(new Set());
  /** 上一次渲染的预选项 id：用于区分「释放预选」与「重新定位」。 */
  const lastPreviewedIdRef = useRef<string | null>(null);
  const scrollerEl = useScrollerElement(scrollerRef);
  const [pointerY, setPointerY] = useState<number | null>(null);
  const [focusedTickIndex, setFocusedTickIndex] = useState<number | null>(null);
  const reducedMotion = usePrefersReducedMotion();

  const leftSlack = leftSlackOverride ?? measuredSlack;

  // §3.2：观测 scroller 与居中内容列的几何，计算左侧可用空白宽度。
  useEffect(() => {
    if (leftSlackOverride !== undefined || isMobile) return;
    const scroller = scrollerEl;
    if (scroller === null) return;

    const measure = () => {
      const content = scroller.querySelector<HTMLElement>("[data-transcript-content]");
      if (content === null) {
        setMeasuredSlack(0);
        return;
      }
      const scrollerRect = scroller.getBoundingClientRect();
      const contentRect = content.getBoundingClientRect();
      setMeasuredSlack(Math.max(0, Math.floor(contentRect.left - scrollerRect.left)));
    };

    measure();
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(measure);
      observer.observe(scroller);
      const content = scroller.querySelector<HTMLElement>("[data-transcript-content]");
      if (content !== null) observer.observe(content);
    }
    window.addEventListener("resize", measure, { passive: true });
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, [scrollerEl, isMobile, leftSlackOverride, milestones.length]);

  // §3.4：passive scroll + rAF 节流追踪当前视口所处轮次。
  useEffect(() => {
    const scroller = scrollerEl;
    if (scroller === null || milestones.length === 0) {
      setActiveId(null);
      return;
    }

    let frameId: number | null = null;
    const update = () => {
      frameId = null;
      setActiveId(findActiveMilestoneId(scroller, milestones));
    };
    update();

    const onScroll = () => {
      if (frameId === null) {
        frameId = window.requestAnimationFrame(update);
      }
    };
    scroller.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      scroller.removeEventListener("scroll", onScroll);
      if (frameId !== null) window.cancelAnimationFrame(frameId);
    };
  }, [scrollerEl, milestones]);

  // §4：切换会话（新旧里程碑 id 完全无交集）时自动收起浮层；同一会话追加轮次保持展开。
  useEffect(() => {
    if (milestones.length === 0) return;
    const ids = new Set(milestones.map((m) => m.id));
    const prev = seenIdsRef.current;
    let overlaps = prev.size === 0;
    for (const id of ids) {
      if (prev.has(id)) {
        overlaps = true;
        break;
      }
    }
    if (!overlaps) {
      setOpen(false);
      setPointerY(null);
      setFocusedTickIndex(null);
    }
    seenIdsRef.current = ids;
  }, [milestones]);

  // 卸载时清理悬停延迟关闭定时器。
  useEffect(() => {
    return () => {
      if (closeTimerRef.current !== null) {
        window.clearTimeout(closeTimerRef.current);
      }
    };
  }, []);

  const activeOrdinalIndex = useMemo(() => {
    if (activeId === null) return null;
    const idx = milestones.findIndex((m) => m.id === activeId);
    return idx >= 0 ? idx : null;
  }, [milestones, activeId]);

  const sampledIndices = useMemo(
    () => sampleRailIndices(milestones.length, MAX_RAIL_TICKS, activeOrdinalIndex),
    [milestones.length, activeOrdinalIndex],
  );

  // 就近吸附 / 键盘聚焦的刻度：既要驱动左侧刻度状态，也要同步右侧浮层预选与滚入视野。
  // 放在提前 return 之前，保证后续 useLayoutEffect 能安全依赖（不破坏 Hooks 顺序）。
  const stridePx = resolveStridePx(ticksRef.current, sampledIndices.length);
  const nearestTickIndex =
    pointerY !== null
      ? findNearestTickIndex(pointerY, sampledIndices.length, stridePx)
      : focusedTickIndex !== null && focusedTickIndex < sampledIndices.length
        ? focusedTickIndex
        : null;
  const previewedMilestoneId =
    nearestTickIndex !== null && sampledIndices[nearestTickIndex] !== undefined
      ? (milestones[sampledIndices[nearestTickIndex]]?.id ?? null)
      : null;

  // §3.3.1：浮层打开时把内部列表滚到当前预选项（其次活跃项，无则最新项）。
  // 只写浮层列表自身的 scrollTop，绝不触碰 transcript scroller。
  useLayoutEffect(() => {
    const previousPreviewedId = lastPreviewedIdRef.current;
    lastPreviewedIdRef.current = previewedMilestoneId;
    if (!open) return;
    // 交还控制权给浮层（mouseenter 浮层 / 离开轨道）只是释放预选，
    // 不应把列表重新滚回 active/latest，否则用户刚定位到的项会滚出视野。
    if (previousPreviewedId !== null && previewedMilestoneId === null) return;
    const list = listRef.current;
    if (list === null) return;
    const latest = milestones.length > 0 ? milestones[milestones.length - 1] : undefined;
    const targetId = previewedMilestoneId ?? activeId ?? latest?.id;
    if (targetId === undefined) return;
    const item = findByMilestoneAttr(list, "data-turn-milestone-item", targetId);
    if (item === undefined) return;
    const viewHeight = list.clientHeight;
    if (viewHeight <= 0) return;
    const top = item.offsetTop;
    const bottom = top + item.offsetHeight;
    if (bottom > list.scrollTop + viewHeight) {
      list.scrollTop = bottom - viewHeight;
    } else if (top < list.scrollTop) {
      list.scrollTop = top;
    }
  }, [open, previewedMilestoneId, activeId, milestones]);

  const clearCloseTimer = useCallback(() => {
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
  }, []);

  const handleOpen = useCallback(() => {
    clearCloseTimer();
    setOpen(true);
  }, [clearCloseTimer]);

  const handleScheduleClose = useCallback(() => {
    clearCloseTimer();
    closeTimerRef.current = window.setTimeout(() => {
      closeTimerRef.current = null;
      setOpen(false);
      setPointerY(null);
      setFocusedTickIndex(null);
    }, HOVER_CLOSE_DELAY_MS);
  }, [clearCloseTimer]);

  const handleBlur = useCallback(
    (e: FocusEvent<HTMLElement>) => {
      const nav = navRef.current;
      if (nav !== null && e.relatedTarget instanceof Node && nav.contains(e.relatedTarget)) {
        return;
      }
      clearCloseTimer();
      setOpen(false);
      setPointerY(null);
      setFocusedTickIndex(null);
    },
    [clearCloseTimer],
  );

  const handleKeyDown = useCallback(
    (e: KeyboardEvent<HTMLElement>) => {
      if (e.key === "Escape") {
        clearCloseTimer();
        setOpen(false);
        setPointerY(null);
        setFocusedTickIndex(null);
      }
    },
    [clearCloseTimer],
  );

  const handleSelect = useCallback(
    (milestone: TurnMilestone, options?: { closePopover?: boolean }) => {
      clearCloseTimer();
      if (options?.closePopover) {
        setOpen(false);
        setPointerY(null);
        setFocusedTickIndex(null);
      }
      onJump(milestone);
    },
    [clearCloseTimer, onJump],
  );

  /** 指针相对 `[data-turn-milestone-ticks]` 顶部的纵向偏移；未挂载时返回 null。 */
  const resolvePointerY = useCallback((clientY: number): number | null => {
    const ticksEl = ticksRef.current;
    if (ticksEl === null) return null;
    return clientY - ticksEl.getBoundingClientRect().top;
  }, []);

  const handleTrackMouseMove = useCallback(
    (e: MouseEvent<HTMLDivElement>) => {
      const y = resolvePointerY(e.clientY);
      if (y === null) return;
      handleOpen();
      setPointerY(y);
      setFocusedTickIndex(null);
    },
    [resolvePointerY, handleOpen],
  );

  const handleTrackMouseLeave = useCallback(() => {
    setPointerY(null);
  }, []);

  // 点击轨道任意位置（刻度间隙、上下内边距）都就近吸附到某一轮，消除命中死区。
  const handleTrackClick = useCallback(
    (e: MouseEvent<HTMLDivElement>) => {
      const y = resolvePointerY(e.clientY);
      if (y === null) return;
      const tickCount = sampledIndices.length;
      const stride = resolveStridePx(ticksRef.current, tickCount);
      const nearest = findNearestTickIndex(y, tickCount, stride);
      if (nearest === null) return;
      const milestone = milestones[sampledIndices[nearest]];
      if (milestone === undefined) return;
      handleSelect(milestone);
    },
    [resolvePointerY, sampledIndices, milestones, handleSelect],
  );

  if (isMobile || milestones.length === 0 || leftSlack < MIN_RAIL_SLACK_PX) {
    return null;
  }

  const latest = milestones[milestones.length - 1];
  const railLeftPx = Math.max(8, Math.min(Math.floor(leftSlack / 2) - 10, leftSlack - 28));

  return (
    <div
      className="pointer-events-none absolute inset-y-3 left-0 z-[15] flex items-center"
      style={{ paddingLeft: `${railLeftPx}px` }}
    >
      <nav
        ref={navRef}
        aria-label={t("chat.milestones.navAria")}
        data-turn-milestone-rail=""
        onMouseEnter={handleOpen}
        onMouseLeave={handleScheduleClose}
        onFocus={handleOpen}
        onBlur={handleBlur}
        onKeyDown={handleKeyDown}
        className="pointer-events-auto relative flex max-h-[65%] items-center"
      >
        {/* 默认收起态：极简竖向刻度轨道，最多 MAX_RAIL_TICKS 个抽样刻度 */}
        <div
          data-turn-milestone-track=""
          onMouseMove={handleTrackMouseMove}
          onMouseLeave={handleTrackMouseLeave}
          onClick={handleTrackClick}
          className="cursor-pointer rounded-full px-1.5 py-2"
        >
          <div ref={ticksRef} data-turn-milestone-ticks="" className="flex w-6 flex-col items-start">
            {sampledIndices.map((idx, tickPos) => {
              const m = milestones[idx];
              const isActive = m.id === activeId;
              const isNearest = nearestTickIndex === tickPos;
              const waveWeight =
                pointerY !== null ? computeTickWaveWeight(pointerY, tickPos, stridePx) : 0;
              const widthPx = computeTickWidthPx({
                isActive,
                isLatest: m.isLatest,
                waveWeight,
                isNearest,
                reducedMotion,
              });
              const previewText = m.preview || t("chat.milestones.attachmentFallback");
              const colorClass = isNearest
                ? m.isLatest
                  ? "bg-blue-500"
                  : "bg-fg"
                : !reducedMotion && waveWeight >= 0.25
                  ? isActive
                    ? "bg-fg"
                    : m.isLatest
                      ? "bg-blue-500/90"
                      : "bg-fg-muted"
                  : isActive
                    ? "bg-fg"
                    : m.isLatest
                      ? "bg-blue-500/80"
                      : "bg-fg-faint/55";
              const transitionClass =
                pointerY !== null
                  ? "transition-colors duration-100 motion-reduce:transition-none"
                  : "transition-[width,background-color] duration-150 ease-out motion-reduce:transition-none";
              return (
                <button
                  key={m.id}
                  type="button"
                  data-turn-milestone-tick={m.id}
                  data-turn-milestone-nearest={isNearest ? "true" : undefined}
                  aria-label={t("chat.milestones.itemAria", {
                    ordinal: m.ordinal,
                    preview: previewText,
                  })}
                  aria-current={isActive ? "location" : undefined}
                  onFocus={() => setFocusedTickIndex(tickPos)}
                  onClick={(e) => {
                    e.stopPropagation();
                    handleSelect(m);
                  }}
                  className="flex h-4 w-full items-center focus:outline-none"
                >
                  <span
                    aria-hidden="true"
                    style={{ width: `${widthPx}px` }}
                    className={["block h-0.5 rounded-full", colorClass, transitionClass].join(" ")}
                  />
                </button>
              );
            })}
          </div>
        </div>

        {/* 悬浮 / 聚焦展开态：紧贴轨道右侧的关键信息浮层 */}
        {open && (
          <div
            data-turn-milestone-popover=""
            onMouseEnter={() => {
              setPointerY(null);
              setFocusedTickIndex(null);
            }}
            className="absolute left-full top-1/2 ml-2 flex max-h-[360px] w-64 -translate-y-1/2 flex-col rounded-lg border border-line-strong bg-panel/95 p-2 shadow-lg backdrop-blur-sm"
          >
            <div className="mb-1.5 flex items-center justify-between gap-2 border-b border-line pb-1.5">
              <span className="truncate text-xs font-medium text-fg-muted">
                {t("chat.milestones.header", { count: milestones.length })}
              </span>
              <button
                type="button"
                aria-label={t("chat.milestones.jumpLatestAria")}
                onClick={() => handleSelect(latest, { closePopover: true })}
                className="shrink-0 rounded border border-line bg-raised/70 px-1.5 py-0.5 text-[11px] font-medium text-blue-500 transition-colors hover:bg-raised"
              >
                {t("chat.milestones.jumpLatest")}
              </button>
            </div>

            {hasOlder && (
              <div className="mb-1 px-1.5 text-[11px] text-fg-faint">
                {t("chat.milestones.olderHint")}
              </div>
            )}

            <div
              ref={listRef}
              data-turn-milestone-list=""
              className="relative flex max-h-[360px] min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto"
            >
              {milestones.map((m) => {
                const isActive = m.id === activeId;
                const isPreviewed = m.id === previewedMilestoneId;
                const previewText = m.preview || t("chat.milestones.attachmentFallback");
                const meta =
                  m.durationMs !== null
                    ? formatWorkDuration(m.durationMs, locale)
                    : m.startedAt !== null
                      ? formatClockTime(m.startedAt)
                      : null;
                return (
                  <button
                    key={m.id}
                    type="button"
                    data-turn-milestone-item={m.id}
                    data-turn-milestone-previewed={isPreviewed ? "true" : undefined}
                    aria-current={isActive ? "location" : undefined}
                    onClick={() => handleSelect(m, { closePopover: true })}
                    className={[
                      "flex w-full shrink-0 items-center gap-1.5 rounded-md px-2 py-1 text-left text-xs transition-colors",
                      isPreviewed
                        ? "bg-raised/90 text-fg ring-1 ring-inset ring-line-strong"
                        : isActive
                          ? "bg-raised text-fg"
                          : "text-fg-muted hover:bg-raised/60 hover:text-fg",
                    ].join(" ")}
                  >
                    {isActive && (
                      <span
                        aria-hidden="true"
                        className="h-3 w-0.5 shrink-0 rounded-full bg-blue-500"
                      />
                    )}
                    <span className="shrink-0 font-mono text-[11px] text-fg-faint">
                      #{m.ordinal}
                    </span>
                    <span className="min-w-0 flex-1 truncate">{previewText}</span>
                    {m.isLatest && (
                      <span className="shrink-0 rounded bg-blue-500/15 px-1 py-px text-[10px] font-medium text-blue-500">
                        {t("chat.milestones.latestBadge")}
                      </span>
                    )}
                    {meta !== null && (
                      <span className="shrink-0 text-[10px] text-fg-faint">{meta}</span>
                    )}
                  </button>
                );
              })}
            </div>
          </div>
        )}
      </nav>
    </div>
  );
}
