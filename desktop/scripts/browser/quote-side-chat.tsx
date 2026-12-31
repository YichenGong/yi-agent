/**
 * Browser-only fixture for the quote & side-chat UI states.
 *
 * Renders the real `ChatView` + real `MessageInput` + real `SideChatPanel` against
 * the project's own `index.css`, so screenshots show shipped styling. States driven
 * by `window.quoteProbe`:
 *   - `pending`  : a pending quote chip + highlighted excerpt + open comment popover
 *   - `sent`     : a user message carrying a sent `TextQuote`
 *   - `side`     : desktop right-hand split `SideChatPanel` with a pending side quote
 *   - `selection`: a captured text selection + the two-action bubble
 */
import { useRef, useState } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";

import { ChatView } from "../../src/components/ChatView";
import { MessageInput } from "../../src/components/MessageInput";
import { SideChatPanel } from "../../src/components/SideChatPanel";
import { StatusBar } from "../../src/components/StatusBar";
import type { SideSession } from "../../src/hooks/useSideSession";
import type { ImageReadCall } from "../../src/lib/useImageData";
import type { Item, TextQuote } from "../../src/lib/protocol";
import type { PendingQuote, PendingSideQuote } from "../../src/lib/textQuoteAnchor";
import type { ThreadMode } from "../../src/lib/threadPermissionMode";
import "../../src/index.css";

const AGENT_TEXT =
  "Here is a paragraph with a distinctive sentence that is worth quoting so we can " +
  "continue the discussion in a side chat with full context.\n\n" +
  "A second sentence follows and adds more detail for the transcript.";

const ITEMS: Item[] = [
  {
    type: "agentMessage",
    id: "a1",
    text: AGENT_TEXT,
  },
  {
    type: "userMessage",
    id: "u1",
    text: "Could you tighten that sentence?",
    quotes: [
      {
        id: "sent-q1",
        itemId: "a1",
        text: "a distinctive sentence that is worth quoting",
        comment: "make it shorter",
      },
    ],
  },
];

const noop = () => {};
const noopAsync = async () => true;

const inertImageCall: ImageReadCall = async () => {
  throw new Error("quote-side-chat fixture: image/read is not wired");
};

const SIDE_ITEMS: SideSession["items"] = [
  { type: "userMessage", id: "side-u1", text: "> a distinctive sentence\n\nwhy is it worth quoting?" },
  { type: "agentMessage", id: "side-a1", text: "Because it frames the design goal." },
];

function makeSide(): SideSession {
  return {
    sideId: "side-1",
    parentId: "t1",
    hostKey: "local",
    status: "idle",
    items: SIDE_ITEMS,
    draft: "",
    usage: {
      total: { input: 12, output: 8, cache_creation: 0, cache_read: 0, reasoning: 0 },
      complete: true,
    },
    running: false,
    stopping: false,
    error: null,
    notice: null,
    closed: false,
  };
}

function Fixture() {
  const [draft, setDraft] = useState("");
  const [mode, setMode] = useState<ThreadMode | null>("normal");
  const [pendingQuotes, setPendingQuotes] = useState<PendingQuote[]>([]);
  const [activeQuoteId, setActiveQuoteId] = useState<string | null>(null);
  const [quoteFocusRequest, setQuoteFocusRequest] = useState<{
    seq: number;
    itemId: string;
    quote: Pick<PendingQuote, "text" | "prefix" | "suffix"> & { textOffset?: number };
    mode: "edit" | "flash";
    quoteId?: string;
  } | null>(null);
  const [sideQuote, setSideQuote] = useState<PendingSideQuote | null>(null);
  const [sideQuoteRevision, setSideQuoteRevision] = useState(0);
  const [showSide, setShowSide] = useState(false);
  const seq = useRef(0);

  const addQuote = () => {
    const quote: PendingQuote = {
      id: "q1",
      itemId: "a1",
      text: "a distinctive sentence that is worth quoting",
      comment: "make it shorter",
      textOffset: AGENT_TEXT.indexOf("a distinctive sentence"),
    };
    flushSync(() => {
      setPendingQuotes([quote]);
      setActiveQuoteId("q1");
      seq.current += 1;
      setQuoteFocusRequest({
        seq: seq.current,
        itemId: "a1",
        quote: { text: quote.text, textOffset: quote.textOffset },
        mode: "edit",
        quoteId: "q1",
      });
    });
  };

  const attachSideQuote = () => {
    flushSync(() => {
      setSideQuote({
        itemId: "a1",
        text: "a distinctive sentence that is worth quoting",
      });
      setSideQuoteRevision((n) => n + 1);
      setShowSide(true);
    });
  };

  Object.assign(window, {
    quoteProbe: {
      /** Pending quote + active comment popover + composer chip. */
      pending(): void {
        addQuote();
      },
      /** Attach a pending quote to the side panel and open the split panel. */
      side(): void {
        attachSideQuote();
      },
      /** Show the right-hand split panel without a pending quote. */
      sideOpen(): void {
        flushSync(() => setShowSide(true));
      },
      /** Create a real browser selection inside the quotable agent message and fire mouseup. */
      select(): void {
        const el = document.querySelector('[data-item-id="a1"] [data-quotable="true"]');
        if (!el) return;
        const target = "a distinctive sentence that is worth quoting";
        const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
        let node = walker.nextNode();
        while (node) {
          const idx = node.textContent?.indexOf(target) ?? -1;
          if (idx >= 0) {
            const range = document.createRange();
            range.setStart(node, idx);
            range.setEnd(node, idx + target.length);
            const sel = window.getSelection();
            sel?.removeAllRanges();
            sel?.addRange(range);
            const scroller = document.querySelector("[data-transcript-scroller]");
            scroller?.dispatchEvent(new MouseEvent("mouseup", { bubbles: true }));
            return;
          }
          node = walker.nextNode();
        }
      },
      /** Clear all quote state. */
      reset(): void {
        flushSync(() => {
          setPendingQuotes([]);
          setActiveQuoteId(null);
          setQuoteFocusRequest(null);
          setSideQuote(null);
          setShowSide(false);
        });
      },
      setTheme(theme: "dark" | "light"): void {
        if (theme === "light") {
          document.documentElement.dataset.theme = "light";
        } else {
          delete document.documentElement.dataset.theme;
        }
      },
      footerAlignment(): {
        statusBarTop: number;
        statusBarHeight: number;
        sideChatTop: number;
        sideChatHeight: number;
        deltaTop: number;
        statusBarBg: string;
        sideChatBg: string;
      } | null {
        const statusBar = document.querySelector<HTMLElement>(".app-statusbar");
        const sideFooter = document.querySelector<HTMLElement>("[data-side-chat-footer]");
        if (!statusBar || !sideFooter) return null;
        const b = statusBar.getBoundingClientRect();
        const s = sideFooter.getBoundingClientRect();
        return {
          statusBarTop: b.top,
          statusBarHeight: b.height,
          sideChatTop: s.top,
          sideChatHeight: s.height,
          deltaTop: Math.abs(b.top - s.top),
          statusBarBg: getComputedStyle(statusBar).backgroundColor,
          sideChatBg: getComputedStyle(sideFooter).backgroundColor,
        };
      },
      composerAlignment(): {
        mainTop: number;
        mainBottom: number;
        mainHeight: number;
        sideTop: number;
        sideBottom: number;
        sideHeight: number;
        deltaTop: number;
        deltaBottom: number;
        deltaHeight: number;
      } | null {
        const mainCard = document.querySelector<HTMLElement>('[data-testid="composer-card"]');
        const sideCard = document.querySelector<HTMLElement>('[data-testid="side-composer-card"]');
        if (!mainCard || !sideCard) return null;
        const m = mainCard.getBoundingClientRect();
        const s = sideCard.getBoundingClientRect();
        return {
          mainTop: m.top,
          mainBottom: m.bottom,
          mainHeight: m.height,
          sideTop: s.top,
          sideBottom: s.bottom,
          sideHeight: s.height,
          deltaTop: Math.abs(m.top - s.top),
          deltaBottom: Math.abs(m.bottom - s.bottom),
          deltaHeight: Math.abs(m.height - s.height),
        };
      },
    },
  });

  const side = showSide ? makeSide() : null;

  return (
    <div className="app-shell flex h-screen flex-col bg-surface text-fg">
      <div className="flex min-h-0 flex-1 flex-row">
        <div className="app-main relative flex min-w-0 flex-1 flex-col">
          <div
            data-main-topbar=""
            className="app-titlebar relative flex h-9 shrink-0 items-center justify-end px-3"
          />
          <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
            <ChatView
              items={ITEMS}
              threadId="quote-fixture"
              call={inertImageCall}
              enableTextSelection
              canAskSide
              pendingQuotes={pendingQuotes}
              activeQuoteId={activeQuoteId}
              quoteFocusRequest={quoteFocusRequest}
              onAddQuote={addQuote}
              onAskSideQuote={(q: PendingSideQuote) =>
                flushSync(() => {
                  setSideQuote(q);
                  setSideQuoteRevision((n) => n + 1);
                  setShowSide(true);
                })
              }
              onUpdateQuoteComment={noop}
              onDeleteQuote={noop}
              onCloseQuoteComment={() => flushSync(() => setActiveQuoteId(null))}
            />
            <div key="composer" className="w-full px-4">
              <div data-composer-inner="" className="mx-auto w-full max-w-3xl">
                <MessageInput
                  variant="chat"
                  turnActive={false}
                  onSend={noopAsync}
                  onInterrupt={noop}
                  mode={mode}
                  onModeChange={setMode}
                  onSlashCommand={() => false}
                  value={draft}
                  onDraftChange={setDraft}
                  attachments={[]}
                  quotes={pendingQuotes}
                  activeQuoteId={activeQuoteId}
                  onSelectQuote={(id) => flushSync(() => setActiveQuoteId(id))}
                  onRemoveQuote={(id) =>
                    flushSync(() => {
                      setPendingQuotes((prev) => prev.filter((q) => q.id !== id));
                    })
                  }
                  onPickAttachments={noop}
                  onRemoveAttachment={noop}
                  threadId="quote-fixture"
                  call={inertImageCall}
                  disabled={false}
                  isMobile={false}
                  dropActive={false}
                />
              </div>
            </div>
          </div>
          <StatusBar
            cwd="/Users/you/Code/api-server"
            status="connected"
            totals={{ input: 12_400, output: 3_200, cacheRead: 48_000, cacheWrite: 0 }}
            subagentTotals={{ input: 0, output: 0, cacheRead: 0 }}
            subagentCount={0}
            fallbackUsage={null}
          />
        </div>
        {side !== null && (
          <aside className="relative flex min-h-0 w-[380px] shrink-0 flex-col border-l border-line bg-surface">
            <SideChatPanel
              side={side}
              phase="open"
              active={true}
              pendingSideQuote={sideQuote}
              quoteRevision={sideQuoteRevision}
              onClearQuote={() => flushSync(() => setSideQuote(null))}
              onSubmit={noopAsync}
              onStop={noop}
              draft=""
              onDraftChange={noop}
            />
          </aside>
        )}
      </div>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
