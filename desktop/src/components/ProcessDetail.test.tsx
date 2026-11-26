/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, fireEvent, cleanup, screen, waitFor, act } from "@testing-library/react";
import { ProcessDetail } from "./ProcessDetail";
import type { ProcessInfo } from "../lib/protocol";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  delete (navigator as unknown as Record<string, unknown>).clipboard;
});

/** 724.4s ⇒ `12m 04s`，与 spec §6 的示意一致。 */
const ELAPSED = 724.4;
const ELAPSED_TEXT = "12m 04s";

const STDOUT = "> vite v6.0.0 ready in 312 ms\n> Local: http://localhost:3000/\n";
const STDERR = "warn: slow\nwarn: slower\nerror: boom\n";

function makeInfo(over: Partial<ProcessInfo> = {}): ProcessInfo {
  return {
    process_id: "proc_1",
    name: "dev-server",
    pid: 4242,
    command: "npm run dev",
    cwd: "/repo/app",
    status: { state: "ready" },
    ready: true,
    on_exit: "kill",
    exit_code: null,
    elapsed_sec: ELAPSED,
    prevent_idle_sleep: false,
    ...over,
  };
}

function makeOutput(over: Partial<{ stdout: string; stderr: string; truncated: boolean }> = {}) {
  return { stdout: STDOUT, stderr: STDERR, truncated: false, ...over };
}

/** 渲染详情视图，默认带上有内容的 stdout / stderr。 */
function setup(opts: {
  info?: ProcessInfo;
  output?: ReturnType<typeof makeOutput> | null;
  onClose?: () => void;
  onKill?: () => Promise<void>;
} = {}) {
  const onClose = opts.onClose ?? vi.fn();
  const onKill = opts.onKill ?? vi.fn().mockResolvedValue(undefined);
  const props = {
    info: opts.info ?? makeInfo(),
    output: opts.output === undefined ? makeOutput() : opts.output,
    onClose,
    onKill,
  };
  const view = render(<ProcessDetail {...props} />);
  const rerenderWith = (next: {
    info?: ProcessInfo;
    output?: ReturnType<typeof makeOutput> | null;
  }) =>
    view.rerender(
      <ProcessDetail
        info={next.info ?? props.info}
        output={next.output === undefined ? props.output : next.output}
        onClose={onClose}
        onKill={onKill}
      />,
    );
  return { ...view, rerenderWith, onClose, onKill };
}

/**
 * jsdom 没有布局引擎：给滚动容器装上可读写的滚动度量。
 *
 * `scrollTop` 直接赋值在 jsdom 里能存住（已实测），所以只需要补 `scrollHeight`
 * 与 `clientHeight` 两个只读量；发 `scroll` 事件模拟用户滚动。
 */
function installMetrics(
  el: HTMLElement,
  init: { scrollHeight: number; clientHeight: number; scrollTop?: number },
) {
  const state = {
    scrollHeight: init.scrollHeight,
    clientHeight: init.clientHeight,
    scrollTop: init.scrollTop ?? 0,
  };
  Object.defineProperty(el, "scrollHeight", {
    configurable: true,
    get: () => state.scrollHeight,
  });
  Object.defineProperty(el, "clientHeight", {
    configurable: true,
    get: () => state.clientHeight,
  });
  Object.defineProperty(el, "scrollTop", {
    configurable: true,
    get: () => state.scrollTop,
    set: (v: number) => {
      state.scrollTop = v;
    },
  });
  return state;
}

function installClipboard() {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });
  return writeText;
}

describe("ProcessDetail breadcrumb and header", () => {
  it("renders a single-line breadcrumb whose back button closes the detail", () => {
    const { onClose } = setup();
    const back = screen.getByRole("button", { name: "返回进程列表" });
    expect(back.textContent).toContain("‹");
    expect(back.textContent).toContain("全部");
    fireEvent.click(back);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("summarises the process with icon, name, state word, pid and elapsed time", () => {
    const { container } = setup();
    expect(container.querySelector("[data-process-status-icon]")).toBeTruthy();
    expect(screen.getByRole("heading", { level: 2 }).textContent).toBe("dev-server");
    expect(screen.getByText("就绪")).toBeTruthy();
    expect(screen.getByText(`pid 4242`)).toBeTruthy();
    expect(screen.getByText(ELAPSED_TEXT)).toBeTruthy();
  });

  it("falls back to the process id when the name is empty", () => {
    setup({ info: makeInfo({ name: null }) });
    expect(screen.getByRole("heading", { level: 2 }).textContent).toBe("proc_1");
  });

  it("shows the exit code only for a terminal process", () => {
    setup({ info: makeInfo({ status: { state: "exited" }, exit_code: 0 }) });
    expect(screen.getByText("退出码 0")).toBeTruthy();
  });

  it("shows the idle-sleep badge only while the process is active and asked for it", () => {
    const { rerenderWith } = setup({ info: makeInfo({ prevent_idle_sleep: true }) });
    expect(screen.getByText("防休眠")).toBeTruthy();
    rerenderWith({ info: makeInfo({ status: { state: "exited" }, exit_code: 0 }) });
    expect(screen.queryByText("防休眠")).toBeNull();
  });

  it("focuses the heading when entering the detail", () => {
    setup();
    const heading = screen.getByRole("heading", { level: 2 });
    expect(heading.getAttribute("tabindex")).toBe("-1");
    expect(document.activeElement).toBe(heading);
  });
});

describe("ProcessDetail info panel", () => {
  it("keeps the full info panel collapsed until the ⓘ toggle is pressed", () => {
    setup();
    const toggle = screen.getByRole("button", { name: "查看完整进程信息" });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("npm run dev")).toBeNull();
    expect(screen.queryByText("/repo/app")).toBeNull();

    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("npm run dev")).toBeTruthy();
    expect(screen.getByText("/repo/app")).toBeTruthy();
    expect(screen.getByText("proc_1")).toBeTruthy();
    expect(screen.getByText("会话结束时自动终止")).toBeTruthy();
    expect(screen.getByText("未开启")).toBeTruthy();
  });

  it("describes the keep-on-exit policy and an enabled sleep guard", () => {
    setup({ info: makeInfo({ on_exit: "keep", prevent_idle_sleep: true }) });
    fireEvent.click(screen.getByRole("button", { name: "查看完整进程信息" }));
    expect(screen.getByText("会话结束后保留运行")).toBeTruthy();
    expect(screen.getByText("已开启")).toBeTruthy();
  });

  it("collapses the panel again when another process is selected", () => {
    const { rerenderWith } = setup();
    const toggle = screen.getByRole("button", { name: "查看完整进程信息" });
    fireEvent.click(toggle);
    expect(screen.getByText("npm run dev")).toBeTruthy();
    rerenderWith({ info: makeInfo({ process_id: "proc_2", command: "cargo run" }) });
    expect(
      screen.getByRole("button", { name: "查看完整进程信息" }).getAttribute("aria-expanded"),
    ).toBe("false");
    expect(screen.queryByText("cargo run")).toBeNull();
  });
});

describe("ProcessDetail start failure", () => {
  it("shows the failure reason without expanding the info panel", () => {
    setup({
      info: makeInfo({
        status: { state: "failed_to_start", reason: "spawn npm ENOENT" },
        pid: null,
      }),
    });
    expect(screen.getByText("spawn npm ENOENT")).toBeTruthy();
    expect(screen.getByText("启动失败")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "查看完整进程信息" }).getAttribute("aria-expanded"),
    ).toBe("false");
  });

  it("does not render an empty banner when no reason was given", () => {
    const { container } = setup({
      info: makeInfo({ status: { state: "failed_to_start" }, pid: null }),
    });
    // 只有状态词染红；没有 reason 就没有那条 danger 背景横幅（空横幅只会占地方）。
    expect(container.querySelector(".bg-diff-del-bg")).toBeNull();
    expect(screen.getByText("启动失败")).toBeTruthy();
  });
});

describe("ProcessDetail stream tabs", () => {
  it("selects stdout by default and switches to stderr on click", () => {
    setup();
    const stdoutTab = screen.getByRole("tab", { name: "stdout" });
    const stderrTab = screen.getByRole("tab", { name: /stderr/ });
    expect(stdoutTab.getAttribute("aria-selected")).toBe("true");
    expect(stderrTab.getAttribute("aria-selected")).toBe("false");
    expect(screen.getByTestId("process-stdout").textContent).toContain("vite v6.0.0 ready");
    expect(screen.queryByTestId("process-stderr")).toBeNull();

    fireEvent.click(stderrTab);
    expect(stderrTab.getAttribute("aria-selected")).toBe("true");
    expect(stdoutTab.getAttribute("aria-selected")).toBe("false");
    expect(screen.getByTestId("process-stderr").textContent).toContain("error: boom");
    expect(screen.queryByTestId("process-stdout")).toBeNull();
  });

  it("shows a danger dot and the line count on the stderr tab when it has output", () => {
    setup();
    const stderrTab = screen.getByRole("tab", { name: /stderr/ });
    // 3 行 stderr ⇒ 标签里出现「· 3」与 6px 红点。
    expect(stderrTab.textContent).toMatch(/stderr\s*·\s*3/);
    expect(stderrTab.querySelector(".bg-trace-danger")).toBeTruthy();
  });

  it("omits the dot and count when stderr is empty", () => {
    setup({ output: makeOutput({ stderr: "" }) });
    const stderrTab = screen.getByRole("tab", { name: /stderr/ });
    expect(stderrTab.textContent?.trim()).toBe("stderr");
    expect(stderrTab.querySelector(".bg-trace-danger")).toBeNull();
  });
});

describe("ProcessDetail copy button", () => {
  it("copies the selected stream and resets the label after two seconds", async () => {
    const writeText = installClipboard();
    vi.useFakeTimers();
    setup();

    fireEvent.click(screen.getByRole("button", { name: "复制" }));
    await act(async () => {
      await Promise.resolve();
    });
    expect(writeText).toHaveBeenCalledWith(STDOUT);
    expect(screen.getByRole("button", { name: "已复制" })).toBeTruthy();

    await act(async () => {
      vi.advanceTimersByTime(2000);
    });
    expect(screen.getByRole("button", { name: "复制" })).toBeTruthy();
  });

  it("copies stderr once that tab is selected", async () => {
    const writeText = installClipboard();
    setup();
    fireEvent.click(screen.getByRole("tab", { name: /stderr/ }));
    fireEvent.click(screen.getByRole("button", { name: "复制" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(STDERR));
  });

  it("is disabled while the selected stream has no content", () => {
    setup({ output: makeOutput({ stdout: "" }) });
    const copy = screen.getByRole("button", { name: "复制" }) as HTMLButtonElement;
    expect(copy.disabled).toBe(true);
    fireEvent.click(screen.getByRole("tab", { name: /stderr/ }));
    expect((screen.getByRole("button", { name: "复制" }) as HTMLButtonElement).disabled).toBe(
      false,
    );
  });

  it("is disabled before the first output read", () => {
    setup({ output: null });
    expect((screen.getByRole("button", { name: "复制" }) as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("ProcessDetail log states", () => {
  it("says it is still reading when output is null", () => {
    setup({ output: null });
    expect(screen.getByText("正在读取输出…")).toBeTruthy();
  });

  it("distinguishes an empty stdout from an empty stderr", () => {
    setup({ output: makeOutput({ stdout: "", stderr: "" }) });
    expect(screen.getByText("暂无 stdout 输出")).toBeTruthy();
    fireEvent.click(screen.getByRole("tab", { name: /stderr/ }));
    expect(screen.getByText("暂无 stderr 输出")).toBeTruthy();
  });

  it("warns that earlier output scrolled out of the buffer", () => {
    setup({ output: makeOutput({ truncated: true }) });
    expect(screen.getByText("较早输出已滚出缓冲区")).toBeTruthy();
  });
});

describe("ProcessDetail auto-follow", () => {
  it("offers 回到最新 ↓ after the user scrolls up, and hides it again on click", () => {
    setup();
    const scroller = screen.getByTestId("process-stdout");
    const state = installMetrics(scroller, {
      scrollHeight: 400,
      clientHeight: 100,
      scrollTop: 300,
    });
    fireEvent.scroll(scroller);
    expect(screen.queryByRole("button", { name: "回到最新输出" })).toBeNull();

    state.scrollTop = 100;
    fireEvent.scroll(scroller);
    expect(screen.getByRole("button", { name: "回到最新输出" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "回到最新输出" }));
    expect(state.scrollTop).toBe(state.scrollHeight);
    expect(screen.queryByRole("button", { name: "回到最新输出" })).toBeNull();
  });

  it("keeps the newest line visible while following", () => {
    const { rerenderWith } = setup();
    const scroller = screen.getByTestId("process-stdout");
    const state = installMetrics(scroller, {
      scrollHeight: 400,
      clientHeight: 100,
      scrollTop: 300,
    });
    fireEvent.scroll(scroller);
    state.scrollHeight = 520;
    rerenderWith({ output: makeOutput({ stdout: `${STDOUT}> hmr update\n` }) });
    expect(state.scrollTop).toBe(520);
  });

  it("resumes following and jumps to the bottom when the stream changes", () => {
    const { container } = setup();
    const scroller = screen.getByTestId("process-stdout");
    const state = installMetrics(scroller, {
      scrollHeight: 400,
      clientHeight: 100,
      scrollTop: 100,
    });
    fireEvent.scroll(scroller);
    expect(screen.getByRole("button", { name: "回到最新输出" })).toBeTruthy();

    fireEvent.click(screen.getByRole("tab", { name: /stderr/ }));
    // 同一个滚动容器在切换流后复用：度量还在，位置必须回到最新。
    expect(screen.queryByRole("button", { name: "回到最新输出" })).toBeNull();
    const next = container.querySelector('[data-testid="process-stderr"]') as HTMLElement;
    expect(next).toBe(scroller);
    expect(state.scrollTop).toBe(state.scrollHeight);
  });
});

describe("ProcessDetail inline kill confirmation", () => {
  it("swaps the kill button for an inline region instead of a modal dialog", () => {
    setup();
    fireEvent.click(screen.getByRole("button", { name: "终止进程" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    const region = screen.getByRole("region", { name: "确认终止进程" });
    expect(region.textContent).toContain("确定终止 dev-server？");
  });

  it("cancels the confirmation on Escape without killing", () => {
    const { onKill } = setup();
    fireEvent.click(screen.getByRole("button", { name: "终止进程" }));
    fireEvent.keyDown(screen.getByRole("region", { name: "确认终止进程" }), { key: "Escape" });
    expect(screen.queryByRole("region", { name: "确认终止进程" })).toBeNull();
    expect(screen.getByRole("button", { name: "终止进程" })).toBeTruthy();
    expect(onKill).not.toHaveBeenCalled();
  });

  it("cancels from the 取消 button as well", () => {
    const { onKill } = setup();
    fireEvent.click(screen.getByRole("button", { name: "终止进程" }));
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(screen.queryByRole("region", { name: "确认终止进程" })).toBeNull();
    expect(onKill).not.toHaveBeenCalled();
  });

  it("submits once even when confirm is double-clicked, showing progress meanwhile", async () => {
    let release: (() => void) | undefined;
    const onKill = vi.fn().mockReturnValue(
      new Promise<void>((resolve) => {
        release = resolve;
      }),
    );
    setup({ onKill });
    fireEvent.click(screen.getByRole("button", { name: "终止进程" }));
    const confirm = screen.getByRole("button", { name: "确认终止" });
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    expect(onKill).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "终止中…" })).toBeTruthy();
    expect((screen.getByRole("button", { name: "取消" }) as HTMLButtonElement).disabled).toBe(true);

    await act(async () => {
      release?.();
    });
    await waitFor(() =>
      expect(screen.queryByRole("region", { name: "确认终止进程" })).toBeNull(),
    );
  });

  it("keeps the panel usable and reports a failure when the kill rejects", async () => {
    const onKill = vi.fn().mockRejectedValue(new Error("boom"));
    setup({ onKill });
    fireEvent.click(screen.getByRole("button", { name: "终止进程" }));
    fireEvent.click(screen.getByRole("button", { name: "确认终止" }));
    expect(await screen.findByText("终止失败，请重试")).toBeTruthy();
    // 界面不锁死：确认按钮恢复可点，重试再发一次请求。
    const retry = screen.getByRole("button", { name: "确认终止" }) as HTMLButtonElement;
    expect(retry.disabled).toBe(false);
    fireEvent.click(retry);
    await waitFor(() => expect(onKill).toHaveBeenCalledTimes(2));
  });

  it("drops the pending confirmation when another process is selected", () => {
    const { rerenderWith } = setup();
    fireEvent.click(screen.getByRole("button", { name: "终止进程" }));
    expect(screen.getByRole("region", { name: "确认终止进程" })).toBeTruthy();
    rerenderWith({ info: makeInfo({ process_id: "proc_2", name: "api" }) });
    expect(screen.queryByRole("region", { name: "确认终止进程" })).toBeNull();
    expect(screen.getByRole("button", { name: "终止进程" })).toBeTruthy();
  });

  it("drops the confirmation when the process reaches a terminal state", () => {
    const { rerenderWith } = setup();
    fireEvent.click(screen.getByRole("button", { name: "终止进程" }));
    rerenderWith({ info: makeInfo({ status: { state: "exited" }, exit_code: 0 }) });
    expect(screen.queryByRole("region", { name: "确认终止进程" })).toBeNull();
    expect(screen.queryByRole("button", { name: "终止进程" })).toBeNull();
  });

  it("hides the whole kill bar for a terminal process", () => {
    setup({ info: makeInfo({ status: { state: "killed" } }) });
    expect(screen.queryByRole("button", { name: "终止进程" })).toBeNull();
    expect(screen.getByText("已终止")).toBeTruthy();
  });
});
