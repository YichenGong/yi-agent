/** @vitest-environment jsdom */
/**
 * 子 agent 详情：单行面包屑 + 精简头部 + 头部正下方的下级子任务条 + 竖轨时间线。
 *
 * 这个组件只做**组合**：头部（面包屑 + 摘要 + 完整信息入口）、子任务条、时间线、
 * 底部消息区。所有状态事实来自 controller 的单一快照，组件自己不推断运行中，
 * 也不自造第二套空态——否则同一个面板会给出互相矛盾的说法。
 */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { SubagentTrace } from "./SubagentTrace";
import type { TraceActionSnapshot } from "../lib/subagentTraceActions";
import type { TraceSubscriptionSnapshot } from "../lib/subagentTraceSubscription";
import type { SubagentRow } from "../lib/subagents";
import { traceRow } from "../test/subagentTraceFixtures";

afterEach(cleanup);

function row(overrides: Partial<SubagentRow> = {}): SubagentRow {
  return {
    taskId: "task-a",
    objective: "整理子 agent 的轨迹",
    state: "running",
    lastStep: "写入 TraceTimeline",
    finished: false,
    parentTaskId: null,
    usage: { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 },
    subagentRole: null,
    model: null,
    ...overrides,
  };
}

function subscription(
  overrides: Partial<TraceSubscriptionSnapshot> = {},
): TraceSubscriptionSnapshot {
  return {
    owner: null,
    phase: "ready",
    rows: [traceRow(1, "assistant_text", { text: "first line" })],
    error: null,
    disconnected: false,
    waitingForPriorRequest: false,
    ...overrides,
  };
}

function actions(overrides: Partial<TraceActionSnapshot> = {}): TraceActionSnapshot {
  return {
    draft: "",
    draftRevision: 0,
    messagePending: false,
    previewPending: false,
    confirmPending: false,
    confirmation: null,
    error: null,
    notice: null,
    ...overrides,
  };
}

function props(overrides: Partial<Parameters<typeof SubagentTrace>[0]> = {}) {
  return {
    identityKey: "a",
    taskId: "task-a",
    row: row(),
    parent: null,
    children: [],
    subscription: subscription(),
    actions: actions(),
    onDrill: vi.fn(),
    onBack: vi.fn(),
    onRetry: vi.fn(),
    onDraftChange: vi.fn(),
    onSend: vi.fn().mockResolvedValue(undefined),
    onPreview: vi.fn().mockResolvedValue(undefined),
    onConfirm: vi.fn().mockResolvedValue(undefined),
    onDismiss: vi.fn(),
    ...overrides,
  };
}

describe("entry", () => {
  it("shows the timeline immediately instead of a whole-trace expansion gate", () => {
    render(<SubagentTrace {...props()} />);

    expect(screen.getByText("first line")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "展开轨迹" })).toBeNull();
    expect(screen.getByLabelText("向这个 agent 发送消息")).toBeTruthy();
  });

  it("focuses the heading on entry so keyboard users land in the panel", () => {
    render(<SubagentTrace {...props()} />);

    const heading = screen.getByRole("heading", { level: 2 });
    expect(heading.getAttribute("tabindex")).toBe("-1");
    expect(document.activeElement).toBe(heading);
  });

  it("shows the short id in the header and the full one only on demand", () => {
    const long = "task-0123456789abcdef0123456789abcdef";
    render(<SubagentTrace {...props({ taskId: long, row: row({ taskId: long }) })} />);

    const header = screen.getByRole("banner");
    expect(header.textContent).not.toContain(long);
    expect(header.textContent).toContain("task-012");

    fireEvent.click(screen.getByRole("button", { name: "查看完整任务信息" }));
    expect(screen.getByText(long)).toBeTruthy();
  });

  it("falls back to the short id in the title instead of claiming the server sent nothing", () => {
    render(<SubagentTrace {...props({ row: row({ objective: null, lastStep: null }) })} />);

    const header = screen.getByRole("banner");
    // 「服务端未提供」只属于完整任务信息面板，头部不再说这句话。
    expect(header.textContent).not.toContain("服务端未提供");

    const heading = screen.getByRole("heading", { level: 2 });
    expect(heading.textContent).toBe("task-a");
  });
});

describe("header summary", () => {
  it("uses the semantic tone tokens instead of the undefined text-success family", () => {
    const { container, rerender } = render(<SubagentTrace {...props()} />);
    const label = () => container.querySelector("[data-subagent-state-label]")!;

    // running 是 warning 档位；颜色只是第二层信号，文案始终在。
    expect(label().textContent).toBe("运行中");
    expect(label().className).toContain("text-trace-warning");

    rerender(<SubagentTrace {...props({ row: row({ state: "completed", finished: true }) })} />);
    expect(label().className).toContain("text-trace-success");

    rerender(<SubagentTrace {...props({ row: row({ state: "blocked", finished: true }) })} />);
    expect(label().className).toContain("text-trace-danger");
    expect(label().className).not.toContain("text-success");
    expect(label().className).not.toContain("text-warning");
    expect(label().className).not.toContain("text-danger");
  });

  it("shows the cumulative token figure only when there is one", () => {
    const { rerender } = render(
      <SubagentTrace
        {...props({
          row: row({ usage: { inputTokens: 6000, outputTokens: 2000, cacheReadTokens: 900 } }),
        })}
      />,
    );
    expect(screen.getByRole("banner").textContent).toContain("8.0k tok");

    rerender(<SubagentTrace {...props()} />);
    expect(screen.getByRole("banner").textContent).not.toContain("tok");
  });
});

describe("breadcrumb", () => {
  it("offers only ‹ 全部 at the top level and goes back to the list", () => {
    const onBack = vi.fn();
    render(<SubagentTrace {...props({ onBack })} />);

    const all = screen.getByRole("button", { name: /全部/ });
    expect(all.textContent).toContain("全部");
    // 父任务与自引用都不是面包屑的一段。
    expect(screen.queryByRole("button", { name: /父任务/ })).toBeNull();

    fireEvent.click(all);
    expect(onBack).toHaveBeenCalled();
  });

  it("adds the parent as a second crumb and drills into it", () => {
    const onDrill = vi.fn();
    const parent = row({ taskId: "task-p", objective: "父任务", parentTaskId: null });
    render(<SubagentTrace {...props({ parent, onDrill })} />);

    const crumbs = screen.getByRole("button", { name: /全部/ }).parentElement!;
    expect(crumbs.textContent).toContain("/");

    fireEvent.click(screen.getByRole("button", { name: /父任务/ }));
    expect(onDrill).toHaveBeenCalledWith("task-p");
  });

  it("offers a refresh next to the breadcrumb once the trace is ready", () => {
    const onRetry = vi.fn();
    render(<SubagentTrace {...props({ onRetry })} />);

    fireEvent.click(screen.getByRole("button", { name: "刷新" }));
    expect(onRetry).toHaveBeenCalled();
  });
});

describe("children bar", () => {
  const child = (id: string, state = "running", objective = `子任务 ${id}`) =>
    row({ taskId: id, objective, state, parentTaskId: "task-a" });

  it("sits between the header and the timeline", () => {
    const { container } = render(<SubagentTrace {...props({ children: [child("task-c")] })} />);

    const header = container.querySelector("header")!;
    const bar = screen.getByRole("button", { name: /下级子任务/ });
    const log = container.querySelector('[role="log"]')!;
    expect(header.compareDocumentPosition(bar) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(bar.compareDocumentPosition(log) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("expands by default up to three children and counts the running ones", () => {
    const children = [child("task-c"), child("task-d", "completed"), child("task-e")];
    render(<SubagentTrace {...props({ children })} />);

    const toggle = screen.getByRole("button", { name: /下级子任务/ });
    expect(toggle.textContent).toContain("下级子任务 (3)");
    expect(toggle.textContent).toContain("2 进行中");
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByRole("button", { name: "进入子任务 子任务 task-c" })).toBeTruthy();
  });

  it("collapses by default when there are more than three children", () => {
    const children = ["task-c", "task-d", "task-e", "task-f"].map((id) => child(id));
    render(<SubagentTrace {...props({ children })} />);

    const toggle = screen.getByRole("button", { name: /下级子任务/ });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("button", { name: "进入子任务 子任务 task-c" })).toBeNull();

    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByRole("button", { name: "进入子任务 子任务 task-c" })).toBeTruthy();
  });

  it("keeps following the default when children arrive after the panel mounts", () => {
    // 面板先挂载、children 后到（真实时序：列表是异步拉回来的）。初值若被存进
    // state，这里就会停在「挂载时 0 个」算出的展开态，六个子任务摊满时间线上方。
    const { rerender } = render(<SubagentTrace {...props({ children: [] })} />);
    expect(screen.queryByRole("button", { name: /下级子任务/ })).toBeNull();

    const children = ["task-c", "task-d", "task-e", "task-f"].map((id) => child(id));
    rerender(<SubagentTrace {...props({ children })} />);

    expect(
      screen.getByRole("button", { name: /下级子任务/ }).getAttribute("aria-expanded"),
    ).toBe("false");
  });

  it("keeps a manual toggle even when more children arrive", () => {
    const two = [child("task-c"), child("task-d")];
    const { rerender } = render(<SubagentTrace {...props({ children: two })} />);
    const toggle = () => screen.getByRole("button", { name: /下级子任务/ });
    expect(toggle().getAttribute("aria-expanded")).toBe("true");

    // 用户主动收起：后续到达的子任务不该把它弹开。
    fireEvent.click(toggle());
    expect(toggle().getAttribute("aria-expanded")).toBe("false");

    rerender(
      <SubagentTrace {...props({ children: [...two, child("task-e"), child("task-f")] })} />,
    );
    expect(toggle().getAttribute("aria-expanded")).toBe("false");
  });

  it("drills into a child through the same open operation", () => {
    const onDrill = vi.fn();
    render(<SubagentTrace {...props({ children: [child("task-c")], onDrill })} />);

    fireEvent.click(screen.getByRole("button", { name: "进入子任务 子任务 task-c" }));
    expect(onDrill).toHaveBeenCalledWith("task-c");
  });

  it("never lists itself as its own child", () => {
    render(<SubagentTrace {...props({ children: [row()] })} />);
    expect(screen.queryByRole("button", { name: /下级子任务/ })).toBeNull();
  });

  it("resets the disclosure to the new task's own default", () => {
    const four = ["task-c", "task-d", "task-e", "task-f"].map((id) => child(id));
    const { rerender } = render(<SubagentTrace {...props({ children: four })} />);
    const toggle = () => screen.getByRole("button", { name: /下级子任务/ });
    expect(toggle().getAttribute("aria-expanded")).toBe("false");

    // 新任务只有一个下级：按它自己的数量重置为展开。
    rerender(
      <SubagentTrace
        {...props({
          identityKey: "b",
          taskId: "task-b",
          row: row({ taskId: "task-b" }),
          children: [row({ taskId: "task-g", objective: "另一子任务", parentTaskId: "task-b" })],
        })}
      />,
    );
    expect(toggle().getAttribute("aria-expanded")).toBe("true");
  });
});

describe("status", () => {
  it("says loading once, in the timeline", () => {
    render(
      <SubagentTrace {...props({ subscription: subscription({ phase: "loading", rows: [] }) })} />,
    );
    expect(screen.getAllByText(/正在加载轨迹/)).toHaveLength(1);
  });

  it("says empty once when a ready trace has no events", () => {
    render(<SubagentTrace {...props({ subscription: subscription({ rows: [] }) })} />);
    expect(screen.getByText("该任务暂无轨迹")).toBeTruthy();
  });

  it("keeps the history visible when the subscription fails", () => {
    render(
      <SubagentTrace
        {...props({ subscription: subscription({ phase: "error", error: "连接已断开" }) })}
      />,
    );

    expect(screen.getByText("first line")).toBeTruthy();
    expect(screen.getByText("连接已断开")).toBeTruthy();
    expect(screen.getByRole("button", { name: "重新订阅" })).toBeTruthy();
  });

  it("reports a disconnection without dropping what was read", () => {
    render(
      <SubagentTrace {...props({ subscription: subscription({ disconnected: true }) })} />,
    );
    expect(screen.getByText("first line")).toBeTruthy();
    expect(screen.getByText("连接已断开")).toBeTruthy();
  });

  it("says a paused task is paused instead of waiting forever", () => {
    render(
      <SubagentTrace
        {...props({ row: row({ state: "paused", finished: false, lastStep: null }) })}
      />,
    );
    expect(screen.getByText("已暂停")).toBeTruthy();
    expect(screen.queryByText(/等待新的执行进展/)).toBeNull();
  });

  it("waits only for a known active state", () => {
    render(<SubagentTrace {...props()} />);
    expect(screen.getByText("等待新的执行进展…")).toBeTruthy();
    // 尾部环与头部环同源：两个都在，说明状态图标是共享组件而不是各自画的。
    expect(document.querySelectorAll("[data-subagent-status-icon]").length).toBeGreaterThanOrEqual(2);
  });

  it("names the terminal state and stops waiting", () => {
    render(
      <SubagentTrace {...props({ row: row({ state: "failed", finished: true }) })} />,
    );
    expect(screen.getByText("失败")).toBeTruthy();
    expect(screen.queryByText("等待新的执行进展…")).toBeNull();
  });

  it("does not claim a task is running when the row is missing", () => {
    render(<SubagentTrace {...props({ row: null })} />);
    expect(screen.getByText("状态未知")).toBeTruthy();
    expect(screen.queryByText("等待新的执行进展…")).toBeNull();
    expect(screen.queryByText("运行中")).toBeNull();
  });

  it("keeps the status line on semantic tokens", () => {
    const { container } = render(
      <SubagentTrace {...props({ subscription: subscription({ phase: "error", error: "断了" }) })} />,
    );
    const line = container.querySelector(".text-trace-danger");
    expect(line).not.toBeNull();
    expect(container.innerHTML).not.toContain("text-danger");
  });
});

describe("task info", () => {
  it("opens the full information inside the timeline and focuses it", () => {
    render(<SubagentTrace {...props()} />);

    fireEvent.click(screen.getByRole("button", { name: "查看完整任务信息" }));
    const heading = screen.getByRole("heading", { name: "完整任务信息" });
    expect(document.activeElement).toBe(heading);
  });

  it("shows the whole task, its objective, its step and the three usage lines", () => {
    const long = "task-0123456789abcdef0123456789abcdef";
    render(
      <SubagentTrace
        {...props({
          taskId: long,
          row: row({
            taskId: long,
            usage: { inputTokens: 12345, outputTokens: 2345, cacheReadTokens: 987654 },
          }),
        })}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "查看完整任务信息" }));
    const region = screen.getByRole("heading", { name: "完整任务信息" }).parentElement!
      .parentElement!;
    expect(region.textContent).toContain(long);
    expect(region.textContent).toContain("整理子 agent 的轨迹");
    expect(region.textContent).toContain("写入 TraceTimeline");
    expect(region.textContent).toContain("12,345");
    expect(region.textContent).toContain("2,345");
    expect(region.textContent).toContain("987,654");
  });

  it("says so when the server sent no objective or step", () => {
    render(<SubagentTrace {...props({ row: row({ objective: null, lastStep: null }) })} />);

    fireEvent.click(screen.getByRole("button", { name: "查看完整任务信息" }));
    const region = screen.getByRole("heading", { name: "完整任务信息" }).parentElement!
      .parentElement!;
    expect(region.textContent).toContain("task-a");
    expect(region.textContent).toContain("服务端未提供");
  });
});

describe("role and model metadata", () => {
  it("shows the role and the resolved model in the full task information", () => {
    render(
      <SubagentTrace
        {...props({ row: row({ subagentRole: "coding", model: "claude-sonnet-4" }) })}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "查看完整任务信息" }));
    const region = screen.getByRole("heading", { name: "完整任务信息" }).parentElement!
      .parentElement!;
    expect(region.textContent).toContain("角色");
    expect(region.textContent).toContain("Coding");
    expect(region.textContent).toContain("模型");
    expect(region.textContent).toContain("claude-sonnet-4");
  });

  it("degrades to 服务端未提供 for a generic subagent with no resolved model", () => {
    // 老 daemon / 通用子任务：两行都在，但值是说「没有」而不是空白。
    render(<SubagentTrace {...props()} />);

    fireEvent.click(screen.getByRole("button", { name: "查看完整任务信息" }));
    const region = screen.getByRole("heading", { name: "完整任务信息" }).parentElement!
      .parentElement!;
    expect(region.querySelectorAll("dt").length).toBeGreaterThan(0);
    expect(region.textContent).toContain("角色");
    expect(region.textContent).toContain("模型");
    expect(region.textContent).toContain("服务端未提供");
  });

  it("does not show a role badge in the header when there is none", () => {
    render(<SubagentTrace {...props()} />);
    // 头部元信息只有 状态 · 短 ID · token；没有角色时不能冒出空角标。
    const header = screen.getByRole("heading", { name: "整理子 agent 的轨迹" }).closest("header")!;
    expect(header.textContent).not.toContain("Explore");
    expect(header.textContent).not.toContain("Coding");
  });

  it("shows a role badge in the header for a specialised child", () => {
    render(<SubagentTrace {...props({ row: row({ subagentRole: "review" }) })} />);
    const header = screen.getByRole("heading", { name: "整理子 agent 的轨迹" }).closest("header")!;
    expect(header.textContent).toContain("Review");
  });
});

describe("composition", () => {
  it("scopes the draft change to the current task", () => {
    const onDraftChange = vi.fn();
    render(<SubagentTrace {...props({ onDraftChange })} />);

    fireEvent.change(screen.getByLabelText("向这个 agent 发送消息"), {
      target: { value: "next" },
    });
    expect(onDraftChange).toHaveBeenCalledWith("next");
  });

  it("stops through the composer using the same task", () => {
    const onPreview = vi.fn().mockResolvedValue(undefined);
    render(<SubagentTrace {...props({ onPreview })} />);

    fireEvent.click(screen.getByRole("button", { name: "停止任务" }));
    expect(onPreview).toHaveBeenCalled();
  });

  it("keeps the actions visible under a long trace", () => {
    const rows = Array.from({ length: 400 }, (_, i) =>
      traceRow(i + 1, "assistant_text", { text: `line ${i + 1}` }),
    );
    render(<SubagentTrace {...props({ subscription: subscription({ rows }) })} />);

    expect(screen.getByLabelText("向这个 agent 发送消息")).toBeTruthy();
    expect(screen.getByRole("button", { name: "停止任务" })).toBeTruthy();
  });
});

describe("isolation", () => {
  it("renders a raw payload instead of dropping an unparsable row", () => {
    const raw = traceRow(7, "future_kind", { a: 1 });
    render(<SubagentTrace {...props({ subscription: subscription({ rows: [raw] }) })} />);

    expect(screen.getByText("无法解析的事件")).toBeTruthy();
  });
});
