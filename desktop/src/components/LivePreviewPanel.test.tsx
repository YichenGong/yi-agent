/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { I18nProvider } from "../lib/i18n";
import type { PreviewStep } from "../lib/preview";
import type { ProcessInfo } from "../lib/protocol";
import type { PreviewState } from "../hooks/usePreviewState";
import { usePreviewState } from "../hooks/usePreviewState";
import { notifyPreviewSnapshotAdded } from "../lib/previewBus";
import { LivePreviewPanel } from "./LivePreviewPanel";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  localStorage.clear();
});

const step = (n: number, files: string[] = [], skipped = false): PreviewStep => ({
  step: n,
  turn_id: "turn-1",
  timestamp_ms: 1_700_000_000_000 + n,
  files,
  summary: `update file-${n}.ts`,
  skipped,
});

const proc = (id: string, urls: string[], state = "running"): ProcessInfo => ({
  process_id: id,
  name: `dev-${id}`,
  pid: 4242,
  command: "npm run dev",
  cwd: "/w",
  status: { state },
  ready: false,
  on_exit: "kill",
  exit_code: null,
  elapsed_sec: 1,
  detected_urls: urls,
});

function makeState(over: Partial<PreviewState> = {}): PreviewState {
  return {
    url: "http://localhost:5173",
    setUrl: vi.fn(),
    detectedUrls: [],
    reloadNonce: 0,
    reload: vi.fn(),
    viewport: "auto",
    setViewport: vi.fn(),
    demoWide: false,
    toggleDemoWide: vi.fn(),
    autoReload: true,
    toggleAutoReload: vi.fn(),
    steps: [],
    checkoutStep: null,
    playing: false,
    play: vi.fn(),
    pause: vi.fn(),
    intervalMs: 1500,
    setIntervalMs: vi.fn(),
    hotReloadToast: null,
    refreshTimeline: vi.fn().mockResolvedValue(undefined),
    checkout: vi.fn().mockResolvedValue(undefined),
    toggleSkipped: vi.fn().mockResolvedValue(undefined),
    onSnapshotAdded: vi.fn(),
    loading: false,
    error: null,
    ...over,
  };
}

function renderPanel(
  state: PreviewState,
  processes: ProcessInfo[] = [],
  onJumpToDiff = vi.fn(),
  turnRunning = false,
) {
  const utils = render(
    <I18nProvider language="zh-CN">
      <LivePreviewPanel
        state={state}
        processes={processes}
        onJumpToDiff={onJumpToDiff}
        turnRunning={turnRunning}
      />
    </I18nProvider>,
  );
  return { ...utils, onJumpToDiff };
}

describe("LivePreviewPanel", () => {
  it("shows LIVE when a URL is connected and no step is checked out", () => {
    renderPanel(makeState());
    const dot = screen.getByTestId("preview-status");
    expect(dot.getAttribute("data-status")).toBe("live");
    expect(dot.getAttribute("aria-label")).toBe("LIVE");
    expect(screen.getByTestId("preview-frame")).toBeTruthy();
  });

  it("shows 回放 while a historical step is checked out", () => {
    renderPanel(makeState({ steps: [step(1), step(2)], checkoutStep: 1 }));
    expect(screen.getByTestId("preview-status").getAttribute("data-status")).toBe("replay");
    expect(screen.getByTestId("preview-status").getAttribute("aria-label")).toBe("回放");
    expect(screen.getByTestId("preview-back-to-live")).toBeTruthy();
  });

  it("shows 未连接 and a clear error when the URL is not a local http address", () => {
    renderPanel(makeState({ url: "https://example.com" }));
    expect(screen.getByTestId("preview-status").getAttribute("data-status")).toBe(
      "disconnected",
    );
    expect(screen.getByTestId("preview-url-error").textContent).toContain("localhost");
    expect(screen.queryByTestId("preview-frame")).toBeNull();
    expect(screen.getByTestId("preview-empty")).toBeTruthy();
  });

  it("does not flag an empty URL as an error", () => {
    renderPanel(makeState({ url: "" }));
    expect(screen.queryByTestId("preview-url-error")).toBeNull();
    expect(screen.getByText("尚未连接预览地址")).toBeTruthy();
  });

  it("forwards URL edits, refresh, viewport and demo-width clicks", () => {
    const state = makeState();
    renderPanel(state);
    fireEvent.change(screen.getByTestId("preview-url-input"), {
      target: { value: "localhost:3000" },
    });
    expect(state.setUrl).toHaveBeenCalledWith("localhost:3000");

    fireEvent.click(screen.getByTestId("preview-refresh"));
    expect(state.reload).toHaveBeenCalled();

    fireEvent.click(screen.getByTestId("preview-viewport-tablet"));
    expect(state.setViewport).toHaveBeenCalledWith("tablet");

    fireEvent.click(screen.getByTestId("preview-demo-width"));
    expect(state.toggleDemoWide).toHaveBeenCalled();
  });

  it("renders the auto-reload toggle and forwards clicks", () => {
    const on = makeState();
    renderPanel(on);
    const toggle = screen.getByTestId("preview-auto-reload");
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    expect(toggle.getAttribute("title")).toBe(
      "文件落盘后自动刷新预览画面（使用自带 HMR 的服务可关闭）",
    );
    fireEvent.click(toggle);
    expect(on.toggleAutoReload).toHaveBeenCalledTimes(1);

    cleanup();
    renderPanel(makeState({ autoReload: false }));
    expect(screen.getByTestId("preview-auto-reload").getAttribute("aria-pressed")).toBe(
      "false",
    );
  });

  it("lists detected URLs with their source process in the dropdown", () => {
    const state = makeState({
      url: "http://localhost:5173",
      detectedUrls: [
        { url: "http://localhost:5173", processId: "a", processName: "dev-a" },
      ],
    });
    renderPanel(state, [proc("a", ["http://localhost:5173"])]);
    const select = screen.getByTestId("preview-detected-select");
    expect(select.textContent).toContain("http://localhost:5173");
    expect(select.textContent).toContain("dev-a");
  });

  it("renders no playback strip until there are steps", () => {
    renderPanel(makeState());
    expect(screen.queryByTestId("preview-play")).toBeNull();
    expect(screen.queryByTestId("preview-progress")).toBeNull();
  });

  it("drives play, pause, speed and the progress slider", () => {
    const state = makeState({ steps: [step(1), step(2), step(3)], checkoutStep: 2 });
    renderPanel(state);

    fireEvent.click(screen.getByTestId("preview-play"));
    expect(state.play).toHaveBeenCalled();

    fireEvent.change(screen.getByTestId("preview-speed"), { target: { value: "800" } });
    expect(state.setIntervalMs).toHaveBeenCalledWith(800);

    fireEvent.change(screen.getByTestId("preview-progress"), { target: { value: "1" } });
    expect(state.checkout).toHaveBeenCalledWith(1);

    fireEvent.click(screen.getByTestId("preview-back-to-live"));
    expect(state.checkout).toHaveBeenCalledWith(null);
  });

  it("shows a pause affordance while playing", () => {
    const state = makeState({ steps: [step(1), step(2)], playing: true });
    renderPanel(state);
    fireEvent.click(screen.getByTestId("preview-play"));
    expect(state.pause).toHaveBeenCalled();
    expect(state.play).not.toHaveBeenCalled();
  });

  it("checks out a step when its capsule is clicked, and toggles skip", () => {
    const state = makeState({ steps: [step(1, ["a.ts"]), step(2, ["b.ts"])], checkoutStep: 2 });
    renderPanel(state);

    fireEvent.click(screen.getByTestId("preview-capsule-1"));
    expect(state.checkout).toHaveBeenCalledWith(1);

    fireEvent.click(screen.getByTestId("preview-skip-1"));
    expect(state.toggleSkipped).toHaveBeenCalledWith(1);
  });

  it("jumps to the Git Diff tab from a changed-file chip", () => {
    const state = makeState({ steps: [step(1, ["src/a.ts", "b.ts"])] });
    const { onJumpToDiff } = renderPanel(state);
    fireEvent.click(screen.getByTestId("preview-file-src/a.ts"));
    expect(onJumpToDiff).toHaveBeenCalled();
  });

  it("renders the Hot Reload pill only while the toast is live", () => {
    const { rerender } = renderPanel(
      makeState({ hotReloadToast: { step: 2, files: ["a.ts"] } }),
    );
    const pill = screen.getByTestId("preview-hot-reload");
    expect(pill.textContent).toContain("Hot Reload");
    expect(pill.textContent).toContain("a.ts");

    rerender(
      <I18nProvider language="zh-CN">
        <LivePreviewPanel state={makeState()} processes={[]} onJumpToDiff={vi.fn()} />
      </I18nProvider>,
    );
    expect(screen.queryByTestId("preview-hot-reload")).toBeNull();
  });

  it("lists running processes in the empty state when there is no URL", () => {
    renderPanel(makeState({ url: "" }), [
      proc("a", ["http://localhost:5173"]),
      proc("b", [], "exited"),
    ]);
    expect(screen.getByText("dev-a")).toBeTruthy();
    expect(screen.queryByText("dev-b")).toBeNull();
  });

  it("reports an RPC error without breaking the empty state", () => {
    renderPanel(makeState({ url: "", error: "method not found" }));
    expect(screen.getByText("method not found")).toBeTruthy();
  });

  /**
   * 刷新必须只改 `src`，不能换 `<iframe>` 的 DOM 节点。
   *
   * 换 `key` 会让 React 销毁并重建整个 `<iframe>`：画面先白屏再从零加载，
   * 滚动位置与页面里的登录态全丢。这里断言的就是「同一个节点」——它是
   * 「不销毁刷新」唯一可观察的判据。
   */
  it("reloading updates iframe src without remounting the DOM node", () => {
    const { rerender } = render(
      <I18nProvider language="zh-CN">
        <LivePreviewPanel
          state={makeState({ reloadNonce: 0 })}
          processes={[]}
          onJumpToDiff={vi.fn()}
        />
      </I18nProvider>,
    );
    const frameBefore = screen.getByTestId("preview-frame");
    expect(frameBefore.getAttribute("src")).toBe("http://localhost:5173");

    rerender(
      <I18nProvider language="zh-CN">
        <LivePreviewPanel
          state={makeState({ reloadNonce: 1 })}
          processes={[]}
          onJumpToDiff={vi.fn()}
        />
      </I18nProvider>,
    );

    const frameAfter = screen.getByTestId("preview-frame");
    expect(frameAfter).toBe(frameBefore);
    expect(frameAfter.getAttribute("src")).toContain("_yi_reload=1");
  });

  it("scales fixed viewport presets to fit a narrow canvas without remounting the iframe", () => {
    let observerCb: ResizeObserverCallback | null = null;
    class MockResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        observerCb = cb;
      }
      observe() {}
      disconnect() {}
      unobserve() {}
    }
    vi.stubGlobal("ResizeObserver", MockResizeObserver);

    const { rerender } = render(
      <I18nProvider language="zh-CN">
        <LivePreviewPanel
          state={makeState({ viewport: "desktop" })}
          processes={[]}
          onJumpToDiff={vi.fn()}
        />
      </I18nProvider>,
    );

    const frame = screen.getByTestId("preview-frame") as HTMLIFrameElement;
    act(() => {
      observerCb?.(
        [{ contentRect: { width: 360, height: 600 } } as ResizeObserverEntry],
        {} as ResizeObserver,
      );
    });

    const expectedScale = 360 / 1024;
    expect(frame.style.width).toBe("1024px");
    expect(frame.style.height).toBe(`${Math.ceil(600 / expectedScale)}px`);
    expect(frame.style.transform).toBe(`scale(${expectedScale})`);
    expect(frame.style.transformOrigin).toBe("top left");

    const stage = screen.getByTestId("preview-stage");
    expect(stage.style.width).toBe("360px");
    expect(stage.style.height).toBe("600px");
    expect(screen.getByTestId("preview-scale-badge").textContent).toBe("35%");

    // 切回 auto：不卸载重建 iframe，撤销 transform 并隐藏缩放徽标。
    rerender(
      <I18nProvider language="zh-CN">
        <LivePreviewPanel
          state={makeState({ viewport: "auto" })}
          processes={[]}
          onJumpToDiff={vi.fn()}
        />
      </I18nProvider>,
    );
    const frameAfter = screen.getByTestId("preview-frame") as HTMLIFrameElement;
    expect(frameAfter).toBe(frame);
    expect(frameAfter.style.transform).toBe("");
    expect(screen.queryByTestId("preview-scale-badge")).toBeNull();
  });

  it("renders a rounded preview viewport frame and lets the canvas expand button toggle demo width", () => {
    const state = makeState({ demoWide: false });
    renderPanel(state);
    const stage = screen.getByTestId("preview-stage");
    expect(stage.className).toContain("rounded-2xl");
    expect(stage.className).toContain("overflow-hidden");

    const expandBtn = screen.getByTestId("preview-canvas-expand");
    fireEvent.click(expandBtn);
    expect(state.toggleDemoWide).toHaveBeenCalledTimes(1);
  });

  it("renders auto-reload as a toggle switch and step capsules with accent styling on the active step", () => {
    const state = makeState({
      autoReload: true,
      steps: [step(1, ["a.ts"]), step(2, ["b.ts"])],
      checkoutStep: 2,
    });
    renderPanel(state);

    const toggle = screen.getByTestId("preview-auto-reload");
    expect(toggle.getAttribute("role")).toBe("switch");
    expect(toggle.getAttribute("aria-checked")).toBe("true");

    const activeCapsule = screen.getByTestId("preview-capsule-2").parentElement!;
    expect(activeCapsule.className).toContain("bg-accent-tint");
    expect(activeCapsule.className).toContain("border-accent-border");
  });

  it("disables replay controls and explains why while a turn is running", () => {
    const state = makeState({ steps: [step(1, ["a.ts"]), step(2, ["b.ts"])] });
    renderPanel(state, [], vi.fn(), true);

    const playBtn = screen.getByTestId("preview-play") as HTMLButtonElement;
    const progress = screen.getByTestId("preview-progress") as HTMLInputElement;
    const capsule = screen.getByTestId("preview-capsule-1") as HTMLButtonElement;

    expect(playBtn.disabled).toBe(true);
    expect(playBtn.title).toContain("任务运行中");
    expect(progress.disabled).toBe(true);
    expect(capsule.disabled).toBe(true);
    expect(screen.getByTestId("preview-replay-hint").textContent).toContain("任务运行中");

    fireEvent.click(playBtn);
    fireEvent.click(capsule);
    expect(state.play).not.toHaveBeenCalled();
    expect(state.checkout).not.toHaveBeenCalled();
  });

  it("disables auto replay and explains why when all steps are skipped", () => {
    const state = makeState({ steps: [step(1, ["a.ts"], true), step(2, ["b.ts"], true)] });
    renderPanel(state);

    const playBtn = screen.getByTestId("preview-play") as HTMLButtonElement;
    expect(playBtn.disabled).toBe(true);
    expect(playBtn.title).toContain("跳过");
    expect(screen.getByTestId("preview-replay-hint").textContent).toContain("跳过");

    fireEvent.click(playBtn);
    expect(state.play).not.toHaveBeenCalled();
  });

  it("renders preview errors outside the scrollable preview canvas so they stay visible", () => {
    renderPanel(makeState({ steps: [step(1)], error: "cannot rewind preview while a turn is running" }));
    const err = screen.getByTestId("preview-error");
    const canvas = screen.getByTestId("preview-canvas");
    expect(err.textContent).toContain("cannot rewind preview while a turn is running");
    expect(canvas.contains(err)).toBe(false);
  });
});

/*
 * 钩子层：自动回放、快照追加、热重载提示的自动消失。
 *
 * 这些是「状态机」而不是「渲染」：放在同文件里，避免为几个 effect 再开一个
 * 只被一个功能使用的测试文件。
 */
function Harness({
  onState,
  request,
  threadId,
  processes,
  enabled = true,
}: {
  onState: (s: PreviewState) => void;
  request: () => never;
  threadId: string | null;
  processes: ProcessInfo[];
  enabled?: boolean;
}) {
  const state = usePreviewState({ request: request as never, threadId, processes, enabled });
  onState(state);
  return null;
}

describe("usePreviewState", () => {
  it("auto-plays through non-skipped steps, then pauses on the last one", async () => {
    vi.useFakeTimers();
    const requests: Array<{ method: string; params: unknown }> = [];
    const client = {
      request: vi.fn(async (method: string, params: unknown) => {
        requests.push({ method, params });
        if (method === "preview/timeline") {
          return { steps: [step(1), step(2, [], true), step(3)], checkout_step: null };
        }
        return { checkout_step: (params as { step: number | null }).step, restored_files: [] };
      }),
    };

    let latest: PreviewState | null = null;
    render(
      <Harness
        onState={(s) => (latest = s)}
        request={() => client as never}
        threadId="t1"
        processes={[]}
      />,
    );
    // 先让时间轴落地。
    await act(async () => {
      await Promise.resolve();
    });

    act(() => latest!.play());
    // 立即走第一步（排到 0ms 后执行）→ step 1。
    await act(async () => {
      vi.advanceTimersByTime(0);
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(latest!.checkoutStep).toBe(1);

    // 跳过 step 2（被标记 skipped），下一跳直接到 3。
    await act(async () => {
      vi.advanceTimersByTime(1500);
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(latest!.checkoutStep).toBe(3);

    // 到尾部即停，不会空转。
    await act(async () => {
      vi.advanceTimersByTime(1500);
      await Promise.resolve();
    });
    expect(latest!.playing).toBe(false);
    const checkouts = requests.filter((r) => r.method === "preview/checkout");
    expect(checkouts.map((r) => (r.params as { step: number }).step)).toEqual([1, 3]);
  });

  it("appends snapshot notifications for the active thread only", async () => {
    let latest: PreviewState | null = null;
    render(
      <Harness
        onState={(s) => (latest = s)}
        request={() => ({ request: vi.fn(async () => ({ steps: [], checkout_step: null })) }) as never}
        threadId="t1"
        processes={[]}
      />,
    );
    await act(async () => {
      await Promise.resolve();
    });

    act(() => notifyPreviewSnapshotAdded({ threadId: "t2", step: step(9) }));
    expect(latest!.steps).toHaveLength(0);

    act(() => notifyPreviewSnapshotAdded({ threadId: "t1", step: step(1, ["a.ts"]) }));
    expect(latest!.steps.map((s) => s.step)).toEqual([1]);
    expect(latest!.hotReloadToast).toEqual({ step: 1, files: ["a.ts"] });

    // 同一步号重放不产生重复胶囊，且不覆盖用户已标记的跳过。
    act(() => notifyPreviewSnapshotAdded({ threadId: "t1", step: step(1, ["a.ts"], true) }));
    expect(latest!.steps).toHaveLength(1);
  });

  it("clears the hot reload toast after 700ms", async () => {
    vi.useFakeTimers();
    let latest: PreviewState | null = null;
    render(
      <Harness
        onState={(s) => (latest = s)}
        request={() => ({ request: vi.fn(async () => ({ steps: [], checkout_step: null })) }) as never}
        threadId="t1"
        processes={[]}
      />,
    );
    await act(async () => {
      await Promise.resolve();
    });

    act(() => notifyPreviewSnapshotAdded({ threadId: "t1", step: step(1) }));
    expect(latest!.hotReloadToast).not.toBeNull();

    await act(async () => {
      vi.advanceTimersByTime(700);
    });
    expect(latest!.hotReloadToast).toBeNull();
  });

  it("derives detected URLs from processes and ignores illegal ones", () => {
    let latest: PreviewState | null = null;
    render(
      <Harness
        onState={(s) => (latest = s)}
        request={() => ({ request: vi.fn(async () => ({ steps: [], checkout_step: null })) }) as never}
        threadId="t1"
        processes={[proc("a", ["http://localhost:5173", "https://evil.example", "http://localhost:5173"])]}
      />,
    );
    expect(latest!.detectedUrls).toEqual([
      { url: "http://localhost:5173", processId: "a", processName: "dev-a" },
    ]);
  });
});

describe("LiveStageGuide integration", () => {
  it("shows the guide card by default on first visit and persists dismissal", () => {
    localStorage.clear();
    const { unmount } = renderPanel(makeState({ url: "" }));

    expect(screen.getByTestId("live-stage-guide-card")).toBeTruthy();
    const toggle = screen.getByTestId("preview-guide-toggle");
    expect(toggle.textContent).toBe("使用说明");
    expect(toggle.getAttribute("aria-pressed")).toBe("true");

    fireEvent.click(screen.getByTestId("live-stage-guide-dismiss"));
    expect(screen.queryByTestId("live-stage-guide-card")).toBeNull();
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    expect(localStorage.getItem("yi-agent.liveStage.guide.seen")).toBe("v1");

    unmount();

    renderPanel(makeState({ url: "" }));
    expect(screen.queryByTestId("live-stage-guide-card")).toBeNull();
    expect(screen.getByTestId("preview-guide-toggle").getAttribute("aria-pressed")).toBe("false");
  });

  it("can be reopened and collapsed via the toolbar button at any time", () => {
    localStorage.setItem("yi-agent.liveStage.guide.seen", "v1");
    renderPanel(makeState());

    expect(screen.queryByTestId("live-stage-guide-card")).toBeNull();
    const toggle = screen.getByTestId("preview-guide-toggle");
    expect(toggle.getAttribute("aria-pressed")).toBe("false");

    fireEvent.click(toggle);
    expect(screen.getByTestId("live-stage-guide-card")).toBeTruthy();
    expect(toggle.getAttribute("aria-pressed")).toBe("true");

    fireEvent.click(toggle);
    expect(screen.queryByTestId("live-stage-guide-card")).toBeNull();
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
  });
});
