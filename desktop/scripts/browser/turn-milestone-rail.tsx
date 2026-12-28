/**
 * Browser-only fixture for the **Turn Milestone Rail** (spec §6.2).
 *
 * No existing fixture renders the rail: it is mounted by `MainLayout` as an
 * `absolute` sibling of `ChatView` inside the transcript container, not inside
 * `ChatView` itself. This fixture reproduces that mounting structure with the
 * real components and the shipped `index.css`:
 *
 *   div.flex.h-screen.flex-col.bg-surface.text-fg       full-viewport shell
 *     div.relative.flex.min-h-0.min-w-0.flex-1.flex-col transcript container
 *       ChatView           (scrollerRef = transcriptRef, 12 user/agent turns)
 *       TurnMilestoneRail  (scrollerRef = transcriptRef, isMobile = false, hasOlder = true)
 *
 * The transcript column is `mx-auto w-full max-w-3xl`, so the fixture sets no
 * width on the shell and lets the viewport drive both regimes:
 *
 *  - 1280px wide -> ~256px left slack (>= MIN_RAIL_SLACK_PX = 48): rail visible,
 *    centred in the slack; focusing a tick (or hovering the nav) opens the popover;
 *  - 420px wide  -> ~16px left slack (< 48): the rail renders `null`.
 *
 * Turn data is fixed: 12 alternating user/agent turns (long enough to scroll),
 * with `turnTimings` filled for most turns, one turn carrying only `startedAt`
 * (clock fallback), two turns missing entirely (no meta), and one attachment-only
 * user message (preview fallback). `window.railProbe` drives the open state and
 * records jumps — see SHOT.md for the hook table.
 */
import { useCallback, useMemo, useRef } from "react";
import { createRoot } from "react-dom/client";

import { ChatView } from "../../src/components/ChatView";
import { TurnMilestoneRail } from "../../src/components/TurnMilestoneRail";
import type { TranscriptWindowApi } from "../../src/hooks/useTranscriptWindow";
import type { Item, TurnTiming } from "../../src/lib/protocol";
import { DEFAULT_LIMITS } from "../../src/lib/transcriptWindow";
import { extractTurnMilestones, type TurnMilestone } from "../../src/lib/turnMilestones";
import "../../src/index.css";

type UserAttachments = NonNullable<Extract<Item, { type: "userMessage" }>["attachments"]>;

interface TurnSeed {
  user: string;
  attachments?: UserAttachments;
  agent: string;
}

const TURNS: ReadonlyArray<TurnSeed> = [
  {
    user:
      "Refactor the transcript scroll controller so it stays pinned to the bottom " +
      "while a turn is streaming, without fighting the user when they scroll up.",
    agent: [
      "I moved the follow decision into the scroll coordinator so there is still exactly one writer for `scrollTop`.",
      "The transcript re-pins to the bottom only when the distance to the end is below the sticky threshold and the user has not scrolled up. A wheel tick upward releases the follow flag immediately; it is re-armed only once the viewport is back within 24px of the bottom and no restore is pending.",
      "Regression test added: stream a delta while the viewport is parked at the top and assert the scroll position does not move.",
    ].join("\n\n"),
  },
  {
    user:
      "Add a browser check for the composer alignment that measures the centred " +
      "column on both wide and narrow viewports.",
    agent: [
      "The check compares `[data-transcript-content]` with the composer card on a 1280px viewport and again after the main column is squeezed by both sidebars.",
      "It re-runs after a viewport resize so a stale measurement cannot hide a regression, and it waits for two animation frames before reading geometry.",
    ].join("\n\n"),
  },
  {
    user: "",
    attachments: [
      {
        name: "design-spec.pdf",
        path: ".yi-agent/attachments/t3/design-spec.pdf",
        mime: "application/pdf",
        size: 184_320,
      },
    ],
    agent: [
      "The attachment arrived without accompanying text, so the milestone preview falls back to the attachment placeholder.",
      "I read the spec and extracted the section on the left-slack threshold: below 48px the rail must not render at all.",
    ].join("\n\n"),
  },
  {
    user: "Why does the rail hide when the left slack drops below 48px?",
    agent: [
      "At 48px of slack there is only enough room for a 10px tick plus the padding on both sides; anything narrower would let the rail sit on top of the message bubbles.",
      "The measurement is `contentRect.left - scrollerRect.left`, observed through a `ResizeObserver` on both the scroller and the centred content column.",
    ].join("\n\n"),
  },
  {
    user: "继续",
    agent: [
      "继续把剩余的实现补齐：滚轮监听改为 passive，并用 requestAnimationFrame 节流，避免每个滚动帧都同步读取布局。",
      "当前活跃轮次的判定按 spec §3.4：找到第一个 `bottom > scrollerTop + 24` 的可见行，再二分查找 `index <= visibleIndex` 的最后一条里程碑。",
    ].join("\n\n"),
  },
  {
    user:
      "把 TurnMilestoneRail 的收起态刻度抽样限制在 32 个以内，并保留当前活跃轮次。",
    agent: [
      "`sampleRailIndices` 始终保留第 1 项与最后一项，并把当前活跃项（若在有效范围内）加入集合，再按等距抽样补足剩余名额。",
      "返回的下标严格递增，悬浮展开后的列表面板仍然展示全部已加载里程碑，并带内部滚动条。",
    ].join("\n\n"),
  },
  {
    user:
      "Make the popover close after a 140ms hover-out delay so the pointer can " +
      "cross the gap from the rail to the card.",
    agent: [
      "Leaving the nav schedules a close timer; re-entering the nav or the popover clears it. Keyboard blur closes immediately when focus moves outside the container, and Escape always closes.",
      "The layout effect that scrolls the internal list to the active row only writes the popover list's own `scrollTop`; it never touches the transcript scroller.",
    ].join("\n\n"),
  },
  {
    user:
      "Show the elapsed work duration from `turnTimings` in each row, falling " +
      "back to the clock start time when only `startedAt` is present.",
    agent: [
      "Rows with a duration reuse `formatWorkDuration(durationMs, locale)` so the label matches the collapsed turn-process header.",
      "When `durationMs` is null but `startedAt` is present, the row shows `HH:mm`; when both are null it shows no meta at all rather than inventing a time.",
    ].join("\n\n"),
  },
  {
    user:
      "Check the `hasOlder` hint at the top of the popover and make sure it does " +
      "not shift the list when it toggles.",
    agent: [
      "The hint is a separate fixed row above the scrollable list, so toggling it does not change the list's scroll offset.",
      "The fixture passes `hasOlder` to the rail so the hint is visible in every expanded screenshot.",
    ].join("\n\n"),
  },
  {
    user:
      "When a milestone is already mounted inside the current window, jump " +
      "immediately instead of waiting for the window range to change.",
    agent: [
      "`hostApi.requestFocus` now releases follow first, then checks whether the target index is inside `[win.start, win.end)` and already has a mounted `[data-item-id]` node.",
      "If it is mounted, the restore and layout pass run immediately; otherwise the index is recorded as a pending jump and consumed after the window opens.",
    ].join("\n\n"),
  },
  {
    user:
      "Add unit tests for preview cleaning: collapse newlines, trim, and truncate " +
      "at 60 characters with an ellipsis.",
    agent: [
      "The tests cover blank text, whitespace-only text, a long single-line prompt and a multi-paragraph prompt whose collapsed form still exceeds the limit.",
      "An attachment-only message keeps an empty preview so the component can render the placeholder text through i18n.",
    ].join("\n\n"),
  },
  {
    user: "Run the full desktop check suite and summarise which screenshots changed.",
    agent: [
      "Vitest is green across the desktop workspace, and the browser geometry checks report the centred column unchanged on every viewport.",
      "Screenshots: wide light/dark show the collapsed rail and its expanded popover, and the narrow captures show no rail at all.",
    ].join("\n\n"),
  },
];

const ITEMS: Item[] = TURNS.flatMap((seed, i) => {
  const turn = i + 1;
  const user: Item = {
    type: "userMessage",
    id: `user-t${turn}`,
    text: seed.user,
    ...(seed.attachments !== undefined ? { attachments: seed.attachments } : {}),
  };
  const agent: Item = { type: "agentMessage", id: `a${turn}`, text: seed.agent };
  return [user, agent];
});

/** Fixed clock so every capture shows the same metadata. */
const BASE_MS = Date.UTC(2026, 11, 27, 9, 12, 0);

function timing(turnId: string, offsetSeconds: number, durationMs: number): TurnTiming {
  const startedAt = BASE_MS + offsetSeconds * 1_000;
  return { turnId, startedAt, completedAt: startedAt + durationMs, durationMs };
}

// t3 and t9 have no timing at all (no meta); t7 only has `startedAt` (HH:mm fallback).
const TIMING_LIST: TurnTiming[] = [
  timing("t1", 0, 42_000),
  timing("t2", 120, 128_000),
  timing("t4", 600, 7_400),
  timing("t5", 640, 420),
  timing("t6", 700, 380_000),
  { turnId: "t7", startedAt: BASE_MS + 1_200_000 },
  timing("t8", 1_800, 61_000),
  timing("t10", 2_400, 900_000),
  timing("t11", 3_600, 4_320_000),
  timing("t12", 5_400, 18_000),
];

const TURN_TIMINGS: ReadonlyMap<string, TurnTiming> = new Map(
  TIMING_LIST.map((entry) => [entry.turnId, entry] as const),
);

// --- probe bookkeeping -------------------------------------------------------

let jumpCalls = 0;
let lastJump: TurnMilestone | null = null;

function scrollerEl(): HTMLElement | null {
  return document.querySelector<HTMLElement>("[data-transcript-scroller]");
}

function rectOf(el: Element | null) {
  if (el === null) return null;
  const r = el.getBoundingClientRect();
  return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height };
}

const afterFrame = (): Promise<void> =>
  new Promise((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  });

const railProbe = {
  /**
   * Open the popover the way a keyboard user does: focus the first tick, which
   * bubbles to the nav's `onFocus`. Awaits two frames before reporting, because
   * `focus()` only queues the React commit (`shot --probe` awaits Promises).
   */
  async open(): Promise<boolean> {
    const tick = document.querySelector<HTMLButtonElement>("[data-turn-milestone-tick]");
    if (tick === null) return false;
    // Focusing an already-focused tick would not re-fire `onFocus` (e.g. after a
    // programmatic row click closed the popover while the tick kept focus), so
    // blur first to guarantee a fresh focus event.
    if (document.activeElement === tick) tick.blur();
    tick.focus();
    await afterFrame();
    return document.querySelector("[data-turn-milestone-popover]") !== null;
  },
  /** Close the popover by blurring whatever holds focus (nav `onBlur`). */
  async close(): Promise<boolean> {
    const active = document.activeElement;
    if (active instanceof HTMLElement) active.blur();
    await afterFrame();
    return document.querySelector("[data-turn-milestone-popover]") === null;
  },
  /** Click one popover row by milestone id (drives `onJump` + auto-close). */
  async click(id: string): Promise<boolean> {
    const rows = Array.from(
      document.querySelectorAll<HTMLButtonElement>("[data-turn-milestone-item]"),
    );
    const row = rows.find((el) => el.getAttribute("data-turn-milestone-item") === id);
    if (row === undefined) return false;
    row.click();
    await afterFrame();
    return true;
  },
  jumpCalls(): number {
    return jumpCalls;
  },
  lastJump(): TurnMilestone | null {
    return lastJump;
  },
  /** Snapshot of visibility and geometry, used to verify both viewport regimes. */
  state() {
    const scroller = scrollerEl();
    const content =
      scroller?.querySelector<HTMLElement>("[data-transcript-content]") ?? null;
    const rail = document.querySelector<HTMLElement>("[data-turn-milestone-rail]");
    const popover = document.querySelector<HTMLElement>("[data-turn-milestone-popover]");
    const leftSlack =
      scroller !== null && content !== null
        ? Math.floor(
            content.getBoundingClientRect().left - scroller.getBoundingClientRect().left,
          )
        : null;
    return {
      theme: document.documentElement.dataset.theme ?? null,
      viewport: { width: window.innerWidth, height: window.innerHeight },
      railVisible: rail !== null,
      popoverOpen: popover !== null,
      ticks: document.querySelectorAll("[data-turn-milestone-tick]").length,
      rows: document.querySelectorAll("[data-turn-milestone-item]").length,
      leftSlack,
      scrollerRect: rectOf(scroller),
      contentRect: rectOf(content),
      railRect: rectOf(rail),
      popoverRect: rectOf(popover),
      jumpCalls,
      lastJump,
    };
  },
};

function Fixture() {
  const transcriptRef = useRef<HTMLDivElement | null>(null);
  const transcriptWindowRef = useRef<TranscriptWindowApi | null>(null);

  const milestones = useMemo(
    () => extractTurnMilestones(ITEMS, { turnTimings: TURN_TIMINGS, activeTurnId: null }),
    [],
  );

  const handleJump = useCallback((milestone: TurnMilestone) => {
    jumpCalls += 1;
    lastJump = milestone;
    (window as unknown as { __railJump?: TurnMilestone }).__railJump = milestone;
    transcriptWindowRef.current?.requestFocus({
      index: milestone.index,
      before: DEFAULT_LIMITS.buffer,
      after: 3 * DEFAULT_LIMITS.buffer,
    });
  }, []);

  // Assign on render like the other fixtures: the probe is a read-only window
  // into real DOM state, never a second source of truth.
  Object.assign(window, { railProbe });

  return (
    <div className="flex h-screen flex-col bg-surface text-fg">
      {/* Same `relative` transcript container MainLayout wraps around ChatView. */}
      <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
        <ChatView
          items={ITEMS}
          threadId="turn-milestone-rail-fixture"
          scrollerRef={transcriptRef}
          windowApiRef={transcriptWindowRef}
          hasOlder
          // Inert: the fixture never loads older history, but the hasOlder state
          // is what makes the rail's popover render its olderHint row.
          onLoadOlder={() => {}}
          turnTimings={TURN_TIMINGS}
          activeTurnId={null}
        />
        <TurnMilestoneRail
          milestones={milestones}
          scrollerRef={transcriptRef}
          isMobile={false}
          hasOlder
          onJump={handleJump}
        />
      </div>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
