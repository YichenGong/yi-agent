// Browser-only fixture for the collapsed CoT (chain-of-thought) card.
//
// It mounts the **real** `ChatView` and drives it the way `App` does during a live
// turn: `Session.apply` folds notifications in, then the host forces a re-render
// with the SAME `items` array. Every pixel therefore comes from
// `src/components/ReasoningBlock.tsx` and the project's own `index.css` — nothing
// here re-creates the card markup.
//
// What only a real layout engine can answer (and jsdom cannot):
//   - does the 3-line preview window really occupy exactly `3lh` while streaming,
//     and `<= 3lh` (natural height) for a short settled history card?
//   - does settling on `turn/completed` keep the card's height identical, i.e.
//     zero vertical layout shift? (`1lh` is a layout-dependent unit; the class
//     `truncate`/`1lh` parity is unverifiable in jsdom.)
//
// The fixture exposes `window.probe` so a CDP script can step through states:
//   startTurn(q) / reasoning(text) / endTurn() / expand() / collapse()
//   measure()      -> geometry of the tail card in the current state
//   setTheme(t)    -> "dark" | "light", through the app's own `applyTheme`
import { useState } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { ChatView } from "../../src/components/ChatView";
import { Session, type NoticeItem, type ReasoningItem } from "../../src/lib/session";
import type { Item } from "../../src/lib/protocol";
import { applyTheme, type Theme } from "../../src/lib/theme";
import "../../src/index.css";

const session = new Session();
let turnSeq = 0;

/**
 * A realistic CoT stream. Four explicit paragraphs, each long enough to wrap past
 * 64 visual units, so the collapsed preview is guaranteed to overflow the 3-line
 * viewport (total lines > 3) and exercise the top fog mask + 4-row push-up. It
 * deliberately mixes a filename with a dot (`session.ts`) and the tail marker
 * `turn/completed` so the expanded-body assertions can locate both.
 */
const COT =
  "第一段：正在检查 session.ts 里的事件路由逻辑，确认 thread/reasoningDelta 的增量文本能够稳定进入 LiveTail。\n" +
  "第二段：接着核对 60fps 弹性逐字吐出节奏，观察聚光前沿与 75ms 微弹入在深浅主题下的对比度是否自然。\n" +
  "第三段：当新折出的第四行把旧行顶入顶部雾化遮罩时，视窗高度应严格锁定在 3lh 且不出现水平溢出。\n" +
  "第四段：最后确认 turn/completed 到达后保留最后三行静态预览，撤除光标与 spinner 且整体高度零抖动。";

function startTurn(question: string) {
  turnSeq += 1;
  session.apply({
    method: "item/started",
    params: {
      thread_id: "t",
      item: { type: "userMessage", id: `u-${turnSeq}`, text: question },
    },
  } as never);
}

function reasoning(text: string) {
  session.apply({
    method: "thread/reasoningDelta",
    params: { thread_id: "t", text, kind: "Content" },
  } as never);
}

function endTurn() {
  session.apply({
    method: "turn/completed",
    params: { thread_id: "t", turn_id: `turn-${turnSeq}`, status: "completed" },
  } as never);
}

/** Every reasoning card currently mounted, in document order. */
function cards(): HTMLElement[] {
  return Array.from(
    document.querySelectorAll<HTMLElement>("[data-testid='reasoning-block']"),
  );
}

function tail(): HTMLElement | undefined {
  const all = cards();
  return all[all.length - 1];
}

/** The `1lh` the preview rows are supposed to be, resolved by the browser. */
function oneLh(el: HTMLElement): number {
  const probe = document.createElement("div");
  probe.style.cssText = "position:absolute;visibility:hidden;height:1lh";
  el.appendChild(probe);
  const h = probe.getBoundingClientRect().height;
  probe.remove();
  return h;
}

function measure() {
  const card = tail();
  if (!card) return { cards: 0 };
  const preview = card.querySelector<HTMLElement>("[data-reasoning-preview]");
  const rows = Array.from(
    card.querySelectorAll<HTMLElement>("[data-reasoning-track] > span"),
  );
  const button = card.querySelector<HTMLElement>("button");
  const cardBox = card.getBoundingClientRect();
  const btnBox = button?.getBoundingClientRect();
  const historyCards = cards().slice(0, -1);
  // The seeded short history card (<= 3 lines) is the earliest one; later theme
  // passes accumulate long CoT cards from previous iterations, so target [0].
  const firstHistory = historyCards[0];
  const historyPreview = firstHistory?.querySelector<HTMLElement>(
    "[data-reasoning-preview]",
  );
  return {
    cards: cards().length,
    // Card height is the number the zero-layout-shift requirement is about:
    // it must be identical before and after `turn/completed`.
    cardHeight: cardBox.height,
    cardWidth: cardBox.width,
    cardTop: cardBox.top,
    headerHeight: btnBox?.height ?? null,
    previewPresent: Boolean(preview),
    previewHeight: preview?.getBoundingClientRect().height ?? null,
    previewWidth: preview?.getBoundingClientRect().width ?? null,
    previewMasked: preview?.getAttribute("data-reasoning-masked") ?? null,
    oneLh: oneLh(card),
    previewText: preview?.textContent?.trim() ?? null,
    // Each track row must be exactly one line tall, or the fade mask shows a
    // half-row and the push-up looks like a jump.
    rowHeights: rows.map((r) => r.getBoundingClientRect().height),
    spinner: Boolean(card.querySelector("[data-reasoning-spinner]")),
    cursor: Boolean(card.querySelector("[data-reasoning-cursor]")),
    expanded: button?.getAttribute("aria-expanded") ?? null,
    // Any history card still animating would be a bug: only the open block may.
    historyAnimating: historyCards.filter(
      (c) =>
        Boolean(c.querySelector("[data-reasoning-spinner]")) ||
        Boolean(c.querySelector("[data-reasoning-cursor]")),
    ).length,
    // Every settled history card must still show its static 3-line preview.
    historyPreviews: historyCards.filter((c) =>
      Boolean(c.querySelector("[data-reasoning-preview]")),
    ).length,
    // The short history card (<= 3 lines) must show natural height, no mask.
    historyMasked:
      historyPreview?.getAttribute("data-reasoning-masked") ?? null,
    historyPreviewHeight:
      historyPreview?.getBoundingClientRect().height ?? null,
    bodyText: card.textContent ?? "",
    // Horizontal clipping: a truncated preview row must not push the card wider
    // than its own max-width, and must not create a horizontal scrollbar.
    overflowsX: card.scrollWidth > card.clientWidth + 1,
  };
}

function Fixture() {
  const [, force] = useState(0);
  const rerender = () => flushSync(() => force((v) => v + 1));

  Object.assign(window, {
    probe: {
      startTurn: (q: string) => {
        startTurn(q);
        rerender();
      },
      reasoning: (text: string) => {
        reasoning(text);
        rerender();
      },
      endTurn: () => {
        endTurn();
        rerender();
      },
      expand: () => {
        tail()?.querySelector<HTMLElement>("button")?.click();
        rerender();
      },
      collapse: () => {
        tail()?.querySelector<HTMLElement>("button")?.click();
        rerender();
      },
      setTheme: (theme: Theme) => flushSync(() => applyTheme(theme)),
      measure,
      activeReasoningId: () => session.activeReasoningId,
      /** Append the whole realistic CoT in one go. */
      cot: () => {
        reasoning(COT);
        rerender();
      },
      count: () => session.items.length,
    },
  });

  return (
    <div style={{ width: 760 }}>
      <ChatView
        items={session.items as (Item | NoticeItem | ReasoningItem)[]}
        threadId="t"
        structuralVersion={session.structuralVersion}
        textVersion={session.textVersion}
        activeReasoningId={session.activeReasoningId}
      />
    </div>
  );
}

// Seed one settled turn before the first paint, so every screenshot also proves a
// *history* CoT block stays minimal (no marquee) while the tail one animates.
startTurn("上一轮的问题");
reasoning("上一轮已经结束的思考内容。");
endTurn();

createRoot(document.getElementById("root")!).render(<Fixture />);
