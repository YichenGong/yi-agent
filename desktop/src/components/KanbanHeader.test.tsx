/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { KanbanHeader } from "./KanbanHeader";

afterEach(cleanup);

describe("KanbanHeader", () => {
  it("renders project name, card counts, filter controls, and callbacks when ready", () => {
    const onSearchQueryChange = vi.fn();
    const onToggleOnlyAttention = vi.fn();
    const onRefresh = vi.fn();
    const onOpenGuide = vi.fn();
    const onClose = vi.fn();

    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={8}
        filteredCount={3}
        attentionCount={2}
        isReadyBoard
        isMobile={false}
        syncNotice="busy"
        searchQuery="fix"
        onSearchQueryChange={onSearchQueryChange}
        onlyAttention={false}
        onToggleOnlyAttention={onToggleOnlyAttention}
        onRefresh={onRefresh}
        onOpenGuide={onOpenGuide}
        onClose={onClose}
      />,
    );

    expect(screen.getByText("my-project")).toBeTruthy();
    expect(screen.getByText("3 / 8 张卡")).toBeTruthy();
    expect(screen.getByText("正在同步…")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "清除筛选" }));
    expect(onSearchQueryChange).toHaveBeenCalledWith("");

    fireEvent.click(screen.getByRole("button", { name: /需关注/ }));
    expect(onToggleOnlyAttention).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "刷新看板" }));
    expect(onRefresh).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "使用说明" }));
    expect(onOpenGuide).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "关闭看板" }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("hides search and attention filter when board is not ready", () => {
    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={0}
        filteredCount={0}
        attentionCount={0}
        isReadyBoard={false}
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={vi.fn()}
        onlyAttention={false}
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );

    expect(screen.queryByRole("searchbox", { name: "筛选卡片" })).toBeNull();
    expect(screen.queryByRole("button", { name: /需关注/ })).toBeNull();
  });

  it("types into the search box and focuses it on the global / shortcut", () => {
    const onSearchQueryChange = vi.fn();
    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={8}
        filteredCount={8}
        attentionCount={0}
        isReadyBoard
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={onSearchQueryChange}
        onlyAttention={false}
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );

    const search = screen.getByRole("searchbox", { name: "筛选卡片" });
    fireEvent.change(search, { target: { value: "merge" } });
    expect(onSearchQueryChange).toHaveBeenCalledWith("merge");

    // `/` 在搜索框之外按下时把焦点挪进搜索框，而不是把斜杠打进去。
    (document.activeElement as HTMLElement | null)?.blur();
    fireEvent.keyDown(document, { key: "/" });
    expect(document.activeElement).toBe(search);
  });

  it("does not steal the / key while typing in an input", () => {
    render(
      <div>
        <input aria-label="other" />
        <KanbanHeader
          project="/Users/dev/my-project"
          totalCount={1}
          filteredCount={1}
          attentionCount={0}
          isReadyBoard
          isMobile={false}
          syncNotice={null}
          searchQuery=""
          onSearchQueryChange={vi.fn()}
          onlyAttention={false}
          onToggleOnlyAttention={vi.fn()}
          onRefresh={vi.fn()}
        />
      </div>,
    );

    const other = screen.getByRole("textbox", { name: "other" });
    other.focus();
    const event = new KeyboardEvent("keydown", {
      key: "/",
      bubbles: true,
      cancelable: true,
    });
    other.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(false);
    expect(document.activeElement).toBe(other);
  });

  it("shows the total count when no filter is active, and reflects onlyAttention", () => {
    const { rerender } = render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={5}
        filteredCount={5}
        attentionCount={2}
        isReadyBoard
        isMobile={false}
        syncNotice={null}
        searchQuery="   "
        onSearchQueryChange={vi.fn()}
        onlyAttention={false}
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );
    expect(screen.getByText("5 张卡")).toBeTruthy();

    rerender(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={5}
        filteredCount={2}
        attentionCount={2}
        isReadyBoard
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={vi.fn()}
        onlyAttention
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );
    expect(screen.getByText("2 / 5 张卡")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: /需关注/ }).getAttribute("aria-pressed"),
    ).toBe("true");
  });
});

describe("KanbanHeader concurrency settings shortcut", () => {
  it("renders a 并发设置 button that fires onOpenSettings before 使用说明", () => {
    const onOpenSettings = vi.fn();
    const onOpenGuide = vi.fn();
    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={1}
        filteredCount={1}
        attentionCount={0}
        isReadyBoard
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={vi.fn()}
        onlyAttention={false}
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
        onOpenSettings={onOpenSettings}
        onOpenGuide={onOpenGuide}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "并发设置" }));
    expect(onOpenSettings).toHaveBeenCalledTimes(1);

    // 顺序：并发设置在「使用说明」之前。
    const labels = screen
      .getAllByRole("button")
      .map((button) => button.textContent?.trim());
    expect(labels.indexOf("并发设置")).toBeLessThan(labels.indexOf("使用说明"));
  });

  it("renders the 并发设置 button even while the board is not ready", () => {
    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={0}
        filteredCount={0}
        attentionCount={0}
        isReadyBoard={false}
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={vi.fn()}
        onlyAttention={false}
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
        onOpenSettings={vi.fn()}
      />,
    );
    expect(screen.getByRole("button", { name: "并发设置" })).toBeTruthy();
  });

  it("does not render 并发设置 without onOpenSettings", () => {
    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={1}
        filteredCount={1}
        attentionCount={0}
        isReadyBoard
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={vi.fn()}
        onlyAttention={false}
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );
    expect(screen.queryByRole("button", { name: "并发设置" })).toBeNull();
  });
});

describe("KanbanHeader server badge", () => {
  it("renders a server badge when serverLabel is provided and hides it for local boards", () => {
    const { rerender } = render(
      <KanbanHeader
        project="/srv/app"
        totalCount={3}
        filteredCount={3}
        attentionCount={0}
        isReadyBoard={true}
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={() => {}}
        onlyAttention={false}
        onToggleOnlyAttention={() => {}}
        onRefresh={() => {}}
      />,
    );
    expect(document.querySelector("[data-kanban-server-badge]")).toBeNull();

    rerender(
      <KanbanHeader
        project="/srv/app"
        serverLabel="构建机"
        totalCount={3}
        filteredCount={3}
        attentionCount={0}
        isReadyBoard={true}
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={() => {}}
        onlyAttention={false}
        onToggleOnlyAttention={() => {}}
        onRefresh={() => {}}
      />,
    );
    const badge = document.querySelector("[data-kanban-server-badge]");
    expect(badge).not.toBeNull();
    expect(badge?.textContent).toBe("构建机");
  });
});

describe("KanbanHeader activity shortcut", () => {
  it("renders an 活跃度 button that fires onOpenActivity when the board is ready", () => {
    const onOpenActivity = vi.fn();
    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={1}
        filteredCount={1}
        attentionCount={0}
        isReadyBoard
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={vi.fn()}
        onlyAttention={false}
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
        onOpenActivity={onOpenActivity}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "活跃度" }));
    expect(onOpenActivity).toHaveBeenCalledTimes(1);
  });

  it("hides the 活跃度 button while the board is not ready", () => {
    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={0}
        filteredCount={0}
        attentionCount={0}
        isReadyBoard={false}
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={vi.fn()}
        onlyAttention={false}
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
        onOpenActivity={vi.fn()}
      />,
    );

    expect(screen.queryByRole("button", { name: "活跃度" })).toBeNull();
  });

  it("does not render the 活跃度 button without onOpenActivity", () => {
    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={1}
        filteredCount={1}
        attentionCount={0}
        isReadyBoard
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={vi.fn()}
        onlyAttention={false}
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );

    expect(screen.queryByRole("button", { name: "活跃度" })).toBeNull();
  });
});
