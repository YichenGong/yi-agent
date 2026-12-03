/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, fireEvent, cleanup, screen, within } from "@testing-library/react";
import { SubagentRail } from "./SubagentRail";
import { SubagentStatusIcon } from "./SubagentStatusIcon";
import { applyChildrenUpdated } from "../lib/subagents";

afterEach(cleanup);

const ZERO = { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 };

const child = (
  taskId: string,
  state: string,
  lastStep?: string,
  opts: {
    parentTaskId?: string | null;
    usage?: typeof ZERO;
    objective?: string | null;
    subagentRole?: string | null;
    model?: string | null;
  } = {},
) => ({
  taskId,
  state,
  objective: opts.objective === undefined ? `objective of ${taskId}` : opts.objective,
  lastStep,
  parentTaskId: opts.parentTaskId ?? null,
  usage: opts.usage ?? ZERO,
  subagentRole: opts.subagentRole ?? null,
  model: opts.model ?? null,
});

/**
 * The row button for a task, found by the contract `aria-label`.
 *
 * The trailing `（` anchors the id: task ids nest (`a-1` is a prefix of `a-1-1`),
 * so an unanchored match would resolve two buttons as soon as the tree is deeper
 * than one level.
 */
function row(taskId: string): HTMLElement {
  return screen.getByRole("button", { name: new RegExp(`查看子 agent ${taskId}（`) });
}

describe("SubagentRail", () => {
  it("renders one row per child with its objective and status", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("a", "running", "running tests"), child("b", "completed")])}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.getByText("objective of a")).toBeTruthy();
    expect(screen.getByText("objective of b")).toBeTruthy();
    // 中文状态，而不是内核的英文枚举：侧栏是给人看的。有步骤的活跃行副行让给
    // 步骤（spec §4.2 的草图就是「正在调用 read …」），状态词进无障碍名。
    expect(row("a").getAttribute("aria-label")).toContain("运行中");
    // 正常完成行保持清爽，但状态仍可由无障碍名读到。
    expect(row("b").getAttribute("aria-label")).toContain("已完成");
    // 活跃行保留最新步骤。
    expect(screen.getByText("running tests")).toBeTruthy();
    // 终态不再展示旧步骤，也不编一个「已结束」：状态本身就是终点。
    expect(screen.queryByText("已结束")).toBeNull();
  });

  it("shows an empty state when the thread has no children", () => {
    render(<SubagentRail rows={[]} onOpen={vi.fn()} />);
    expect(screen.getByText("暂无子 agent")).toBeTruthy();
    expect(screen.getByText("委派子任务后，执行树与实时进展会显示在这里")).toBeTruthy();
    // 没有行就没有汇总条：0 / 0 的读数只是噪音。
    expect(screen.queryByText(/^全部 /)).toBeNull();
  });

  it("invokes onOpen with the task id when a row is clicked", () => {
    const onOpen = vi.fn();
    render(<SubagentRail rows={applyChildrenUpdated([child("task-7", "running")])} onOpen={onOpen} />);
    fireEvent.click(screen.getByRole("button", { name: /查看子 agent task-7/ }));
    expect(onOpen).toHaveBeenCalledWith("task-7");
  });

  it("offers a collapse control when the caller wants one", () => {
    const onCollapse = vi.fn();
    render(<SubagentRail rows={[]} onOpen={vi.fn()} onCollapse={onCollapse} />);
    fireEvent.click(screen.getByRole("button", { name: /收起子 agent/ }));
    expect(onCollapse).toHaveBeenCalled();
  });

  it("marks the row the user has opened", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("task-1", "running"), child("task-2", "running")])}
        onOpen={vi.fn()}
        selectedTaskId="task-2"
      />,
    );
    expect(row("task-2").getAttribute("aria-current")).toBe("true");
    expect(row("task-1").getAttribute("aria-current")).toBeNull();
  });

  it("falls back to the short task id when a child has no objective", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("9f3a1c2b-0000-4000-8000-000000000000", "running", undefined, { objective: null })])}
        onOpen={vi.fn()}
      />,
    );
    // 完整 id 进无障碍名，短 id 进标题：uuid 在标题里没人读得动。
    expect(screen.getByText("9f3a1c2b")).toBeTruthy();
    expect(row("9f3a1c2b-0000-4000-8000-000000000000").getAttribute("aria-label")).toContain(
      "9f3a1c2b-0000-4000-8000-000000000000",
    );
  });

  it("labels every state through the shared table, not a local switch", () => {
    const states: Array<[string, string]> = [
      ["queued", "排队中"],
      ["running", "运行中"],
      ["waiting_for_permission", "等待授权"],
      ["waiting_for_children", "等待子任务"],
      ["paused", "已暂停"],
      ["completed", "已完成"],
      ["cancelled", "已取消"],
      ["blocked", "已阻塞"],
      ["budget_exhausted", "预算耗尽"],
      ["recovery_required", "需要恢复"],
    ];
    render(
      <SubagentRail
        rows={applyChildrenUpdated(states.map(([state], i) => child(`t${i}`, state)))}
        onOpen={vi.fn()}
      />,
    );
    // 颜色不是唯一信号：每一行的无障碍名都带着共享表给的那句中文。
    for (const [index, [, label]] of states.entries()) {
      expect(row(`t${index}`).getAttribute("aria-label")).toContain(label);
    }
    // 原始英文枚举不该出现在界面上。
    for (const [state] of states) {
      expect(screen.queryByText(`[${state}]`)).toBeNull();
    }
  });

  it("prints the waiting label in the sub-line so the state is visible, not just coloured", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("w", "waiting_for_permission"), child("q", "queued")])}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.getByText("等待授权")).toBeTruthy();
    expect(screen.getByText("排队中")).toBeTruthy();
  });

  it("keeps a finished-successful row to a single line", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("ok", "completed", "ran tests")])}
        onOpen={vi.fn()}
      />,
    );
    // 正常完成不需要副行解释；旧步骤更不能出现（那会让它看起来还在动）。
    expect(screen.queryByText("ran tests")).toBeNull();
    expect(screen.queryByText("已完成")).toBeNull();
    expect(row("ok").getAttribute("aria-label")).toContain("已完成");
  });

  it("shows a paused task as paused rather than working", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("p", "paused", "running tests")])}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.getByText("已暂停")).toBeTruthy();
    // 暂停时旧步骤会让人以为还在跑；状态已经说明一切。
    expect(screen.queryByText("running tests")).toBeNull();
  });

  it("falls back to the state word when a running task has no step yet", () => {
    render(<SubagentRail rows={applyChildrenUpdated([child("fresh", "running")])} onOpen={vi.fn()} />);
    // 没有步骤可讲时才印状态词：否则一行只剩标题，读者不知道它到底在不在动。
    expect(screen.getByText("运行中")).toBeTruthy();
  });

  it("keeps the last step for a live task", () => {
    render(
      <SubagentRail rows={applyChildrenUpdated([child("a", "running", "editing src/app.ts")])} onOpen={vi.fn()} />,
    );
    expect(screen.getByText("editing src/app.ts")).toBeTruthy();
  });

  it("falls back to the task id for an unknown state without inventing a label", () => {
    render(<SubagentRail rows={applyChildrenUpdated([child("weird", "brand_new_state")])} onOpen={vi.fn()} />);
    expect(screen.getByText("brand_new_state")).toBeTruthy();
  });

  it("always names the state in the aria-label so colour is never the only signal", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("blocked-1", "blocked"), child("run-1", "running")])}
        onOpen={vi.fn()}
      />,
    );
    expect(row("blocked-1").getAttribute("aria-label")).toContain("查看子 agent blocked-1");
    expect(row("blocked-1").getAttribute("aria-label")).toContain("已阻塞");
    expect(row("run-1").getAttribute("aria-label")).toContain("运行中");
  });

  it("summarises totals and counts, and filters to in-progress rows", () => {
    const rows = applyChildrenUpdated([
      child("a", "running", undefined, { usage: { inputTokens: 12000, outputTokens: 400, cacheReadTokens: 999 } }),
      child("b", "waiting_for_permission"),
      child("c", "paused"),
      child("d", "completed"),
      child("e", "cancelled"),
    ]);
    render(<SubagentRail rows={rows} onOpen={vi.fn()} />);

    expect(screen.getByText("全部 5")).toBeTruthy();
    expect(screen.getByText("进行中 2")).toBeTruthy();
    // 总量口径是 input + output（与 UsageCard 一致），cache read 不进这个数。
    expect(screen.getByText("总计 12.4k")).toBeTruthy();

    const all = screen.getByRole("button", { name: "全部 5" });
    const active = screen.getByRole("button", { name: "进行中 2" });
    expect(all.getAttribute("aria-pressed")).toBe("true");
    expect(active.getAttribute("aria-pressed")).toBe("false");

    fireEvent.click(active);
    expect(active.getAttribute("aria-pressed")).toBe("true");
    expect(row("a")).toBeTruthy();
    expect(row("b")).toBeTruthy();
    // 暂停、完成、取消都不算「进行中」。
    for (const hidden of ["c", "d", "e"]) {
      expect(screen.queryByRole("button", { name: new RegExp(`查看子 agent ${hidden}`) })).toBeNull();
    }

    fireEvent.click(screen.getByRole("button", { name: "全部 5" }));
    expect(row("c")).toBeTruthy();
    expect(row("d")).toBeTruthy();
  });

  it("hides the in-progress filter when nothing is active", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("a", "completed"), child("b", "failed")])}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.getByText("全部 2")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /进行中/ })).toBeNull();
  });

  it("falls back to all rows when the filtered view becomes empty", () => {
    const { rerender } = render(
      <SubagentRail
        rows={applyChildrenUpdated([child("a", "running"), child("b", "completed")])}
        onOpen={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "进行中 1" }));
    expect(screen.queryByRole("button", { name: /查看子 agent b/ })).toBeNull();

    // 最后一个活跃任务结束：筛选条已无数可筛，界面必须自己退回全部，
    // 否则用户面对一个永远空着的列表。
    rerender(
      <SubagentRail
        rows={applyChildrenUpdated([child("a", "completed"), child("b", "completed")])}
        onOpen={vi.fn()}
      />,
    );
    expect(row("a")).toBeTruthy();
    expect(row("b")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /进行中/ })).toBeNull();
  });

  it("shows a compact token figure per row only when the row has usage", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([
          child("spent", "running", undefined, {
            usage: { inputTokens: 12000, outputTokens: 400, cacheReadTokens: 500 },
          }),
          child("blank", "running"),
        ])}
        onOpen={vi.fn()}
      />,
    );
    expect(within(row("spent")).getByText("12.4k")).toBeTruthy();
    // 0 token 不是「0」而是「不值得一提」：每行都挂个 0 只会成为噪音。
    expect(within(row("blank")).queryByText(/^0/)).toBeNull();
  });

  it("indents children under their parent with a depth of one", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([
          child("parent", "running"),
          child("kid", "running", undefined, { parentTaskId: "parent" }),
        ])}
        onOpen={vi.fn()}
      />,
    );
    expect(row("parent").getAttribute("data-depth")).toBe("0");
    expect(row("kid").getAttribute("data-depth")).toBe("1");
  });

  it("badges the logical level once the indent stops growing", () => {
    const chain = ["a", "b", "c", "d", "e", "f"];
    render(
      <SubagentRail
        rows={applyChildrenUpdated(
          chain.map((taskId, index) =>
            child(taskId, "running", undefined, { parentTaskId: index === 0 ? null : chain[index - 1] }),
          ),
        )}
        onOpen={vi.fn()}
      />,
    );
    expect(row("d").getAttribute("data-depth")).toBe("3");
    expect(row("f").getAttribute("data-depth")).toBe("5");
    // 缩进最多三层；深度到 4 起（L4 是 depth 3）才靠角标说清自己在第几层。
    expect(screen.queryByText("L4")).toBeNull();
    expect(screen.getByText("L5")).toBeTruthy();
    expect(screen.getByText("L6")).toBeTruthy();
    expect(screen.queryByText("L1")).toBeNull();
    expect(screen.queryByText("L2")).toBeNull();
  });

  it("draws a continuation line only in ancestor columns, never on the row's own elbow", () => {
    // 根 a 有后一个兄弟 b，于是 a 的子节点会拿到 guides[0] = true。但那一列正是
    // 子节点自己的拐角列：照下标直读会在 └ 上再压一条通高竖线，让它看起来像 ├。
    render(
      <SubagentRail
        rows={applyChildrenUpdated([
          child("a", "running"),
          child("a-only", "running", undefined, { parentTaskId: "a" }),
          child("b", "running"),
        ])}
        onOpen={vi.fn()}
      />,
    );
    const guides = row("a-only").querySelectorAll("[data-guide]");
    const ancestors = row("a-only").querySelectorAll('[data-guide="ancestor"]');
    const elbows = row("a-only").querySelectorAll('[data-guide="elbow"]');
    expect(ancestors.length).toBe(0);
    // 一个拐角：竖线只到中线（末位），另加一根横线——三笔里没有一笔是自己的通高线。
    expect(elbows.length).toBe(1);
    expect(guides.length).toBe(2);
    // 末位兄弟的竖线有明确高度，不是 top-0 到 bottom-0 的通高线。
    expect((elbows[0] as HTMLElement).style.height).toBe("8px");
    expect((elbows[0] as HTMLElement).style.bottom).toBe("");
  });

  it("keeps an ancestor column's line when a later sibling follows at that level", () => {
    // a 非末位 → 它的子节点列要有延续线；a-1 非末位 → 它的子节点列同理。
    render(
      <SubagentRail
        rows={applyChildrenUpdated([
          child("a", "running"),
          child("a-1", "running", undefined, { parentTaskId: "a" }),
          child("a-1-1", "running", undefined, { parentTaskId: "a-1" }),
          child("a-1-2", "running", undefined, { parentTaskId: "a-1" }),
          child("a-2", "running", undefined, { parentTaskId: "a" }),
        ])}
        onOpen={vi.fn()}
      />,
    );
    // a-1-2 在第二层：a-1 之后还有 a-2，所以列 0 必须继续画下来，a-2 才接得上。
    expect(row("a-1-2").querySelectorAll('[data-guide="ancestor"]').length).toBe(1);
    expect(row("a-1-2").querySelectorAll('[data-guide="elbow"]').length).toBe(1);
    // a-2 在第一层且是末位：没有祖先列，只留一个半高拐角。
    expect(row("a-2").querySelectorAll("[data-guide]").length).toBe(2);
    // a-2 之前的 a-1 不是末位，竖线贯通（没有 height, 用 bottom: 0 拉到行底）。
    const a1Elbow = row("a-1").querySelector('[data-guide="elbow"]') as HTMLElement;
    expect(a1Elbow.style.bottom).toBe("0px");
    expect(a1Elbow.style.height).toBe("");
  });

  it("exposes a heading and per-row refs so focus can come back", () => {
    const heading = { current: null as HTMLHeadingElement | null };
    const nodes = new Map<string, HTMLButtonElement | null>();
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("task-3", "running")])}
        onOpen={vi.fn()}
        headingRef={heading}
        rowRef={(taskId, node) => {
          nodes.set(taskId, node);
        }}
      />,
    );

    expect(heading.current?.textContent).toContain("子 agent");
    expect(nodes.get("task-3")?.getAttribute("aria-label")).toContain("task-3");
    expect(nodes.get("task-3")?.tabIndex).toBe(0);
  });

  it("truncates a long objective to two lines instead of pushing the row apart", () => {
    const long = "x".repeat(400);
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("long", "running", undefined, { objective: long })])}
        onOpen={vi.fn()}
      />,
    );
    const text = screen.getByText(long);
    expect(text.className).toContain("line-clamp-2");
  });

  it("keeps the per-row ref pointing at the row's button in tree order", () => {
    const seen: string[] = [];
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("p", "running"), child("c", "running", undefined, { parentTaskId: "p" })])}
        onOpen={vi.fn()}
        rowRef={(taskId) => {
          seen.push(taskId);
        }}
      />,
    );
    expect(seen).toEqual(["p", "c"]);
  });
});

describe("SubagentStatusIcon", () => {
  const icon = (container: HTMLElement) => container.querySelector("[data-subagent-status-icon]");

  it("uses a spinning ring for a running task", () => {
    const { container } = render(<SubagentStatusIcon state="running" />);
    const el = icon(container)!;
    expect(el.getAttribute("data-variant")).toBe("ring");
    expect(el.className).toContain("border-t-fg");
    expect(el.className).toContain("rounded-full");
    expect(el.getAttribute("aria-hidden")).toBe("true");
    // jsdom 没有 WAAPI，退化成 CSS；兜底必须带 motion-safe: 前缀。
    expect(el.className).toContain("motion-safe:animate-spin");
    expect(el.className).not.toMatch(/(^|\s)animate-spin(\s|$)/);
  });

  it("colours the ring by wait kind instead of the generic accent", () => {
    const { container } = render(<SubagentStatusIcon state="waiting_for_permission" />);
    expect(icon(container)!.className).toContain("border-t-trace-warning");
  });

  it("dims the ring for a queued task", () => {
    const { container } = render(<SubagentStatusIcon state="queued" />);
    expect(icon(container)!.className).toContain("border-t-fg-muted");
  });

  it("draws a check for success and a cross for failure", () => {
    const done = render(<SubagentStatusIcon state="completed" />);
    expect(icon(done.container)!.getAttribute("data-variant")).toBe("check");
    // jsdom 的 SVGElement.className 是 SVGAnimatedString，读 class 属性才是字符串。
    expect(icon(done.container)!.getAttribute("class")).toContain("text-trace-success");
    done.unmount();

    const failed = render(<SubagentStatusIcon state="blocked" />);
    expect(icon(failed.container)!.getAttribute("data-variant")).toBe("cross");
    expect(icon(failed.container)!.getAttribute("class")).toContain("text-trace-danger");
  });

  it("draws a neutral mark for paused and cancelled", () => {
    const paused = render(<SubagentStatusIcon state="paused" />);
    expect(icon(paused.container)!.getAttribute("data-variant")).toBe("pause");
    expect(icon(paused.container)!.getAttribute("class")).toContain("text-fg-faint");
    paused.unmount();

    const cancelled = render(<SubagentStatusIcon state="cancelled" />);
    expect(icon(cancelled.container)!.getAttribute("data-variant")).toBe("dash");
  });

  it("honours the size prop", () => {
    const { container } = render(<SubagentStatusIcon state="completed" size="md" />);
    const svg = icon(container)!;
    expect(svg.getAttribute("width")).toBe("14");
  });

  it("falls back to a neutral mark for an unknown state", () => {
    const { container } = render(<SubagentStatusIcon state="brand_new_state" />);
    expect(icon(container)!.getAttribute("data-variant")).toBe("dash");
    expect(icon(container)!.getAttribute("data-state")).toBe("brand_new_state");
  });
});

describe("role badge and resolved model", () => {
  it("shows a role badge and the model the worker actually resolved", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([
          child("a", "running", "reading files", { subagentRole: "explore", model: "gpt-4o-mini" }),
        ])}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.getByText("Explore")).toBeTruthy();
    // 副行里带上实际解析出的模型名：用户要能看出来「这一路真的跑在哪」。
    expect(row("a").textContent).toContain("gpt-4o-mini");
  });

  it("renders no role badge for a generic subagent", () => {
    render(<SubagentRail rows={applyChildrenUpdated([child("a", "running")])} onOpen={vi.fn()} />);
    expect(screen.queryByText("Explore")).toBeNull();
    expect(screen.queryByText("Plan")).toBeNull();
    expect(screen.queryByText("Coding")).toBeNull();
    expect(screen.queryByText("Review")).toBeNull();
    // 没有角色时不能留下空的角标容器或孤零零的分隔符。
    expect(row("a").textContent).not.toContain("·  ");
  });

  it("does not leave a dangling separator when only the model is known", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("a", "running", undefined, { model: "gpt-4o-mini" })])}
        onOpen={vi.fn()}
      />,
    );
    expect(row("a").textContent).toContain("gpt-4o-mini");
    expect(row("a").textContent).not.toContain("·  ·");
  });

  it("treats a blank role or model as absent", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("a", "running", undefined, { subagentRole: "   ", model: "  " })])}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.queryByText("Explore")).toBeNull();
    expect(row("a").textContent).not.toContain("·");
  });

  it("labels an unknown future role instead of dropping it", () => {
    render(
      <SubagentRail
        rows={applyChildrenUpdated([child("a", "running", undefined, { subagentRole: "orchestrator" })])}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.getByText("Orchestrator")).toBeTruthy();
  });
});
