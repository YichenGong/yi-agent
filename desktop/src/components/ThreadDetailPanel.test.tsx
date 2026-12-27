/** @vitest-environment jsdom */
import { describe, it, expect, afterEach, vi } from "vitest";
import { act, render, fireEvent, cleanup, screen } from "@testing-library/react";
import { ThreadDetailPanel } from "./ThreadDetailPanel";
import { PANEL_WIDTH_STORAGE_KEY, DEFAULT_PANEL_WIDTH } from "../lib/panelWidth";

afterEach(cleanup);

// `SubagentTrace` no longer carries its own close button (the panel owns the
// frame and the close action), so its props have no `onClose`.
const traceProps = {
  identityKey: '["local",0,"t1","task-1"]',
  taskId: "task-1",
  row: null,
  parent: null,
  children: [],
  subscription: {
    owner: null,
    phase: "ready" as const,
    rows: [
      {
        eventId: 1,
        taskId: "task-1",
        kind: "assistant_text",
        payloadJson: JSON.stringify({ type: "assistant_text", text: "first line" }),
      },
    ],
    error: null,
    disconnected: false,
    waitingForPriorRequest: false,
  },
  actions: {
    draft: "",
    draftRevision: 0,
    messagePending: false,
    previewPending: false,
    confirmPending: false,
    confirmation: null,
    error: null,
    notice: null,
  },
  onDrill: () => {},
  onBack: () => {},
  onRetry: () => {},
  onDraftChange: () => {},
  onSend: async () => {},
  onPreview: async () => {},
  onConfirm: async () => {},
  onDismiss: () => {},
};

const diffProps = {
  diff: null,
  loading: false,
  error: null,
  activeCommit: null,
  onRefresh: () => {},
  onOpenCommit: () => {},
  onCloseCommit: () => {},
  note: null,
};

const processProps = {
  processes: [
    {
      process_id: "proc_1",
      name: "dev",
      pid: 4242,
      command: "npm run dev",
      cwd: "/w",
      status: { state: "running" },
      ready: false,
      on_exit: "kill" as const,
      exit_code: null,
      elapsed_sec: 1.5,
    },
  ],
  selectedProcessId: null,
  onOpenProcess: () => {},
  onCloseProcess: () => {},
  output: null,
  onKill: async () => {},
};

const baseProps = {
  onTabChange: () => {},
  onClose: () => {},
  railRows: [],
  // 计数由 `App` 算好传进来（与状态栏入口同源），面板不再自己过滤。
  activeCount: 0,
  selectedTaskId: null,
  onOpenTask: () => {},
  traceProps: null,
  diffProps,
  processProps,
  isMobile: false,
};

describe("ThreadDetailPanel", () => {
  it("renders both tabs and switches on click", () => {
    const onTabChange = vi.fn();
    render(<ThreadDetailPanel {...baseProps} tab="subagents" onTabChange={onTabChange} />);
    expect(screen.getByRole("tab", { name: "子 agent" })).toBeTruthy();
    fireEvent.click(screen.getByRole("tab", { name: "Git Diff" }));
    expect(onTabChange).toHaveBeenCalledWith("diff");
  });

  it("shows the child list on the subagents tab and opens a card", () => {
    const onOpenTask = vi.fn();
    const rows = [
      {
        taskId: "task-7",
        objective: "整理日志",
        state: "running",
        lastStep: "读文件",
        finished: false,
        parentTaskId: null,
        usage: { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 },
        subagentRole: null,
        model: null,
      },
    ];
    render(<ThreadDetailPanel {...baseProps} tab="subagents" railRows={rows} onOpenTask={onOpenTask} />);
    fireEvent.click(screen.getByRole("button", { name: /查看子 agent task-7/ }));
    expect(onOpenTask).toHaveBeenCalledWith("task-7");
  });

  it("shows the trace without a second back button of its own", () => {
    const onBack = vi.fn();
    render(
      <ThreadDetailPanel
        {...baseProps}
        tab="subagents"
        selectedTaskId="t1"
        traceProps={{ ...traceProps, onBack }}
      />,
    );
    // 轨迹正文直接可见（不再有整条轨迹的展开门），且不显示卡片列表。
    expect(screen.getByText("first line")).toBeTruthy();
    expect(screen.queryByText("暂无子 agent")).toBeNull();

    // 外层重复的「← 返回子 agent 列表」已删除：退出的路只有轨迹自己的面包屑。
    expect(screen.queryByRole("button", { name: /返回子 agent 列表/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /全部/ }));
    // 面包屑的「‹ 全部」就是退回列表；App 把 `onBack` 绑到 `leaveSubagentTask`。
    expect(onBack).toHaveBeenCalled();
  });

  describe("子 agent Tab 的计数", () => {
    const railRow = (taskId: string, state: string) => ({
      taskId,
      objective: `任务 ${taskId}`,
      state,
      lastStep: null,
      finished: state === "completed",
      parentTaskId: null,
      usage: { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 },
      subagentRole: null,
      model: null,
    });

    it("names the tab plainly when there are no children", () => {
      render(<ThreadDetailPanel {...baseProps} tab="subagents" railRows={[]} />);
      const tab = screen.getByRole("tab", { name: "子 agent" });
      expect(tab.textContent).toBe("子 agent");
    });

    it("shows active over total with a spinning ring while any child is running", () => {
      const rows = [
        railRow("a", "running"),
        railRow("b", "waiting_for_permission"),
        railRow("c", "completed"),
      ];
      render(
        <ThreadDetailPanel {...baseProps} tab="subagents" railRows={rows} activeCount={2} />,
      );

      const tab = screen.getByRole("tab", { name: /子 agent/ });
      expect(tab.textContent).toContain("2/3");
      // 旋转环是共享状态图标，不是 Tab 自己画的一个点。
      const icon = tab.querySelector("[data-subagent-status-icon]");
      expect(icon).not.toBeNull();
      expect(icon!.getAttribute("data-variant")).toBe("ring");
    });

    it("shows just the total once every child has settled", () => {
      const rows = [railRow("a", "completed"), railRow("b", "failed")];
      render(
        <ThreadDetailPanel {...baseProps} tab="subagents" railRows={rows} activeCount={0} />,
      );

      const tab = screen.getByRole("tab", { name: /子 agent/ });
      expect(tab.textContent).toContain("子 agent 2");
      expect(tab.querySelector("[data-subagent-status-icon]")).toBeNull();
    });
  });

  it("shows the diff body on the diff tab", () => {
    render(
      <ThreadDetailPanel {...baseProps} tab="diff" diffProps={{ ...diffProps, error: "boom" }} />,
    );
    expect(screen.getByText("boom")).toBeTruthy();
  });

  it("offers a processes tab that switches on click", () => {
    const onTabChange = vi.fn();
    render(<ThreadDetailPanel {...baseProps} tab="subagents" onTabChange={onTabChange} />);
    fireEvent.click(screen.getByRole("tab", { name: /后台进程/ }));
    expect(onTabChange).toHaveBeenCalledWith("processes");
  });

  it("lists processes on the processes tab and opens one", () => {
    const onOpenProcess = vi.fn();
    render(
      <ThreadDetailPanel
        {...baseProps}
        tab="processes"
        processProps={{ ...processProps, onOpenProcess }}
      />,
    );
    expect(screen.getByText("dev")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /查看进程 dev/ }));
    expect(onOpenProcess).toHaveBeenCalledWith("proc_1");
  });

  it("shows process detail with output on the processes tab when one is selected", () => {
    render(
      <ThreadDetailPanel
        {...baseProps}
        tab="processes"
        processProps={{
          ...processProps,
          selectedProcessId: "proc_1",
          output: { stdout: "ready on 3000\n", stderr: "", truncated: false },
        }}
      />,
    );
    expect(screen.getByText(/ready on 3000/)).toBeTruthy();
    expect(screen.getByRole("button", { name: /返回进程列表/ })).toBeTruthy();
  });

  describe("后台进程 Tab 的计数", () => {
    const proc = (id: string, state: string) => ({
      process_id: id,
      name: id,
      pid: 1000,
      command: `run ${id}`,
      cwd: "/w",
      status: { state },
      ready: false,
      on_exit: "kill" as const,
      exit_code: null,
      elapsed_sec: 1,
    });

    const tabWith = (processes: ReturnType<typeof proc>[]) => {
      render(
        <ThreadDetailPanel
          {...baseProps}
          tab="processes"
          processProps={{ ...processProps, processes }}
        />,
      );
      return screen.getByRole("tab", { name: /后台进程/ });
    };

    it("names the tab plainly when there are no processes", () => {
      expect(tabWith([]).textContent).toBe("后台进程");
    });

    it("shows a spinning ring and active over total while a process is starting or running", () => {
      const tab = tabWith([proc("a", "starting"), proc("b", "running"), proc("c", "exited")]);
      expect(tab.textContent).toContain("2/3");
      const icon = tab.querySelector("[data-process-status-icon]");
      expect(icon).not.toBeNull();
      expect(icon!.getAttribute("data-variant")).toBe("ring");
    });

    it("shows the ready dot when every active process is merely ready", () => {
      const tab = tabWith([proc("a", "ready"), proc("b", "killed")]);
      expect(tab.textContent).toContain("1/2");
      const icon = tab.querySelector("[data-process-status-icon]");
      expect(icon).not.toBeNull();
      expect(icon!.getAttribute("data-variant")).toBe("ready");
    });

    it("shows just the total once every process has settled", () => {
      const tab = tabWith([proc("a", "exited"), proc("b", "killed")]);
      expect(tab.textContent).toContain("后台进程 2");
      expect(tab.querySelector("[data-process-status-icon]")).toBeNull();
    });
  });

  /*
   * 推理速度 Tab（实验特性 `inference_telemetry`）。
   *
   * 门控在面板内：`inferenceTelemetryEnabled` 为假时连 Tab 按钮都不该存在，
   * 这样 release 构建与开关关闭时的侧栏与改动前逐像素一致。
   */
  describe("推理 Tab", () => {
    const snapshot = {
      phase: "decode" as const,
      model: "claude-x",
      prefillTokPerSec: 3200,
      decodeTokPerSec: 184,
      liveTokPerSec: 184,
      turnAvgTokPerSec: 176,
      peakTokPerSec: 210,
      lastTtftMs: 320,
      lastOutputTokens: 512,
      lastEstimated: false,
      prefillMs: 320,
      decodeMs: 2780,
      toolMs: 900,
      samples: [],
      calls: [],
      waterfall: [],
    };

    const inferenceProps = {
      snapshot,
      demoMode: false,
      onToggleDemoMode: () => {},
    };

    const sectionWidth = (container: HTMLElement) =>
      (container.querySelector('[aria-label="会话详情"]') as HTMLElement).style.width;

    it("hides the inference tab unless the flag is on", () => {
      render(<ThreadDetailPanel {...baseProps} tab="subagents" />);
      expect(screen.queryByRole("tab", { name: "推理速度" })).toBeNull();

      cleanup();
      render(
        <ThreadDetailPanel
          {...baseProps}
          tab="subagents"
          inferenceTelemetryEnabled={false}
          inferenceProps={inferenceProps}
        />,
      );
      expect(screen.queryByRole("tab", { name: "推理速度" })).toBeNull();
    });

    it("renders the inference tab and its panel when the flag is on", () => {
      render(
        <ThreadDetailPanel
          {...baseProps}
          tab="inference"
          inferenceTelemetryEnabled
          inferenceProps={inferenceProps}
        />,
      );
      expect(screen.getByRole("tab", { name: "推理速度" })).toBeTruthy();
      expect(screen.getByTestId("inference-panel")).toBeTruthy();
    });

    it("switches to the inference tab on click", () => {
      const onTabChange = vi.fn();
      render(
        <ThreadDetailPanel
          {...baseProps}
          tab="subagents"
          onTabChange={onTabChange}
          inferenceTelemetryEnabled
          inferenceProps={inferenceProps}
        />,
      );
      fireEvent.click(screen.getByRole("tab", { name: "推理速度" }));
      expect(onTabChange).toHaveBeenCalledWith("inference");
    });

    it("widens temporarily in demo mode without persisting the width", () => {
      localStorage.removeItem(PANEL_WIDTH_STORAGE_KEY);
      const { container, rerender } = render(
        <ThreadDetailPanel
          {...baseProps}
          tab="inference"
          inferenceTelemetryEnabled
          inferenceProps={inferenceProps}
        />,
      );
      expect(sectionWidth(container)).toBe(`${DEFAULT_PANEL_WIDTH}px`);

      // 演示态：临时扩到 520px。这是**展示宽度**，不是用户的日常宽度。
      rerender(
        <ThreadDetailPanel
          {...baseProps}
          tab="inference"
          inferenceTelemetryEnabled
          inferenceProps={{ ...inferenceProps, demoMode: true }}
        />,
      );
      expect(sectionWidth(container)).toBe("520px");
      // 关键：临时扩宽绝不写进 localStorage，否则退出后日常宽度就永久变了。
      expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBeNull();

      // 退出演示模式 → 精确还原。
      rerender(
        <ThreadDetailPanel
          {...baseProps}
          tab="inference"
          inferenceTelemetryEnabled
          inferenceProps={{ ...inferenceProps, demoMode: false }}
        />,
      );
      expect(sectionWidth(container)).toBe(`${DEFAULT_PANEL_WIDTH}px`);
    });

    it("does not widen once the user leaves the inference tab in demo mode", () => {
      localStorage.removeItem(PANEL_WIDTH_STORAGE_KEY);
      const { container, rerender } = render(
        <ThreadDetailPanel
          {...baseProps}
          tab="inference"
          inferenceTelemetryEnabled
          inferenceProps={{ ...inferenceProps, demoMode: true }}
        />,
      );
      expect(sectionWidth(container)).toBe("520px");

      // 演示态仍开着，但用户切走了 Tab：临时宽度只属于推理 Tab。
      rerender(
        <ThreadDetailPanel
          {...baseProps}
          tab="diff"
          inferenceTelemetryEnabled
          inferenceProps={{ ...inferenceProps, demoMode: true }}
        />,
      );
      expect(sectionWidth(container)).toBe(`${DEFAULT_PANEL_WIDTH}px`);
      expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBeNull();
    });

    it("never widens on mobile, regardless of demo mode", () => {
      // 手机端的宽度由媒体查询定：inline width 会盖掉抽屉的规则。
      const { container } = render(
        <ThreadDetailPanel
          {...baseProps}
          tab="inference"
          isMobile
          inferenceTelemetryEnabled
          inferenceProps={{ ...inferenceProps, demoMode: true }}
        />,
      );
      expect(sectionWidth(container)).toBe("");
    });
  });

  /*
   * 实时演播台 Tab（实验特性 `live_preview`）。
   *
   * 与「推理速度」同一门控：开关关闭时连 Tab 按钮都不渲染；开启时若同会话内
   * 切走 Tab，iframe 只隐藏不卸载（保活），换会话则由 `threadId` 的 key 重建。
   */
  describe("实时演播台 Tab", () => {
    const previewState = {
      url: "http://localhost:5173",
      setUrl: () => {},
      detectedUrls: [],
      reloadNonce: 0,
      reload: () => {},
      viewport: "auto" as const,
      setViewport: () => {},
      demoWide: false,
      toggleDemoWide: () => {},
      autoReload: false,
      toggleAutoReload: vi.fn(),
      steps: [],
      checkoutStep: null,
      playing: false,
      play: () => {},
      pause: () => {},
      intervalMs: 1500 as const,
      setIntervalMs: () => {},
      hotReloadToast: null,
      refreshTimeline: async () => {},
      checkout: async () => {},
      toggleSkipped: async () => {},
      onSnapshotAdded: () => {},
      loading: false,
      error: null,
    };

    const previewProps = {
      threadId: "t1",
      state: previewState,
      processes: [],
      onJumpToDiff: () => {},
    };

    const sectionWidth = (container: HTMLElement) =>
      (container.querySelector('[aria-label="会话详情"]') as HTMLElement).style.width;

    it("hides the preview tab unless the flag is on", () => {
      render(<ThreadDetailPanel {...baseProps} tab="subagents" />);
      expect(screen.queryByRole("tab", { name: "实时演播台" })).toBeNull();

      cleanup();
      render(
        <ThreadDetailPanel
          {...baseProps}
          tab="subagents"
          livePreviewEnabled={false}
          previewProps={previewProps}
        />,
      );
      expect(screen.queryByRole("tab", { name: "实时演播台" })).toBeNull();
    });

    it("renders the preview tab and keeps the frame mounted when the flag is on", () => {
      render(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={previewProps}
        />,
      );
      expect(screen.getByRole("tab", { name: "实时演播台" })).toBeTruthy();
      expect(screen.getByTestId("preview-frame")).toBeTruthy();
    });

    it("switches to the preview tab on click", () => {
      const onTabChange = vi.fn();
      render(
        <ThreadDetailPanel
          {...baseProps}
          tab="subagents"
          onTabChange={onTabChange}
          livePreviewEnabled
          previewProps={previewProps}
        />,
      );
      fireEvent.click(screen.getByRole("tab", { name: "实时演播台" }));
      expect(onTabChange).toHaveBeenCalledWith("preview");
    });

    it("highlights the active tab with accent text and bottom indicator border", () => {
      render(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={{ ...previewProps, threadId: "t1" }}
        />,
      );
      const previewTab = screen.getByRole("tab", { name: "实时演播台" });
      const diffTab = screen.getByRole("tab", { name: "Git Diff" });
      expect(previewTab.className).toContain("text-accent-fg");
      expect(previewTab.className).toContain("border-accent-solid");
      expect(diffTab.className).toContain("border-transparent");
    });

    it("keeps the iframe mounted but hidden while on another tab (same thread)", () => {
      const { rerender } = render(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={previewProps}
        />,
      );
      expect(screen.getByTestId("preview-frame")).toBeTruthy();

      rerender(
        <ThreadDetailPanel
          {...baseProps}
          tab="diff"
          livePreviewEnabled
          previewProps={previewProps}
        />,
      );
      // 仍在 DOM 里（保活），但整块被 `hidden` 包住。
      const frame = screen.getByTestId("preview-frame");
      expect(frame.closest(".hidden")).not.toBeNull();
    });

    it("remounts the iframe on thread change", () => {
      const { rerender } = render(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={previewProps}
        />,
      );
      expect(screen.getByTestId("preview-frame")).toBeTruthy();

      rerender(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={{ ...previewProps, threadId: "t2" }}
        />,
      );
      // 新会话的 key 重建子树：画面仍渲染，但这是重新挂载的一份。
      expect(screen.getByTestId("preview-frame")).toBeTruthy();
    });

    it("widens to 640px only in preview demo mode and never persists it", () => {
      localStorage.removeItem(PANEL_WIDTH_STORAGE_KEY);
      const { container, rerender } = render(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={previewProps}
        />,
      );
      expect(sectionWidth(container)).toBe(`${DEFAULT_PANEL_WIDTH}px`);

      rerender(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={{ ...previewProps, state: { ...previewState, demoWide: true } }}
        />,
      );
      // 640px 仍受视口安全上限约束（jsdom 视口 1024 → 60% = 614）。
      const capped = Math.min(
        640,
        Math.max(320, Math.floor(window.innerWidth * 0.6)),
        window.innerWidth,
      );
      expect(sectionWidth(container)).toBe(`${capped}px`);
      expect(capped).toBeGreaterThan(DEFAULT_PANEL_WIDTH);
      expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBeNull();

      // 切走预览 Tab：临时宽度只属于预览，立刻还原。
      rerender(
        <ThreadDetailPanel
          {...baseProps}
          tab="diff"
          livePreviewEnabled
          previewProps={{ ...previewProps, state: { ...previewState, demoWide: true } }}
        />,
      );
      expect(sectionWidth(container)).toBe(`${DEFAULT_PANEL_WIDTH}px`);
      expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBeNull();
    });

    it("never widens preview on mobile", () => {
      const { container } = render(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          isMobile
          livePreviewEnabled
          previewProps={{ ...previewProps, state: { ...previewState, demoWide: true } }}
        />,
      );
      expect(sectionWidth(container)).toBe("");
    });

    it("mounts a drag shield over the panel body while resizing and removes it on mouseup", () => {
      render(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={previewProps}
        />,
      );
      expect(screen.queryByTestId("detail-panel-drag-shield")).toBeNull();

      const handle = screen.getByRole("separator", { name: "调整会话详情栏宽度" });
      fireEvent.mouseDown(handle, { clientX: 600 });
      expect(screen.getByTestId("detail-panel-drag-shield")).toBeTruthy();

      fireEvent.mouseMove(document, { clientX: 540 });
      fireEvent.mouseUp(document);
      expect(screen.queryByTestId("detail-panel-drag-shield")).toBeNull();
    });

    it("starts dragging from the effective width in demoWide mode and exits demoWide on move", () => {
      localStorage.removeItem(PANEL_WIDTH_STORAGE_KEY);
      const toggleDemoWide = vi.fn();
      const { container, rerender } = render(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={{
            ...previewProps,
            state: { ...previewState, demoWide: true, toggleDemoWide },
          }}
        />,
      );
      const initialEffective = Math.min(
        640,
        Math.max(320, Math.floor(window.innerWidth * 0.6)),
        window.innerWidth,
      );
      expect(sectionWidth(container)).toBe(`${initialEffective}px`);

      const handle = screen.getByRole("separator", { name: "调整会话详情栏宽度" });
      fireEvent.mouseDown(handle, { clientX: 500 });
      // 向右拖 100px（缩窄）：从 effectiveWidth 起算，应立即退出 demoWide 并缩到 initialEffective - 100。
      fireEvent.mouseMove(document, { clientX: 600 });
      expect(toggleDemoWide).toHaveBeenCalledTimes(1);

      // 模拟父状态因 toggleDemoWide 变为 false。
      rerender(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={{
            ...previewProps,
            state: { ...previewState, demoWide: false, toggleDemoWide },
          }}
        />,
      );
      fireEvent.mouseUp(document);
      expect(sectionWidth(container)).toBe(`${initialEffective - 100}px`);
    });

    it("recomputes the demoWide viewport safety cap on window resize", () => {
      const origWidth = window.innerWidth;
      Object.defineProperty(window, "innerWidth", { value: 1200, configurable: true });
      try {
        const { container } = render(
          <ThreadDetailPanel
            {...baseProps}
            tab="preview"
            livePreviewEnabled
            previewProps={{
              ...previewProps,
              state: { ...previewState, demoWide: true },
            }}
          />,
        );
        expect(sectionWidth(container)).toBe("640px");

        act(() => {
          Object.defineProperty(window, "innerWidth", { value: 800, configurable: true });
          window.dispatchEvent(new Event("resize"));
        });
        // 800 * 0.6 = 480 < 640
        expect(sectionWidth(container)).toBe("480px");
      } finally {
        Object.defineProperty(window, "innerWidth", { value: origWidth, configurable: true });
      }
    });
  });

  it("closes through the panel header", () => {
    const onClose = vi.fn();
    render(<ThreadDetailPanel {...baseProps} tab="subagents" onClose={onClose} />);
    fireEvent.click(screen.getByRole("button", { name: "关闭详情" }));
    expect(onClose).toHaveBeenCalled();
  });

  // 右栏宽度可拖拽：手柄在左缘，往左拖变宽。桌面端才有手柄。
  it("resizes by dragging the left-edge handle and persists the width", () => {
    localStorage.removeItem(PANEL_WIDTH_STORAGE_KEY);
    const { container } = render(<ThreadDetailPanel {...baseProps} tab="subagents" />);
    const section = container.querySelector('[aria-label="会话详情"]') as HTMLElement;
    expect(section.style.width).toBe(`${DEFAULT_PANEL_WIDTH}px`);

    const handle = screen.getByRole("separator", { name: "调整会话详情栏宽度" });
    fireEvent.mouseDown(handle, { clientX: 500 });
    fireEvent.mouseMove(document, { clientX: 440 }); // 往左 60px → 变宽 60px
    fireEvent.mouseUp(document);

    expect(section.style.width).toBe(`${DEFAULT_PANEL_WIDTH + 60}px`);
    expect(localStorage.getItem(PANEL_WIDTH_STORAGE_KEY)).toBe(String(DEFAULT_PANEL_WIDTH + 60));
  });

  it("omits the resize handle on mobile", () => {
    render(<ThreadDetailPanel {...baseProps} tab="subagents" isMobile />);
    expect(screen.queryByRole("separator", { name: "调整会话详情栏宽度" })).toBeNull();
  });
});
