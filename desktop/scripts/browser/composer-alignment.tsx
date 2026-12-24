/**
 * Browser-only fixture for the **composer / transcript column alignment**.
 *
 * Renders the real `ChatView` and the real `MessageInput variant="chat"`, against the
 * project's own `index.css`, so the geometry measured by `composer-alignment-check.mjs`
 * is the shipped geometry and not a lookalike. Nothing here re-implements a component's
 * markup: the transcript column comes from `ChatView` and the card from `MessageInput`.
 *
 * The shell around them is reproduced because `App.tsx` owns it. Every class string below
 * is copied **verbatim** from `App.tsx`'s chat-state branch (the same reason
 * `home-page.tsx` copies its shell):
 *
 *   div.app-shell         flex h-screen flex-col bg-surface text-fg
 *     div                 flex min-h-0 flex-1 flex-row
 *       div.app-main      relative flex min-w-0 flex-1 flex-col
 *         div.app-titlebar relative flex h-9 shrink-0 items-center justify-end px-3
 *         div             relative flex min-h-0 min-w-0 flex-1 flex-col   (chat state)
 *           ChatView
 *           div[key=composer]      w-full px-4
 *             div[data-composer-inner]  mx-auto w-full max-w-3xl
 *               MessageInput variant="chat"
 *
 * The whole point of the check is that `[data-transcript-content]` (inside `ChatView`)
 * and `[data-testid="composer-card"]` (inside `MessageInput`) resolve to the same
 * left/right edges. That only holds if the two gutters sit on mirrored layers, which is
 * exactly what this fixture reproduces without the sidebar: the transcript scroller
 * supplies `px-4` and the composer's outer wrapper supplies `px-4`.
 *
 * The fixture deliberately sets no width on anything between the viewport and the
 * components, so the check can drive width through the viewport alone.
 */
import { useState } from "react";
import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";

import { ChatView } from "../../src/components/ChatView";
import { MessageInput } from "../../src/components/MessageInput";
import type { ImageReadCall } from "../../src/lib/useImageData";
import type { PendingAttachment } from "../../src/lib/attachmentLimits";
import type { ThreadMode } from "../../src/lib/threadPermissionMode";
import "../../src/index.css";

/**
 * A handful of user messages. The transcript content column is `mx-auto w-full
 * max-w-3xl` and does not depend on item count, so five is plenty — and keeps the
 * fixture from paying the cost of a long list.
 */
const ITEMS = Array.from({ length: 5 }, (_, i) => ({
  type: "userMessage" as const,
  id: `m-${i}`,
  text: `alignment message ${i}`,
}));

/** Inert no-op stand-ins: the fixture only renders the shell, it never drives it. */
const noop = () => {};
const noopAsync = async () => true;

/**
 * `image/read` seam. Required by `MessageInput` but never called here: the fixture has
 * no attachments, so no chip ever asks for a thumbnail.
 */
const inertImageCall: ImageReadCall = async () => {
  throw new Error("composer-alignment fixture: image/read is not wired");
};

function Fixture() {
  // Controlled draft, exactly as `App` keeps `value` on the session.
  const [draft, setDraft] = useState("");
  const [attachments, setAttachments] = useState<PendingAttachment[]>([]);
  const [mode, setMode] = useState<ThreadMode | null>("normal");

  // Screenshot probe: `--probe "probe.setAttachments([...])"` populates the pending
  // row so `ui-screenshot` can inspect the attachment-card UI. The fixture's default
  // state stays empty, so the geometry check (`composer-alignment-check.mjs`) is
  // unaffected. Only for screenshots, not production logic.
  Object.assign(window, {
    probe: {
      setAttachments(list: PendingAttachment[]): void {
        flushSync(() => setAttachments(list));
      },
    },
  });

  return (
    <div className="app-shell flex h-screen flex-col bg-surface text-fg">
      <div className="flex min-h-0 flex-1 flex-row">
        <div className="app-main relative flex min-w-0 flex-1 flex-col">
          {/* Transparent desktop drag strip: part of the real shell geometry. */}
          <div
            data-main-topbar=""
            className="app-titlebar relative flex h-9 shrink-0 items-center justify-end px-3"
          />
          {/* Chat-state main column, verbatim from App.tsx. */}
          <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
            <ChatView items={ITEMS} threadId="alignment-fixture" call={inertImageCall} />
            {/* Two-layer composer stack, verbatim from App.tsx. The outer layer owns
                the horizontal gutter; the inner layer owns the centered max width. */}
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
                  attachments={attachments}
                  onPickAttachments={noop}
                  onRemoveAttachment={noop}
                  call={inertImageCall}
                  disabled={false}
                  isMobile={false}
                  dropActive={false}
                />
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
