/** @vitest-environment jsdom */
import { describe, it, expect, afterEach, vi } from "vitest";
import { render, screen, cleanup, fireEvent, waitFor } from "@testing-library/react";
import { StatusBar } from "./StatusBar";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";

/**
 * 在资源管理器中显示 cwd：桌面壳才有的 native opener。静态 import 在模块顶层
 * 被 mock 掉，用例按调用参数断言。
 */
const { revealSpy } = vi.hoisted(() => ({ revealSpy: vi.fn(async () => {}) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ revealItemInDir: revealSpy }));

afterEach(() => {
  cleanup();
  restoreTauriHost();
  vi.unstubAllGlobals();
  revealSpy.mockClear();
});

/**
 * 默认「没有 subagent」的 StatusBar。
 *
 * 几乎每个用例都只关心主会话那三个数字；把 subagent 两项收敛到这里，新增
 * prop 时不必逐个调用点补。需要 subagent 的用例显式覆盖即可。
 */
function bar(
  props: Omit<Parameters<typeof StatusBar>[0], "subagentTotals" | "subagentCount"> &
    Partial<Pick<Parameters<typeof StatusBar>[0], "subagentTotals" | "subagentCount">>,
) {
  return (
    <StatusBar
      subagentTotals={{ input: 0, output: 0, cacheRead: 0 }}
      subagentCount={0}
      {...props}
    />
  );
}

describe("StatusBar", () => {
  it("renders the connection status and cwd", () => {
    render(bar({ cwd: "/w", status: "connected", totals: null, fallbackUsage: null }));
    // 底栏用中文说法，原始状态留在 `title` 里供排查。
    expect(screen.getByText("已连接")).toBeTruthy();
    expect(screen.getByText("已连接").getAttribute("title")).toBe("connected");
    expect(screen.getByText("/w")).toBeTruthy();
  });

  it("abbreviates long cwd paths while keeping the full path in title", () => {
    const full =
      "/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/scratch-proj";
    const { rerender } = render(
      bar({ cwd: full, status: "connected", totals: null, fallbackUsage: null }),
    );
    const el = screen.getByText("~/Documents/…/scratch-proj");
    expect(el.getAttribute("title")).toBe(full);

    // 短路径保持原样，不因缩写逻辑被改写。
    rerender(bar({ cwd: "/w", status: "connected", totals: null, fallbackUsage: null }));
    expect(screen.getByText("/w")).toBeTruthy();
    expect(screen.getByText("/w").getAttribute("title")).toBe("/w");
  });

  it("no longer renders the model text", () => {
    // 模型已从状态栏移出（改由会话输入区的下拉承担）。这里不再传任何 model，
    // 并钉死一段绝不会来自状态栏的模型字样。`toBeInTheDocument` 不可用
    // （本工作区没有 @testing-library/jest-dom），用等价的 `toBeNull`。
    render(bar({ cwd: "/w", status: "connected", totals: null, fallbackUsage: null }));
    expect(screen.queryByText("claude-x")).toBeNull();
  });

  it("carries the class the phone CSS hooks on to keep the bar one line", () => {
    // 手机端「状态栏单行」的 CSS 门禁（见 index.css 的
    // `[data-mobile="true"] .app-statusbar`）挂在根元素这个类名上：改名或漏加，
    // 用量文字就会在窄屏折行、把底栏再撑高。这里让 JS 侧与 CSS 侧的锚点对齐。
    const { container } = render(bar({ cwd: "/w", status: "connected", totals: null, fallbackUsage: null }));
    expect(container.firstElementChild?.className).toContain("app-statusbar");
  });

  it("uses a top border and shared footer height token to align with the sidebar footer", () => {
    const { container } = render(
      bar({ cwd: "/w", status: "connected", totals: null, fallbackUsage: null }),
    );
    const root = container.firstElementChild as HTMLElement;
    const tokens = root.className.split(/\s+/);
    expect(tokens).toContain("app-statusbar");
    expect(tokens).toContain("border-t");
    expect(tokens).toContain("border-line");
    expect(tokens).toContain("h-[var(--app-footer-height)]");
    expect(tokens).toContain("shrink-0");
    expect(tokens).not.toContain("border-b");
  });

  it("offers a re-pair entry only when the host passes one", () => {
    const { rerender } = render(bar({ cwd: "/w", status: "connecting", totals: null, fallbackUsage: null }));
    expect(screen.queryByRole("button", { name: "重新配对" })).toBeNull();

    rerender(bar({ cwd: "/w", status: "connecting", totals: null, fallbackUsage: null, onRepair: () => {} }));
    expect(screen.getByRole("button", { name: "重新配对" })).toBeTruthy();
  });

  it("invokes the re-pair callback when clicked", () => {
    const onRepair = vi.fn();
    render(bar({ cwd: "/w", status: "connecting", totals: null, fallbackUsage: null, onRepair: onRepair }));
    fireEvent.click(screen.getByRole("button", { name: "重新配对" }));
    expect(onRepair).toHaveBeenCalledTimes(1);
  });

  it("shows cumulative usage through rolling digits plus one screen-reader sentence", () => {
    const { container } = render(
      bar({ cwd: "/w", status: "connected", totals: { input: 1_234_567, output: 8_900, cacheRead: 2_000_000, cacheWrite: 0 }, fallbackUsage: null, usageId: "thread-1" }),
    );
    // 折叠态是三组数字：累计 input / 累计 cache read / 累计 output。
    expect(container.querySelectorAll(".rolling-number")).toHaveLength(3);
    // 数字位与单位是分开的节点（逐位滚动 + 独立单位），按结构断言。
    const units = Array.from(container.querySelectorAll(".rolling-unit")).map((e) => e.textContent);
    expect(units).toEqual(["M", "M", "k"]);
    const digitCounts = Array.from(container.querySelectorAll(".rolling-number")).map(
      (n) => n.querySelectorAll(".rolling-digit").length,
    );
    // 1.23M / 2.00M / 8.9k → 3 / 3 / 2 位。
    expect(digitCounts).toEqual([3, 3, 2]);
    expect(container.querySelectorAll(".rolling-point")).toHaveLength(3);
    // 完整文本另有一份，读屏与文本查询都能拿到精确数字。
    const sentence = container.querySelector(".sr-only");
    expect(sentence?.textContent).toBe(
      "1,234,567 cumulative input / 2,000,000 cumulative cache read / 8,900 cumulative output",
    );
    expect(screen.getByRole("button", { name: "Token usage details" })).toBeTruthy();
  });

  it("shows the sum of session and subagent usage when collapsed", () => {
    const { container } = render(
      bar({
        cwd: "/w",
        status: "connected",
        totals: { input: 1_000, output: 100, cacheRead: 10_000, cacheWrite: 0 },
        subagentTotals: { input: 500, output: 50, cacheRead: 5_000 },
        subagentCount: 2,
        fallbackUsage: null,
        usageId: "thread-1",
      }),
    );
    // 折叠态是合计：1000+500 / 10000+5000 / 100+50。
    // 紧凑写法下 1.5k / 15.0k / 150 —— 直接读每个数字的完整文本更稳。
    // 1.5k / 15.0k 有单位；150 是整数，单位为空因而没有对应节点。
    const units = Array.from(container.querySelectorAll(".rolling-unit")).map((e) => e.textContent);
    expect(units).toEqual(["k", "k"]);
    // 读屏句子是精确值，用它钉死「合计」而不只是主会话：
    // output 是 100+50=150（主会话单独的 100 会在这里露馅）。
    const sentence = container.querySelector(".sr-only")?.textContent ?? "";
    expect(sentence).toContain("1,500 cumulative input");
    expect(sentence).toContain("15,000 cumulative cache read");
    expect(sentence).toContain("150 cumulative output");
    expect(sentence).toContain("including subagents, 2 subagents");
  });

  it("keeps the existing sentence when there are no subagents", () => {
    const { container } = render(
      bar({
        cwd: "/w",
        status: "connected",
        totals: { input: 1_000, output: 100, cacheRead: 10_000, cacheWrite: 0 },
        fallbackUsage: null,
        usageId: "thread-1",
      }),
    );
    expect(container.querySelector(".sr-only")?.textContent).toBe(
      "1,000 cumulative input / 10,000 cumulative cache read / 100 cumulative output",
    );
  });

  it("splits session and subagent usage in the expanded panel", () => {
    render(
      bar({
        cwd: "/w",
        status: "connected",
        totals: { input: 1_000, output: 100, cacheRead: 10_000, cacheWrite: 0 },
        subagentTotals: { input: 500, output: 50, cacheRead: 5_000 },
        subagentCount: 2,
        // 给个能定价的模型：这样主会话成本是真数字，唯一的「—」必定来自
        // subagent 那行，断言才有区分度。
        fallbackUsage: { model: "claude-sonnet-4-20250514", input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
        usageId: "thread-1",
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Token usage details" }));
    // 两组标题都在，且各自的数字是分开的那一份。
    expect(screen.getByText("Session")).toBeTruthy();
    expect(screen.getByText("Subagents")).toBeTruthy();
    expect(screen.getByText("1,000 tokens")).toBeTruthy();
    expect(screen.getByText("500 tokens")).toBeTruthy();
    expect(screen.getByText("5,000 tokens")).toBeTruthy();
    /*
     * 成本按组归属，而不是给合计加一句「仅主会话」的脚注：
     * 两组各有自己的 Cost 行，Subagents 那份是 —。
     *
     * 之所以是 —：subagent 的模型名没随用量上报（`AgentChildUsage` 只有三个
     * token 字段），没有价目就无从估价。破折号说的是「算不出来」，比把成本
     * 钉在合计旁边、再补一句排除说明更贴近事实，也让两组结构对称。
     */
    // 两组各有一行成本：主会话一行、subagent 一行（后者是 —）。
    expect(screen.getAllByText("Cost")).toHaveLength(2);
    expect(screen.getByText("—")).toBeTruthy();
    // 旧的脚注式限定语必须消失，它与「成本归属到组」是两套表达，同时出现会打架。
    expect(screen.queryByText("（仅主会话）")).toBeNull();
  });

  it("hides the subagent section when there are no subagents", () => {
    render(
      bar({
        cwd: "/w",
        status: "connected",
        totals: { input: 1_000, output: 100, cacheRead: 10_000, cacheWrite: 0 },
        fallbackUsage: null,
        usageId: "thread-1",
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Token usage details" }));
    // 没有 subagent 就不留死行，也不出现成本限定语。
    expect(screen.queryByText("Subagents")).toBeNull();
    expect(screen.queryByText("Session")).toBeNull();
    // 没有 subagent 时只有一行成本（就是全部），不需要限定语，也没有第二组。
    // 不给 model 时这一行的值本身是 —（未知模型），与 subagent 的缺失是两回事。
    expect(screen.getAllByText("Cost")).toHaveLength(1);
    expect(screen.queryByText("（仅主会话）")).toBeNull();
  });

  it("falls back to the last-call snapshot when the server sent no totals", () => {
    const { container } = render(
      bar({ cwd: "/w", status: "connected", totals: null, fallbackUsage: { model: "m", input: 1234, output: 5678, cacheRead: 10, cacheWrite: 0 }, usageId: "thread-1" }),
    );
    // 老服务端没有累计值：显示最后一轮的数，不是空白——但也不能冒充累计。
    expect(container.querySelectorAll(".rolling-number")).toHaveLength(3);
    // 1,234 → 1.2k，单位是 k。
    expect(container.querySelector(".rolling-unit")?.textContent).toBe("k");
    expect(container.querySelector(".sr-only")?.textContent).toContain("in /");
  });

  it("shows nothing when there is neither totals nor a snapshot", () => {
    const { container } = render(
      bar({ cwd: "/w", status: "connected", totals: null, fallbackUsage: null }),
    );
    expect(container.querySelectorAll(".rolling-number")).toHaveLength(0);
    expect(screen.queryByRole("button", { name: "Token usage details" })).toBeNull();
  });

  it("opens the usage panel on click", () => {
    render(
      bar({ cwd: "/w", status: "connected", totals: { input: 1, output: 2, cacheRead: 0, cacheWrite: 0 }, fallbackUsage: null, usageId: "thread-1" }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Token usage details" }));
    expect(screen.getByRole("dialog")).toBeTruthy();
  });

  it("opens the usage panel upward, since the bar is the window's last row", () => {
    // 状态栏是 `h-screen` 外壳的最后一行，浮层若向下（`top-full`）展开就整个落到
    // 视口之外：面板撑高文档，右侧因此出现滚动条/黑边（真实 Chrome 实测 800x600
    // 时面板 bottom 超出视口 169px、文档溢出 169px）。必须向上（`bottom-full`）。
    const { container } = render(
      bar({ cwd: "/w", status: "connected", totals: { input: 1, output: 2, cacheRead: 0, cacheWrite: 0 }, fallbackUsage: null, usageId: "thread-1" }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Token usage details" }));
    const panel = container.querySelector("#usage-panel");
    expect(panel).toBeTruthy();
    const classes = panel?.className.split(/\s+/) ?? [];
    expect(classes).toContain("bottom-full");
    expect(classes).not.toContain("top-full");
  });

  /*
   * 旁支没有自己的标题栏（spec §4.1）：当前会话只能借状态栏这个已有文本位
   * 表达。三件事必须同时成立才算接对——替换的是**连接状态那句**、圆点仍是
   * 连接状态、父的用量不叠进来。
   */
  it("replaces the status text with the conversation label while connected", () => {
    const { container } = render(
      bar({
        cwd: "/w",
        status: "connected",
        totals: null,
        fallbackUsage: null,
        conversationLabel: "/side · 只读 · /back 返回",
      }),
    );
    expect(screen.getByText("/side · 只读 · /back 返回")).toBeTruthy();
    expect(screen.queryByText("已连接")).toBeNull();
    // 圆点是**连接**状态，不因为换了会话身份就变色。
    const dot = container.querySelector("span.rounded-full");
    expect(dot?.className).toContain("bg-emerald-500");
  });

  it("keeps the connection status when the label is absent or disconnected", () => {
    const { rerender } = render(
      bar({ cwd: "/w", status: "connected", totals: null, fallbackUsage: null }),
    );
    expect(screen.getByText("已连接")).toBeTruthy();

    // 断线时「连接中断」比「你在哪条会话」更重要，标签不得顶掉唯一的故障说明。
    rerender(
      bar({
        cwd: "/w",
        status: "exited",
        totals: null,
        fallbackUsage: null,
        conversationLabel: "/side · 只读 · /back 返回",
      }),
    );
    expect(screen.queryByText("/side · 只读 · /back 返回")).toBeNull();
    expect(screen.getByText("已断开，正在重连…")).toBeTruthy();
  });

  it("never mixes the parent totals into a side conversation's usage", () => {
    // 同一时刻只渲染一组数字。旁支的用量由调用方按旁支自己的 map 传进来，
    // 这里断言的是「标签不会顺手把父的数字也带过来」。
    render(
      bar({
        cwd: "/w",
        status: "connected",
        totals: null,
        fallbackUsage: null,
        conversationLabel: "/side · 只读 · /back 返回",
      }),
    );
    expect(screen.queryByRole("button", { name: "Token usage details" })).toBeNull();
  });

  /*
   * 推理速度遥测徽章（实验特性，`inference_telemetry`）。只有宿主传入
   * `inferenceBadge` 时才渲染：缺省 / null 一律不出，保证正式版与 release
   * 构建的状态栏逐像素不变。
   */
  describe("推理速度徽章", () => {
    const base = {
      cwd: "/w",
      status: "connected",
      totals: null,
      fallbackUsage: null,
    };

    it("omits the tok/s badge when the host passes nothing", () => {
      render(bar(base));
      expect(screen.queryByTestId("inference-badge")).toBeNull();
      expect(screen.queryByText("tok/s")).toBeNull();
    });

    it("omits the tok/s badge when the host passes null", () => {
      render(bar({ ...base, inferenceBadge: null }));
      expect(screen.queryByTestId("inference-badge")).toBeNull();
      expect(screen.queryByText("tok/s")).toBeNull();
    });

    it("renders the settled rate and reports the click", () => {
      const onClick = vi.fn();
      render(bar({ ...base, inferenceBadge: { tokPerSec: 184, active: false, onClick } }));
      const badge = screen.getByTestId("inference-badge");
      // RollingNumber 是纯视觉组件（数字带整体 aria-hidden），读数只能从
      // aria-label 上断言：184 tok/s。
      expect(badge.getAttribute("aria-label")).toBe("184 tok/s");
      expect(badge.querySelectorAll(".rolling-number")).toHaveLength(1);
      fireEvent.click(badge);
      expect(onClick).toHaveBeenCalledTimes(1);
    });

    it("renders a single decimal below ten", () => {
      const onClick = vi.fn();
      render(bar({ ...base, inferenceBadge: { tokPerSec: 5.3, active: true, onClick } }));
      // 5.3 → RollingNumber 收 53 + fractionDigits=1（小数点在渲染期定位）。
      const badge = screen.getByTestId("inference-badge");
      expect(badge.getAttribute("aria-label")).toBe("5.3 tok/s");
      expect(badge.querySelectorAll(".rolling-point")).toHaveLength(1);
      // 活跃态另有一个脉冲点，活跃与否是两种可区分的外观。
      expect(badge.querySelector("[data-inference-pulse]")).not.toBeNull();
    });

    it("omits the badge when tokPerSec is null or non-finite instead of rendering -- tok/s", () => {
      const onClick = vi.fn();
      const { rerender } = render(
        bar({ ...base, inferenceBadge: { tokPerSec: null, active: false, onClick } }),
      );
      expect(screen.queryByTestId("inference-badge")).toBeNull();
      expect(screen.queryByText("tok/s")).toBeNull();

      rerender(bar({ ...base, inferenceBadge: { tokPerSec: Number.NaN, active: false, onClick } }));
      expect(screen.queryByTestId("inference-badge")).toBeNull();
      expect(screen.queryByText("tok/s")).toBeNull();

      rerender(bar({ ...base, inferenceBadge: { tokPerSec: Number.POSITIVE_INFINITY, active: false, onClick } }));
      expect(screen.queryByTestId("inference-badge")).toBeNull();
      expect(screen.queryByText("tok/s")).toBeNull();
    });
  });

  it("renders no SSH badge for a local session", () => {
    const { container } = render(
      bar({ cwd: "/w", status: "connected", totals: null, fallbackUsage: null }),
    );
    // 本地会话的状态栏逐像素不变：没有徽章的锚点。
    expect(container.querySelector("[data-remote-badge]")).toBeNull();
    expect(screen.queryByText(/SSH:/)).toBeNull();
  });

  it("renders the SSH environment badge when working on a remote server", () => {
    const { container } = render(
      bar({
        cwd: "/home/dev/proj",
        status: "connected",
        totals: null,
        fallbackUsage: null,
        remoteEnvironment: { label: "构建机", host: "dev@build-box" },
      }),
    );
    const badge = container.querySelector("[data-remote-badge]")!;
    expect(badge.getAttribute("data-remote-badge")).toBe("构建机");
    // 徽章文本同时给出「是哪台」与「在哪连」：只说 label 的话，两台同名机器
    // 就分不出来了；只说 host 的话，认不出用户给它的名字。
    expect(badge.textContent).toContain("构建机");
    expect(badge.textContent).toContain("dev@build-box");
  });

  it("prevents status text, dot, and right cluster from shrinking or wrapping when cwd is long", () => {
    const longWorktreeCwd =
      "/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/kanban/2026-12-24-footer-divider-alignment-design-2026-12-24-footer-divider-alignment";
    const { container } = render(
      bar({
        cwd: longWorktreeCwd,
        status: "connected",
        totals: { input: 1_234_567, output: 8_900, cacheRead: 2_000_000, cacheWrite: 0 },
        fallbackUsage: null,
        usageId: "thread-long-cwd",
        remoteEnvironment: { label: "build-box", host: "dev@build-box.internal" },
        inferenceBadge: { tokPerSec: 42.3, active: true, onClick: () => {} },
      }),
    );

    const root = container.firstElementChild as HTMLElement;
    const dot = root.querySelector('span.rounded-full[title="connected"]') as HTMLElement;
    const statusText = screen.getByText("已连接");
    const cwdEl = root.querySelector(`span[title="${longWorktreeCwd}"]`) as HTMLElement;
    const remoteBadge = root.querySelector("[data-remote-badge]") as HTMLElement;
    const rightCluster = root.querySelector("div.ml-auto") as HTMLElement;

    expect(dot.className).toContain("shrink-0");

    expect(statusText.className).toContain("shrink-0");
    expect(statusText.className).toContain("whitespace-nowrap");

    expect(remoteBadge.className).toContain("shrink-0");
    expect(remoteBadge.className).toContain("whitespace-nowrap");

    expect(cwdEl.className).toContain("min-w-0");
    expect(cwdEl.className).toContain("truncate");

    expect(rightCluster.className).toContain("shrink-0");
    expect(rightCluster.className).toContain("whitespace-nowrap");
  });

  describe("cwd 路径动作", () => {
    it("copies the full cwd to the clipboard and confirms it", async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      vi.stubGlobal("navigator", { clipboard: { writeText } });
      render(
        bar({
          cwd: "/Users/dev/proj",
          status: "connected",
          totals: null,
          fallbackUsage: null,
        }),
      );

      const copy = screen.getByRole("button", { name: "复制路径" });
      fireEvent.click(copy);

      expect(writeText).toHaveBeenCalledWith("/Users/dev/proj");
      await waitFor(() => expect(copy.getAttribute("title")).toBe("已复制"));
    });

    it("reveals the cwd in the file manager on the Tauri desktop", () => {
      stubTauriHost();
      render(
        bar({
          cwd: "/Users/dev/proj",
          status: "connected",
          totals: null,
          fallbackUsage: null,
        }),
      );
      const reveal = screen.getByRole("button", { name: "在文件管理器中显示" });
      fireEvent.click(reveal);
      expect(revealSpy).toHaveBeenCalledWith("/Users/dev/proj");
    });

    it("hides the reveal action outside the Tauri desktop (browser/iOS)", () => {
      restoreTauriHost();
      render(
        bar({
          cwd: "/Users/dev/proj",
          status: "connected",
          totals: null,
          fallbackUsage: null,
        }),
      );
      expect(screen.queryByRole("button", { name: "在文件管理器中显示" })).toBeNull();
    });

    it("hides the reveal action on a remote (SSH) session, whose cwd is not a local path", () => {
      stubTauriHost();
      render(
        bar({
          cwd: "/remote/build/proj",
          status: "connected",
          totals: null,
          fallbackUsage: null,
          remoteEnvironment: { label: "构建机", host: "dev@build-box" },
        }),
      );
      // 复制仍然可用（远端路径文本有意义），但本机资源管理器打不开远端路径。
      expect(screen.getByRole("button", { name: "复制路径" })).toBeTruthy();
      expect(screen.queryByRole("button", { name: "在文件管理器中显示" })).toBeNull();
    });

    it("reveals the cwd again once the session is local on the Tauri desktop", () => {
      stubTauriHost();
      render(
        bar({
          cwd: "/Users/dev/proj",
          status: "connected",
          totals: null,
          fallbackUsage: null,
          remoteEnvironment: null,
        }),
      );
      const reveal = screen.getByRole("button", { name: "在文件管理器中显示" });
      fireEvent.click(reveal);
      expect(revealSpy).toHaveBeenCalledWith("/Users/dev/proj");
    });

    it("renders a Windows cwd with native backslashes on the Windows desktop", () => {
      const spy = vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
      );
      try {
        render(
          bar({
            cwd: "D:\\work\\project\\src",
            status: "connected",
            totals: null,
            fallbackUsage: null,
          }),
        );
        expect(screen.getByText("D:\\work\\project\\src")).toBeTruthy();
      } finally {
        spy.mockRestore();
      }
    });
  });
});

/**
 * 长跑持久模式徽章（spec §3.5.1）。
 *
 * 与 `InferenceBadge` 同一约定：`null` 或不传时整块不渲染，所以不共享状态栏
 * 的会话必须逐像素不变。
 */
describe("StatusBar persistent badge", () => {
  const base = { cwd: "/w", status: "connected", totals: null, fallbackUsage: null } as const;

  it("renders nothing when the host passes null or omits the prop", () => {
    render(bar({ ...base, persistentBadge: null }));
    expect(screen.queryByTestId("persistent-badge")).toBeNull();
    expect(screen.queryByText(/Persistent/)).toBeNull();

    cleanup();
    render(bar({ ...base }));
    expect(screen.queryByTestId("persistent-badge")).toBeNull();
  });

  it("renders the persistent badge when persistent mode is on", () => {
    render(bar({ ...base, persistentBadge: { mode: "persistent" } }));
    const badge = screen.getByTestId("persistent-badge");
    expect(badge.getAttribute("data-persistent-mode")).toBe("persistent");
    expect(badge.textContent).toContain("Persistent");
    expect(badge.getAttribute("title")).toBe("∞ Persistent");
  });

  it("renders the sleeping badge with target duration and reason in its tooltip", () => {
    render(
      bar({ ...base, persistentBadge: { mode: "sleeping", seconds: 30, reason: "wait for build" } }),
    );
    const badge = screen.getByTestId("persistent-badge");
    expect(badge.getAttribute("data-persistent-mode")).toBe("sleeping");
    expect(badge.textContent).toContain("Sleeping");
    const title = badge.getAttribute("title") ?? "";
    // tooltip 必须同时带上目标时长与原因：`∞ Sleeping` 本身解释不了在等什么。
    expect(title).toContain("30");
    expect(title).toContain("wait for build");
  });

  it("omits the reason in the tooltip when the host gives only a duration", () => {
    render(bar({ ...base, persistentBadge: { mode: "sleeping", seconds: 5 } }));
    const badge = screen.getByTestId("persistent-badge");
    const title = badge.getAttribute("title") ?? "";
    expect(title).toContain("5");
    // 没有 reason 时不能留一个空的 `()`。
    expect(title).not.toContain("(");
  });

  it("falls back to the plain sleeping label when neither duration nor reason is given", () => {
    render(bar({ ...base, persistentBadge: { mode: "sleeping" } }));
    const badge = screen.getByTestId("persistent-badge");
    expect(badge.getAttribute("title")).toBe("∞ Sleeping");
  });
});
