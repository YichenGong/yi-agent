/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, fireEvent, cleanup, screen, within } from "@testing-library/react";
import { ProcessRail } from "./ProcessRail";
import type { ProcessInfo, ProcessStatus } from "../lib/protocol";

afterEach(cleanup);

/**
 * 造一条进程快照。
 *
 * `extra` 覆盖默认字段；要带退出码/原因时直接传完整的 `status`，避免再造一个
 * 「状态对象拼装器」——测试里的状态必须一眼看清。
 */
const p = (id: string, state: string, extra: Partial<ProcessInfo> = {}): ProcessInfo => ({
  process_id: id,
  name: null,
  pid: 4242,
  command: "npm run dev",
  cwd: "/tmp",
  status: { state } as ProcessStatus,
  ready: state === "ready",
  on_exit: "kill",
  exit_code: null,
  elapsed_sec: 1.5,
  ...extra,
});

/**
 * 按无障碍名找一行。
 *
 * 尾部 `（` 锚定名称：进程名可能互为前缀（`dev` / `dev-server`），没有锚点会
 * 一次匹配到两行。筛选条按钮的名字是「全部 N」/「运行中 M」，不会撞上。
 */
function row(name: string): HTMLElement {
  return screen.getByRole("button", { name: new RegExp(`查看进程 ${name}（`) });
}

/** 列表里所有进程行的文字顺序，用来断言「活跃在前、已结束在后」。 */
function rowNames(): string[] {
  return screen
    .getAllByRole("button", { name: /^查看进程 / })
    .map((button) => button.getAttribute("aria-label") ?? "");
}

describe("ProcessRail", () => {
  it("shows a centered empty state with a description when there are no processes", () => {
    const { container } = render(<ProcessRail processes={[]} onOpen={vi.fn()} />);
    expect(screen.getByText("暂无后台进程")).toBeTruthy();
    expect(
      screen.getByText("启动长期运行的服务或后台命令后，状态与实时日志会显示在这里"),
    ).toBeTruthy();
    // 空列表不渲染筛选条：没有可筛的东西，按钮只会是噪音。
    expect(screen.queryByRole("button", { name: /全部/ })).toBeNull();
    expect(container.querySelector("svg")).toBeTruthy();
  });

  it("renders 全部 N / 运行中 M in the filter bar with 全部 pressed by default", () => {
    render(
      <ProcessRail
        processes={[
          p("a", "running", { name: "dev" }),
          p("b", "ready", { name: "watcher" }),
          p("c", "exited", { name: "build" }),
          p("d", "killed", { name: "old" }),
        ]}
        onOpen={vi.fn()}
      />,
    );
    const all = screen.getByRole("button", { name: "全部 4" });
    const active = screen.getByRole("button", { name: "运行中 2" });
    expect(all.getAttribute("aria-pressed")).toBe("true");
    expect(active.getAttribute("aria-pressed")).toBe("false");
  });

  it("orders active processes before finished ones in the 全部 view", () => {
    render(
      <ProcessRail
        processes={[
          p("old-1", "exited", { name: "zeta" }),
          p("live-1", "running", { name: "alpha" }),
          p("live-2", "ready", { name: "beta" }),
        ]}
        onOpen={vi.fn()}
      />,
    );
    expect(rowNames()).toEqual([
      expect.stringContaining("查看进程 alpha"),
      expect.stringContaining("查看进程 beta"),
      expect.stringContaining("查看进程 zeta"),
    ]);
  });

  it("shows only active processes after clicking 运行中", () => {
    render(
      <ProcessRail
        processes={[
          p("live", "running", { name: "dev" }),
          p("done", "exited", { name: "build" }),
        ]}
        onOpen={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "运行中 1" }));
    expect(row("dev")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /查看进程 build/ })).toBeNull();
    expect(screen.getByRole("button", { name: "运行中 1" }).getAttribute("aria-pressed")).toBe(
      "true",
    );
  });

  it("hides 运行中 when nothing is active and falls back to showing everyone", () => {
    const processes = [p("done", "exited", { name: "build" })];
    const { rerender } = render(
      <ProcessRail
        processes={[p("live", "running", { name: "dev" }), ...processes]}
        onOpen={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "运行中 1" }));
    expect(screen.queryByRole("button", { name: /查看进程 build/ })).toBeNull();

    // 最后一个活跃进程结束：筛选条不能把用户锁死在一个永远空的「运行中」里。
    rerender(<ProcessRail processes={processes} onOpen={vi.fn()} />);
    expect(screen.queryByRole("button", { name: /运行中/ })).toBeNull();
    expect(row("build")).toBeTruthy();
  });

  it("renders a linear row with status icon, name and elapsed time instead of bracket labels", () => {
    const { container } = render(
      <ProcessRail
        processes={[p("proc_1", "running", { name: "dev-server", elapsed_sec: 42.3 })]}
        onOpen={vi.fn()}
      />,
    );
    const button = row("dev-server");
    expect(button.querySelector("[data-process-status-icon]")).toBeTruthy();
    expect(within(button).getByText("dev-server")).toBeTruthy();
    expect(within(button).getByText("42.3s")).toBeTruthy();
    // 方括号状态标签是旧卡片形态的标志，线性行里由图标 + 副行承载语义。
    expect(container.textContent).not.toContain("[运行中]");
    expect(container.textContent).not.toContain("[");
  });

  it("falls back to the process id when there is no name", () => {
    render(<ProcessRail processes={[p("proc_9", "running")]} onOpen={vi.fn()} />);
    expect(row("proc_9")).toBeTruthy();
    expect(screen.getByText("proc_9")).toBeTruthy();
  });

  it("shows the command as a monospace subline for running processes", () => {
    render(
      <ProcessRail
        processes={[p("proc_1", "running", { name: "dev", command: "npm run dev -- --port 3000" })]}
        onOpen={vi.fn()}
      />,
    );
    const command = within(row("dev")).getByText("npm run dev -- --port 3000");
    expect(command.className).toContain("font-mono");
    expect(row("dev").textContent).toContain("npm run dev -- --port 3000");
  });

  it("prefixes the command with 启动中 for starting processes", () => {
    render(
      <ProcessRail
        processes={[p("proc_1", "starting", { name: "dev", command: "npm run dev" })]}
        onOpen={vi.fn()}
      />,
    );
    expect(row("dev").textContent).toContain("启动中 · npm run dev");
    expect(within(row("dev")).getByText("npm run dev").className).toContain("font-mono");
  });

  it("shows 已退出 · 退出码 0 for a clean exit", () => {
    render(
      <ProcessRail
        processes={[
          p("proc_1", "exited", {
            name: "build-assets",
            status: { state: "exited", code: 0 },
            exit_code: 0,
          }),
        ]}
        onOpen={vi.fn()}
      />,
    );
    expect(row("build-assets").textContent).toContain("已退出 · 退出码 0");
  });

  it("shows 异常退出 · 退出码 1 in the danger tone for a non-zero exit", () => {
    render(
      <ProcessRail
        processes={[
          p("proc_1", "exited", {
            name: "db-migrate",
            status: { state: "exited", code: 1 },
            exit_code: 1,
          }),
        ]}
        onOpen={vi.fn()}
      />,
    );
    const subline = within(row("db-migrate")).getByText(/异常退出 · 退出码 1/);
    expect(subline.className).toContain("text-trace-danger");
  });

  it("shows 启动失败 · reason for a process that failed to start", () => {
    render(
      <ProcessRail
        processes={[
          p("proc_1", "failed_to_start", {
            name: "db-migrate",
            status: { state: "failed_to_start", reason: "permission denied" },
          }),
        ]}
        onOpen={vi.fn()}
      />,
    );
    const subline = within(row("db-migrate")).getByText(/启动失败 · permission denied/);
    expect(subline.className).toContain("text-trace-danger");
  });

  it("shows 已终止 for a killed process", () => {
    render(
      <ProcessRail processes={[p("proc_1", "killed", { name: "old-job" })]} onOpen={vi.fn()} />,
    );
    expect(row("old-job").textContent).toContain("已终止");
  });

  it("shows a 防休眠 badge only for an active process that requested it", () => {
    render(
      <ProcessRail
        processes={[
          p("a", "running", { name: "guarded", prevent_idle_sleep: true }),
          p("b", "running", { name: "plain", prevent_idle_sleep: false }),
          p("c", "running", { name: "legacy" }),
          p("d", "exited", { name: "finished", prevent_idle_sleep: true }),
        ]}
        onOpen={vi.fn()}
      />,
    );
    expect(within(row("guarded")).getByText("防休眠")).toBeTruthy();
    expect(within(row("plain")).queryByText("防休眠")).toBeNull();
    expect(within(row("legacy")).queryByText("防休眠")).toBeNull();
    // 已结束的进程不再占用防休眠，角标只是噪音。
    expect(within(row("finished")).queryByText("防休眠")).toBeNull();
  });

  it("marks the opened process with aria-current and calls onOpen with its id", () => {
    const onOpen = vi.fn();
    render(
      <ProcessRail
        processes={[p("proc_1", "running", { name: "a" }), p("proc_2", "running", { name: "b" })]}
        onOpen={onOpen}
        selectedProcessId="proc_2"
      />,
    );
    expect(row("b").getAttribute("aria-current")).toBe("true");
    expect(row("a").getAttribute("aria-current")).toBeNull();

    fireEvent.click(row("a"));
    expect(onOpen).toHaveBeenCalledWith("proc_1");
  });

  it("puts the name, status and pid into the accessible label", () => {
    render(<ProcessRail processes={[p("proc_1", "ready", { name: "dev-server" })]} onOpen={vi.fn()} />);
    expect(
      screen.getByRole("button", { name: "查看进程 dev-server（就绪，pid 4242）" }),
    ).toBeTruthy();
  });

  it("omits the pid from the accessible label when there is none", () => {
    render(
      <ProcessRail
        processes={[p("proc_1", "ready", { name: "dev-server", pid: null })]}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.getByRole("button", { name: "查看进程 dev-server（就绪）" })).toBeTruthy();
  });

  it("wraps the list in an aside with a heading when not embedded", () => {
    render(
      <ProcessRail processes={[p("proc_1", "running", { name: "dev" })]} onOpen={vi.fn()} />,
    );
    const aside = screen.getByRole("complementary", { name: "后台进程" });
    expect(aside).toBeTruthy();
    expect(within(aside).getByText("后台进程")).toBeTruthy();
  });

  it("does not render the aside wrapper when embedded", () => {
    const { container } = render(
      <ProcessRail
        processes={[p("proc_1", "running", { name: "dev" })]}
        onOpen={vi.fn()}
        embedded
      />,
    );
    expect(container.querySelector("aside")).toBeNull();
    expect(row("dev")).toBeTruthy();
  });
});
