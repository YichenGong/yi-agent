/** @vitest-environment jsdom */
import { describe, it, expect, afterEach, vi } from "vitest";
import { render, screen, fireEvent, cleanup, waitFor } from "@testing-library/react";
import { ToolCallCard } from "./ToolCallCard";
import type { Item } from "../lib/protocol";

type ToolCallItem = Extract<Item, { type: "toolCall" }>;

// 图片字节由 `image/read` 另取；这里只验证卡片把 hook 给出的 URL 画成 <img>。
vi.mock("../lib/useImageData", () => ({
  useImageData: () => ({ url: "blob:tool-image", error: null }),
}));

// 稳定的读取接缝（组件只在有 `call` 时才画图片）。
const call = async () => ({ data: "", nextOffset: null, mediaType: "image/png", size: 0 });

afterEach(cleanup);

const bash = (input: unknown, over: Partial<ToolCallItem> = {}): ToolCallItem => ({
  type: "toolCall",
  id: "i1",
  call_id: "c1",
  name: "bash",
  input,
  status: "completed",
  ...over,
});

describe("ToolCallCard", () => {
  it("shows the command in the collapsed header", () => {
    render(<ToolCallCard item={bash({ command: "git status --short" })} />);
    expect(screen.getByText("git status --short")).toBeTruthy();
  });

  it("shows the path for a read", () => {
    render(<ToolCallCard item={bash({ path: "src/App.tsx" }, { name: "read" })} />);
    expect(screen.getByText("src/App.tsx")).toBeTruthy();
  });

  it("falls back to the bare tool name for an unknown tool", () => {
    render(<ToolCallCard item={bash(42, { name: "mystery" })} />);
    expect(screen.getByText("mystery")).toBeTruthy();
  });

  it("still renders the full input JSON when expanded", () => {
    const { container } = render(<ToolCallCard item={bash({ command: "ls -la" })} />);
    fireEvent.click(screen.getByRole("button"));
    expect(container.textContent).toContain('"command": "ls -la"');
  });

  it("labels the summary for hover and screen readers", () => {
    render(<ToolCallCard item={bash({ command: "ls -la" })} />);
    expect(screen.getByTitle("ls -la")).toBeTruthy();
  });

  it("shows a placeholder when the tool name is empty", () => {
    render(<ToolCallCard item={bash({ command: "ls -la" }, { name: "" })} />);
    expect(screen.getByText("(unknown tool)")).toBeTruthy();
  });

  it("renders image refs from the tool result", () => {
    const { getAllByTestId } = render(
      <ToolCallCard
        item={bash(
          { path: "shot.png" },
          {
            name: "screenshot",
            // 工具结果里的 size 恒为 0（未知），不得据此跳过渲染。
            images: [
              { path: ".yi-agent/attachments/t1/ab-shot.png", media_type: "image/png", size: 0 },
            ],
          },
        )}
        threadId="t1"
        call={call}
      />,
    );
    // 图片与结果同属展开区（在 Result 之前），展开后可见。
    fireEvent.click(screen.getByRole("button"));
    const imgs = getAllByTestId("tool-image");
    expect(imgs).toHaveLength(1);
    expect(imgs[0].getAttribute("src")).toBe("blob:tool-image");
  });

  it("renders no image when the tool result has no refs", () => {
    const { queryAllByTestId } = render(<ToolCallCard item={bash({ command: "ls" })} />);
    expect(queryAllByTestId("tool-image")).toHaveLength(0);
  });
});

/**
 * 手机端首屏只回摘要（`compactToolCalls`），大 toolCall 带 `truncated: true`。
 * 展开时才去 `thread/readItem` 取全文。下面这组用例钉住「不展开不花钱」、
 * 「展开取一次」、「失败可重试」、「换回全文后不再显示截断 UI」四件事。
 */
describe("ToolCallCard truncated payload", () => {
  const truncatedItem = (over: Partial<ToolCallItem> = {}): ToolCallItem =>
    bash({ path: "notes/a.md" }, { truncated: true, ...over });

  it("does not load anything while collapsed", () => {
    const load = vi.fn(async () => {});
    render(<ToolCallCard item={truncatedItem()} onLoadFullItem={load} />);
    expect(load).not.toHaveBeenCalled();
    // 折叠态也不该出现截断提示：它属于展开区。
    expect(screen.queryByText("正在加载完整内容…")).toBeNull();
  });

  it("loads the full item once on expand and shows a loading hint", async () => {
    let release: () => void = () => {};
    const load = vi.fn(
      () => new Promise<void>((resolve) => { release = resolve; }),
    );
    render(<ToolCallCard item={truncatedItem()} onLoadFullItem={load} />);
    fireEvent.click(screen.getByRole("button"));

    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith("i1");
    expect(screen.getByText("正在加载完整内容…")).toBeTruthy();

    release();
    await waitFor(() =>
      expect(screen.queryByText("正在加载完整内容…")).toBeNull(),
    );
  });

  it("surfaces a failure and retries on demand", async () => {
    const load = vi
      .fn<() => Promise<void>>()
      .mockRejectedValueOnce(new Error("relay dropped"))
      .mockResolvedValueOnce(undefined);
    render(<ToolCallCard item={truncatedItem()} onLoadFullItem={load} />);
    fireEvent.click(screen.getByRole("button"));

    await waitFor(() => expect(screen.getByText(/relay dropped/)).toBeTruthy());
    expect(load).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByText("重试"));
    await waitFor(() => expect(load).toHaveBeenCalledTimes(2));
    // 成功后错误提示必须消失，否则用户会以为还在失败。
    await waitFor(() => expect(screen.queryByText(/relay dropped/)).toBeNull());
  });

  it("renders the full payload once the parent swaps in the untruncated item", async () => {
    const load = vi.fn(async () => {});
    const { container, rerender } = render(
      <ToolCallCard item={truncatedItem()} onLoadFullItem={load} />,
    );
    fireEvent.click(screen.getByRole("button"));
    // 加载结束后条目仍是截断态（父组件还没换），退回到「可以再取一次」的提示。
    await waitFor(() => expect(container.textContent).toContain("内容已截断"));

    rerender(
      <ToolCallCard
        item={bash({ path: "notes/a.md", content: "full body" })}
        onLoadFullItem={load}
      />,
    );
    expect(container.textContent).not.toContain("内容已截断");
    expect(screen.queryByText("正在加载完整内容…")).toBeNull();
    expect(container.textContent).toContain("full body");
  });

  it("never calls the loader for an untruncated card", () => {
    const load = vi.fn(async () => {});
    render(<ToolCallCard item={bash({ command: "ls" })} onLoadFullItem={load} />);
    fireEvent.click(screen.getByRole("button"));
    expect(load).not.toHaveBeenCalled();
  });
});
