/** @vitest-environment jsdom */
import { fireEvent, render, screen, cleanup } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { parseIncomingSessionMessage } from "../lib/incomingSessionMessage";
import { IncomingSessionBubble } from "./IncomingSessionBubble";

afterEach(() => cleanup());

const noopCall = vi.fn();

function renderBubble(
  text: string,
  opts: {
    onOpenThread?: (id: string, environment?: string) => void;
    environmentLabelOf?: (env: string) => string;
    query?: string;
    attachments?: Array<{ path: string; name: string; size: number }>;
  } = {},
) {
  const parsed = parseIncomingSessionMessage(text);
  if (!parsed) throw new Error(`expected valid incoming message: ${text}`);
  return render(
    <IncomingSessionBubble
      item={{
        type: "userMessage",
        id: "u-in-1",
        text,
        attachments: opts.attachments,
      }}
      parsed={parsed}
      threadId="t-current"
      call={noopCall}
      query={opts.query ?? ""}
      onOpenThread={opts.onOpenThread}
      environmentLabelOf={opts.environmentLabelOf}
      renderImage={(p) => <img data-testid="mock-img" alt={p} />}
      fileNameOf={(p) => p.split("/").pop() ?? p}
    />,
  );
}

describe("IncomingSessionBubble", () => {
  it("renders peer message as left-aligned bubble with title, project chip, stripped body, and jump button", () => {
    const onOpenThread = vi.fn();
    renderBubble("[来自会话 thread-42 | 后端重构 @ api-server] 请帮忙看下接口字段", {
      onOpenThread,
    });

    const bubble = screen.getByTestId("incoming-session-bubble");
    expect(bubble.getAttribute("data-incoming-kind")).toBe("peer");
    expect(bubble.className).toContain("self-start");
    expect(bubble.textContent).toContain("后端重构");
    expect(bubble.textContent).toContain("@ api-server");
    expect(bubble.textContent).toContain("请帮忙看下接口字段");
    expect(bubble.textContent).not.toContain("[来自会话");

    const jumpBtn = screen.getByTestId("incoming-session-jump");
    fireEvent.click(jumpBtn);
    expect(onOpenThread).toHaveBeenCalledWith("thread-42", undefined);
  });

  it("shows the environment badge via environmentLabelOf and forwards the environment on jump", () => {
    const onOpenThread = vi.fn();
    renderBubble("[来自会话 srv-gpu:thread-9 | 训练任务 @ trainer] loss 降了", {
      onOpenThread,
      environmentLabelOf: (env) => (env === "srv-gpu" ? "GPU 机器" : env),
    });

    const bubble = screen.getByTestId("incoming-session-bubble");
    const badge = screen.getByTestId("incoming-session-environment");
    expect(badge.textContent).toBe("GPU 机器");
    expect(bubble.textContent).toContain("训练任务");

    fireEvent.click(screen.getByTestId("incoming-session-jump"));
    expect(onOpenThread).toHaveBeenCalledWith("thread-9", "srv-gpu");
  });

  it("falls back to the raw environment id when no label resolver is given", () => {
    renderBubble("[来自会话 srv-gpu:thread-9] loss 降了");
    expect(screen.getByTestId("incoming-session-environment").textContent).toBe("srv-gpu");
  });

  it("omits the environment badge for same-environment (legacy) headers", () => {
    renderBubble("[来自会话 thread-42 | 后端重构 @ api-server] 正文");
    expect(screen.queryByTestId("incoming-session-environment")).toBeNull();
  });

  it("omits jump button when onOpenThread is not provided", () => {
    renderBubble("[来自会话 0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b] 同步进度");
    expect(screen.queryByTestId("incoming-session-jump")).toBeNull();
    expect(screen.getByTestId("incoming-session-bubble").textContent).toContain("0196a1b2…");
  });

  it("renders lead message with lead label and no jump button", () => {
    const onOpenThread = vi.fn();
    renderBubble("[来自项目组长] 先完成单元测试", { onOpenThread });

    const bubble = screen.getByTestId("incoming-session-bubble");
    expect(bubble.getAttribute("data-incoming-kind")).toBe("lead");
    expect(bubble.className).toContain("self-start");
    expect(bubble.textContent).toContain("项目组长");
    expect(bubble.textContent).toContain("先完成单元测试");
    expect(bubble.textContent).not.toContain("[来自项目组长]");
    expect(screen.queryByTestId("incoming-session-jump")).toBeNull();
  });

  it("highlights search query in both header and body and preserves attachments", () => {
    const { container } = renderBubble("[来自会话 t1 | 搜索目标 @ backend] 正文里的目标", {
      query: "目标",
      attachments: [{ path: "/tmp/spec.md", name: "spec.md", size: 1 }],
    });
    const marks = container.querySelectorAll("mark.search-hit");
    expect(marks.length).toBe(2);
    expect(screen.getByTestId("bubble-attachment").textContent).toBe("spec.md");
  });

  it("caps and truncates project chip and attachment chip so long names never clip", () => {
    const { container } = renderBubble(
      "[来自会话 t1 | 会话标题 @ very-long-project-name-without-breaks] 正文",
      {
        attachments: [
          { path: "/tmp/very-long-attachment-name-without-breaks.pdf", name: "长附件.pdf", size: 1 },
        ],
      },
    );
    const projectChip = container.querySelector("span.rounded-full");
    expect(projectChip).not.toBeNull();
    expect(projectChip!.className).toContain("max-w-full");
    expect(projectChip!.className).toContain("truncate");

    const attachmentChip = screen.getByTestId("bubble-attachment");
    expect(attachmentChip.className).toContain("max-w-full");
    expect(attachmentChip.className).toContain("truncate");
  });
});
