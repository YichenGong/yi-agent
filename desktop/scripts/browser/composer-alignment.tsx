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
 *       div.app-main      @container/main relative flex min-w-0 flex-1 flex-col
 *         div.app-titlebar relative flex h-9 shrink-0 items-center justify-end px-3
 *         div             relative flex min-h-0 min-w-0 flex-1 flex-col   (chat state)
 *           ChatView
 *           div[key=composer]      w-full px-2.5 @[520px]/main:px-4
 *             div[data-composer-inner]  mx-auto w-full max-w-3xl
 *               MessageInput variant="chat"
 *
 * The whole point of the check is that `[data-transcript-content]` (inside `ChatView`)
 * and `[data-testid="composer-card"]` (inside `MessageInput`) resolve to the same
 * left/right edges. That only holds if the two gutters sit on mirrored layers, which is
 * exactly what this fixture reproduces without the sidebar: the transcript scroller
 * supplies `px-2.5 @[520px]/main:px-4` and the composer's outer wrapper supplies the
 * same responsive gutter.
 *
 * The fixture deliberately sets no width on anything between the viewport and the
 * components, so the check can drive width through the viewport alone.
 *
 * Desktop-squeeze probe: `window.probe.setDesktopSqueeze({ leftSidebarWidth,
 * rightPanelWidth, turnActive, showModelPicker })` adds fixed-width `aside` siblings
 * around `.app-main` (the same `shrink-0` flex items the real shell uses) so the main
 * column can be narrowed to ~300px on a 1280px desktop. With a long-named model in the
 * `ModelPicker` and a running turn, `composer-alignment-check.mjs` asserts every toolbar
 * button's rect stays inside the composer card.
 */
import { useState } from "react";
import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";

import { ChatView } from "../../src/components/ChatView";
import { MessageInput } from "../../src/components/MessageInput";
import { ModelPicker } from "../../src/components/ModelPicker";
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

/**
 * `model/list` seam for the optional `ModelPicker` in the squeeze probe. Returns one
 * model with a deliberately long name so the picker's label is at its widest — the
 * desktop-squeeze check measures whether the toolbar still fits inside the card.
 * Every other method is a no-op: the probe never opens the dropdown or writes.
 */
const LONG_MODEL_NAME = "claude-sonnet-4-5-20250929-thinking-long-name";

const inertModelCall = async (method: string) => {
  if (method === "model/list") {
    return {
      models: [
        {
          name: LONG_MODEL_NAME,
          provider: "anthropic",
          api_url: "https://api.example.invalid",
          model: LONG_MODEL_NAME,
          has_key: true,
          api_key_masked: "••••",
        },
      ],
      default_model: LONG_MODEL_NAME,
      subagent_model: null,
      effective: LONG_MODEL_NAME,
    };
  }
  return {};
};

function Fixture() {
  // Controlled draft, exactly as `App` keeps `value` on the session.
  // `?prompt=long` starts with the multi-paragraph prompt instead of an empty draft.
  const [draft, setDraft] = useState(() => (promptParam === "long" ? LONG_PROMPT : ""));
  const [attachments, setAttachments] = useState<PendingAttachment[]>([]);
  const [mode, setMode] = useState<ThreadMode | null>("normal");
  // Desktop-squeeze probe state. All default to "no squeeze", so the existing
  // viewport alignment checks see exactly the geometry they saw before.
  const [leftSidebarWidth, setLeftSidebarWidth] = useState(0);
  const [rightPanelWidth, setRightPanelWidth] = useState(0);
  const [turnActive, setTurnActive] = useState(false);
  const [showModelPicker, setShowModelPicker] = useState(false);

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
       * 桌面挤压探针：在 `.app-main` 两侧加固定宽度的兄弟列（左会话侧栏 / 右详情栏），
       * 同时可打开运行态与模型下拉，用来量工具栏在窄主列下是否仍困在输入卡内。
       * 缺省全为 0 / false，既有对齐用例的几何不受影响。
       */
      setDesktopSqueeze(opts: {
        leftSidebarWidth?: number;
        rightPanelWidth?: number;
        turnActive?: boolean;
        showModelPicker?: boolean;
      }): void {
        flushSync(() => {
          setLeftSidebarWidth(opts.leftSidebarWidth ?? 0);
          setRightPanelWidth(opts.rightPanelWidth ?? 0);
          setTurnActive(opts.turnActive ?? false);
          setShowModelPicker(opts.showModelPicker ?? false);
        });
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
        {leftSidebarWidth > 0 && (
          /* Fixed-width stand-in for `ThreadSidebar`'s `<aside>`: same `shrink-0`
             flex item, so `.app-main` loses exactly this many pixels. */
          <aside
            data-squeeze-left=""
            className="relative flex min-h-0 shrink-0 flex-col border-r border-line bg-panel"
            style={{ width: leftSidebarWidth }}
          />
        )}
        <div className="app-main @container/main relative flex min-w-0 flex-1 flex-col">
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
            <div key="composer" className="w-full px-2.5 @[520px]/main:px-4">
              <div data-composer-inner="" className="mx-auto w-full max-w-3xl">
                <MessageInput
                  variant="chat"
                  turnActive={turnActive}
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
                  threadId="alignment-fixture"
                  call={inertImageCall}
                  disabled={false}
                  isMobile={false}
                  dropActive={false}
                  modelPicker={
                    showModelPicker ? (
                      <ModelPicker
                        call={inertModelCall}
                        threadId="alignment-fixture"
                        currentRef={null}
                        currentModel={LONG_MODEL_NAME}
                        onChanged={noop}
                      />
                    ) : undefined
                  }
                />
              </div>
            </div>
          </div>
        </div>
        {rightPanelWidth > 0 && (
          /* Fixed-width stand-in for `ThreadDetailPanel`'s `<aside>`: same
             `shrink-0` flex item, so `.app-main` loses exactly this many pixels. */
          <aside
            data-squeeze-right=""
            className="relative flex min-h-0 shrink-0 flex-col border-l border-line bg-surface"
            style={{ width: rightPanelWidth }}
          />
        )}
      </div>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
