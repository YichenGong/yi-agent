/**
 * Browser-only fixture for the empty-session **home page** (hero + composer + sidebar).
 *
 * Renders the **real** `HomeHero`, `MessageInput variant="home"` and `ThreadSidebar`
 * against the project's own `index.css`, so a screenshot proves the shipped home
 * styling rather than a lookalike. Nothing here re-implements a component's markup:
 * the hero headline, the composer card and the sidebar header all come from
 * `src/components/`.
 *
 * The shell around them is reproduced because `App.tsx` owns it: Tasks 1-4 shipped the
 * pieces (tokens, `HomeHero`, the `variant="home"` composer, the sidebar top header) but
 * the wiring that mounts them in the empty-session state lives in Task 5, which is not
 * in this base commit. The geometry below copies the spec's home layout exactly:
 *
 *   div.app-shell  flex h-screen flex-col bg-surface text-fg
 *     div          flex min-h-0 flex-1 flex-row
 *       div        flex min-h-0 shrink-0            (sidebar wrapper, as in App)
 *         ThreadSidebar                             (its own `aside`, fixed width)
 *       div.app-main relative flex min-w-0 flex-1 flex-col bg-surface
 *         div.app-titlebar h-9 shrink-0             (transparent desktop drag strip)
 *         div        relative flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-6 pt-6 pb-12
 *           HomeHero                                (its own root carries `mt-auto mb-7 shrink-0`)
 *           div[key=composer] mb-auto w-full max-w-3xl shrink-0
 *             div[data-composer-inner] w-full
 *               div.mb-2 flex justify-start         (draft-state WorkspaceBubble row)
 *                 WorkspaceBubble
 *               MessageInput variant="home"
 *         StatusBar                                 (window-level, `border-t border-line`)
 *
 * `window.homePageProbe` mirrors `compactCardProbe`: `set({ theme })` drives the palette
 * through the same `applyTheme` the app uses, `state()` / `resolvedTheme()` report what
 * is on screen. `composerGeometry()` reports the textarea's rendered height, scroll
 * height, `overflow-y` and the hero's top edge — the measurements the auto-grow browser
 * check asserts on. `?prompt=long` (or `homePageProbe.setPrompt(true)` at runtime) seeds
 * the draft with a multi-paragraph prompt so the textarea has to grow.
 */
import { useState } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";

import { HomeHero } from "../../src/components/HomeHero";
import { MessageInput } from "../../src/components/MessageInput";
import { StatusBar } from "../../src/components/StatusBar";
import { ThreadSidebar } from "../../src/components/ThreadSidebar";
import { WorkspaceBubble } from "../../src/components/WorkspaceBubble";
import type { ImageReadCall } from "../../src/lib/useImageData";
import { DEFAULT_TAG_NAMES } from "../../src/lib/threadTags";
import type { PendingAttachment } from "../../src/lib/attachmentLimits";
import type { ThreadMode } from "../../src/lib/threadPermissionMode";
import type { ThreadSummary, Workspace, WorkspaceGroup } from "../../src/lib/protocol";
import { applyTheme, type Theme } from "../../src/lib/theme";
import type { UpdaterState } from "../../src/lib/appUpdater";
import { saveSidebarWidth } from "../../src/lib/sidebarWidth";
import "../../src/index.css";

/**
 * Sidebar content: two workspaces with a couple of threads each, so the list area below
 * the header is not empty (an empty list would make the `bg-panel-top` vs `bg-panel`
 * contrast impossible to judge by eye).
 */
const SAMPLE_THREADS: Record<string, ThreadSummary[]> = {
  "/Users/you/Code/api-server": [
    thread("t-1", "Refactor the auth middleware", "/Users/you/Code/api-server"),
    thread("t-2", "Add pagination to /projects", "/Users/you/Code/api-server"),
    thread("t-3", "Investigate cold-start latency", "/Users/you/Code/api-server"),
  ],
  "/Users/you/Code/web-app": [
    thread("t-4", "Polish the settings dialog", "/Users/you/Code/web-app"),
    thread("t-5", "Fix table row hover flicker", "/Users/you/Code/web-app"),
  ],
};

function thread(id: string, title: string, cwd: string): ThreadSummary {
  return {
    thread_id: id,
    cwd,
    model: "claude-sonnet-4-5",
    created_at: 0,
    updated_at: 0,
    title,
  };
}

const GROUPS: WorkspaceGroup[] = Object.entries(SAMPLE_THREADS).map(([workspace, threads]) => ({
  workspace,
  exists: true,
  threads,
}));

const WORKSPACES: Workspace[] = [
  { path: "/Users/you/Code/api-server", exists: true },
  { path: "/Users/you/Code/web-app", exists: true },
];

/** Inert no-op stand-ins: the fixture only *shows* the shell, it never drives it. */
const noop = () => {};
const noopAsync = async () => true;
const noopGroup = async () => true;
const noopGroupId = async () => null;

/**
 * `image/read` seam. Required by `MessageInput` but never called here: the fixture has
 * no attachments, so no chip ever asks for a thumbnail.
 */
const inertImageCall: ImageReadCall = async () => {
  throw new Error("home-page fixture: image/read is not wired");
};

const afterFrame = (): Promise<void> =>
  new Promise((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  });

interface ProbeState {
  theme: Theme;
  /** `null` 表示不传 `updater`（侧栏不渲染更新按钮），与 App 里 web/iOS 路径一致。 */
  updater: UpdaterState | null;
}

/**
 * 截图时可经查询参数预置状态：`?updater=available|downloading|installing|error`
 * 与 `?sidebarWidth=200`（窄侧栏）。`window.homePageProbe.set(...)` 也可在
 * `--probe` 里运行时切换。这里只为截图服务，不参与生产逻辑。
 */
function initialUpdaterFromQuery(): UpdaterState | null {
  const phase = new URLSearchParams(window.location.search).get("updater");
  switch (phase) {
    case "available":
      return { phase: "available", version: "0.1.26", notes: "修复了若干问题。" };
    case "downloading":
      return {
        phase: "downloading",
        version: "0.1.26",
        downloadedBytes: 42 * 1024 * 1024,
        totalBytes: 100 * 1024 * 1024,
        percent: 42,
      };
    case "installing":
      return { phase: "installing", version: "0.1.26" };
    case "error":
      return { phase: "error", version: "0.1.26", message: "network timeout" };
    default:
      return null;
  }
}

/**
 * Realistic multi-paragraph prompt for `?prompt=long` (or `homePageProbe.setPrompt(true)`):
 * paragraphs, a bullet list and a fenced code block — about 30 wrapped lines at the
 * composer's `max-w-3xl` width, so it overflows both the home cap (`min(50vh, 460px)`)
 * and the chat cap (`min(36vh, 320px)`). Screenshot/geometry fixture only; keep in sync
 * with `composer-alignment.tsx`.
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

const queryWidth = Number(new URLSearchParams(window.location.search).get("sidebarWidth"));
if (Number.isFinite(queryWidth) && queryWidth > 0) {
  saveSidebarWidth(queryWidth);
}

/** `?prompt=long` seeds the draft so the textarea has to grow; default stays empty. */
const promptParam = new URLSearchParams(window.location.search).get("prompt");

function Fixture() {
  const [state, setState] = useState<ProbeState>({
    theme: "dark",
    updater: initialUpdaterFromQuery(),
  });
  // Controlled draft so typing works, exactly as `App` keeps `value` on the session.
  // `?prompt=long` starts with the multi-paragraph prompt instead of an empty draft.
  const [draft, setDraft] = useState(() => (promptParam === "long" ? LONG_PROMPT : ""));
  const [attachments] = useState<PendingAttachment[]>([]);
  const [mode, setMode] = useState<ThreadMode | null>("normal");
  // 草稿态工作区（作业同 App.tsx 的 `draftThread.cwd`）：默认沿用上次窗口所在
  // 工作区（与 StatusBar cwd 一致），点开气泡可切到另一个工作区。
  const [draftCwd, setDraftCwd] = useState<string | null>(
    WORKSPACES[0]?.path ?? null,
  );

  const mutate = (patch: Partial<ProbeState>) => {
    flushSync(() => setState((old) => ({ ...old, ...patch })));
  };

  Object.assign(window, {
    homePageProbe: {
      async set(opts: { theme?: Theme; updater?: UpdaterState | null }): Promise<void> {
        const theme = opts.theme;
        if (theme !== undefined) {
          flushSync(() => applyTheme(theme));
          mutate({ theme });
        }
        if (opts.updater !== undefined) {
          mutate({ updater: opts.updater });
        }
        await afterFrame();
      },
      state(): ProbeState {
        return { ...state };
      },
      /** Resolved palette actually on `<html>`; `auto` never reaches it. */
      resolvedTheme(): string {
        return document.documentElement.dataset.theme ?? "";
      },
      /**
       * 左右底栏几何：侧栏设置区（`[data-sidebar-footer]`）与主区 `StatusBar`
       * （`.app-statusbar`）的顶缘与高度。分隔线对齐的验收标准是 `deltaTop === 0`
       * 且两者高度都是 `--app-footer-height`（41px）；jsdom 量不到几何，只有真实
       * 浏览器能证明。
       */
      footerAlignment(): {
        sidebarTop: number;
        sidebarHeight: number;
        statusBarTop: number;
        statusBarHeight: number;
        deltaTop: number;
      } | null {
        const sidebar = document.querySelector<HTMLElement>("[data-sidebar-footer]");
        const statusBar = document.querySelector<HTMLElement>(".app-statusbar");
        if (!sidebar || !statusBar) return null;
        const s = sidebar.getBoundingClientRect();
        const b = statusBar.getBoundingClientRect();
        return {
          sidebarTop: s.top,
          sidebarHeight: s.height,
          statusBarTop: b.top,
          statusBarHeight: b.height,
          deltaTop: Math.abs(s.top - b.top),
        };
      },
      /**
       * 输入框自动增高的几何探针：textarea 渲染高度、内容滚动高度、`overflow-y`
       * 与首页 `h1` 的顶缘。`textareaHeight` 取值用 `getBoundingClientRect().height`
       *（含 padding/border），`overflowY` 用于断言触顶后转为内部滚动，`heroTop`
       * 用于断言极矮视口下首页标题不被裁到负坐标。无 textarea 时返回 `null`。
       */
      composerGeometry(): {
        textareaHeight: number;
        textareaScrollHeight: number;
        textareaOverflowY: string;
        heroTop: number | null;
      } | null {
        const textarea = document.querySelector<HTMLTextAreaElement>("textarea");
        if (!textarea) return null;
        const hero = document.querySelector<HTMLElement>('[data-testid="home-hero"] h1, h1');
        return {
          textareaHeight: textarea.getBoundingClientRect().height,
          textareaScrollHeight: textarea.scrollHeight,
          textareaOverflowY: getComputedStyle(textarea).overflowY,
          heroTop: hero ? hero.getBoundingClientRect().top : null,
        };
      },
      /** 运行时填充/清空草稿，供 `--probe "homePageProbe.setPrompt(true)"` 截图使用。 */
      setPrompt(long: boolean): void {
        flushSync(() => setDraft(long ? LONG_PROMPT : ""));
      },
      /** 运行时切换草稿工作区（传 `null` 看未选工作区的虚线气泡态）。 */
      setWorkspace(cwd: string | null): void {
        flushSync(() => setDraftCwd(cwd));
      },
    },
  });

  return (
    <div className="app-shell flex h-screen flex-col bg-surface text-fg">
      <div className="flex min-h-0 flex-1 flex-row">
        {/* Sidebar wrapper mirrors App: it must itself be a flex container with
            `min-h-0`, otherwise the `aside` sizes to its content and pushes the row
            taller than the viewport. */}
        <div className="flex min-h-0 shrink-0">
          <ThreadSidebar
            groups={GROUPS}
            workspaces={WORKSPACES}
            currentId={null}
            revealRequest={null}
            pinned={[]}
            statuses={new Map()}
            runningSubagents={0}
            unread={new Map()}
            onSelect={noop}
            onRename={noop}
            onDelete={noop}
            onFork={noop}
            onTogglePin={noop}
            onSetTag={noop}
            onBatchDelete={noop}
            onBatchFork={noop}
            onBatchTogglePin={noop}
            onBatchSetTag={noop}
            onCreateGroup={noopGroupId}
            onUpdateGroup={noopGroup}
            onSetGroupMembers={noopGroup}
            onDeleteGroup={noopGroup}
            onError={noop}
            tagNames={DEFAULT_TAG_NAMES}
            onReorderPinned={noop}
            onNew={noop}
            onRemoveWorkspace={noop}
            onBrowse={noop}
            onOpenKanban={noop}
            kanbanAdded={[]}
            onAddKanban={noop}
            onRemoveKanban={noop}
            activeKanbanProject={null}
            isMobile={false}
            onCollapseSidebar={noop}
            statusStale={false}
            onOpenSettings={noop}
            onLinkFolder={noop}
            onUnlinkFolder={noop}
            leadAgentEnabled={false}
            environmentSwitcher={null}
            updater={state.updater ? { state: state.updater, onInstall: noop } : undefined}
          />
        </div>
        <div className="app-main relative flex min-w-0 flex-1 flex-col bg-surface">
          {/* Transparent desktop drag strip: `h-9`, no background — it melts into
              `bg-surface`. Kept because it is part of the real shell geometry. */}
          <div
            data-main-topbar=""
            data-tauri-drag-region
            className="app-titlebar relative flex h-9 shrink-0 items-center justify-end px-3"
          />
          {/* Home-empty container, verbatim from `MainLayout` (the `!isHomeEmpty` branch
              is the chat column). Vertical centering comes from `mt-auto` on HomeHero and
              `mb-auto` on the composer wrapper instead of `justify-center`, so a short
              viewport pushes the hero against `pt-6` instead of clipping it at a negative
              top offset; `overflow-y-auto` keeps the rest reachable. */}
          <div className="relative flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-6 pt-6 pb-12">
            <HomeHero />
            <div key="composer" className="mb-auto w-full max-w-3xl shrink-0">
              <div data-composer-inner="" className="w-full">
                <div className="mb-2 flex justify-start">
                  <WorkspaceBubble
                    cwd={draftCwd}
                    workspaces={WORKSPACES}
                    onSelect={setDraftCwd}
                    onBrowse={noop}
                  />
                </div>
                <MessageInput
                  variant="home"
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
          {/* Window-level status bar, unconditional just as `MainLayout` renders it
              (it stays put under the kanban view too). Mounted here so the sidebar
              footer's `border-t` and the status bar's `border-t` can be measured
              together in a real browser. */}
          <StatusBar
            cwd="/Users/you/Code/api-server"
            status="connected"
            totals={{ input: 12_400, output: 3_200, cacheRead: 48_000, cacheWrite: 0 }}
            subagentTotals={{ input: 0, output: 0, cacheRead: 0 }}
            subagentCount={0}
            fallbackUsage={null}
          />
        </div>
      </div>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
