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
 * Realistic multi-paragraph prompt for `?prompt=long`: paragraphs, a bullet list and a
 * fenced code block — about 30 wrapped lines at `max-w-3xl`, enough to overflow the chat
 * cap (`min(36vh, 320px)`) so the textarea switches to internal scroll. Screenshot /
 * geometry fixture only; keep in sync with `home-page.tsx`.
 */
const LONG_PROMPT = [
  "Refactor the session transcript scroll controller so it stays pinned to the bottom while a turn is streaming, without fighting the user when they scroll up.",
  "",
  "Requirements:",
  "- Keep the sticky-bottom behavior when the user is within 24px of the bottom.",
  "- Stop auto-scrolling as soon as the user scrolls up, even by one wheel tick.",
  "- Resume auto-scrolling when the user scrolls back to the bottom, not before.",
  "- Do not steal scroll position while the textarea auto-grows or shrinks.",
  "- Preserve the existing `data-transcript-scroller` and `data-transcript-content` hooks.",
  "- Add unit tests for the pure scroll-state helper and a browser check for geometry.",
  "",
  "Acceptance criteria:",
  "1. Streaming a long tool output never jumps the transcript to the top.",
  "2. Switching threads resets the scroll position to the bottom of the new thread.",
  "3. Mobile layout keeps the same behavior with a smaller composer cap.",
  "",
  "Reference snippet from the current controller:",
  "",
  "```ts",
  "const distance = el.scrollHeight - el.scrollTop - el.clientHeight;",
  "if (distance < STICKY_THRESHOLD && !userPinnedUp) {",
  "  el.scrollTop = el.scrollHeight;",
  "}",
  "```",
  "",
  "Please keep the diff small and explain any behavior change in the PR description. Do not touch the Rust sidecar or the wire protocol; this is a desktop UI-only change.",
].join("\n");

/** `?prompt=long` seeds the draft so the textarea has to grow; default stays empty. */
const promptParam = new URLSearchParams(window.location.search).get("prompt");

/**
 * `image/read` seam. Required by `MessageInput` but never called here: the fixture has
 * no attachments, so no chip ever asks for a thumbnail.
 */
const inertImageCall: ImageReadCall = async () => {
  throw new Error("composer-alignment fixture: image/read is not wired");
};

function Fixture() {
  // Controlled draft, exactly as `App` keeps `value` on the session.
  // `?prompt=long` starts with the multi-paragraph prompt instead of an empty draft.
  const [draft, setDraft] = useState(() => (promptParam === "long" ? LONG_PROMPT : ""));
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
      /** 运行时填充/清空草稿，供 `--probe "probe.setPrompt(true)"` 截图使用。 */
      setPrompt(long: boolean): void {
        flushSync(() => setDraft(long ? LONG_PROMPT : ""));
      },
      /**
       * 输入框自动增高的几何探针（与 `homePageProbe.composerGeometry` 同形）：
       * textarea 渲染高度、内容滚动高度、`overflow-y`（chat 档触顶应为 `auto`）。
       * 无 textarea 时返回 `null`。
       */
      composerGeometry(): {
        textareaHeight: number;
        textareaScrollHeight: number;
        textareaOverflowY: string;
        heroTop: number | null;
      } | null {
        const textarea = document.querySelector<HTMLTextAreaElement>("textarea");
        if (!textarea) return null;
        const hero = document.querySelector<HTMLElement>("h1");
        return {
          textareaHeight: textarea.getBoundingClientRect().height,
          textareaScrollHeight: textarea.scrollHeight,
          textareaOverflowY: getComputedStyle(textarea).overflowY,
          heroTop: hero ? hero.getBoundingClientRect().top : null,
        };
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
