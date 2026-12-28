/**
 * Browser-only fixture for the LiveStage (实时预览台) + 左侧会话栏 + 详情栏 Tab 栏.
 *
 * Renders the **real** `ThreadSidebar`, the real `ThreadDetailPanel` with a static
 * `workspaceTabs` prop whose single tab is `preview`, and the real
 * `LivePreviewPanel` against the project's own
 * `index.css`, so one screenshot proves the sidebar tone, the accent tab
 * underline and the LiveStage surfaces together, in both themes.
 *
 * Nothing here re-implements a component's markup. The shell mirrors `App.tsx`:
 *
 *   div.app-shell  flex h-screen flex-col bg-surface text-fg
 *     div          flex min-h-0 flex-1 flex-row
 *       div        flex min-h-0 shrink-0   (sidebar wrapper)
 *         ThreadSidebar                   (currentId="t-1" → active selected row)
 *       div.app-main relative flex min-w-0 flex-1 flex-col bg-surface
 *         div.app-titlebar h-9 shrink-0   (transparent desktop drag strip)
 *         div        relative flex min-h-0 flex-1 justify-end
 *           ThreadDetailPanel             (workspaceTabs: single `preview` tab, demoWide → 640px)
 *
 * Query parameters (`?view=…`) and `window.liveStageProbe` drive the scenarios:
 *
 * - default / `?view=replay` — replaying step 3 of 5, with a Hot Reload bubble;
 * - `?view=live`             — LIVE, timeline, auto-reload on;
 * - `?view=empty`            — no URL yet, dashed empty card listing processes;
 * - `?view=guide`            — first-run guide card open over the stage;
 * - `?view=paused`           — replay paused at step 2, playing=false.
 *
 * `preview-frame` points at the fixture-local `live-stage-page.html` served by
 * the same Vite instance, so the rounded stage shows real framed content rather
 * than an unreachable-page error.
 */
import { useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";

import { ThreadSidebar } from "../../src/components/ThreadSidebar";
import { ThreadDetailPanel } from "../../src/components/ThreadDetailPanel";
import type { RpcCall } from "../../src/lib/rpcCall";
import {
  createInitialWorkspaceState,
  openSingletonTab,
  type SingletonTabKind,
  type UseWorkspaceTabsResult,
} from "../../src/hooks/useWorkspaceTabs";
import type { PreviewIntervalMs, PreviewState } from "../../src/hooks/usePreviewState";
import { DEFAULT_TAG_NAMES } from "../../src/lib/threadTags";
import type { ProcessInfo, ThreadSummary, Workspace, WorkspaceGroup } from "../../src/lib/protocol";
import type { PreviewStep, ViewportId } from "../../src/lib/preview";
import { saveExpandedWorkspaces } from "../../src/lib/workspaceExpansion";
import { applyTheme, type Theme } from "../../src/lib/theme";
import "../../src/index.css";

type View = "replay" | "live" | "empty" | "guide" | "paused";

const THREADS: ThreadSummary[] = [
  {
    thread_id: "t-1",
    cwd: "/Users/you/Code/web-app",
    model: "claude-sonnet-4-5",
    created_at: 0,
    updated_at: 0,
    title: "Polish the settings dialog",
  },
  {
    thread_id: "t-2",
    cwd: "/Users/you/Code/web-app",
    model: "claude-sonnet-4-5",
    created_at: 0,
    updated_at: 0,
    title: "Fix table row hover flicker",
  },
  {
    thread_id: "t-3",
    cwd: "/Users/you/Code/web-app",
    model: "claude-sonnet-4-5",
    created_at: 0,
    updated_at: 0,
    title: "Add empty state to activity feed",
  },
];

const GROUPS: WorkspaceGroup[] = [
  {
    workspace: "/Users/you/Code/web-app",
    exists: true,
    threads: THREADS,
  },
  {
    workspace: "/Users/you/Code/api-server",
    exists: true,
    threads: [
      {
        thread_id: "t-4",
        cwd: "/Users/you/Code/api-server",
        model: "claude-sonnet-4-5",
        created_at: 0,
        updated_at: 0,
        title: "Refactor the auth middleware",
      },
    ],
  },
];

const WORKSPACES: Workspace[] = [
  { path: "/Users/you/Code/web-app", exists: true },
  { path: "/Users/you/Code/api-server", exists: true },
];

const STEPS: PreviewStep[] = [
  {
    step: 1,
    turn_id: "turn-1",
    timestamp_ms: 1_700_000_000_000,
    files: ["src/components/LivePreviewPanel.tsx"],
    summary: "重构 LiveStage 外壳",
    skipped: false,
  },
  {
    step: 2,
    turn_id: "turn-2",
    timestamp_ms: 1_700_000_060_000,
    files: ["src/components/LivePreviewPanel.tsx", "src/components/LiveStageGuideCard.tsx"],
    summary: "圆角画布与状态气泡",
    skipped: false,
  },
  {
    step: 3,
    turn_id: "turn-3",
    timestamp_ms: 1_700_000_120_000,
    files: ["src/components/LivePreviewPanel.tsx"],
    summary: "时间轴与步骤胶囊",
    skipped: false,
  },
  {
    step: 4,
    turn_id: "turn-4",
    timestamp_ms: 1_700_000_180_000,
    files: ["src/components/LivePreviewPanel.tsx", "src/index.css"],
    summary: "Auto reload 拨动开关",
    skipped: false,
  },
  {
    step: 5,
    turn_id: "turn-5",
    timestamp_ms: 1_700_000_240_000,
    files: ["src/components/LivePreviewPanel.tsx"],
    summary: "探测下拉与地址栏",
    skipped: true,
  },
];

/**
 * The stage iframe loads a page served by the same Vite instance that hosts this
 * fixture, so the frame shows real content (a settings dialog) instead of
 * Chrome's unreachable-page error. `validatePreviewUrl` accepts the loopback
 * origin, and the URL is short enough to sit in the address field.
 */
const LIVE_URL = `${window.location.origin}/scripts/browser/live-stage-page.html`;

const PROCESSES: ProcessInfo[] = [
  {
    process_id: "proc-dev-web",
    name: "dev-web",
    pid: 4242,
    command: "npm run dev -- --host 127.0.0.1 --port 5173",
    cwd: "/Users/you/Code/web-app",
    status: { state: "ready" },
    ready: true,
    on_exit: "kill",
    exit_code: null,
    elapsed_sec: 42.5,
    prevent_idle_sleep: true,
    detected_urls: [LIVE_URL],
  },
];

const DETECTED = [
  {
    url: LIVE_URL,
    processId: "proc-dev-web",
    processName: "dev-web",
  },
];


/** `ThreadDetailPanel` now needs an RPC call handle; this fixture has no backend. */
const fakeCall: RpcCall = () => Promise.reject(new Error("no rpc in fixture"));

/** Static tab set for the fixture (no interactivity needed; the check script only reads DOM). */
function stubWorkspaceTabs(
  kinds: SingletonTabKind[],
  active: SingletonTabKind,
): UseWorkspaceTabsResult {
  let state = kinds.reduce(
    (acc, kind) => openSingletonTab(acc, kind),
    createInitialWorkspaceState(),
  );
  state = openSingletonTab(state, active);
  const activeTab = state.tabs.find((tab) => tab.id === state.activeTabId)!;
  return {
    tabs: state.tabs,
    activeTab,
    openNewTab: () => {},
    openSingletonTab: () => {},
    openFileTab: () => {},
    activateTab: () => {},
    closeTab: () => {},
    setFileTabDirty: () => {},
    removeSingletonTab: () => {},
  };
}

const PREVIEW_TABS = stubWorkspaceTabs(["preview"], "preview");

const noop = () => {};
const noopAsync = async (): Promise<void> => {};
const noopGroup = async () => true;
const noopGroupId = async () => null;

// Workspaces default to collapsed; expand the first one so the active row is visible.
saveExpandedWorkspaces(new Set(["/Users/you/Code/web-app"]));

/** localStorage key read by `LivePreviewPanel` to decide whether to open the guide. */
const GUIDE_SEEN_KEY = "yi-agent.liveStage.guide.seen";

function viewFromQuery(): View {
  const raw = new URLSearchParams(window.location.search).get("view");
  switch (raw) {
    case "live":
    case "empty":
    case "guide":
    case "paused":
      return raw;
    default:
      return "replay";
  }
}

const INITIAL_VIEW = viewFromQuery();
if (INITIAL_VIEW !== "guide") {
  // Skip the first-run guide card unless the scenario asks for it.
  try {
    localStorage.setItem(GUIDE_SEEN_KEY, "v1");
  } catch {
    // private mode: guide simply opens; harmless for a screenshot
  }
}

interface FixtureState {
  view: View;
  url: string;
  viewport: ViewportId;
  demoWide: boolean;
  autoReload: boolean;
  playing: boolean;
  intervalMs: PreviewIntervalMs;
  checkoutStep: number | null;
  hotReloadToast: { step: number; files: string[] } | null;
  loading: boolean;
  error: string | null;
}

function initialState(view: View): FixtureState {
  switch (view) {
    case "live":
      return {
        view,
        url: LIVE_URL,
        viewport: "auto",
        demoWide: true,
        autoReload: true,
        playing: false,
        intervalMs: 1500,
        checkoutStep: null,
        hotReloadToast: null,
        loading: false,
        error: null,
      };
    case "empty":
      return {
        view,
        url: "",
        viewport: "auto",
        demoWide: true,
        autoReload: true,
        playing: false,
        intervalMs: 1500,
        checkoutStep: null,
        hotReloadToast: null,
        loading: false,
        error: null,
      };
    case "paused":
      return {
        view,
        url: LIVE_URL,
        viewport: "auto",
        demoWide: true,
        autoReload: true,
        playing: false,
        intervalMs: 1500,
        checkoutStep: 2,
        hotReloadToast: null,
        loading: false,
        error: null,
      };
    case "guide":
      return {
        view,
        url: LIVE_URL,
        viewport: "auto",
        demoWide: true,
        autoReload: true,
        playing: false,
        intervalMs: 1500,
        checkoutStep: 3,
        hotReloadToast: null,
        loading: false,
        error: null,
      };
    case "replay":
    default:
      return {
        view,
        url: LIVE_URL,
        viewport: "auto",
        demoWide: true,
        autoReload: true,
        playing: false,
        intervalMs: 1500,
        checkoutStep: 3,
        hotReloadToast: {
          step: 3,
          files: ["src/components/LivePreviewPanel.tsx"],
        },
        loading: false,
        error: null,
      };
  }
}

const afterFrame = (): Promise<void> =>
  new Promise((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  });

declare global {
  interface Window {
    liveStageProbe?: {
      set: (patch: Partial<FixtureState>) => Promise<void>;
      theme: (theme: Theme) => void;
      state: () => FixtureState;
      geometry: () => Record<string, unknown> | null;
    };
  }
}

function Fixture() {
  const [s, setS] = useState<FixtureState>(() => initialState(INITIAL_VIEW));
  const [reloadNonce, setReloadNonce] = useState(0);
  // Bumped on every scenario switch so `LivePreviewPanel` remounts: the guide card
  // reads its `seen` flag once in a `useState` initializer, so a probe switching
  // to `guide` must remount after clearing that flag.
  const [remount, setRemount] = useState(0);
  const sRef = useRef(s);
  sRef.current = s;

  const patch = (next: Partial<FixtureState>) => {
    flushSync(() => setS((old) => ({ ...old, ...next })));
  };

  useEffect(() => {
    Object.assign(window, {
      liveStageProbe: {
        async set(next: Partial<FixtureState>): Promise<void> {
          if (next.view !== undefined) {
            try {
              if (next.view === "guide") localStorage.removeItem(GUIDE_SEEN_KEY);
              else localStorage.setItem(GUIDE_SEEN_KEY, "v1");
            } catch {
              // private mode: harmless for a screenshot
            }
            flushSync(() => {
              setS(initialState(next.view as View));
              setRemount((n) => n + 1);
            });
          }
          const rest: Partial<FixtureState> = { ...next };
          delete rest.view;
          if (Object.keys(rest).length > 0) {
            flushSync(() => setS((old) => ({ ...old, ...rest })));
          }
          await afterFrame();
        },
        theme(theme: Theme): void {
          applyTheme(theme);
        },
        state(): FixtureState {
          return { ...sRef.current };
        },
        geometry() {
          const panel = document.querySelector<HTMLElement>(
            'aside[aria-label="会话详情"]',
          );
          const canvas = document.querySelector<HTMLElement>(
            '[data-testid="preview-canvas"]',
          );
          const stage = document.querySelector<HTMLElement>(
            '[data-testid="preview-stage"]',
          );
          if (!panel || !canvas || !stage) return null;
          const p = panel.getBoundingClientRect();
          const c = canvas.getBoundingClientRect();
          const st = stage.getBoundingClientRect();
          return {
            panelWidth: p.width,
            panelScrollOverflow:
              panel.scrollWidth - panel.clientWidth,
            canvasWidth: c.width,
            canvasHeight: c.height,
            stageWidth: st.width,
            stageHeight: st.height,
            stageInsideCanvas:
              st.left >= c.left - 1 &&
              st.right <= c.right + 1 &&
              st.top >= c.top - 1 &&
              st.bottom <= c.bottom + 1,
            tabs: Array.from(
              panel.querySelectorAll<HTMLElement>('[role="tab"]'),
            ).map((tab) => ({
              text: tab.textContent?.trim() ?? "",
              selected: tab.getAttribute("aria-selected") === "true",
              borderBottom: getComputedStyle(tab).borderBottomColor,
              fontWeight: getComputedStyle(tab).fontWeight,
            })),
            activeRow: (() => {
              const row = document.querySelector<HTMLElement>(
                '[data-thread-row][aria-current="true"]',
              );
              if (!row) return null;
              const cs = getComputedStyle(row);
              return {
                id: row.getAttribute("data-thread-row"),
                background: cs.backgroundColor,
                color: cs.color,
              };
            })(),
          };
        },
      },
    });
    applyTheme("dark");
  }, []);

  const state: PreviewState = {
    url: s.url,
    setUrl: (next) => patch({ url: next }),
    detectedUrls: s.url === "" ? [] : DETECTED,
    reloadNonce,
    reload: () => setReloadNonce((n) => n + 1),
    autoReload: s.autoReload,
    toggleAutoReload: () => patch({ autoReload: !s.autoReload }),
    viewport: s.viewport,
    setViewport: (next) => patch({ viewport: next }),
    demoWide: s.demoWide,
    toggleDemoWide: () => patch({ demoWide: !s.demoWide }),
    steps: s.url === "" ? [] : STEPS,
    checkoutStep: s.checkoutStep,
    playing: s.playing,
    play: () => patch({ playing: true }),
    pause: () => patch({ playing: false }),
    intervalMs: s.intervalMs,
    setIntervalMs: (next) => patch({ intervalMs: next }),
    hotReloadToast: s.hotReloadToast,
    refreshTimeline: async () => {},
    checkout: async (step) => patch({ checkoutStep: step }),
    toggleSkipped: async () => {},
    onSnapshotAdded: noop,
    loading: s.loading,
    error: s.error,
  };

  return (
    <div className="app-shell flex h-screen flex-col bg-surface text-fg">
      <div className="flex min-h-0 flex-1 flex-row">
        {/* Sidebar wrapper mirrors App: a flex container with `min-h-0`. */}
        <div className="flex min-h-0 shrink-0">
          <ThreadSidebar
            groups={GROUPS}
            workspaces={WORKSPACES}
            currentId="t-1"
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
          />
        </div>
        <div className="app-main relative flex min-w-0 flex-1 flex-col bg-surface">
          <div
            data-main-topbar=""
            data-tauri-drag-region
            className="app-titlebar relative flex h-9 shrink-0 items-center justify-end px-3"
          />
          <div className="flex min-h-0 flex-1 justify-end">
            <ThreadDetailPanel
              workspaceTabs={PREVIEW_TABS}
              threadId={`t-1-${s.view}-${remount}`}
              workspaceRoot={null}
              call={fakeCall}
              onClose={noop}
              railRows={[]}
              activeCount={0}
              selectedTaskId={null}
              onOpenTask={noop}
              traceProps={null}
              diffProps={{
                diff: null,
                loading: false,
                error: null,
                activeCommit: null,
                onRefresh: noop,
                onOpenCommit: noop,
                onCloseCommit: noop,
                note: null,
              }}
              processProps={{
                processes: PROCESSES,
                selectedProcessId: null,
                onOpenProcess: noop,
                onCloseProcess: noop,
                output: null,
                onKill: noopAsync,
              }}
              isMobile={false}
              livePreviewEnabled
              previewProps={{
                state,
                processes: PROCESSES,
                onJumpToDiff: noop,
                threadId: `t-1-${s.view}-${remount}`,
              }}
            />
          </div>
        </div>
      </div>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
