/**
 * Browser-only fixture for the background process panel.
 *
 * Renders the **real** `ThreadDetailPanel` with a static `workspaceTabs` prop
 * whose single tab is `processes`, the real `ProcessRail` / `ProcessDetail`,
 * and the project's own `index.css`. Nothing
 * here fakes layout: the rail is 260px wide because `ThreadDetailPanel` reads its
 * width from `loadPanelWidth`, which is the same path the shipped app takes.
 *
 * Four scenarios sit side by side at the narrowest allowed panel width (260px):
 *
 * 1. empty      — one row of nothing: the empty state the tab shows on a fresh
 *                 session;
 * 2. list       — six rows covering every status the wire protocol can produce
 *                 (starting / ready + 防休眠 / exited(0) / exited(1) /
 *                 failed_to_start / killed);
 * 3. detail     — a ready process with long stdout, non-empty stderr and the `ⓘ`
 *                 metadata panel expanded;
 * 4. detailFailed — a `failed_to_start` process: the reason banner plus stderr,
 *                 which is where a start failure actually explains itself.
 *
 * `window.processProbe` drives scenario, theme and width so the screenshot CLI can
 * reach any of them without a fixture reload. Clicks are used instead of copying
 * `ProcessDetail`'s internal state out into props, because those states (info
 * expanded, stream selected, kill confirm) are owned by the component: driving the
 * real buttons is the only way the screenshot proves the real interaction.
 */
import { useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";

import { ThreadDetailPanel } from "../../src/components/ThreadDetailPanel";
import type { RpcCall } from "../../src/lib/rpcCall";
import {
  createInitialWorkspaceState,
  openSingletonTab,
  type SingletonTabKind,
  type UseWorkspaceTabsResult,
} from "../../src/hooks/useWorkspaceTabs";
import type { ProcessInfo } from "../../src/lib/protocol";
import { applyTheme, type Theme } from "../../src/lib/theme";
import "../../src/index.css";

type View = "empty" | "list" | "detail" | "detailFailed";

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

const PROCESS_TABS = stubWorkspaceTabs(["processes"], "processes");
type Layout = "gallery" | "single";
type Stream = "stdout" | "stderr";

interface Output {
  stdout: string;
  stderr: string;
  truncated: boolean;
}

/** A `process/list` row with every field spelled out, as the daemon serialises it. */
function proc(over: Partial<ProcessInfo> & Pick<ProcessInfo, "process_id">): ProcessInfo {
  return {
    name: null,
    pid: null,
    command: "",
    cwd: "/Users/someone/Documents/TechnicalStuff/projects/personalProjects/yi-agent",
    status: { state: "running" },
    ready: false,
    on_exit: "kill",
    exit_code: null,
    elapsed_sec: 12,
    prevent_idle_sleep: false,
    ...over,
  };
}

/** A path long enough to matter at 260px and free of spaces, so wrapping is tested. */
const LONG_PATH =
  "/Users/someone/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/" +
  "desktop-process-uiux/desktop/src/components/DeeplyNestedWithoutAnySpaces/SomeVeryLongFileName.tsx";

const READY = proc({
  process_id: "proc-4f21",
  name: "frontend dev server",
  pid: 41207,
  command: "npm run dev -- --host 127.0.0.1 --port 5173",
  status: { state: "ready" },
  ready: true,
  elapsed_sec: 312.4,
  prevent_idle_sleep: true,
});

const FAILED = proc({
  process_id: "proc-9c03",
  name: "sidecar",
  command: "/Applications/yi-agent.app/Contents/MacOS/yi-agent app-server --listen stdio://",
  cwd: "/Users/someone/Documents/TechnicalStuff/projects/personalProjects/yi-agent/desktop",
  status: {
    state: "failed_to_start",
    reason:
      "ENOENT: 找不到可执行文件 /Applications/yi-agent.app/Contents/MacOS/yi-agent" +
      "（打包产物里只复制了 desktop 启动器）",
  },
  on_exit: "keep",
  elapsed_sec: 0.3,
});

/** Six rows, one per wire status, in the order the daemon would list them. */
const MIXED: ProcessInfo[] = [
  proc({
    process_id: "proc-1a07",
    name: "web-preview",
    command: "npm run dev -- --port 5173",
    status: { state: "starting" },
    elapsed_sec: 2.4,
  }),
  READY,
  proc({
    process_id: "proc-77b2",
    name: "unit test run",
    pid: 41255,
    command: "npx vitest run src/lib/processes.test.ts",
    status: { state: "exited", code: 0 },
    exit_code: 0,
    elapsed_sec: 61.2,
  }),
  proc({
    process_id: "proc-88d1",
    name: "typecheck",
    pid: 41288,
    command: "npx tsc --noEmit",
    status: { state: "exited", code: 1 },
    exit_code: 1,
    elapsed_sec: 88.9,
  }),
  FAILED,
  proc({
    process_id: "proc-5e40",
    name: "watch loop",
    pid: 41290,
    command: "cargo watch -x check -s 'cargo fmt --all'",
    status: { state: "killed" },
    elapsed_sec: 145,
  }),
];

const READY_STDOUT = [
  "VITE v8.0.16  ready in 412 ms",
  "",
  "  ➜  Local:   http://127.0.0.1:5173/",
  "  ➜  Network: http://10.0.0.23:5173/",
  "  ➜  press h + enter to show help",
  "",
  "10:02:11 [vite] page reload src/App.tsx",
  "10:02:19 [vite] hmr update /src/components/ProcessDetail.tsx",
  "10:02:26 [vite] hmr update /src/components/ProcessRail.tsx",
  "10:02:31 [tailwind] rebuilding stylesheet…",
  "10:02:31 [tailwind] done in 38 ms",
  "10:02:47 [vite] hmr update /src/components/ThreadDetailPanel.tsx",
  "10:03:02 GET / 200 4 ms",
  "10:03:02 GET /src/main.tsx 200 2 ms",
  "10:03:02 GET /src/index.css 200 6 ms",
  "10:03:14 [vite] hmr update /src/lib/processes.ts",
  "10:03:29 [vite] page reload src/components/StatusBar.tsx",
  "10:03:41 [tailwind] rebuilding stylesheet…",
  "10:03:41 [tailwind] done in 41 ms",
  "10:04:05 GET /scripts/browser/process-panel.html 200 1 ms",
  "10:04:05 GET /scripts/browser/process-panel.tsx 200 3 ms",
  "10:04:06 [vite] hmr update /src/components/ProcessStatusIcon.tsx",
  "10:04:18 [tailwind] rebuilding stylesheet…",
  "10:04:18 [tailwind] done in 36 ms",
  "",
].join("\n");

const READY_STDERR = [
  "10:01:58 [vite] warning: dynamically imported module is never used:",
  `  ${LONG_PATH}`,
  `  imported by /Users/someone/Documents/TechnicalStuff/projects/personalProjects/yi-agent/desktop/src/App.tsx`,
  "10:02:31 [tailwind] source scan skipped (outside content globs):",
  `  ${LONG_PATH}`,
  "10:04:18 [tailwind] 2 candidates ignored: text-[11px], bg-diff-del-bg/40",
  "",
].join("\n");

const FAILED_STDOUT = [
  "超时 2000ms 内未收到 hello",
  "",
].join("\n");

const FAILED_STDERR = [
  "error: failed to spawn sidecar",
  `  cause: ENOENT: no such file or directory, posix_spawn '${LONG_PATH.replace(
    "src/components/DeeplyNestedWithoutAnySpaces/SomeVeryLongFileName.tsx",
    "Contents/MacOS/yi-agent",
  )}'`,
  "  hint: 重新运行 `npm run sidecar:release` 或检查打包产物的 externalBin 配置",
  "",
].join("\n");

const OUTPUT: Record<string, Output> = {
  [READY.process_id]: { stdout: READY_STDOUT, stderr: READY_STDERR, truncated: false },
  [FAILED.process_id]: { stdout: FAILED_STDOUT, stderr: FAILED_STDERR, truncated: false },
};

/** Per-scenario defaults a plain screenshot must already show. */
const DEFAULTS: Record<View, { infoOpen: boolean; stream: Stream; killConfirm: boolean }> = {
  empty: { infoOpen: false, stream: "stdout", killConfirm: false },
  list: { infoOpen: false, stream: "stdout", killConfirm: false },
  detail: { infoOpen: true, stream: "stdout", killConfirm: false },
  // A start failure explains itself on stderr, so that is the stream worth showing.
  detailFailed: { infoOpen: false, stream: "stderr", killConfirm: false },
};

const TITLES: Record<View, string> = {
  empty: "① 空态 · 暂无后台进程",
  list: "② 列表 · 6 条混合状态",
  detail: "③ 详情 · 就绪 + ⓘ 元数据",
  detailFailed: "④ 详情 · 启动失败 + stderr",
};

const GALLERY: View[] = ["empty", "list", "detail", "detailFailed"];

/** Narrowest allowed panel width — the case every layout rule was designed against. */
const GALLERY_WIDTH = 260;

// `ThreadDetailPanel` reads its width once at mount from localStorage, so the width
// has to be in place before the first render (and re-written before each remount).
function writeWidth(width: number): void {
  try {
    localStorage.setItem("yi-agent.panelWidth", String(width));
  } catch {
    /* storage unavailable: the panel falls back to its default width */
  }
}
writeWidth(GALLERY_WIDTH);

/** Scope DOM queries to one scenario column so gallery mode can drive each panel. */
function scope(view: View): ParentNode {
  return document.querySelector<HTMLElement>(`[data-scenario="${view}"]`) ?? document;
}

function infoButton(view: View): HTMLButtonElement | null {
  return scope(view).querySelector<HTMLButtonElement>('button[aria-label="查看完整进程信息"]');
}

function setInfo(view: View, open: boolean): void {
  const button = infoButton(view);
  if (button === null) return;
  if ((button.getAttribute("aria-expanded") === "true") !== open) button.click();
}

function setStream(view: View, stream: Stream): void {
  const tabs = [
    ...scope(view).querySelectorAll<HTMLButtonElement>('[aria-label="输出流"] button[role="tab"]'),
  ];
  const tab = tabs.find((candidate) => (candidate.textContent ?? "").trim().startsWith(stream));
  if (tab === undefined) return;
  if (tab.getAttribute("aria-selected") !== "true") tab.click();
}

function setKillConfirm(view: View, open: boolean): void {
  const root = scope(view);
  const buttons = [...root.querySelectorAll<HTMLButtonElement>("button")];
  const text = (button: HTMLButtonElement) => (button.textContent ?? "").trim();
  if (open) {
    const trigger = buttons.find((button) => text(button) === "终止进程");
    trigger?.click();
    return;
  }
  const cancel = buttons.find((button) => text(button) === "取消");
  cancel?.click();
}

/** Scroll the log to the top and tell React, so the 「回到最新 ↓」 affordance appears. */
function scrollUp(view: View = "detail"): void {
  const scroller = scope(view).querySelector<HTMLElement>(
    '[data-testid="process-stdout"], [data-testid="process-stderr"]',
  );
  if (scroller === null) return;
  scroller.scrollTop = 0;
  scroller.dispatchEvent(new Event("scroll", { bubbles: true }));
}

function outputFor(selected: string | null): Output | null {
  return selected === null ? null : (OUTPUT[selected] ?? null);
}

function panelProps(view: View) {
  const processes = view === "empty" ? [] : MIXED;
  const selectedProcessId =
    view === "detail" ? READY.process_id : view === "detailFailed" ? FAILED.process_id : null;

  return {
    workspaceTabs: PROCESS_TABS,
    threadId: "t-1",
    workspaceRoot: null,
    call: fakeCall,
    onClose: () => {},
    railRows: [],
    activeCount: 0,
    selectedTaskId: null,
    onOpenTask: () => {},
    traceProps: null,
    // Never rendered (the tab is always `processes`) but required by the prop type.
    diffProps: {
      diff: null,
      loading: false,
      error: null,
      activeCommit: null,
      onRefresh: () => {},
      onOpenCommit: () => {},
      onCloseCommit: () => {},
      note: null,
    },
    processProps: {
      processes,
      selectedProcessId,
      onOpenProcess: () => {},
      onCloseProcess: () => {},
      output: outputFor(selectedProcessId),
      // Killing is a no-op here: the fixture only ever *shows* the confirm step.
      onKill: () => Promise.resolve(),
    },
    isMobile: false,
  };
}

function visibleDetailViews(layout: Layout, view: View): View[] {
  if (layout === "single") return view === "detail" || view === "detailFailed" ? [view] : [];
  return ["detail", "detailFailed"];
}

const afterFrame = (): Promise<void> =>
  new Promise((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  });

interface ProbeState {
  layout: Layout;
  view: View;
  width: number;
  panelKey: number;
}

function Fixture() {
  const [state, setState] = useState<ProbeState>({
    layout: "gallery",
    view: "list",
    width: GALLERY_WIDTH,
    panelKey: 0,
  });
  const stateRef = useRef(state);
  stateRef.current = state;

  // Mounted panels start from the scenario defaults; probes change them afterwards.
  useEffect(() => {
    for (const view of visibleDetailViews(state.layout, state.view)) {
      const wanted = DEFAULTS[view];
      setStream(view, wanted.stream);
      setKillConfirm(view, wanted.killConfirm);
      setInfo(view, wanted.infoOpen);
    }
  }, [state.layout, state.view, state.width, state.panelKey]);

  useEffect(() => {
    const mutate = (patch: Partial<ProbeState>) => {
      flushSync(() => setState((old) => ({ ...old, ...patch })));
    };

    const apply = () => {
      const current = stateRef.current;
      for (const view of visibleDetailViews(current.layout, current.view)) {
        const wanted = DEFAULTS[view];
        setStream(view, wanted.stream);
        setKillConfirm(view, wanted.killConfirm);
        setInfo(view, wanted.infoOpen);
      }
    };

    Object.assign(window, {
      processProbe: {
        /**
         * Drive scenario, theme, width and detail-view state in one call.
         *
         * `view: "gallery"` shows all four columns side by side; any concrete view
         * narrows to that one column, which is what the per-viewport checks do.
         */
        async set(opts: {
          view?: View | "gallery";
          theme?: Theme;
          width?: number;
          infoOpen?: boolean;
          killConfirm?: boolean;
          stream?: Stream;
        }): Promise<void> {
          if (opts.theme !== undefined) flushSync(() => applyTheme(opts.theme));

          const patch: Partial<ProbeState> = {};
          if (opts.view !== undefined) {
            if (opts.view === "gallery") patch.layout = "gallery";
            else {
              patch.layout = "single";
              patch.view = opts.view;
            }
          }
          if (opts.width !== undefined && opts.width !== stateRef.current.width) {
            writeWidth(opts.width);
            patch.width = opts.width;
            // Width is read at mount, so a width change means a remount.
            patch.panelKey = stateRef.current.panelKey + 1;
          }
          if (Object.keys(patch).length > 0) mutate(patch);
          await afterFrame();

          const targets = visibleDetailViews(stateRef.current.layout, stateRef.current.view);
          for (const view of targets) {
            if (opts.stream !== undefined) setStream(view, opts.stream);
            if (opts.infoOpen !== undefined) setInfo(view, opts.infoOpen);
            if (opts.killConfirm !== undefined) setKillConfirm(view, opts.killConfirm);
          }
          await afterFrame();
        },
        openInfo(): void {
          for (const view of visibleDetailViews(stateRef.current.layout, stateRef.current.view)) {
            setInfo(view, true);
          }
        },
        closeInfo(): void {
          for (const view of visibleDetailViews(stateRef.current.layout, stateRef.current.view)) {
            setInfo(view, false);
          }
        },
        openKillConfirm(): void {
          for (const view of visibleDetailViews(stateRef.current.layout, stateRef.current.view)) {
            setKillConfirm(view, true);
          }
        },
        cancelKillConfirm(): void {
          for (const view of visibleDetailViews(stateRef.current.layout, stateRef.current.view)) {
            setKillConfirm(view, false);
          }
        },
        selectStderr(): void {
          for (const view of visibleDetailViews(stateRef.current.layout, stateRef.current.view)) {
            setStream(view, "stderr");
          }
        },
        selectStdout(): void {
          for (const view of visibleDetailViews(stateRef.current.layout, stateRef.current.view)) {
            setStream(view, "stdout");
          }
        },
        scrollUp(): void {
          for (const view of visibleDetailViews(stateRef.current.layout, stateRef.current.view)) {
            scrollUp(view);
          }
        },
        /** Restore the scenario defaults after a probe changed them. */
        reset(): void {
          apply();
        },
        panelWidth(): number {
          const panel = scope(
            stateRef.current.layout === "single" ? stateRef.current.view : "list",
          ).querySelector<HTMLElement>('aside[aria-label="会话详情"]');
          return panel?.getBoundingClientRect().width ?? 0;
        },
        state(): ProbeState {
          return { ...stateRef.current };
        },
      },
    });
  }, []);

  const panelKeyFor = (view: View) => `${view}-${state.width}-${state.panelKey}`;

  if (state.layout === "single") {
    return (
      <div className="flex h-screen flex-col gap-2 overflow-hidden bg-surface p-3">
        <p className="shrink-0 truncate text-[11px] text-fg-subtle">{TITLES[state.view]}</p>
        <div className="flex min-h-0 flex-1">
          <ThreadDetailPanel key={panelKeyFor(state.view)} {...panelProps(state.view)} />
        </div>
      </div>
    );
  }

  return (
    <div className="flex h-screen items-stretch gap-3 overflow-hidden bg-surface p-3">
      {GALLERY.map((view) => (
        <section
          key={view}
          data-scenario={view}
          className="flex min-h-0 min-w-0 flex-col"
        >
          <p className="mb-1 shrink-0 truncate text-[11px] text-fg-subtle">{TITLES[view]}</p>
          <div className="flex min-h-0 flex-1">
            <ThreadDetailPanel key={panelKeyFor(view)} {...panelProps(view)} />
          </div>
        </section>
      ))}
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
