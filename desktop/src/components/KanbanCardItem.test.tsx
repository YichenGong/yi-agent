/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { KanbanCardItem } from "./KanbanCardItem";
import { toCards } from "../lib/kanbanColumns";

afterEach(cleanup);

describe("KanbanCardItem", () => {
  it("renders title, status badge, detail snippet, branch info, and non-nested buttons", () => {
    const onSelect = vi.fn();
    const onOpenThread = vi.fn();
    const onMergeRequest = vi.fn();

    const [card] = toCards({
      cards: [
        {
          id: "c1",
          title: "Improve kanban cards",
          state: "awaiting_merge",
          kind: "merge",
          source: "kanban/ui",
          base: "main",
          detail: "ready for review",
          thread_id: "t1",
          enqueued_at: "2026-12-04T11:00:00Z",
        },
      ],
    });

    const { container } = render(
      <ul>
        <KanbanCardItem
          card={card}
          selected={false}
          mergeBusy={false}
          onSelect={onSelect}
          onOpenThread={onOpenThread}
          onMergeRequest={onMergeRequest}
          onMergeCancel={vi.fn()}
        />
      </ul>,
    );

    // Ensure no nested buttons exist
    expect(container.querySelector("button button")).toBeNull();

    expect(screen.getByText("待合并")).toBeTruthy();
    expect(screen.getByText("ready for review")).toBeTruthy();
    expect(screen.getByText("kanban/ui → main")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /Improve kanban cards/ }));
    expect(onSelect).toHaveBeenCalledWith("c1");

    fireEvent.click(screen.getByRole("button", { name: "打开会话" }));
    expect(onOpenThread).toHaveBeenCalledWith("t1");

    fireEvent.click(screen.getByRole("button", { name: "合并" }));
    expect(onMergeRequest).toHaveBeenCalledWith("c1");
  });

  it("shows merge queue position and cancel button for merge_queued, and no cancel for merging", () => {
    const onMergeCancel = vi.fn();
    const [queued, merging] = toCards({
      cards: [
        { id: "q1", title: "Queued", state: "merge_queued", merge_queue_position: 2 },
        { id: "m1", title: "Merging", state: "running", merging: true },
      ],
    });

    const { rerender } = render(
      <ul>
        <KanbanCardItem
          card={queued}
          selected={false}
          mergeBusy
          onSelect={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={onMergeCancel}
        />
      </ul>,
    );
    expect(screen.getByText("合并队列 #2")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "取消排队" }));
    expect(onMergeCancel).toHaveBeenCalledWith("q1");

    rerender(
      <ul>
        <KanbanCardItem
          card={merging}
          selected={false}
          mergeBusy
          onSelect={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={onMergeCancel}
        />
      </ul>,
    );
    expect(screen.getByText("合并中")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /取消/ })).toBeNull();
  });

  it("uses the danger tone dot for failed cards and shows the failure reason", () => {
    const [card] = toCards({
      cards: [
        {
          id: "f1",
          title: "Broken task",
          state: "failed",
          detail: "cargo test exited 101",
        },
      ],
    });

    const { container } = render(
      <ul>
        <KanbanCardItem
          card={card}
          selected={false}
          mergeBusy={false}
          onSelect={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={vi.fn()}
        />
      </ul>,
    );

    expect(screen.getByText("失败")).toBeTruthy();
    expect(container.querySelector(".bg-trace-danger")).not.toBeNull();
    expect(screen.getByText("cargo test exited 101")).toBeTruthy();
    // 失败卡不是合并卡：没有合并动作按钮。
    expect(screen.queryByRole("button", { name: "合并" })).toBeNull();
  });

  it("switches merge action copy for busy board and pending requests", () => {
    const onMergeRequest = vi.fn();
    const [card] = toCards({
      cards: [{ id: "a1", title: "Needs merge", state: "awaiting_merge" }],
    });

    const { rerender } = render(
      <ul>
        <KanbanCardItem
          card={card}
          selected={false}
          mergeBusy
          onSelect={vi.fn()}
          onMergeRequest={onMergeRequest}
          onMergeCancel={vi.fn()}
        />
      </ul>,
    );
    expect(screen.getByRole("button", { name: "加入合并队列" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "合并" })).toBeNull();

    rerender(
      <ul>
        <KanbanCardItem
          card={card}
          selected={false}
          pendingAction="request"
          mergeBusy={false}
          onSelect={vi.fn()}
          onMergeRequest={onMergeRequest}
          onMergeCancel={vi.fn()}
        />
      </ul>,
    );
    const submitting = screen.getByRole("button", { name: "提交中…" });
    expect(submitting.hasAttribute("disabled")).toBe(true);
    fireEvent.click(submitting);
    expect(onMergeRequest).not.toHaveBeenCalled();
  });

  it("shows 取消中… and disables the cancel button while pending", () => {
    const onMergeCancel = vi.fn();
    const [card] = toCards({
      cards: [{ id: "q9", title: "Queued", state: "merge_queued" }],
    });

    render(
      <ul>
        <KanbanCardItem
          card={card}
          selected={false}
          pendingAction="cancel"
          mergeBusy
          onSelect={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={onMergeCancel}
        />
      </ul>,
    );

    const cancelling = screen.getByRole("button", { name: "取消中…" });
    expect(cancelling.hasAttribute("disabled")).toBe(true);
    fireEvent.click(cancelling);
    expect(onMergeCancel).not.toHaveBeenCalled();
  });

  it("marks the selected card visually and omits the quick-open button without a thread", () => {
    const [card] = toCards({
      cards: [{ id: "s1", title: "Selected card", state: "queued" }],
    });

    const { container } = render(
      <ul>
        <KanbanCardItem
          card={card}
          selected
          mergeBusy={false}
          onSelect={vi.fn()}
          onOpenThread={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={vi.fn()}
        />
      </ul>,
    );

    const item = container.querySelector("li")!;
    expect(item.className).toContain("border-line-strong");
    expect(item.className).toContain("ring-1");
    // 卡上没有 threadId：快捷进会话按钮不该出现。
    expect(screen.queryByRole("button", { name: "打开会话" })).toBeNull();
    expect(screen.getByText("排队中")).toBeTruthy();
  });
  it("shows 置顶 for merge_queued cards beyond #1 and calls onMergePrioritize", () => {
    const onMergePrioritize = vi.fn();
    const [card] = toCards({
      cards: [{ id: "q2", title: "Queued", state: "merge_queued", merge_queue_position: 2 }],
    });

    render(
      <ul>
        <KanbanCardItem
          card={card}
          selected={false}
          mergeBusy
          onSelect={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={vi.fn()}
          onMergePrioritize={onMergePrioritize}
        />
      </ul>,
    );

    expect(screen.getByRole("button", { name: "取消排队" })).toBeTruthy();
    const pin = screen.getByRole("button", { name: "置顶" });
    expect(pin.hasAttribute("disabled")).toBe(false);
    fireEvent.click(pin);
    expect(onMergePrioritize).toHaveBeenCalledWith("q2");
  });

  it("hides 置顶 for the merge queue head (#1)", () => {
    const [card] = toCards({
      cards: [{ id: "q1", title: "Head", state: "merge_queued", merge_queue_position: 1 }],
    });

    render(
      <ul>
        <KanbanCardItem
          card={card}
          selected={false}
          mergeBusy
          onSelect={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={vi.fn()}
          onMergePrioritize={vi.fn()}
        />
      </ul>,
    );

    expect(screen.queryByRole("button", { name: "置顶" })).toBeNull();
    expect(screen.getByRole("button", { name: "取消排队" })).toBeTruthy();
  });

  it("shows 置顶中… and disables both merge queue buttons while prioritizing", () => {
    const onMergeCancel = vi.fn();
    const onMergePrioritize = vi.fn();
    const [card] = toCards({
      cards: [{ id: "q2", title: "Queued", state: "merge_queued", merge_queue_position: 2 }],
    });

    render(
      <ul>
        <KanbanCardItem
          card={card}
          selected={false}
          pendingAction="prioritize"
          mergeBusy
          onSelect={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={onMergeCancel}
          onMergePrioritize={onMergePrioritize}
        />
      </ul>,
    );

    const prioritizing = screen.getByRole("button", { name: "置顶中…" });
    const cancel = screen.getByRole("button", { name: "取消排队" });
    expect(prioritizing.hasAttribute("disabled")).toBe(true);
    expect(cancel.hasAttribute("disabled")).toBe(true);
    fireEvent.click(prioritizing);
    fireEvent.click(cancel);
    expect(onMergePrioritize).not.toHaveBeenCalled();
    expect(onMergeCancel).not.toHaveBeenCalled();
  });
});

describe("KanbanCardItem dependency visuals", () => {
  const renderCard = (
    rawCards: Array<Record<string, unknown>>,
    index = 0,
    props: Partial<Parameters<typeof KanbanCardItem>[0]> = {},
  ) => {
    const cards = toCards({ cards: rawCards });
    return render(
      <ul>
        <KanbanCardItem
          card={cards[index]}
          selected={false}
          mergeBusy={false}
          onSelect={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={vi.fn()}
          {...props}
        />
      </ul>,
    );
  };

  it("renders no dependency chrome at all for a plain card", () => {
    const { container } = renderCard([{ id: "plain", title: "Plain card", state: "queued" }]);
    expect(container.querySelector("[data-dependency-summary]")).toBeNull();
    expect(container.querySelector("[data-blocking-count]")).toBeNull();
    expect(container.querySelector("[data-related]")).toBeNull();
  });

  it("shows the waiting status label and summary line for a card waiting on a dependency", () => {
    const { container } = renderCard([
      {
        id: "b",
        title: "Card B",
        state: "queued",
        depends_on: ["a"],
        blocked_by: [
          { id: "a", title: "Card A", state: "running", reason: "waiting" },
        ],
      },
    ]);

    expect(screen.getByText("等待前置")).toBeTruthy();
    const summary = container.querySelector("[data-dependency-summary]");
    expect(summary).not.toBeNull();
    expect(summary!.textContent).toBe("等「Card A」合并");
    expect(summary!.getAttribute("data-abnormal")).toBeNull();
    // 正常等待不进「需关注」，色点仍是中性灰。
    expect(container.querySelector(".bg-trace-danger")).toBeNull();
    expect(container.querySelector(".bg-fg-faint")).not.toBeNull();
    // 规格 §4.1.1：等待前置要带链条小图标，让「卡住了」不只靠文字表达。
    expect(container.querySelector("[data-waiting-deps]")).not.toBeNull();
  });

  it("shows the chain icon only for waiting, not for ready or abnormal cards", () => {
    const ready = renderCard([{ id: "ready", title: "Ready", state: "queued" }]);
    expect(ready.container.querySelector("[data-waiting-deps]")).toBeNull();
    ready.unmount();

    const abnormal = renderCard([
      {
        id: "bad",
        title: "Bad",
        state: "queued",
        blocked_by: [{ id: "a", title: "Card A", state: "failed", reason: "failed" }],
      },
    ]);
    expect(abnormal.container.querySelector("[data-waiting-deps]")).toBeNull();
  });

  it("marks an abnormal dependency with a danger tone and danger summary", () => {
    const { container } = renderCard([
      {
        id: "b",
        title: "Card B",
        state: "queued",
        depends_on: ["a"],
        blocked_by: [
          { id: "a", title: "Card A", state: "failed", reason: "failed" },
        ],
      },
    ]);

    expect(screen.getByText("前置已失败")).toBeTruthy();
    expect(container.querySelector(".bg-trace-danger")).not.toBeNull();
    const summary = container.querySelector("[data-dependency-summary]");
    expect(summary!.textContent).toBe("前置「Card A」已失败");
    expect(summary!.getAttribute("data-abnormal")).toBe("true");
    expect(summary!.className).toContain("text-trace-danger");
  });

  it("shows a downstream blocking badge for an unfinished card with dependents", () => {
    const { container } = renderCard([
      {
        id: "a",
        title: "Card A",
        state: "running",
        dependents: [
          { id: "b", title: "Card B", state: "queued" },
          { id: "c", title: "Card C", state: "queued" },
        ],
      },
    ]);

    const badge = container.querySelector("[data-blocking-count]");
    expect(badge).not.toBeNull();
    expect(badge!.textContent).toBe("阻塞 2 项");
    expect(badge!.getAttribute("title")).toContain("Card B");
    expect(badge!.getAttribute("title")).toContain("Card C");
  });

  it("hides the blocking badge once the card is done", () => {
    const { container } = renderCard([
      {
        id: "a",
        title: "Card A",
        state: "done",
        dependents: [{ id: "b", title: "Card B", state: "queued" }],
      },
    ]);
    expect(container.querySelector("[data-blocking-count]")).toBeNull();
  });

  it.each([
    ["upstream", "border-trace-info/60"],
    ["downstream", "border-trace-success/60"],
  ] as const)("soft-highlights a %s neighbour card", (related, expectedClass) => {
    const { container } = renderCard(
      [{ id: "a", title: "Card A", state: "queued" }],
      0,
      { related },
    );
    const item = container.querySelector("[data-related]")!;
    expect(item.getAttribute("data-related")).toBe(related);
    expect(item.className).toContain(expectedClass);
  });
});
