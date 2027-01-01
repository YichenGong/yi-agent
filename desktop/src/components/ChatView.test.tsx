/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach, beforeEach } from "vitest";
import { render, cleanup, screen, fireEvent, waitFor, act } from "@testing-library/react";
import type { Item } from "../lib/protocol";
import type { TranscriptWindowApi } from "../hooks/useTranscriptWindow";
import type { NoticeItem, ReasoningItem } from "../lib/session";
import { Session } from "../lib/session";
import type { ViewAnchor } from "../lib/viewAnchor";

const getScroller = (container: HTMLElement) =>
  container.querySelector("[data-transcript-scroller]") as HTMLElement;

// Count how often the settled tool card's component body runs. A streamed delta
// on the trailing agent message must not touch items that cannot have changed.
const calls = vi.hoisted(() => ({ tool: 0, text: 0 }));

vi.mock("./ToolCallCard", () => ({
  ToolCallCard: ({ item }: { item: { name: string } }) => {
    calls.tool += 1;
    return <div data-testid="tool">{item.name}</div>;
  },
}));

vi.mock("./MarkdownText", () => ({
  AgentMessage: ({ text, query = "" }: { text: string; query?: string }) => {
    // Counted so a streamed delta on the tail cannot hide a re-render of the
    // settled messages above it.
    calls.text += 1;
    if (!query) return <div>{text}</div>;
    // 真实 `AgentMessage` 经 rehype 插件产出 `mark.search-hit`；这里对非空 query
    // 复刻同样的最小契约，供「折叠区内的搜索命中自动展开并标亮」等用例断言。
    const parts: React.ReactNode[] = [];
    const hay = text.toLowerCase();
    const needle = query.toLowerCase();
    let from = 0;
    let key = 0;
    for (;;) {
      const at = hay.indexOf(needle, from);
      if (at === -1) break;
      if (at > from) parts.push(text.slice(from, at));
      parts.push(
        <mark key={key++} className="search-hit">
          {text.slice(at, at + needle.length)}
        </mark>,
      );
      from = at + needle.length;
    }
    if (from < text.length) parts.push(text.slice(from));
    return <div>{parts}</div>;
  },
}));

// 图片字节由 `image/read` 另取（见 useImageData），此处只验证气泡把 hook 给出的
// URL 画成一个 <img>。真实的分片/缓存行为在 useImageData.test.ts 里测。
vi.mock("../lib/useImageData", () => ({
  useImageData: () => ({ url: "blob:test-image", error: null }),
}));

// `measureTranscript` 是「视口测量」的唯一入口，窗口重算一帧就会调用它。
// 等同于把真实实现包一层 spy（仅计数，行为不变）：用来区分「程序化 scrollTop
// 写入的回声」有没有错误地触发一次窗口重算。
vi.mock("../lib/transcriptGeometry", { spy: true });

import { ChatView } from "./ChatView";
import { measureTranscript } from "../lib/transcriptGeometry";

afterEach(() => {
  cleanup();
  calls.tool = 0;
  calls.text = 0;
});

function items(): Item[] {
  return [
    { type: "userMessage", id: "u1", text: "do the thing" },
    {
      type: "toolCall",
      id: "tc1",
      call_id: "c1",
      name: "bash",
      input: { cmd: "ls" },
      status: "completed",
      result: "ok",
    },
    { type: "agentMessage", id: "a1", text: "" },
  ];
}

const setText = (list: Item[], text: string) => {
  (list[2] as { type: "agentMessage"; id: string; text: string }).text = text;
};

describe("ChatView streaming", () => {
  it("does not re-render settled items while the trailing message streams", () => {
    const list = items();
    const { rerender } = render(<ChatView items={list} />);
    expect(calls.tool).toBe(1);

    for (let i = 1; i <= 5; i++) {
      setText(list, "chunk ".repeat(i));
      rerender(<ChatView items={list} />);
    }

    // The settled tool card is behind the streaming message: re-parsing it on
    // every delta is what starves the sidebar spinner's animation frame.
    expect(calls.tool).toBe(1);
  });

  it("still re-renders a tool card whose status changed", () => {
    const list = items();
    // `Session.apply` replaces the slot with a new item object on item/completed.
    // The card sits in the prefix (the streaming agent message is the tail), and
    // an in-place slot replace is invisible to the prefix's identity checks —
    // which is exactly why `Session` bumps `structuralVersion` there. Driving the
    // same pair here is what a real completed tool call looks like to `ChatView`.
    const { getByTestId, rerender } = render(<ChatView items={list} structuralVersion={1} />);
    expect(getByTestId("tool").textContent).toBe("bash");

    list[1] = {
      type: "toolCall",
      id: "tc1",
      call_id: "c1",
      name: "bash",
      input: { cmd: "ls" },
      status: "failed",
      result: "boom",
    };
    rerender(<ChatView items={list} structuralVersion={2} />);
    expect(calls.tool).toBe(2);
  });

  it("keeps the streamed text visible", () => {
    const list = items();
    const { container, rerender } = render(<ChatView items={list} />);
    setText(list, "hello world");
    rerender(<ChatView items={list} />);
    expect(container.textContent).toContain("hello world");
  });

  it("exposes the transcript scroller as the outer scroll container", () => {
    const { container } = render(<ChatView items={items()} />);
    const scroller = container.querySelector("[data-transcript-scroller]") as HTMLElement;
    expect(scroller).toBeTruthy();
    expect(scroller.contains(container.querySelector("[data-item-id]"))).toBe(true);
  });
});

describe("ChatView search highlighting", () => {
  function userItems(): (Item | NoticeItem | ReasoningItem)[] {
    return [{ type: "userMessage", id: "u1", text: "alpha beta alpha" }];
  }

  it("marks hits inside user bubbles", () => {
    const { container } = render(<ChatView items={userItems()} query="alpha" />);
    expect(container.querySelectorAll("mark.search-hit").length).toBe(2);
  });

  it("renders no mark when the query is empty", () => {
    const { container } = render(<ChatView items={userItems()} query="" />);
    expect(container.querySelectorAll("mark.search-hit").length).toBe(0);
  });

  it("keeps user text intact around the mark", () => {
    const { container } = render(<ChatView items={userItems()} query="beta" />);
    expect(container.textContent).toContain("alpha beta alpha");
  });

  it("hands its scrolling element out through scrollerRef", () => {
    // 搜索要读 scrollTop/clientHeight 判断"当前视口"，而真正滚动的是
    // ChatView 内部这个节点，不是 App 外层容器。借不出去就只能永远选中第一个。
    const ref: { current: HTMLDivElement | null } = { current: null };
    const { container } = render(<ChatView items={userItems()} scrollerRef={ref} />);
    expect(ref.current).toBe(getScroller(container));
  });
});

describe("ChatView user attachments", () => {
  it("lists the attachments on a user bubble", () => {
    const { getAllByTestId } = render(
      <ChatView
        items={[
          {
            type: "userMessage",
            id: "u1",
            text: "总结一下",
            attachments: [
              { name: "报告.pdf", path: ".yi-agent/attachments/t1/x-报告.pdf", size: 10 },
              { name: "预算.xlsx", path: ".yi-agent/attachments/t1/y-预算.xlsx", size: 20 },
            ],
          },
        ]}
      />,
    );
    expect(screen.getByText("总结一下")).toBeTruthy();
    const chips = getAllByTestId("bubble-attachment");
    expect(chips.map((c) => c.textContent)).toEqual(["报告.pdf", "预算.xlsx"]);
    // 完整路径只作为悬停提示，不进气泡正文。
    expect(chips[0].getAttribute("title")).toBe(".yi-agent/attachments/t1/x-报告.pdf");
  });

  it("renders a user bubble without attachments unchanged", () => {
    const { getByText, queryAllByTestId } = render(
      <ChatView items={[{ type: "userMessage", id: "u2", text: "hi" }]} />,
    );
    expect(getByText("hi")).toBeTruthy();
    expect(queryAllByTestId("bubble-attachment")).toHaveLength(0);
    expect(getByText("hi").textContent).toBe("hi");
  });

  it("falls back to the file name when an attachment has no name", () => {
    const { getAllByTestId } = render(
      <ChatView
        items={[
          {
            type: "userMessage",
            id: "u3",
            text: "看看",
            attachments: [{ name: "", path: ".yi-agent/attachments/t1/abc-预算.xlsx", size: 3 }],
          },
        ]}
      />,
    );
    // 不能留一个没有标题的空白 chip：退回路径最后一段。
    const chips = getAllByTestId("bubble-attachment");
    expect(chips.map((c) => c.textContent)).toEqual(["abc-预算.xlsx"]);
  });

  it("shows the directory path with a trailing slash for directory attachments", () => {
    const { getAllByTestId } = render(
      <ChatView
        items={[
          {
            type: "userMessage",
            id: "u4",
            text: "看看这个目录",
            attachments: [
              { name: "components", path: "src/components", mime: "inode/directory", size: 0 },
            ],
          },
        ]}
      />,
    );
    const chips = getAllByTestId("bubble-attachment");
    expect(chips.map((c) => c.textContent)).toEqual(["src/components/"]);
    expect(chips[0].getAttribute("title")).toBe("src/components");
  });
});

describe("ChatView user images", () => {
  it("renders an image for each server-echoed ref on a user bubble", () => {
    const { getAllByTestId } = render(
      <ChatView
        items={[
          {
            type: "userMessage",
            id: "u4",
            text: "看这两张",
            images: [
              { path: ".yi-agent/attachments/t1/ab-a.png", media_type: "image/png", size: 3 },
              { path: ".yi-agent/attachments/t1/cd-b.jpg", media_type: "image/jpeg", size: 4 },
            ],
          },
        ]}
      />,
    );
    // 乐观回声只带文档附件；已发送的图片只能靠服务端回声里的 refs 画出来。
    const imgs = getAllByTestId("bubble-image");
    expect(imgs).toHaveLength(2);
    expect(imgs[0].getAttribute("src")).toBe("blob:test-image");
  });

  it("renders no image when a message has no image refs", () => {
    const { queryAllByTestId } = render(
      <ChatView items={[{ type: "userMessage", id: "u5", text: "纯文字" }]} />,
    );
    expect(queryAllByTestId("bubble-image")).toHaveLength(0);
  });
});

describe("ChatView notices", () => {
  it("renders a config notice as a card", () => {
    const list = [
      {
        type: "notice",
        id: "n1",
        text: "",
        body: {
          kind: "config",
          data: { model: "claude-sonnet-4", sandbox: "WorkspaceWrite" },
          error: null,
        },
      },
    ] as unknown as (Item | NoticeItem)[];
    render(<ChatView items={list} />);
    expect(screen.getByTestId("config-card")).toBeTruthy();
    expect(screen.getByText("当前配置")).toBeTruthy();
    expect(screen.getByText("workspace-write")).toBeTruthy();
  });

  it("renders a usage notice as the usage card", () => {
    const list = [
      {
        type: "notice",
        id: "n5",
        text: "",
        body: {
          kind: "usage",
          report: {
            title: "Token 用量",
            model: "claude-sonnet-4-20250514",
            context: { used: 100, limit: null },
            session: { rows: [{ label: "Input", value: 100 }], isSnapshot: false },
            subagent: null,
            cost: "$0.01",
          },
        },
      },
    ] as unknown as (Item | NoticeItem)[];
    render(<ChatView items={list} />);
    // 结构化载荷才是 /usage 的呈现；落到普通胶囊会把卡片压成一行灰字。
    expect(screen.getByTestId("usage-card")).toBeTruthy();
    expect(screen.queryByTestId("notice")).toBeNull();
  });

  it("renders a context notice as the context card", () => {
    const list = [
      {
        type: "notice",
        id: "n6",
        text: "",
        body: {
          kind: "context",
          error: null,
          data: {
            model: "claude-sonnet-4",
            used_tokens: 1_000,
            used_source: "measured",
            estimated_total_tokens: 1_000,
            context_window: 160_000,
            context_window_is_default: false,
            compact_threshold: 128_000,
            compact_ratio: 80,
            remaining_to_window: 159_000,
            remaining_to_compact: 127_000,
            request_max_images: 5,
            preserve_thinking: false,
            message_count: 2,
            breakdown: {
              system_prompt_tokens: 1_000,
              builtin_tools: { tokens: 0, count: 0 },
              mcp_tools: { tokens: 0, count: 0 },
              user_messages: { tokens: 0, count: 0 },
              assistant_messages: { tokens: 0, thinking_tokens: 0, count: 0 },
              tool_activity: { tokens: 0, count: 0 },
              images: { tokens: 0, count: 0 },
            },
            is_cold: false,
          },
        },
      },
    ] as unknown as (Item | NoticeItem)[];
    render(<ChatView items={list} />);
    // 结构化载荷才是 /context 的呈现；落到普通胶囊会把卡片压成一行灰字。
    expect(screen.getByTestId("context-card")).toBeTruthy();
    expect(screen.queryByTestId("notice")).toBeNull();
    expect(screen.getByText("上下文状态")).toBeTruthy();
  });

  it("renders the context card when the read failed and data is null", () => {
    const list = [
      {
        type: "notice",
        id: "n7",
        text: "",
        body: { kind: "context", data: null, error: "boom" },
      },
    ] as unknown as (Item | NoticeItem)[];
    render(<ChatView items={list} />);
    expect(screen.getByTestId("context-card")).toBeTruthy();
    expect(screen.getByText("读取上下文状态失败: boom")).toBeTruthy();
  });

  it("renders compact notice body as CompactCard and forwards retry callback", () => {
    const onRetryCompact = vi.fn();
    const item: NoticeItem = {
      type: "notice",
      id: "local-c1",
      text: "",
      body: {
        kind: "compact",
        phase: "failed",
        startedAt: 1000,
        finishedAt: 2000,
        error: "upstream error",
      },
    };
    render(<ChatView items={[item]} onRetryCompact={onRetryCompact} />);
    expect(screen.getByText("压缩失败")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "重试" }));
    expect(onRetryCompact).toHaveBeenCalledWith("local-c1");
  });

  it("renders a plain notice as the compact capsule", () => {
    const list = [{ type: "notice", id: "n2", text: "对话已清空" }] as unknown as (
      | Item
      | NoticeItem
    )[];
    render(<ChatView items={list} />);
    expect(screen.getByText("对话已清空")).toBeTruthy();
    expect(screen.queryByTestId("config-card")).toBeNull();
  });

  it("renders the card when the read failed and data is null", () => {
    // 读取失败：data 为 null 但 error 非空——父分支必须只看载荷是否存在，
    // 不能把「data 为空」误判成普通 notice 的胶囊。
    const list = [
      {
        type: "notice",
        id: "n3",
        text: "",
        body: { kind: "config", data: null, error: "boom" },
      },
    ] as unknown as (Item | NoticeItem)[];
    render(<ChatView items={list} />);
    expect(screen.getByTestId("config-card")).toBeTruthy();
    expect(screen.getByText("读取配置失败: boom")).toBeTruthy();
  });

  it("renders a help notice as the help card", () => {
    const list = [
      {
        type: "notice",
        id: "n4",
        text: "",
        body: { kind: "help", target: null, error: null },
      },
    ] as unknown as (Item | NoticeItem)[];
    render(<ChatView items={list} />);
    expect(screen.getByTestId("help-card")).toBeTruthy();
    expect(screen.getByText("可用命令")).toBeTruthy();
    expect(screen.getByText("清空对话上下文")).toBeTruthy();
  });

  it("renders a help notice for one command as its detail card", () => {
    const list = [
      {
        type: "notice",
        id: "n5",
        text: "",
        body: { kind: "help", target: "usage", error: null },
      },
    ] as unknown as (Item | NoticeItem)[];
    render(<ChatView items={list} />);
    expect(screen.getByText("命令 /usage")).toBeTruthy();
    expect(screen.getByText("查看 token 用量与上下文占用")).toBeTruthy();
  });
});

describe("ChatView reasoning", () => {
  const block = { type: "reasoning", id: "r1", text: "let me think about this" };

  it("renders a「思考」block, collapsed by default and expandable", () => {
    render(<ChatView items={[block] as unknown as (Item | NoticeItem)[]} />);
    const el = screen.getByTestId("reasoning-block");
    const toggle = screen.getByRole("button", { name: /思考/ });
    // 默认折叠：展示 3 行静态预览（不是整段正文，但预览里有文本）。
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    const preview = el.querySelector("[data-reasoning-preview]");
    expect(preview).not.toBeNull();
    expect(preview?.textContent).toContain("let me think about this");
    // 可展开。
    fireEvent.click(toggle);
    expect(screen.getByText("let me think about this")).toBeTruthy();
    expect(screen.getByRole("button", { name: /思考/ }).getAttribute("aria-expanded")).toBe("true");
  });

  it("renders a replayed server thinking item with the same collapsible card", () => {
    // 历史回放（thread/resume / 冷缓存）期没有本地推理块，思考卡片由服务端的
    // `Item::Thinking` 直接驱动——复用同一张折叠卡片，不新建组件。
    const thinking = {
      type: "thinking",
      id: "item-turn1-2",
      text: "历史思考内容",
      redacted: false,
    };
    render(<ChatView items={[thinking] as unknown as (Item | NoticeItem)[]} />);
    const el = screen.getByTestId("reasoning-block");
    const toggle = screen.getByRole("button", { name: /思考/ });
    const preview = el.querySelector("[data-reasoning-preview]");
    expect(preview).not.toBeNull();
    expect(preview?.textContent).toContain("历史思考内容");
    fireEvent.click(toggle);
    expect(screen.getByText("历史思考内容")).toBeTruthy();
  });

  it("renders a redacted thinking item as a placeholder, not raw text", () => {
    const thinking = { type: "thinking", id: "th1", text: "", redacted: true };
    render(<ChatView items={[thinking] as unknown as (Item | NoticeItem)[]} />);
    // 占位文案可见且不暴露凭证；空明文不渲染成一坨空白。
    expect(screen.getByTestId("reasoning-block")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /思考/ }));
    expect(screen.getByText("已加密的思考")).toBeTruthy();
  });

  it("renders an empty non-redacted thinking item as a「已推理（无明文）」placeholder", () => {
    // 模型推理过但本次没有可展示的明文（实测 Sol 部分轮次 summary 为空）。
    // 此前展开后是一片空白。
    const thinking = { type: "thinking", id: "th2", text: "", redacted: false };
    render(<ChatView items={[thinking] as unknown as (Item | NoticeItem)[]} />);
    fireEvent.click(screen.getByRole("button", { name: /思考/ }));
    expect(screen.getByText("已推理（无明文）")).toBeTruthy();
  });

  it("keeps rendering the real summary when one is present", () => {
    // 有明文时不得被占位文案顶掉。
    const thinking = { type: "thinking", id: "th3", text: "真实摘要", redacted: false };
    render(<ChatView items={[thinking] as unknown as (Item | NoticeItem)[]} />);
    fireEvent.click(screen.getByRole("button", { name: /思考/ }));
    expect(screen.getByText("真实摘要")).toBeTruthy();
    expect(screen.queryByText("已推理（无明文）")).toBeNull();
  });

  it("passes streaming=true only to the active tail reasoning block and keeps static 3-line preview when settled", () => {
    const oldBlock = { type: "reasoning", id: "r0", text: "历史思考内容。" };
    const activeBlock = { type: "reasoning", id: "r1", text: "正在高速推理这段逻辑。" };
    const { rerender } = render(
      <ChatView
        items={[oldBlock, activeBlock] as unknown as (Item | NoticeItem)[]}
        activeReasoningId="r1"
      />,
    );
    const blocks = screen.getAllByTestId("reasoning-block");
    expect(blocks).toHaveLength(2);
    // 历史块静态展示预览，不带 spinner 与光标
    expect(blocks[0].querySelector("[data-reasoning-spinner]")).toBeNull();
    expect(blocks[0].querySelector("[data-reasoning-cursor]")).toBeNull();
    expect(blocks[0].querySelector("[data-reasoning-preview]")?.textContent).toContain(
      "历史思考内容。",
    );
    // 尾部活跃块带 spinner、光标与预览
    expect(blocks[1].querySelector("[data-reasoning-spinner]")).not.toBeNull();
    expect(blocks[1].querySelector("[data-reasoning-cursor]")).not.toBeNull();
    expect(blocks[1].querySelector("[data-reasoning-preview]")?.textContent).toContain(
      "正在高速推理这段逻辑。",
    );

    // 思考结束后（activeReasoningId 变为 null）保留 3 行预览，撤除 spinner 与光标
    rerender(
      <ChatView
        items={[oldBlock, activeBlock] as unknown as (Item | NoticeItem)[]}
        activeReasoningId={null}
      />,
    );
    const settledBlocks = screen.getAllByTestId("reasoning-block");
    expect(settledBlocks[1].querySelector("[data-reasoning-spinner]")).toBeNull();
    expect(settledBlocks[1].querySelector("[data-reasoning-cursor]")).toBeNull();
    expect(
      settledBlocks[1].querySelector("[data-reasoning-preview]")?.textContent,
    ).toContain("正在高速推理这段逻辑。");
  });
});

describe("ChatView server notices", () => {
  it("renders Info and Warn notices as notice nodes with their text", () => {
    render(
      <ChatView
        items={[{ type: "notice", id: "n", text: "一条提示", level: "Info" }] as unknown as (
          | Item
          | NoticeItem
        )[]}
      />,
    );
    expect(screen.getByTestId("notice").textContent).toBe("一条提示");
    cleanup();
    render(
      <ChatView
        items={[{ type: "notice", id: "n", text: "一条提示", level: "Warn" }] as unknown as (
          | Item
          | NoticeItem
        )[]}
      />,
    );
    expect(screen.getByTestId("notice").textContent).toBe("一条提示");
  });
});

describe("ChatView retry banner", () => {
  afterEach(cleanup);

  it("names every retry cause so a capacity fault is not misreported as a stall", () => {
    // The banner is the only place a user learns why the turn is waiting. Each
    // cause must render its own wording: a 429 is not a stall, and an
    // unreachable provider is neither.
    const cases: Array<[Parameters<typeof ChatView>[0]["retrying"], string]> = [
      [{ attempt: 1, max: 3, cause: "idle_stall" }, "Provider stalled"],
      [{ attempt: 2, max: 3, cause: "request_timeout" }, "Provider request timed out"],
      [{ attempt: 1, max: 3, cause: "rate_limited" }, "Provider rate limited (429)"],
      [{ attempt: 1, max: 3, cause: "server_error" }, "Provider server error (5xx)"],
      [{ attempt: 1, max: 3, cause: "network_error" }, "Provider unreachable"],
    ];

    for (const [retrying, expected] of cases) {
      const { container, unmount } = render(<ChatView items={[]} retrying={retrying} />);
      const text = container.textContent ?? "";
      expect(text).toContain(expected);
      expect(text).toContain(`retrying ${retrying!.attempt}/${retrying!.max}`);
      unmount();
    }
  });
});

describe("ChatView frozen prefix", () => {
  it("does not re-render history above the streaming tail", () => {
    const history: Item[] = [];
    for (let i = 0; i < 200; i += 1) {
      history.push({ type: "agentMessage", id: `h${i}`, text: `history ${i}` });
    }
    const tail = { type: "agentMessage", id: "tail", text: "" } as Item;
    const list = [...history, tail];

    const { rerender } = render(<ChatView items={list} />);
    const settled = calls.text;
    // 窗口化之后只有首屏 60 条会挂载（`initialSize`），而不是全部 201 条。
    // 本用例真正要钉的是「流式增量不重渲染已挂载的历史」，首屏条数随窗口策略
    // 变化，所以这里按实际挂载数断言，避免把窗口大小写死进一条无关的用例。
    expect(settled).toBe(60);

    // Stream 5 deltas *in place*, exactly like `Session.apply` does.
    for (let i = 1; i <= 5; i += 1) {
      (tail as { text: string }).text = "chunk ".repeat(i);
      rerender(<ChatView items={list} />);
    }

    // Only the tail may have re-rendered. The mounted history items must not have.
    expect(calls.text - settled).toBeLessThanOrEqual(5);
  });

  it("re-renders history when structuralVersion changes", () => {
    const history: Item[] = [
      { type: "agentMessage", id: "h1", text: "old" },
      { type: "agentMessage", id: "tail", text: "streaming" },
    ];
    const { rerender } = render(<ChatView items={history} structuralVersion={1} />);
    const before = calls.text;

    // An `item/completed` replace: same index, new object, new text.
    history[0] = { type: "agentMessage", id: "h1", text: "settled" };
    rerender(<ChatView items={history} structuralVersion={2} />);

    expect(calls.text).toBeGreaterThan(before);
    expect(screen.getByText("settled")).toBeTruthy();
  });

  it("切会话必须换一本高度账本，不继承上一条会话的中位数", () => {
    // Spec §4.4 第 1 条。上一条会话的消息高度对这一条毫无意义：长会话（每条 500px）
    // 切到短会话（每条 60px）时，若沿用同一本账本，短会话第一屏的 spacer 会按 500px
    // 预留——滚动条比例与跳转位置一起失真（实测换会话后 spacer 仍是 5600px）。
    //
    // 判据：A 里把中位数抬到 500 后切到 B（窗口同样停在非跟随位置），B 的 spacer
    // 必须回到 B 自己的测量值/fallback，而不是 500。
    const list: Item[] = Array.from({ length: 200 }, (_, i) => ({
      type: "agentMessage" as const,
      id: `a${i}`,
      text: `row ${i}`,
    }));
    const other: Item[] = Array.from({ length: 200 }, (_, i) => ({
      type: "agentMessage" as const,
      id: `b${i}`,
      text: `row ${i}`,
    }));
    const { container, rerender } = render(<ChatView items={list} threadId="A" structuralVersion={1} />);
    const scroller = container.querySelector("[data-transcript-scroller]") as HTMLElement;
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => 100_000 });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 800 });
    Object.defineProperty(scroller, "scrollTop", { configurable: true, get: () => 0, set: () => {} });

    const spacerOf = () => {
      const spacer = container.querySelector("[data-spacer='top']") as HTMLElement | null;
      return spacer === null ? 0 : Number.parseFloat(spacer.style.height || "0");
    };

    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = { rect: proto.getBoundingClientRect };
    try {
      // A：每条 500px。
      proto.getBoundingClientRect = function (this: HTMLElement) {
        const base = { left: 0, right: 0, width: 0, x: 0, toJSON() {} };
        if (this.hasAttribute("data-transcript-scroller")) {
          return { top: 0, bottom: 800, height: 800, y: 0, ...base } as DOMRect;
        }
        if (this.dataset.itemId === undefined) return { top: 0, bottom: 0, height: 0, y: 0, ...base } as DOMRect;
        return { top: 12, bottom: 512, height: 500, y: 12, ...base } as DOMRect;
      };
      rerender(<ChatView items={list} threadId="A" structuralVersion={2} />);
      expect(spacerOf()).toBe(140 * 500);

      // B：切过去后每条只有 60px。新账本从 fallback(40) 重新收敛到 60；
      // 关键断言是**不等于 500**——继承旧账本时这里会是 140 * 500。
      proto.getBoundingClientRect = function (this: HTMLElement) {
        const base = { left: 0, right: 0, width: 0, x: 0, toJSON() {} };
        if (this.hasAttribute("data-transcript-scroller")) {
          return { top: 0, bottom: 800, height: 800, y: 0, ...base } as DOMRect;
        }
        if (this.dataset.itemId === undefined) return { top: 0, bottom: 0, height: 0, y: 0, ...base } as DOMRect;
        return { top: 12, bottom: 72, height: 60, y: 12, ...base } as DOMRect;
      };
      rerender(<ChatView items={other} threadId="B" structuralVersion={1} />);
      expect(spacerOf()).not.toBe(140 * 500);
      expect(spacerOf()).toBe(140 * 60);
    } finally {
      proto.getBoundingClientRect = saved.rect;
    }
  });

  it("updates the spacers the same layout cycle heights are measured", () => {
    // Spec §4.4 第 2、3 条：中位数变化要形成**合并后的** heightRevision，让 spacer、
    // 测量与补偿在同一个布局周期更新；不能把首次收敛出来的高度差一直攒到下一次
    // 窗口移动。旧实现只依赖 `win.start/end`：首屏测量落定后 spacer 不动，要等
    // 用户滚动（或窗口变化）才更正——表现就是「刚进会话高度不对，动一下才对」。
    //
    // 判据：同一会话、窗口不变，只让挂载行报出高度，spacer 必须跟着变。
    const list: Item[] = Array.from({ length: 200 }, (_, i) => ({
      type: "agentMessage" as const,
      id: `a${i}`,
      text: `row ${i}`,
    }));
    const { container, rerender } = render(<ChatView items={list} threadId="A" structuralVersion={1} />);
    const scroller = container.querySelector("[data-transcript-scroller]") as HTMLElement;
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => 100_000 });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 800 });
    Object.defineProperty(scroller, "scrollTop", { configurable: true, get: () => 0, set: () => {} });

    const spacerOf = () => {
      const spacer = container.querySelector("[data-spacer='top']") as HTMLElement | null;
      return spacer === null ? 0 : Number.parseFloat(spacer.style.height || "0");
    };
    // 未测量时用 fallback。
    expect(spacerOf()).toBe(140 * 40);

    // 现在挂载行「真的有 500 高」。逐节点打桩在重渲染后失效，所以直接改**原型**
    // 并在此后不再触发会重建节点的路径。
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = { rect: proto.getBoundingClientRect };
    proto.getBoundingClientRect = function (this: HTMLElement) {
      const base = { left: 0, right: 0, width: 0, x: 0, toJSON() {} };
      if (this.hasAttribute("data-transcript-scroller")) {
        return { top: 0, bottom: 800, height: 800, y: 0, ...base } as DOMRect;
      }
      if (this.dataset.itemId === undefined) return { top: 0, bottom: 0, height: 0, y: 0, ...base } as DOMRect;
      return { top: 12, bottom: 512, height: 500, y: 12, ...base } as DOMRect;
    };

    try {
      // 触发一次渲染让记账 effect 重跑（窗口不变）。
      rerender(<ChatView items={list} threadId="A" structuralVersion={2} />);
      expect(spacerOf()).toBe(140 * 500);
    } finally {
      proto.getBoundingClientRect = saved.rect;
    }
  });

  it("marks the transcript scroll container for measurement scripts", () => {
    // 验收脚本（D 组）按这个属性抓滚动容器。`data-thread-id` 不够用：它随
    // 会话变化，旁支还会用合成 id。
    const { container } = render(<ChatView items={items()} threadId="t1" />);
    const scroller = container.querySelector("[data-transcript-scroller]") as HTMLElement;
    expect(scroller).toBeTruthy();
    expect(scroller.getAttribute("data-thread-id")).toBe("t1");
  });

  it("updates data-item-index when an item is inserted ahead of the window", () => {
    // 测量层（`transcriptGeometry`）按 `data-item-index` 把 DOM 行映射回**绝对**
    // 序号，窗口化与锚点恢复全靠它换算。前面插入一条消息会让后面所有行的绝对
    // index 平移；`ChatItem` 的 memo 比较器若只看 item/text/query，这些行不会
    // 重渲染，DOM 上留着旧 index —— 测量层于是认为它们还属于旧的区间，
    // spacer 高度与恢复目标一起算错。
    const list: Item[] = [
      { type: "agentMessage", id: "a1", text: "one" },
      { type: "agentMessage", id: "a2", text: "two" },
      { type: "agentMessage", id: "a3", text: "three" },
    ];
    const { container, rerender } = render(<ChatView items={list} structuralVersion={1} />);
    const indexOf = (id: string) =>
      container.querySelector(`[data-item-id="${id}"]`)?.getAttribute("data-item-index");

    expect(indexOf("a1")).toBe("0");
    expect(indexOf("a2")).toBe("1");

    // 历史回放向前补了一页：所有既有条目的绝对 index +1。
    const grown: Item[] = [{ type: "userMessage", id: "u0", text: "earlier" }, ...list];
    rerender(<ChatView items={grown} structuralVersion={2} />);

    expect(indexOf("a1")).toBe("1");
    expect(indexOf("a2")).toBe("2");
    expect(indexOf("u0")).toBe("0");
  });

  it("keeps a prefix reasoning block expanded across a structural change", () => {
    // A structural bump must re-render the prefix **in place**, not remount it.
    // `ReasoningBlock`'s expanded flag and `ToolCallCard`'s open flag are local
    // state: remounting silently collapses a CoT the user opened, and re-issues
    // every prefix bubble's image read. Structural bumps are frequent during a
    // turn (`item/started` / `item/completed` / tool events), so a `key` here
    // means such a block can never stay open while the session is live.
    const history = [
      { type: "userMessage", id: "u1", text: "hi" },
      { type: "reasoning", id: "r1", text: "deep thought" },
      { type: "agentMessage", id: "tail", text: "streaming" },
    ] as unknown as (Item | NoticeItem)[];
    const { rerender } = render(<ChatView items={history} structuralVersion={1} />);

    const toggle = screen.getByRole("button", { name: /思考/ });
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("deep thought")).toBeTruthy();

    // A structural change elsewhere in the prefix: same index, new object —
    // exactly what `Session` does on `item/completed`.
    history[0] = { type: "userMessage", id: "u1", text: "hi again" } as unknown as Item;
    rerender(<ChatView items={history} structuralVersion={2} />);

    expect(screen.getByText("hi again")).toBeTruthy();
    expect(screen.getByRole("button", { name: /思考/ }).getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("deep thought")).toBeTruthy();
  });
});

describe("ChatView live tail", () => {
  // The tail is not always the streaming agent message: `Session` pushes a
  // reasoning block at the end when CoT resumes after the answer has started,
  // which displaces the still-streaming message into the frozen prefix. These
  // drive the real `Session` so the shape cannot drift from `apply`.
  const listOf = (s: Session) => s.items as unknown as (Item | NoticeItem)[];

  it("keeps streaming text live when CoT resumes and pushes it into the prefix", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "first " } });
    // CoT resumes after the text started: the block lands at the tail and the
    // streaming agent message is now the second-to-last item.
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "hmm", kind: "Content" },
    });
    expect(s.items.map((i) => i.type)).toEqual(["agentMessage", "reasoning"]);

    const view = (session: Session) => (
      <ChatView items={listOf(session)} structuralVersion={session.structuralVersion} />
    );
    const { rerender, container } = render(view(s));
    expect(container.textContent).toContain("first");

    // A plain append, exactly like `Session.apply` does it.
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "second " } });
    // The append is in place, so nothing `ChatView` compares by identity has
    // moved; `Session` flags the displaced target instead so the prefix rebuilds.
    rerender(view(s));

    // The reply must not freeze just because a CoT block moved in behind it.
    expect(container.textContent).toContain("first second");
  });

  it("keeps appended CoT visible while the reasoning block is the tail", () => {
    const s = new Session();
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "think", kind: "Content" },
    });
    const view = (session: Session) => (
      <ChatView items={listOf(session)} structuralVersion={session.structuralVersion} />
    );
    const { rerender, container } = render(view(s));
    fireEvent.click(screen.getByRole("button", { name: /思考/ })); // expand
    expect(container.textContent).toContain("think");

    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: " MORE", kind: "Content" },
    });
    rerender(view(s));

    expect(container.textContent).toContain("think MORE");
  });
});

describe("ChatView streaming markdown throttle", () => {
  it("re-parses far fewer times than there are deltas, and still shows the final text", async () => {
    const list: Item[] = [{ type: "agentMessage", id: "a1", text: "" } as Item];
    const { container, rerender } = render(<ChatView items={list} />);
    const settled = calls.text;

    for (let i = 1; i <= 100; i += 1) {
      (list[0] as { text: string }).text = "tok ".repeat(i);
      rerender(<ChatView items={list} />);
    }

    // Far fewer than 100: the window collapses them.
    expect(calls.text - settled).toBeLessThan(50);

    // And the terminal value is visible — a throttle must not swallow it. The
    // trailing edge defers by up to one window, so await it (a synchronous
    // assertion here would fail for ANY correct throttle).
    (list[0] as { text: string }).text = "FINAL";
    rerender(<ChatView items={list} />);
    await waitFor(() => expect(container.textContent).toContain("FINAL"));
  });
});

describe("ChatView tail handover", () => {
  it("does not leak the previous tail's throttled text into the next message", () => {
    // A throttle is stateful; that state must not outlive the message it
    // belongs to. Streaming deltas mutate the tail in place, so the *tail
    // identity* is what changes when a turn ends and the next message starts —
    // the throttle has to restart with it. Sharing one throttle across whoever
    // is the tail makes the new reply render as a copy of the previous one
    // until the old window elapses.
    const first = { type: "agentMessage", id: "a1", text: "" } as Item;
    const list: Item[] = [first];
    const { container, rerender } = render(<ChatView items={list} />);

    (first as { text: string }).text = "answer-one";
    rerender(<ChatView items={list} />);

    // Second turn starts inside the same throttle window.
    const second = { type: "agentMessage", id: "a2", text: "answer-two" } as Item;
    list.push(second);
    rerender(<ChatView items={list} />);

    expect(container.textContent).toContain("answer-two");
    // The previous message stays rendered exactly once, in the frozen prefix.
    expect(container.textContent?.match(/answer-one/g)).toHaveLength(1);
  });
});

describe("ChatView item ids", () => {
  it("tags every message with its protocol id so a reading position can be anchored", () => {
    const list = items();
    const { container } = render(<ChatView items={list} threadId="t1" />);
    const ids = Array.from(container.querySelectorAll("[data-item-id]")).map(
      (el) => el.getAttribute("data-item-id"),
    );
    expect(ids).toEqual(list.map((it) => it.id));
  });

  it("wraps each message under its data-item-id anchor", () => {
    const { container } = render(<ChatView items={items()} threadId="t1" />);
    const first = container.querySelector("[data-item-id]") as HTMLElement;
    expect(first).toBeTruthy();
    expect(first.firstElementChild).toBeTruthy();
  });
});

describe("ChatView remembers the reading position", () => {
  // 采集是 rAF 节流的；把它换成 setTimeout 让测试能确定地等到回调跑完。
  beforeEach(() => {
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));
  });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  /** jsdom 没有布局：给滚动容器与每条消息装上可读的位置度量。 */
  function installLayout(scroller: HTMLElement, tops: number[], scrollHeight = 3000) {
    const state = { scrollTop: 0 };
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => scrollHeight });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 600 });
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => state.scrollTop,
      set: (v: number) => {
        state.scrollTop = v;
      },
    });
    const rect = (top: number, height = 0) =>
      ({ top, left: 0, bottom: top + height, right: 0, width: 0, height, x: 0, y: top, toJSON() {} }) as DOMRect;
    scroller.getBoundingClientRect = () => rect(0, 600);
    const nodes = Array.from(scroller.querySelectorAll<HTMLElement>("[data-item-id]"));
    nodes.forEach((node, i) => {
      node.getBoundingClientRect = () => rect(tops[i] - state.scrollTop);
    });
    return state;
  }

  /** 等一拍：让 rAF 桩（setTimeout 0）的回调真正执行完。 */
  const settle = async () => {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 5));
    });
  };

  it("reports the top visible message while the user reads history", async () => {
    const seen: Array<[string, unknown]> = [];
    const list = items();
    const { container } = render(
      <ChatView items={list} threadId="t1" onRememberView={(id, a) => seen.push([id, a])} />,
    );
    const scroller = getScroller(container);
    const state = installLayout(scroller, [0, 1000, 2000]);
    state.scrollTop = 1200;
    fireEvent.scroll(scroller);
    await settle();
    const last = seen[seen.length - 1];
    expect(last?.[0]).toBe("t1");
    expect(last?.[1]).toEqual({ itemId: "tc1", offset: -200 });
  });

  it("does not overwrite a thread's position while its content is still loading", async () => {
    // 切到一条还没加载的会话时 DOM 里没有任何消息；此时若上报 `null`，就等于把
    // 它原来的阅读位置抹成「贴底」，用户再回来时永远落在底部。
    const seen: Array<[string, unknown]> = [];
    const list = items();
    const { container, rerender } = render(
      <ChatView items={list} threadId="t1" onRememberView={(id, a) => seen.push([id, a])} />,
    );
    const scroller = getScroller(container);
    const state = installLayout(scroller, [12, 112, 212]);
    state.scrollTop = 1200;
    fireEvent.scroll(scroller);
    await settle();

    rerender(<ChatView items={[]} threadId="t2" onRememberView={(id, a) => seen.push([id, a])} />);
    await settle();
    expect(seen.filter(([id]) => id === "t2")).toEqual([]);
  });

  it("anchors the first message when the user scrolls to the very top", async () => {
    // 容器有 `py-3`：最顶时首条消息在 +12，旧逻辑返回 null（被当成贴底）。
    const seen: Array<[string, unknown]> = [];
    const { container } = render(
      <ChatView items={items()} threadId="t1" onRememberView={(id, a) => seen.push([id, a])} />,
    );
    const scroller = getScroller(container);
    const state = installLayout(scroller, [12, 112, 212]);
    state.scrollTop = 0;
    fireEvent.scroll(scroller);
    await settle();
    expect(seen[seen.length - 1][1]).toEqual({ itemId: "u1", offset: 12 });
  });

  it("reports null when the user is at the bottom", async () => {
    const seen: Array<[string, unknown]> = [];
    const { container } = render(
      <ChatView items={items()} threadId="t1" onRememberView={(id, a) => seen.push([id, a])} />,
    );
    const scroller = getScroller(container);
    const state = installLayout(scroller, [0, 1000, 2000]);
    state.scrollTop = 2400; // scrollHeight 3000 - clientHeight 600
    fireEvent.scroll(scroller);
    await settle();
    expect(seen[seen.length - 1]).toEqual(["t1", null]);
  });

  it("attributes the last position to the thread that was on screen", async () => {
    // 切换线程时旧内容已被替换，靠"离开前最后记住的那次"归属到旧 id。
    const seen: Array<[string, unknown]> = [];
    const list = items();
    const { container, rerender } = render(
      <ChatView items={list} threadId="t1" onRememberView={(id, a) => seen.push([id, a])} />,
    );
    const scroller = getScroller(container);
    const state = installLayout(scroller, [0, 1000, 2000]);
    state.scrollTop = 1200;
    fireEvent.scroll(scroller);
    await settle();
    rerender(<ChatView items={list} threadId="t2" onRememberView={(id, a) => seen.push([id, a])} />);
    const forT1 = seen.filter(([id]) => id === "t1");
    expect(forT1[forT1.length - 1][1]).toEqual({ itemId: "tc1", offset: -200 });
  });
});

describe("ChatView auto-scroll", () => {
  /** jsdom 没有布局引擎：给滚动容器装上可读写的滚动度量。 */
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

  function setup(init: { scrollTop?: number } = {}) {
    const list = items();
    const { container, rerender } = render(<ChatView items={list} threadId="t1" />);
    const scroller = getScroller(container);
    const state = installMetrics(scroller, {
      scrollHeight: 1000,
      clientHeight: 400,
      scrollTop: init.scrollTop ?? 600,
    });
    fireEvent.scroll(scroller);
    return { list, container, rerender, scroller, state };
  }

  it("leaves the reading position alone while the agent streams", () => {
    // 用户上翻历史时，每来一个 delta 都不能把视口拽回底部——那会让用户
    // 在生成期间反复手动上滑，等于无法浏览上面的内容。
    const { list, rerender, state } = setup({ scrollTop: 100 });
    for (let i = 1; i <= 5; i += 1) {
      setText(list, "chunk ".repeat(i));
      state.scrollHeight = 1000 + i * 100; // content grew below
      rerender(<ChatView items={list} threadId="t1" />);
    }
    expect(state.scrollTop).toBe(100);
  });

  it("keeps following the stream while the user is at the bottom", () => {
    const { list, rerender, state } = setup({ scrollTop: 600 });
    setText(list, "hello");
    state.scrollHeight = 1100;
    rerender(<ChatView items={list} threadId="t1" />);
    expect(state.scrollTop).toBe(1100);
  });

  it("keeps following a reply that is no longer the transcript tail", () => {
    // 服务端会在正文之后插入 CoT 块 / 工具卡（`translate.rs` 的 ThinkingBlock
    // 与 ToolCall 两条臂都会走 `item/started`）。此时仍在流式的回答被顶到
    // `length - 2`，它不再是尾部项。旧实现的跟随信号只取「尾部是 agentMessage
    // 时的文本」，于是依赖数组不变、effect 不跑，视口冻住，新增长的全落在可视区
    // 下方——用户看到的就是「回复不出现，切走再切回才看得到」（重挂载会强制贴底）。
    const list: Array<Item | ReasoningItem> = [
      { type: "userMessage", id: "u1", text: "do the thing" },
      { type: "agentMessage", id: "a1", text: "" },
      { type: "reasoning", id: "local-r1", text: "thinking" },
    ];
    const { container, rerender } = render(<ChatView items={list} threadId="t1" textVersion={0} />);
    const scroller = getScroller(container);
    const state = installMetrics(scroller, { scrollHeight: 1000, clientHeight: 400, scrollTop: 600 });
    fireEvent.scroll(scroller);

    for (let i = 1; i <= 3; i += 1) {
      (list[1] as { text: string }).text = "chunk ".repeat(i);
      state.scrollHeight += 100; // content grew below the viewport
      // Only the text counter moves: item count, tail text and structure are all
      // unchanged, which is exactly the live non-tail streaming case.
      rerender(<ChatView items={list} threadId="t1" textVersion={i} />);
    }
    expect(state.scrollTop).toBe(state.scrollHeight);
  });

  it("jumps to a new error banner even when the user scrolled up", () => {
    // 错误横幅是一次性事件，用户必须看到；它不能被「上翻历史」吞掉。
    const { list, rerender, state } = setup({ scrollTop: 100 });
    state.scrollHeight = 1040;
    rerender(<ChatView items={list} threadId="t1" error="boom" />);
    expect(state.scrollTop).toBe(1040);
  });

  it("scrolls to a new compact card even when the user scrolled up", () => {
    // `/compact` 的结果卡是一次性回执：用户主动敲了命令，卡片必须当场可见。
    // 它的 `type` 是 `notice` 而非 `userMessage`，只看 `userMessage` 会把它漏掉，
    // 压缩期间停在原位的用户就看不到这条回执。
    const { list, rerender, state } = setup({ scrollTop: 100 });
    const compact: NoticeItem = {
      type: "notice",
      id: "srv-c1",
      text: "",
      body: { kind: "compact", phase: "running", startedAt: 1000 },
    };
    (list as Array<Item | NoticeItem>).push(compact);
    state.scrollHeight = 1040;
    rerender(<ChatView items={list} threadId="t1" />);
    expect(state.scrollTop).toBe(state.scrollHeight);
  });

  it("opens a thread with history at the newest content", () => {
    // 首次挂载时元素还没有滚动位置（scrollTop 为 0），贴底意图会被读成 false；
    // 打开会话必须仍然落在最新内容上，而不是让用户自己滑到底。
    const proto = HTMLElement.prototype;
    const state = { scrollTop: 0 };
    Object.defineProperty(proto, "scrollHeight", { configurable: true, get: () => 1000 });
    Object.defineProperty(proto, "clientHeight", { configurable: true, get: () => 400 });
    Object.defineProperty(proto, "scrollTop", {
      configurable: true,
      get: () => state.scrollTop,
      set: (v: number) => {
        state.scrollTop = v;
      },
    });
    try {
      render(<ChatView items={items()} threadId="t1" />);
      expect(state.scrollTop).toBe(1000);
    } finally {
      delete (proto as unknown as Record<string, unknown>).scrollHeight;
      delete (proto as unknown as Record<string, unknown>).clientHeight;
      delete (proto as unknown as Record<string, unknown>).scrollTop;
    }
  });

  it("jumps to the newest content when the target thread has no remembered position", () => {
    // 首次进入一条没有记录的会话：仍然落在最新内容上。
    const { list, rerender, state } = setup({ scrollTop: 100 });
    rerender(<ChatView items={list} threadId="t2" anchor={undefined} />);
    expect(state.scrollTop).toBe(1000);
  });

  it("restores the remembered position instead of jumping to the newest content", () => {
    // A → B → A：A 有记录，回来必须停在那条消息上，而不是被拽到底部。
    const list = items();
    const { container, rerender } = render(<ChatView items={list} threadId="t2" />);
    const scroller = getScroller(container);
    const state = installMetrics(scroller, {
      scrollHeight: 3000,
      clientHeight: 400,
      scrollTop: 0,
    });
    const rect = (top: number, height = 0) =>
      ({ top, left: 0, bottom: top + height, right: 0, width: 0, height, x: 0, y: top, toJSON() {} }) as DOMRect;
    scroller.getBoundingClientRect = () => rect(0, 400);
    const rows = Array.from(scroller.querySelectorAll<HTMLElement>("[data-item-id]"));
    const tops = [0, 800, 1600];
    rows.forEach((row, i) => {
      row.getBoundingClientRect = () => rect(tops[i] - state.scrollTop);
    });

    rerender(<ChatView items={list} threadId="t1" anchor={{ itemId: "tc1", offset: -100 }} />);
    // 800 - (-100) = 900
    expect(state.scrollTop).toBe(900);
  });

  it("waits for the transcript before restoring, then anchors the message", () => {
    // 冷会话：切过去的瞬间内容还没到（resume 尚未回包）。此时不能把恢复"用掉"，
    // 否则回包后永远不再对位，用户被留在底部。内容到达时节点是新建的，所以这里
    // 用原型级布局桩，让后建的节点也能量到位置。
    const tops: Record<string, number> = { u1: 0, tc1: 800, a1: 1600 };
    const state = { scrollTop: 0 };
    let scroller: HTMLElement | null = null;
    const rect = (top: number) =>
      ({ top, left: 0, bottom: top, right: 0, width: 0, height: 0, x: 0, y: top, toJSON() {} }) as DOMRect;
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = {
      rect: proto.getBoundingClientRect,
      scrollHeight: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight"),
      clientHeight: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
      scrollTop: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop"),
    };
    proto.getBoundingClientRect = function (this: HTMLElement) {
      if (this === scroller) return rect(0);
      return rect((tops[this.dataset.itemId ?? ""] ?? 0) - state.scrollTop);
    };
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? 3000 : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? 400 : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollTop", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.scrollTop : 0; },
      set(this: HTMLElement, v: number) { if (this === scroller) state.scrollTop = v; },
    });

    try {
      const list = items();
      const { container, rerender } = render(<ChatView items={list} threadId="t2" />);
      scroller = getScroller(container);

      // 切到 t1，内容还在补齐。
      rerender(<ChatView items={[]} threadId="t1" anchor={{ itemId: "tc1", offset: -100 }} syncing />);
      // 内容到达、补齐结束：必须补上恢复（800 - (-100) = 900）。
      rerender(<ChatView items={list} threadId="t1" anchor={{ itemId: "tc1", offset: -100 }} />);
      expect(state.scrollTop).toBe(900);
    } finally {
      proto.getBoundingClientRect = saved.rect;
      for (const [name, desc] of [
        ["scrollHeight", saved.scrollHeight],
        ["clientHeight", saved.clientHeight],
        ["scrollTop", saved.scrollTop],
      ] as const) {
        if (desc) Object.defineProperty(HTMLElement.prototype, name, desc);
        else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[name];
      }
    }
  });

  it("restores after a frame-by-frame replay even though the anchor prop is stable", () => {
    // 生产环境的 `anchorFor()` 返回 Map 里同一个对象：引用恒定。冷会话回放是
    // **分帧**到达的，`anchor` 不会换身份，所以恢复不能只依赖 `anchor` 变化——
    // 必须由"内容到达"驱动，否则永远补不上（实测停在 2424 而非 1200）。
    const tops: Record<string, number> = {};
    const state = { scrollTop: 0, contentH: 0 };
    let scroller: HTMLElement | null = null;
    const ROW = 100;
    const PAD = 12;
    const VIEWPORT = 600;
    const rect = (top: number) =>
      ({ top, left: 0, bottom: top, right: 0, width: 0, height: 0, x: 0, y: top, toJSON() {} }) as DOMRect;
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = {
      rect: proto.getBoundingClientRect,
      sh: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight"),
      ch: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
      st: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop"),
    };
    proto.getBoundingClientRect = function (this: HTMLElement) {
      if (this === scroller) return rect(0);
      return rect(PAD - state.scrollTop + (tops[this.dataset.itemId ?? ""] ?? 0));
    };
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.contentH + PAD * 2 : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? VIEWPORT : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollTop", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.scrollTop : 0; },
      set(this: HTMLElement, v: number) {
        if (this !== scroller) return;
        state.scrollTop = Math.max(0, Math.min(v, state.contentH + PAD * 2 - VIEWPORT));
      },
    });

    try {
      const many = (prefix: string, n: number): Item[] =>
        Array.from({ length: n }, (_, i) => ({ type: "userMessage", id: `${prefix}${i}`, text: "" }));
      const setContent = (list: Item[]) => {
        for (const k of Object.keys(tops)) delete tops[k];
        list.forEach((it, i) => { tops[it.id] = i * ROW; });
        state.contentH = list.length * ROW;
      };
      const A = many("a", 30);
      const B = many("b", 5);
      // 与 `useSessionState` 一致：同一个对象存在 Map 里，读出来引用不变。
      const anchorA = { itemId: "a12", offset: 0 };

      setContent(B);
      const { container, rerender } = render(
        <ChatView items={B} threadId="B" anchor={null} />,
      );
      scroller = getScroller(container);

      // 切回 A：冷，内容还没到，正在补齐。
      rerender(<ChatView items={[]} threadId="A" anchor={anchorA} syncing />);
      // 回放分帧到达（引用始终是 anchorA）。中途某帧可能不含锚点那条。
      for (const n of [10, 20, 30]) {
        const partial = A.slice(0, n);
        setContent(partial);
        rerender(<ChatView items={partial} threadId="A" anchor={anchorA} syncing />);
      }
      // 回放完成。
      setContent(A);
      rerender(<ChatView items={A} threadId="A" anchor={anchorA} />);
      // `offset: 0` = 这条消息顶边贴着视口顶。它的内容坐标是 `py-3`(12) + 1200，
      // 所以恢复出的 scrollTop 是 1212 —— 采集与恢复用的是同一套坐标系，
      // 往返后"顶边在视口顶"这一点必须保持不变。
      expect(state.scrollTop).toBe(1212);
    } finally {
      proto.getBoundingClientRect = saved.rect;
      for (const [name, desc] of [
        ["scrollHeight", saved.sh],
        ["clientHeight", saved.ch],
        ["scrollTop", saved.st],
      ] as const) {
        if (desc) Object.defineProperty(HTMLElement.prototype, name, desc);
        else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[name];
      }
    }
  });

  it("re-anchors when content above the anchor grows after the restore", async () => {
    // 恢复的那一刻图片还没加载完（`BubbleImage` 无 url 时返回 null，高度 0），
    // 图片到达后上方内容变高，锚点那条就被推离了视口顶。恢复不能只做一次
    // 像素写入，必须在锚点行**实际位移**后重新对位。
    const tops: Record<string, number> = {};
    const state = { scrollTop: 0, contentH: 0 };
    let scroller: HTMLElement | null = null;
    const PAD = 12;
    const VIEWPORT = 600;
    const rect = (top: number) =>
      ({ top, left: 0, bottom: top, right: 0, width: 0, height: 0, x: 0, y: top, toJSON() {} }) as DOMRect;
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = {
      rect: proto.getBoundingClientRect,
      sh: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight"),
      ch: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
      st: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop"),
    };
    proto.getBoundingClientRect = function (this: HTMLElement) {
      if (this === scroller) return rect(0);
      return rect(PAD - state.scrollTop + (tops[this.dataset.itemId ?? ""] ?? 0));
    };
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.contentH + PAD * 2 : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? VIEWPORT : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollTop", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.scrollTop : 0; },
      set(this: HTMLElement, v: number) {
        if (this !== scroller) return;
        state.scrollTop = Math.max(0, Math.min(v, state.contentH + PAD * 2 - VIEWPORT));
      },
    });

    try {
      const list: Item[] = Array.from({ length: 20 }, (_, i) => ({
        type: "userMessage" as const,
        id: `a${i}`,
        text: `m${i}`,
      }));
      const ROW = 100;
      const rebuild = (firstRowHeight: number) => {
        for (const k of Object.keys(tops)) delete tops[k];
        tops.a0 = 0;
        for (let i = 1; i < 20; i++) tops[`a${i}`] = firstRowHeight + (i - 1) * ROW;
        state.contentH = firstRowHeight + 19 * ROW;
      };
      rebuild(ROW);

      const anchorA = { itemId: "a10", offset: 0 };
      const { container, rerender } = render(<ChatView items={list} threadId="B" anchor={null} />);
      scroller = getScroller(container);

      rerender(<ChatView items={list} threadId="A" anchor={anchorA} />);
      // 首行图片加载完成：高 100 -> 400，锚点上方多出 300px。
      rebuild(400);
      rerender(<ChatView items={list} threadId="A" anchor={anchorA} />);
      // 布局变化是异步可观测的（ResizeObserver / 轮询兜底），等它跑完。
      await act(async () => { await new Promise((r) => setTimeout(r, 150)); });
      // 锚点行顶边必须仍在视口顶。`a10` 的内容坐标 = py-3(12) + 400 + 9*100
      // = 1312；`offset: 0` 即"顶边贴视口顶"，所以恢复出的 scrollTop 就是 1312。
      expect(state.scrollTop).toBe(1312);
    } finally {
      proto.getBoundingClientRect = saved.rect;
      for (const [name, desc] of [
        ["scrollHeight", saved.sh],
        ["clientHeight", saved.ch],
        ["scrollTop", saved.st],
      ] as const) {
        if (desc) Object.defineProperty(HTMLElement.prototype, name, desc);
        else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[name];
      }
    }
  });

  it("does not mistake its own scrollTop write for the user taking over", async () => {
    // 真实浏览器在**程序化**写入 `scrollTop` 之后也会异步派发 `scroll` 事件。
    // 把它当成"用户接管"，漂移校正从恢复那一刻起就永久失效：锚点上方图片加载
    // 变高后，锚点行被推下去而没人再管（实测停在 1012，应为 1312）。
    const tops: Record<string, number> = {};
    const state = { scrollTop: 0, contentH: 0 };
    let scroller: HTMLElement | null = null;
    const PAD = 12;
    const VIEWPORT = 600;
    const ROW = 100;
    const rect = (top: number) =>
      ({ top, left: 0, bottom: top, right: 0, width: 0, height: 0, x: 0, y: top, toJSON() {} }) as DOMRect;
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = {
      rect: proto.getBoundingClientRect,
      sh: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight"),
      ch: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
      st: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop"),
    };
    proto.getBoundingClientRect = function (this: HTMLElement) {
      if (this === scroller) return rect(0);
      return rect(PAD - state.scrollTop + (tops[this.dataset.itemId ?? ""] ?? 0));
    };
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.contentH + PAD * 2 : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? VIEWPORT : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollTop", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.scrollTop : 0; },
      set(this: HTMLElement, v: number) {
        if (this !== scroller) return;
        state.scrollTop = Math.max(0, Math.min(v, state.contentH + PAD * 2 - VIEWPORT));
        // 浏览器在下一次渲染的 scroll steps 派发，不保证早于 0ms 定时器。
        setTimeout(() => { scroller?.dispatchEvent(new Event("scroll")); }, 16);
      },
    });

    try {
      const list: Item[] = Array.from({ length: 20 }, (_, i) => ({
        type: "userMessage" as const,
        id: `a${i}`,
        text: `m${i}`,
      }));
      const rebuild = (firstRowHeight: number) => {
        for (const k of Object.keys(tops)) delete tops[k];
        tops.a0 = 0;
        for (let i = 1; i < 20; i++) tops[`a${i}`] = firstRowHeight + (i - 1) * ROW;
        state.contentH = firstRowHeight + 19 * ROW;
      };
      rebuild(ROW);

      const anchorA = { itemId: "a10", offset: 0 };
      const { container, rerender } = render(<ChatView items={list} threadId="B" anchor={null} />);
      scroller = getScroller(container);
      rerender(<ChatView items={list} threadId="A" anchor={anchorA} />);
      await act(async () => { await new Promise((r) => setTimeout(r, 30)); });

      rebuild(400);
      rerender(<ChatView items={list} threadId="A" anchor={anchorA} />);
      await act(async () => { await new Promise((r) => setTimeout(r, 200)); });
      expect(state.scrollTop).toBe(PAD + 400 + 9 * ROW);
    } finally {
      proto.getBoundingClientRect = saved.rect;
      for (const [name, desc] of [
        ["scrollHeight", saved.sh],
        ["clientHeight", saved.ch],
        ["scrollTop", saved.st],
      ] as const) {
        if (desc) Object.defineProperty(HTMLElement.prototype, name, desc);
        else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[name];
      }
    }
  });

  it("hands control back to the user once they scroll after a restore", async () => {
    // 漂移校正只能在用户还没动的时候生效；否则用户每滚一下就被拽回去。
    const tops: Record<string, number> = {};
    const state = { scrollTop: 0, contentH: 0 };
    let scroller: HTMLElement | null = null;
    const PAD = 12;
    const VIEWPORT = 600;
    const rect = (top: number) =>
      ({ top, left: 0, bottom: top, right: 0, width: 0, height: 0, x: 0, y: top, toJSON() {} }) as DOMRect;
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = {
      rect: proto.getBoundingClientRect,
      sh: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight"),
      ch: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
      st: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop"),
    };
    proto.getBoundingClientRect = function (this: HTMLElement) {
      if (this === scroller) return rect(0);
      return rect(PAD - state.scrollTop + (tops[this.dataset.itemId ?? ""] ?? 0));
    };
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.contentH + PAD * 2 : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? VIEWPORT : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollTop", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.scrollTop : 0; },
      set(this: HTMLElement, v: number) {
        if (this !== scroller) return;
        state.scrollTop = Math.max(0, Math.min(v, state.contentH + PAD * 2 - VIEWPORT));
      },
    });

    try {
      const list: Item[] = Array.from({ length: 20 }, (_, i) => ({
        type: "userMessage" as const,
        id: `a${i}`,
        text: `m${i}`,
      }));
      const ROW = 100;
      const rebuild = (firstRowHeight: number) => {
        for (const k of Object.keys(tops)) delete tops[k];
        tops.a0 = 0;
        for (let i = 1; i < 20; i++) tops[`a${i}`] = firstRowHeight + (i - 1) * ROW;
        state.contentH = firstRowHeight + 19 * ROW;
      };
      rebuild(ROW);

      const anchorA = { itemId: "a10", offset: 0 };
      const { container, rerender } = render(<ChatView items={list} threadId="B" anchor={null} />);
      scroller = getScroller(container);
      rerender(<ChatView items={list} threadId="A" anchor={anchorA} />);

      // 用户自己往上翻到 500（放弃了原恢复锚点 a10）。
      state.scrollTop = 500;
      fireEvent.scroll(scroller);
      // 接着上方 a0 长高 300px（100 -> 400）：
      // 不能被旧锚点 a10 的偏移拽回 1312，而是按内容坐标系真实位移 +300 补偿到 800，
      // 既 100% 保留用户刚滚出的位置，又让当前正在读的 a5 在屏幕里静止不动。
      rebuild(400);
      rerender(<ChatView items={list} threadId="A" anchor={anchorA} />);
      await act(async () => { await new Promise((r) => setTimeout(r, 150)); });
      expect(state.scrollTop).toBe(800);
    } finally {
      proto.getBoundingClientRect = saved.rect;
      for (const [name, desc] of [
        ["scrollHeight", saved.sh],
        ["clientHeight", saved.ch],
        ["scrollTop", saved.st],
      ] as const) {
        if (desc) Object.defineProperty(HTMLElement.prototype, name, desc);
        else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[name];
      }
    }
  });

  it("falls back to the bottom when the anchored message is gone", () => {
    const list = items();
    const { container, rerender } = render(<ChatView items={list} threadId="t2" />);
    const scroller = getScroller(container);
    const state = installMetrics(scroller, { scrollHeight: 2000, clientHeight: 400, scrollTop: 0 });
    rerender(
      <ChatView
        items={list}
        threadId="t1"
        anchor={{ itemId: "item-that-was-deleted", offset: 0 }}
      />,
    );
    expect(state.scrollTop).toBe(2000);
  });

  it("does not follow new content once a restored position is on screen", () => {
    // 恢复后必须放弃跟随；否则下一条 delta 就把人拽回底部。
    const list = items();
    const { container, rerender } = render(<ChatView items={list} threadId="t2" />);
    const scroller = getScroller(container);
    const state = installMetrics(scroller, { scrollHeight: 3000, clientHeight: 400, scrollTop: 0 });
    const rect = (top: number, height = 0) =>
      ({ top, left: 0, bottom: top + height, right: 0, width: 0, height, x: 0, y: top, toJSON() {} }) as DOMRect;
    scroller.getBoundingClientRect = () => rect(0, 400);
    const rows = Array.from(scroller.querySelectorAll<HTMLElement>("[data-item-id]"));
    const tops = [0, 800, 1600];
    rows.forEach((row, i) => {
      row.getBoundingClientRect = () => rect(tops[i] - state.scrollTop);
    });
    rerender(<ChatView items={list} threadId="t1" anchor={{ itemId: "tc1", offset: -100 }} />);
    expect(state.scrollTop).toBe(900);
    setText(list, "new delta");
    state.scrollHeight = 3400;
    rerender(<ChatView items={list} threadId="t1" anchor={{ itemId: "tc1", offset: -100 }} />);
    expect(state.scrollTop).toBe(900);
  });
  it("resets user takeover when returning to the same thread", async () => {
    const list: Item[] = Array.from({ length: 20 }, (_, i) => ({
      type: "userMessage" as const,
      id: `a${i}`,
      text: `m${i}`,
    }));
    const tops: Record<string, number> = {};
    const state = { scrollTop: 0, contentH: 2000 };
    let scroller: HTMLElement | null = null;
    const rect = (top: number) =>
      ({ top, left: 0, bottom: top, right: 0, width: 0, height: 0, x: 0, y: top, toJSON() {} }) as DOMRect;
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = {
      rect: proto.getBoundingClientRect,
      sh: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight"),
      ch: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
      st: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop"),
    };
    proto.getBoundingClientRect = function (this: HTMLElement) {
      if (this === scroller) return rect(0);
      return rect(12 + (tops[this.dataset.itemId ?? ""] ?? 0) - state.scrollTop);
    };
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.contentH + 24 : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? 600 : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollTop", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.scrollTop : 0; },
      set(this: HTMLElement, value: number) { if (this === scroller) state.scrollTop = value; },
    });

    try {
      tops.a0 = 0;
      for (let i = 1; i < list.length; i++) tops[`a${i}`] = i * 100;
      const anchorA = { itemId: "a10", offset: 0 };
      const { container, rerender } = render(
        <ChatView items={list} threadId="A" anchor={anchorA} />,
      );
      scroller = getScroller(container);
      // A 已恢复，用户主动滚动，随后切 B 再返回 A。
      state.scrollTop = 500;
      fireEvent.scroll(scroller);
      rerender(<ChatView items={list} threadId="B" anchor={null} />);
      rerender(<ChatView items={list} threadId="A" anchor={anchorA} />);
      expect(state.scrollTop).toBe(1012);

      // A 中锚点上方的异步内容变高；用户回到 A 后应重新得到自动校正。
      for (let i = 1; i < list.length; i++) tops[`a${i}`] = i * 100 + 400;
      state.contentH += 400;
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 150)); });
      expect(state.scrollTop).toBe(1412);
    } finally {
      proto.getBoundingClientRect = saved.rect;
      for (const [name, descriptor] of [
        ["scrollHeight", saved.sh],
        ["clientHeight", saved.ch],
        ["scrollTop", saved.st],
      ] as const) {
        if (descriptor) Object.defineProperty(HTMLElement.prototype, name, descriptor);
        else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[name];
      }
    }
  });
});

describe("ChatView keeps reporting 'bottom' while the stream grows", () => {
  beforeEach(() => {
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));
  });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("does not remember an anchor just because content grew before the capture frame", async () => {
    // 真实浏览器里 `scroll` 事件是异步派发的：我们贴底之后内容又长高了，采集那一帧
    // 读到的绝对 gap 早就超过阈值。用当下 gap 判定就会把「仍在底部」记成「在读历史」，
    // 切走再回来时被恢复到一个消息锚点，随后 releaseFollow 让跟随永久停掉。
    const seen: Array<[string, unknown]> = [];
    const list = items();
    const { container } = render(
      <ChatView items={list} threadId="t1" onRememberView={(id, a) => seen.push([id, a])} />,
    );
    const scroller = getScroller(container);
    const state = { scrollTop: 0, scrollHeight: 3000 };
    Object.defineProperty(scroller, "scrollHeight", {
      configurable: true,
      get: () => state.scrollHeight,
    });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 600 });
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => state.scrollTop,
      set: (v: number) => {
        state.scrollTop = v;
      },
    });
    const rect = (top: number, height = 0) =>
      ({ top, left: 0, bottom: top + height, right: 0, width: 0, height, x: 0, y: top, toJSON() {} }) as DOMRect;
    scroller.getBoundingClientRect = () => rect(0, 600);
    Array.from(scroller.querySelectorAll<HTMLElement>("[data-item-id]")).forEach((node, i) => {
      node.getBoundingClientRect = () => rect([0, 1000, 2000][i] - state.scrollTop);
    });

    // 用户仍在底部：scrollTop 是当前最大值 2400。
    state.scrollTop = 2400;
    fireEvent.scroll(scroller);
    // 采集帧还没跑，内容先长高了 800px（流式 delta）。
    state.scrollHeight = 3800;
    await act(async () => {
      await new Promise((r) => setTimeout(r, 5));
    });

    // 视口一行都没动，仍在底部 ⇒ 必须记成 null（贴底），而不是某条消息的锚点。
    expect(seen[seen.length - 1]).toEqual(["t1", null]);
  });
});

describe("transcript windowing", () => {
  /** 建 n 条 agentMessage，id 稳定。 */
  function manyItems(n: number): Item[] {
    return Array.from({ length: n }, (_, i) => ({
      type: "agentMessage",
      id: `m${i}`,
      text: `row ${i}`,
    })) as Item[];
  }

  function renderWith(list: Item[]) {
    return render(
      <ChatView
        items={list}
        threadId="t1"
        structuralVersion={1}
        query=""
        call={() => Promise.reject(new Error("no images"))}
      />,
    );
  }

  it("3000 条会话冷启动只挂载 60 个 item 节点", () => {
    const { container } = renderWith(manyItems(3000));
    expect(container.querySelectorAll("[data-item-id]")).toHaveLength(60);
  });

  it("渲染上下的 spacer，未挂载区间不是真空", () => {
    const { container } = renderWith(manyItems(3000));
    const top = container.querySelector("[data-spacer='top']") as HTMLElement | null;
    const bottom = container.querySelector("[data-spacer='bottom']") as HTMLElement | null;
    expect(top).not.toBeNull();
    expect(bottom).not.toBeNull();
    // 冷启动跟随的是尾部：上方必须撑出 3000-60 条的高度，下方为 0。
    expect(parseFloat(top!.style.height)).toBeGreaterThan(0);
    expect(parseFloat(bottom!.style.height)).toBe(0);
  });

  it("keeps both spacers as aria-hidden scroll placeholders with numeric height", () => {
    // 未挂载区间必须真的占位：上下 spacer 带 `aria-hidden`，且高度来自行数估算。
    const { container } = renderWith(manyItems(3000));
    for (const which of ["top", "bottom"] as const) {
      const spacer = container.querySelector(`[data-spacer='${which}']`) as HTMLElement;
      expect(spacer).not.toBeNull();
      expect(spacer.getAttribute("aria-hidden")).toBe("true");
      expect(Number.isFinite(parseFloat(spacer.style.height))).toBe(true);
    }
  });

  it("尾部那条只渲染一次（HistoryWindow 与 LiveTail 不重复）", () => {
    const { container } = renderWith(manyItems(3000));
    const ids = Array.from(container.querySelectorAll("[data-item-id]")).map((n) =>
      n.getAttribute("data-item-id"),
    );
    expect(ids[ids.length - 1]).toBe("m2999");
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("短会话（少于首屏）全挂且没有重复", () => {
    const { container } = renderWith(manyItems(7));
    const ids = Array.from(container.querySelectorAll("[data-item-id]")).map((n) =>
      n.getAttribute("data-item-id"),
    );
    expect(ids).toEqual(["m0", "m1", "m2", "m3", "m4", "m5", "m6"]);
  });

  it("空会话不崩", () => {
    const { container } = renderWith([]);
    expect(container.querySelectorAll("[data-item-id]")).toHaveLength(0);
  });
});

describe("capture() only measures the mounted window", () => {
  it("3000 条会话单次采集的 getBoundingClientRect 次数不超过挂载区两倍", () => {
    const spy = vi.spyOn(Element.prototype, "getBoundingClientRect");
    const many = Array.from({ length: 3000 }, (_, i) => ({
      type: "agentMessage",
      id: `m${i}`,
      text: `row ${i}`,
    })) as Item[];
    const { container } = render(
      <ChatView items={many} threadId="t1" structuralVersion={1} query="" />,
    );
    const scroller = container.querySelector("[data-thread-id]") as HTMLElement;
    spy.mockClear();
    fireEvent.scroll(scroller);
    // 只挂载 60 条，再加上容器与首尾节点的测量，远小于 3000。
    expect(container.querySelectorAll("[data-item-id]").length).toBe(60);
    expect(spy.mock.calls.length).toBeLessThan(200);
    spy.mockRestore();
  });

  it("挂载区高度写回 HeightBook 后 spacer 跟着收敛（0 高度必须被忽略）", () => {
    // jsdom 的 `getBoundingClientRect().height` 恒为 0，正是「未布局」的真实形状。
    // 若没有 `if (h > 0)` 守卫，这 60 条会被记成 0 高度，中位数塌到 0，spacer
    // 归零 —— 滚动条比例整个失真。
    //
    // 断言必须发生在**一次重渲染之后**：`windowBook.record` 不是 state，写入本身
    // 不触发渲染，spacer 只在下次渲染时才用新中位数重算。所以这里改
    // `structuralVersion` 强制重渲染，否则断言读的还是首次渲染的快照，注入缺陷
    // 也照样通过（已实测：无守卫时本用例曾经是空断言）。
    const many = Array.from({ length: 3000 }, (_, i) => ({
      type: "agentMessage",
      id: `m${i}`,
      text: `row ${i}`,
    })) as Item[];
    const { container, rerender } = render(
      <ChatView items={many} threadId="t1" structuralVersion={1} query="" />,
    );
    rerender(<ChatView items={many} threadId="t1" structuralVersion={2} query="" />);
    const top = container.querySelector("[data-spacer='top']") as HTMLElement;
    // fallback 中位数 40 -> 2940 条未挂载 * 40 = 117600。塌到 0 时会读到 0。
    expect(parseFloat(top.style.height)).toBe(117600);
  });
});

describe("ChatView streaming layout measurement is O(1)", () => {
  it("纯文本流式（仅 textVersion 变化）只对尾部节点调用 getBoundingClientRect", () => {
    const list = Array.from({ length: 8 }, (_, i) => ({
      type: "agentMessage" as const,
      id: `s${i}`,
      text: `row ${i}`,
    })) as Item[];
    const { container, rerender } = render(
      <ChatView items={list} threadId="t-stream" textVersion={0} />,
    );
    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => 1000 });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 400 });
    Object.defineProperty(scroller, "scrollTop", { configurable: true, value: 0, writable: true });
    const rows = Array.from(scroller.querySelectorAll<HTMLElement>("[data-item-id]"));
    expect(rows.length).toBe(8);

    // 逐行实例计数：不依赖原型 spy（前序测试可能留下自有属性覆盖），
    // 只记录「这一帧对哪些挂载行真的量了几何」。
    const measured: string[] = [];
    rows.forEach((row, i) => {
      row.getBoundingClientRect = () => {
        measured.push(row.dataset.itemId ?? "");
        return {
          top: i * 100,
          bottom: i * 100 + 100,
          height: 100,
          width: 600,
          left: 0,
          right: 600,
        } as DOMRect;
      };
    });
    // 容器本身也计数，但它不在挂载行集合里。
    scroller.getBoundingClientRect = () => {
      measured.push("__scroller__");
      return { top: 0, bottom: 400, height: 400, width: 600, left: 0, right: 600 } as DOMRect;
    };

    // 结构与窗口不变，只推进 textVersion（流式 token）。
    (list[7] as { text: string }).text = "row 7 streamed";
    rerender(<ChatView items={list} threadId="t-stream" textVersion={1} />);

    // O(1)：只量尾部那一条，不逐行量挂载区。
    expect(measured).toEqual([rows[rows.length - 1].dataset.itemId]);
  });
});

describe("window change compensates scrollTop", () => {
  /**
   * jsdom 不实现布局，`scrollHeight` 恒为 0，因此这里给滚动容器装一对受控的
   * 几何属性，让补偿逻辑看到「窗口变更前后的真实高度差」。
   *
   * 注意两点，都是 jsdom 特有的：
   * - `scrollTop` 的 setter 必须模拟浏览器的夹取，`useStickToBottom.pin()` 正是
   *   靠 `scrollTop = scrollHeight` 被夹到真正的底部。
   * - 几何只能在 `render` 之后安装，于是组件的第一次 layout effect 会把
   *   `scrollHeight = 0` 记成基线，命中「首帧不补偿」的早退。所以每条用例都要
   *   先做一次窗口变更（高度不变）把基线建立起来，再改高度做真正的断言。
   */
  function installGeometry(
    el: HTMLElement,
    state: { scrollHeight: number; clientHeight: number; scrollTop: number },
  ) {
    Object.defineProperty(el, "scrollHeight", { get: () => state.scrollHeight, configurable: true });
    Object.defineProperty(el, "clientHeight", { get: () => state.clientHeight, configurable: true });
    Object.defineProperty(el, "scrollTop", {
      get: () => state.scrollTop,
      set: (v: number) => {
        const max = Math.max(0, state.scrollHeight - state.clientHeight);
        state.scrollTop = Math.min(Math.max(0, v), max);
      },
      configurable: true,
    });
    return state;
  }

  const rows = (from: number, to: number, sink: Item[]) => {
    for (let i = from; i < to; i += 1) {
      sink.push({ type: "agentMessage", id: `m${i}`, text: `row ${i}` } as Item);
    }
    return sink;
  };

  it("区间变化时补偿 scrollTop（跟随中则重新贴底）", () => {
    const many = rows(0, 3000, []);
    const { container, rerender } = render(
      <ChatView items={many} threadId="t1" structuralVersion={1} query="" />,
    );
    const scroller = container.querySelector("[data-thread-id]") as HTMLElement;
    const geo = installGeometry(scroller, { scrollHeight: 10_000, clientHeight: 800, scrollTop: 5_000 });

    // 建立基线（高度不变，差值 0，不写位置），且顺带把窗口挪一次。
    rerender(<ChatView items={rows(3000, 3060, [...many])} threadId="t1" structuralVersion={2} query="" />);
    const after = rows(3060, 3120, rows(3000, 3060, [...many]));

    // 真正的窗口变更：上方多挂一页，内容 10000 -> 14000。
    geo.scrollHeight = 14_000;
    rerender(<ChatView items={after} threadId="t1" structuralVersion={3} query="" />);

    // 跟随中：视口必须落到新底部 = 14000 - 800，而不是留在 5000。
    expect(geo.scrollTop).toBe(13_200);
  });

  it("非跟随（用户在读历史）时按锚点行的真实位移纠正，而不是贴底", () => {
    // Spec §4.4 第 3、4 条：每次布局提交维护上一份几何；布局变化后按**该消息的
    // 实际坐标**恢复，不把整体 `scrollHeight` 差都解释为「在上方新增」。
    //
    // 旧断言的形状（5000 + 4000 = 9000）正是被禁止的：4000 里有多少长在视口上方
    // 它并不知道。这里给出可判别的三种结果：
    //   贴底            -> 13224
    //   整体高度差      -> 9000
    //   锚点行的真实位移 -> 5300   ← 唯一正确
    const PAD = 12;
    const VIEWPORT = 800;
    const COUNT = 100;
    const ROW = 100;
    const tops: Record<string, number> = {};
    let contentH = COUNT * ROW;
    const state = { scrollTop: 5_000 };
    let scroller: HTMLElement | null = null;
    const rect = (top: number) =>
      ({ top, left: 0, bottom: top, right: 0, width: 0, height: 0, x: 0, y: top, toJSON() {} }) as DOMRect;
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = {
      rect: proto.getBoundingClientRect,
      sh: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight"),
      ch: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
      st: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop"),
    };
    proto.getBoundingClientRect = function (this: HTMLElement) {
      // 容器按**属性**识别而不是按引用：首次渲染时 `scroller` 变量还没赋值，
      // 按引用判断会走另一条分支，坐标基线凭空差一个容器 padding。
      if (this.hasAttribute("data-thread-id")) return rect(0);
      return rect(PAD - state.scrollTop + (tops[this.dataset.itemId ?? ""] ?? 0));
    };
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? contentH + PAD * 2 : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? VIEWPORT : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollTop", {
      configurable: true,
      get(this: HTMLElement) { return this === scroller ? state.scrollTop : 0; },
      set(this: HTMLElement, v: number) {
        if (this !== scroller) return;
        state.scrollTop = Math.max(0, Math.min(v, contentH + PAD * 2 - VIEWPORT));
      },
    });

    // 只有「上方长了多少」会平移挂载行；下方增长只抬高总高度。`mounted` 是给
    // **全部**行的坐标，与实际挂载区一致，避免拿未挂载行冒充锚点。
    const layoutRows = (aboveExtra: number, belowExtra: number) => {
      for (const k of Object.keys(tops)) delete tops[k];
      for (let i = 0; i < COUNT; i += 1) tops[`m${i}`] = aboveExtra + i * ROW;
      contentH = COUNT * ROW + aboveExtra + belowExtra;
    };

    try {
      layoutRows(0, 0);
      const list = rows(0, COUNT, []);
      const { container, rerender } = render(
        <ChatView items={list} threadId="t1" structuralVersion={1} query="" />,
      );
      scroller = container.querySelector("[data-thread-id]") as HTMLElement;
      // 用户上翻到历史（两次 scroll 事件才判定上翻）。
      state.scrollTop = 6_000;
      fireEvent.scroll(scroller);
      state.scrollTop = 5_000;
      fireEvent.scroll(scroller);
      // 上方长 300、下方长 3700：总量 10000 -> 14000。
      layoutRows(300, 3_700);
      rerender(<ChatView items={list} threadId="t1" structuralVersion={2} query="" />);

      expect(state.scrollTop).toBe(5_300);
      expect(state.scrollTop).not.toBe(13_224);
      expect(state.scrollTop).not.toBe(9_000);
    } finally {
      proto.getBoundingClientRect = saved.rect;
      for (const [name, desc] of [
        ["scrollHeight", saved.sh],
        ["clientHeight", saved.ch],
        ["scrollTop", saved.st],
      ] as const) {
        if (desc) Object.defineProperty(HTMLElement.prototype, name, desc);
        else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[name];
      }
    }
  });
});

describe("anchor restore with windowing", () => {
  const threeThousand = () =>
    Array.from({ length: 3000 }, (_, i) => ({
      type: "agentMessage",
      id: `m${i}`,
      text: `row ${i}`,
    })) as Item[];

  const mountedIds = (container: HTMLElement) =>
    Array.from(container.querySelectorAll("[data-item-id]")).map((n) =>
      n.getAttribute("data-item-id"),
    );

  it("锚点在未挂载区间时先开窗把它挂出来，而不是跳到底部", async () => {
    // 窗口化后首屏只有末尾 60 条，`m500` 不在 DOM 里。按 DOM 查找会找不到，
    // 旧逻辑据此判定「锚点真的没了」并跳到底部——这就是要消除的退化。
    const { container } = render(
      <ChatView
        items={threeThousand()}
        threadId="t1"
        structuralVersion={1}
        query=""
        anchor={{ itemId: "m500", offset: 0 }}
      />,
    );
    // 开窗走 rAF（hook 的 recompute 每帧最多一次），必须等它落地。
    await waitFor(() => expect(mountedIds(container)).toContain("m500"));
    // 开窗而不是全量挂载：锚点周围一页 + buffer，总数远小于 3000。
    expect(mountedIds(container).length).toBeLessThan(1000);
  });

  it("开窗恢复后，锚点上方内容变高仍会被重新对位", async () => {
    // 长会话里锚点通常不在首屏挂载区，恢复要先用 `requestFocus` 开窗，锚点行
    // 才挂得上。`heldAnchor` 因此是在**窗口变更之后**那个 commit 才被写下的；
    // 漂移校正的 effect 若只依赖 threadId/items.length，就会在
    // 「heldAnchor 还是 null」的那个 commit 里早退、从此再也建不起观察者——
    // 位置写对了，但锚点上方图片加载变高后再没人校正（实测停在 1012，应为 1312）。
    // 这条用例刻意用 300 条、锚点在中段，强制走开窗路径。
    const tops: Record<string, number> = {};
    const state = { scrollTop: 0, contentH: 0 };
    let scroller: HTMLElement | null = null;
    const PAD = 12;
    const VIEWPORT = 600;
    const ROW = 100;
    const N = 300;
    const rect = (top: number) =>
      ({ top, left: 0, bottom: top, right: 0, width: 0, height: 0, x: 0, y: top, toJSON() {} }) as DOMRect;
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = {
      rect: proto.getBoundingClientRect,
      sh: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight"),
      ch: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
      st: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop"),
    };
    proto.getBoundingClientRect = function (this: HTMLElement) {
      if (this === scroller) return rect(0);
      return rect(PAD - state.scrollTop + (tops[this.dataset.itemId ?? ""] ?? 0));
    };
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get(this: HTMLElement) {
        return this === scroller ? state.contentH + PAD * 2 : 0;
      },
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get(this: HTMLElement) {
        return this === scroller ? VIEWPORT : 0;
      },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollTop", {
      configurable: true,
      get(this: HTMLElement) {
        return this === scroller ? state.scrollTop : 0;
      },
      set(this: HTMLElement, v: number) {
        if (this !== scroller) return;
        state.scrollTop = Math.max(0, Math.min(v, state.contentH + PAD * 2 - VIEWPORT));
      },
    });

    try {
      const list: Item[] = Array.from({ length: N }, (_, i) => ({
        type: "userMessage" as const,
        id: `a${i}`,
        text: `m${i}`,
      }));
      const rebuild = (firstRowHeight: number) => {
        for (const k of Object.keys(tops)) delete tops[k];
        tops.a0 = 0;
        for (let i = 1; i < N; i++) tops[`a${i}`] = firstRowHeight + (i - 1) * ROW;
        state.contentH = firstRowHeight + (N - 1) * ROW;
      };
      rebuild(ROW);

      const anchorA = { itemId: "a10", offset: 0 };
      const { container, rerender } = render(
        <ChatView items={list} threadId="B" anchor={null} />,
      );
      scroller = getScroller(container);

      rerender(<ChatView items={list} threadId="A" anchor={anchorA} />);
      // 开窗走 rAF，锚点行在下一个 commit 才挂上，再等挂载后 effect 对位。
      await act(async () => {
        await new Promise((r) => setTimeout(r, 200));
      });
      // a10 的内容坐标 = py-3(12) + 10*100 = 1012；offset 0 即顶边贴视口顶。
      expect(state.scrollTop).toBe(PAD + 10 * ROW);

      // 上方图片到达：a0 从 100 变 400，锚点被推下 300px。
      rebuild(400);
      rerender(<ChatView items={list} threadId="A" anchor={anchorA} />);
      await act(async () => {
        await new Promise((r) => setTimeout(r, 400));
      });
      expect(state.scrollTop).toBe(PAD + 400 + 9 * ROW);
    } finally {
      proto.getBoundingClientRect = saved.rect;
      for (const [name, desc] of [
        ["scrollHeight", saved.sh],
        ["clientHeight", saved.ch],
        ["scrollTop", saved.st],
      ] as const) {
        if (desc) Object.defineProperty(HTMLElement.prototype, name, desc);
        else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[name];
      }
    }
  });

  it("切换会话时窗口必须回到尾部首屏（ChatView 必须把 threadId 传给窗口 hook）", async () => {
    // `useTranscriptWindow` 自己按 threadId 隔离窗口并不够：`ChatView` 若忘了把
    // `threadId` 传下去，hook 收到的永远是 undefined，隔离逻辑就永远不触发，
    // 而 hook 层的单测会自己传 threadId，照样全绿——这里才是接线的那道护栏。
    //
    // 真实浏览器实测（两条等长的 1024 条会话）：在 A 里上翻到历史中间后切到 B，
    // B 直接落在 A 的中间区间，用户看不到最新内容。
    const ROW = 40; // 与 `createHeightBook` 的 fallback 中位数一致，spacer 不随测量漂移
    const VIEWPORT = 600;
    const PAD = 12; // 容器 py-3
    const state = { scrollTop: 0, scroller: null as HTMLElement | null };
    const rect = (top: number, height: number) =>
      ({ top, left: 0, bottom: top + height, right: 0, width: 0, height, x: 0, y: top, toJSON() {} }) as DOMRect;
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = {
      rect: proto.getBoundingClientRect,
      sh: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight"),
      ch: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
      st: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop"),
    };
    const spacerOf = (which: string) =>
      parseFloat(
        (document.querySelector(`[data-spacer='${which}']`) as HTMLElement | null)?.style.height ??
          "0",
      ) || 0;
    // 挂载区的真实几何：内容坐标 = 上方占位 + 行序号 * 行高。
    proto.getBoundingClientRect = function (this: HTMLElement) {
      if (this === state.scroller) return rect(0, VIEWPORT);
      const rows = Array.from(document.querySelectorAll("[data-item-id]"));
      const index = rows.indexOf(this);
      if (index < 0) return rect(0, 0);
      return rect(spacerOf("top") + PAD + index * ROW - state.scrollTop, ROW);
    };
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get(this: HTMLElement) {
        if (this !== state.scroller) return 0;
        const rows = document.querySelectorAll("[data-item-id]").length;
        return spacerOf("top") + spacerOf("bottom") + rows * ROW + PAD * 2;
      },
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get(this: HTMLElement) {
        return this === state.scroller ? VIEWPORT : 0;
      },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollTop", {
      configurable: true,
      get(this: HTMLElement) {
        return this === state.scroller ? state.scrollTop : 0;
      },
      set(this: HTMLElement, v: number) {
        if (this !== state.scroller) return;
        const rows = document.querySelectorAll("[data-item-id]").length;
        const max = spacerOf("top") + spacerOf("bottom") + rows * ROW + PAD * 2 - VIEWPORT;
        state.scrollTop = Math.max(0, Math.min(v, max));
      },
    });

    try {
      const makeSession = (prefix: string) =>
        Array.from({ length: 300 }, (_, i) => ({
          type: "userMessage" as const,
          id: `${prefix}${i}`,
          text: `${prefix} row ${i}`,
        })) as Item[];
      const listA = makeSession("a");
      const listB = makeSession("b");
      const mounted = (container: HTMLElement) =>
        Array.from(container.querySelectorAll("[data-item-id]")).map(
          (n) => n.getAttribute("data-item-id"),
        );

      const { container, rerender } = render(<ChatView items={listA} threadId="A" anchor={null} />);
      state.scroller = getScroller(container);
      await act(async () => {
        await new Promise((r) => setTimeout(r, 100));
      });
      expect(mounted(container)).toHaveLength(60);
      expect(mounted(container)[mounted(container).length - 1]).toBe("a299");

      // 滚到「挂载区顶边贴住视口顶」：这会触发向上分页一页（`pageSize`）。
      state.scrollTop = spacerOf("top") + PAD;
      await act(async () => {
        state.scroller!.dispatchEvent(new Event("scroll"));
        await new Promise((r) => setTimeout(r, 200));
      });
      const paged = mounted(container).length;
      expect(paged).toBeGreaterThan(60);

      // 换会话：必须回到 B 自己的尾部首屏，而不是继承 A 的这一窗。
      rerender(<ChatView items={listB} threadId="B" anchor={null} />);
      await act(async () => {
        await new Promise((r) => setTimeout(r, 200));
      });
      expect(mounted(container)).toHaveLength(60);
      expect(mounted(container)[mounted(container).length - 1]).toBe("b299");
    } finally {
      proto.getBoundingClientRect = saved.rect;
      for (const [name, desc] of [
        ["scrollHeight", saved.sh],
        ["clientHeight", saved.ch],
        ["scrollTop", saved.st],
      ] as const) {
        if (desc) Object.defineProperty(HTMLElement.prototype, name, desc);
        else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[name];
      }
    }
  });

  it("锚点确实不存在时回退到底部（渲染最后一条）", () => {
    // 与上一条对照：index === -1 是「真的没了」，必须仍然贴底，不能为了
    // 开窗而停在一个无意义的像素上。
    const { container } = render(
      <ChatView
        items={threeThousand()}
        threadId="t1"
        structuralVersion={1}
        query=""
        anchor={{ itemId: "gone", offset: 0 }}
      />,
    );
    expect(mountedIds(container)).toContain("m2999");
  });
});

describe("ChatView requestFocus for an in-window target", () => {
  it("scrolls to an already-mounted item with a top offset of 12px and releases follow", async () => {
    // 回归：目标条号已落在当前挂载窗口 `[win.start, win.end)` 内时，
    // `windowApi.requestFocus` 算出的窗口区间不变，消费 `pendingJumpRef` 的
    // effect 不会重跑——旧实现点了没有任何滚动反应（且不释放贴底跟随）。
    // 现在必须当场 `requestRestore({ offset: 12 })` + `planLayout()`。
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));

    const PAD = 12; // 容器 py-3
    const ROW = 100;
    const VIEWPORT = 400;
    const list = Array.from({ length: 10 }, (_, i) => ({
      type: "userMessage" as const,
      id: `user-t${i}`,
      text: `turn ${i}`,
    })) as Item[];
    const state = { scrollTop: 0, contentH: list.length * ROW };
    const windowApiRef: { current: TranscriptWindowApi | null } = { current: null };
    const rect = (top: number, height = 0) =>
      ({
        top,
        left: 0,
        bottom: top + height,
        right: 0,
        width: 0,
        height,
        x: 0,
        y: top,
        toJSON: () => {},
      }) as DOMRect;

    try {
      const { container, rerender } = render(
        <ChatView
          items={list}
          error={null}
          threadId="t-in-window"
          windowApiRef={windowApiRef}
        />,
      );
      const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
      Object.defineProperty(scroller, "scrollHeight", {
        configurable: true,
        get: () => state.contentH + PAD * 2,
      });
      Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => VIEWPORT });
      Object.defineProperty(scroller, "scrollTop", {
        configurable: true,
        get: () => state.scrollTop,
        set: (v: number) => {
          state.scrollTop = Math.max(0, Math.min(v, state.contentH + PAD * 2 - VIEWPORT));
        },
      });
      scroller.getBoundingClientRect = () => rect(0, VIEWPORT);
      const rows = Array.from(scroller.querySelectorAll<HTMLElement>("[data-item-id]"));
      // 短会话全挂载：10 条都在 DOM 里。
      expect(rows.map((n) => n.dataset.itemId)).toEqual(list.map((it) => it.id));
      rows.forEach((row, idx) => {
        row.getBoundingClientRect = () => rect(PAD + idx * ROW - state.scrollTop, ROW);
      });

      // 让首帧的 rAF 驱动窗口与贴底落定：短会话全挂载且处于贴底跟随态。
      await act(async () => {
        await new Promise((r) => setTimeout(r, 20));
      });
      expect(windowApiRef.current).not.toBeNull();
      expect(state.scrollTop).toBe(list.length * ROW + PAD * 2 - VIEWPORT);

      act(() => {
        windowApiRef.current?.requestFocus({ index: 2, before: 20, after: 60 });
      });

      // 目标行内容坐标 = py-3(12) + 2 * 100 = 212；offset 12 → scrollTop 200。
      expect(state.scrollTop).toBe(PAD + 2 * ROW - 12);
      // 该行顶边留在离视口顶 12px 的呼吸间距上，而不是贴死视口顶。
      expect(rows[2].getBoundingClientRect().top).toBe(12);

      // 跟随已释放：内容继续变高时不能把视口拽回底部。
      state.contentH += 300;
      await act(async () => {
        rerender(
          <ChatView
            items={list}
            error={null}
            threadId="t-in-window"
            textVersion={1}
            windowApiRef={windowApiRef}
          />,
        );
        await new Promise((r) => setTimeout(r, 20));
      });
      expect(state.scrollTop).toBe(PAD + 2 * ROW - 12);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("active search hit is marked in the mounted window", () => {
  it("给当前命中的那一个 mark 打 data-search-active", () => {
    // CSS 靠这个属性把「当前命中」画得比其余命中更实。窗口化后当前命中可能
    // 根本未挂载，但已挂载时必须标上，否则用户看不出自己在第几个。
    // 用 userMessage：它走真实的 `HighlightText`，会产出真 `mark`。
    // agentMessage 在本测试文件里被 mock 成纯 div，没有 mark 可标。
    const items = [
      { type: "userMessage", id: "a", text: "needle one" },
      { type: "userMessage", id: "b", text: "needle two" },
    ] as Item[];
    const { container } = render(
      <ChatView
        items={items}
        threadId="t1"
        query="needle"
        activeHit={{ itemId: "b", offset: 0 }}
      />,
    );
    const marked = Array.from(container.querySelectorAll("[data-search-active]")).map(
      (n) => n.textContent,
    );
    expect(marked).toEqual(["needle"]);
    // 被标的是 id=b 那一行里的 mark，不是第一条。
    const rowB = Array.from(container.querySelectorAll("[data-item-id]")).find(
      (n) => n.getAttribute("data-item-id") === "b",
    );
    expect(rowB?.querySelector("[data-search-active]")).not.toBeNull();
  });
});

describe("ChatView load-older banner (stage 2)", () => {
  /**
   * jsdom 没有布局：滚动容器需要一个**可写**的 `scrollTop`（布局协调器会写它），
   * 以及真实的 `scrollHeight`/`clientHeight`。只给 getter 会让 `planLayout` 的
   * 写入抛错——这正是本文件别处用 get/set 成对桩的原因。
   */
  function installBannerLayout(container: HTMLElement, scrollTop: number): HTMLElement {
    const scroller = container.querySelector("[data-transcript-scroller]") as HTMLElement;
    const state = { scrollTop };
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => 3000 });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 600 });
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => state.scrollTop,
      set: (v: number) => {
        state.scrollTop = v;
      },
    });
    scroller.getBoundingClientRect = () =>
      ({ top: 0, left: 0, bottom: 600, right: 0, width: 0, height: 600, x: 0, y: 0, toJSON() {} }) as DOMRect;
    return scroller;
  }

  // 分页状态由 `App.tsx` 的 `ThreadView` 拥有，`ChatView` 只负责呈现与触发。
  // 这套用例钉住三件事：入口必须可点（短内容/未触发滚动时的手动兜底）、
  // 加载中不得重复触发（否则一次上翻会打出多个 `thread/readItems`）、
  // 三个标志全假时**一个节点都不多**（桌面端零视觉变化）。

  it("renders the manual entry and calls onLoadOlder when clicked", () => {
    const onLoadOlder = vi.fn();
    render(<ChatView items={items()} threadId="t1" hasOlder onLoadOlder={onLoadOlder} />);
    const button = screen.getByRole("button", { name: "加载更早消息" });
    fireEvent.click(button);
    expect(onLoadOlder).toHaveBeenCalledTimes(1);
  });

  it("shows the loading state and never re-triggers while loading", async () => {
    const onLoadOlder = vi.fn();
    const list = items();
    const { container } = render(
      <ChatView
        items={list}
        threadId="t1"
        hasOlder
        loadingOlder
        onLoadOlder={onLoadOlder}
      />,
    );
    expect(screen.getByText("正在加载更早消息…")).toBeTruthy();
    // 加载中的状态条不是按钮：没有可点的入口。
    expect(screen.queryByRole("button", { name: "加载更早消息" })).toBeNull();

    // 已经到达最头部（窗口 start === 0）并滚到顶，也不得再次触发。
    const scroller = installBannerLayout(container, 0);
    fireEvent.scroll(scroller);
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
    expect(onLoadOlder).not.toHaveBeenCalled();
  });

  it("renders the error text with a retry button that re-triggers", () => {
    const onLoadOlder = vi.fn();
    render(
      <ChatView
        items={items()}
        threadId="t1"
        hasOlder
        olderError="网络中断"
        onLoadOlder={onLoadOlder}
      />,
    );
    expect(screen.getByText(/网络中断/)).toBeTruthy();
    const retry = screen.getByRole("button", { name: "重试" });
    fireEvent.click(retry);
    expect(onLoadOlder).toHaveBeenCalledTimes(1);
  });

  it("renders no banner at all when there is nothing older to load", () => {
    // 桌面端 / 已加载完整会话：零视觉变化是这里唯一的判据。
    const { container } = render(<ChatView items={items()} threadId="t1" />);
    expect(screen.queryByText("正在加载更早消息…")).toBeNull();
    expect(screen.queryByText("加载更早消息")).toBeNull();
    expect(screen.queryByText("重试")).toBeNull();
    // 状态条本身带 stable 标记，一个都不该出现。
    expect(container.querySelectorAll("[data-load-older-banner]").length).toBe(0);
  });

  it("auto-triggers when the window is at the head and scrolled to the top", async () => {
    // 窗口已在最头部（条目数少于一屏时 `win.start === 0`）且用户滚到顶部：
    // 无需点击，自动补拉更早历史。
    const onLoadOlder = vi.fn();
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));
    try {
      const { container } = render(
        <ChatView items={items()} threadId="t1" hasOlder onLoadOlder={onLoadOlder} />,
      );
      const scroller = installBannerLayout(container, 0);
      fireEvent.scroll(scroller);
      await act(async () => {
        await new Promise((r) => setTimeout(r, 10));
      });
      expect(onLoadOlder).toHaveBeenCalledTimes(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("does not auto-trigger when the reader is below the top", async () => {
    const onLoadOlder = vi.fn();
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));
    try {
      const { container } = render(
        <ChatView items={items()} threadId="t1" hasOlder onLoadOlder={onLoadOlder} />,
      );
      const scroller = installBannerLayout(container, 4000);
      fireEvent.scroll(scroller);
      await act(async () => {
        await new Promise((r) => setTimeout(r, 10));
      });
      expect(onLoadOlder).not.toHaveBeenCalled();
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("ChatView centered content column", () => {
  it("keeps the transcript content inside the scroller with spacers and rows", () => {
    const { container } = render(
      <ChatView
        items={[
          { type: "userMessage", id: "u1", text: "hello" },
          { type: "agentMessage", id: "a1", text: "world" },
        ]}
        threadId="t-center"
      />,
    );

    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]");
    const content = container.querySelector<HTMLElement>("[data-transcript-content]");
    expect(scroller).not.toBeNull();
    expect(content).not.toBeNull();
    expect(content!.parentElement).toBe(scroller);

    // Spacers and message rows live inside the centered column.
    expect(content!.querySelector('[data-spacer="top"]')).not.toBeNull();
    expect(content!.querySelector('[data-spacer="bottom"]')).not.toBeNull();
    expect(content!.querySelector('[data-item-id="u1"]')).not.toBeNull();
    expect(content!.querySelector('[data-item-id="a1"]')).not.toBeNull();
  });
});

describe("collapsibleTurnProcess experimental mode", () => {
  type AnyItem = Item | NoticeItem | ReasoningItem;

  /** 一轮带过程的对话：用户请求 + 思考 + 工具调用 + 中间播报 + 最终报告。 */
  function processTurn(): AnyItem[] {
    return [
      { type: "userMessage", id: "user-t1", text: "重构这个模块" },
      { type: "thinking", id: "th1", text: "先看看依赖关系", redacted: false },
      {
        type: "toolCall",
        id: "tc1",
        call_id: "c1",
        name: "bash",
        input: { cmd: "ls" },
        status: "completed",
        result: "ok",
      },
      { type: "agentMessage", id: "mid1", text: "先做一半，中间进度播报" },
      { type: "agentMessage", id: "final1", text: "最终报告：全部完成" },
    ] as AnyItem[];
  }

  const foldOf = (container: HTMLElement, groupKey: string): HTMLElement | null =>
    container.querySelector<HTMLElement>(`[data-turn-process-fold="${groupKey}"]`);
  const mountedIds = (container: HTMLElement) =>
    Array.from(container.querySelectorAll<HTMLElement>("[data-item-id]")).map(
      (n) => n.getAttribute("data-item-id"),
    );

  it("flag off (default) renders legacy flat transcript with zero TurnProcessFold nodes", () => {
    const list = processTurn();
    const { container } = render(<ChatView items={list} threadId="t1" />);
    expect(container.querySelectorAll("[data-turn-process-fold]").length).toBe(0);
    // 与主线完全一致：全部条目平铺，绝对下标连续。
    expect(mountedIds(container)).toEqual(["user-t1", "th1", "tc1", "mid1", "final1"]);
    const indices = Array.from(container.querySelectorAll<HTMLElement>("[data-item-index]")).map(
      (n) => n.getAttribute("data-item-index"),
    );
    expect(indices).toEqual(["0", "1", "2", "3", "4"]);

    // 显式 `false` 也是一样：不渲染折叠区，不新增任何节点。
    const explicit = render(
      <ChatView
        items={list}
        threadId="t1"
        collapsibleTurnProcess={false}
        turnActive={false}
        turnTimings={new Map([["t1", { turnId: "t1", startedAt: 0, durationMs: 92_000 }]])}
      />,
    );
    expect(explicit.container.querySelectorAll("[data-turn-process-fold]").length).toBe(0);
    expect(mountedIds(explicit.container)).toEqual(["user-t1", "th1", "tc1", "mid1", "final1"]);
  });

  it("active turn expands process items and auto-collapses when turn finishes", () => {
    const list = processTurn();
    const { container, rerender } = render(
      <ChatView
        items={list}
        threadId="t1"
        collapsibleTurnProcess
        turnActive
        activeTurnId="t1"
        turnTimings={new Map([["t1", { turnId: "t1", startedAt: 1_700_000_000_000 }]])}
      />,
    );

    // 进行中：折叠区展开，思考块与工具卡可见；全部过程项都归入过程区（连同
    // 那条中间播报——进行中尚不知道哪条是最终报告）。
    const fold = foldOf(container, "user-t1");
    expect(fold).not.toBeNull();
    expect(fold!.getAttribute("data-collapsed")).toBe("false");
    expect(fold!.querySelectorAll("[data-item-id]").length).toBe(4);
    expect(mountedIds(container)).toEqual(["user-t1", "th1", "tc1", "mid1", "final1"]);
    expect(fold!.querySelector('[data-item-id="th1"]')).not.toBeNull();
    expect(fold!.querySelector('[data-item-id="tc1"]')).not.toBeNull();
    expect(screen.getByTestId("tool").textContent).toBe("bash");
    // 折叠外壳本身不得输出三件行属性（唯一来源仍是 ChatItem）。
    expect(fold!.hasAttribute("data-item-id")).toBe(false);
    expect(fold!.hasAttribute("data-item-index")).toBe(false);
    expect(fold!.hasAttribute("data-transcript-region")).toBe(false);
    // 用户气泡不进折叠区。
    expect(fold!.querySelector('[data-item-id="user-t1"]')).toBeNull();
    expect(container.querySelector('[data-item-id="user-t1"]')).not.toBeNull();

    // 回合结束：自动折叠；工具卡/思考块不再挂载；耗时出现在折叠栏；用户气泡与
    // 最终报告清晰可见。
    rerender(
      <ChatView
        items={list}
        threadId="t1"
        collapsibleTurnProcess
        turnActive={false}
        turnTimings={
          new Map([
            [
              "t1",
              { turnId: "t1", startedAt: 1_700_000_000_000, durationMs: 92_000 },
            ],
          ])
        }
      />,
    );
    const settled = foldOf(container, "user-t1");
    expect(settled).not.toBeNull();
    expect(settled!.getAttribute("data-collapsed")).toBe("true");
    // 过程项（思考 / 工具卡 / 中间播报）不再挂载。
    expect(settled!.querySelectorAll("[data-item-id]").length).toBe(0);
    expect(mountedIds(container)).toEqual(["user-t1", "final1"]);
    expect(screen.queryByTestId("tool")).toBeNull();
    // 折叠栏显示本轮开发耗时（92s）。
    expect(settled!.textContent).toContain("已完成开发工作 · 耗时 1 分 32 秒");
    expect(screen.getByText("最终报告：全部完成")).toBeTruthy();
    expect(screen.getByText("重构这个模块")).toBeTruthy();

    // 点击折叠栏标题展开：完整过程项重新挂载。
    const toggle = settled!.querySelector<HTMLButtonElement>("button[aria-expanded]");
    expect(toggle).not.toBeNull();
    fireEvent.click(toggle!);
    const expanded = foldOf(container, "user-t1");
    expect(expanded!.getAttribute("data-collapsed")).toBe("false");
    expect(mountedIds(container)).toEqual(["user-t1", "th1", "tc1", "mid1", "final1"]);
    expect(screen.getByTestId("tool").textContent).toBe("bash");
    // 展开后最终报告仍在折叠区之外（只渲染一次，不重复）。
    expect(container.querySelectorAll('[data-item-id="final1"]').length).toBe(1);

    // 再次点击收起。
    fireEvent.click(foldOf(container, "user-t1")!.querySelector<HTMLButtonElement>("button[aria-expanded]")!);
    expect(foldOf(container, "user-t1")!.getAttribute("data-collapsed")).toBe("true");
    expect(mountedIds(container)).toEqual(["user-t1", "final1"]);
  });

  it("simple single-reply turn without process items renders no fold chrome", () => {
    const list: AnyItem[] = [
      { type: "userMessage", id: "user-t2", text: "你好" },
      { type: "agentMessage", id: "a2", text: "你好，有什么可以帮你？" },
    ] as AnyItem[];
    const { container } = render(
      <ChatView items={list} threadId="t1" collapsibleTurnProcess turnActive={false} />,
    );
    expect(container.querySelectorAll("[data-turn-process-fold]").length).toBe(0);
    // 两条都平铺可见，无多余节点。
    expect(mountedIds(container)).toEqual(["user-t2", "a2"]);
    expect(screen.getByText("你好")).toBeTruthy();
    expect(screen.getByText("你好，有什么可以帮你？")).toBeTruthy();
  });

  it("activeHit inside collapsed process auto-expands that turn fold", async () => {
    // 被折叠的中间播报：已完结回合里 `mid1` 落在 `processIndices`（中间 agentMessage），
    // 搜索命中它时应自动展开该回合并给目标 mark 打 `data-search-active`。
    const list = processTurn();
    const { container, rerender } = render(
      <ChatView
        items={list}
        threadId="t1"
        collapsibleTurnProcess
        turnActive={false}
        query="播报"
        activeHit={{ itemId: "mid1", offset: 0 }}
      />,
    );

    // 自动展开后目标过程项挂载并标亮当前命中。
    await waitFor(() =>
      expect(foldOf(container, "user-t1")!.getAttribute("data-collapsed")).toBe("false"),
    );
    const target = container.querySelector<HTMLElement>('[data-item-id="mid1"]');
    expect(target).not.toBeNull();
    expect(target!.querySelector("mark.search-hit[data-search-active='true']")).not.toBeNull();
    expect(target!.querySelector("mark.search-hit")?.textContent).toBe("播报");

    // 用户手动收起后不得再次被顶开（自动展开每个命中只生效一次）。
    fireEvent.click(
      foldOf(container, "user-t1")!.querySelector<HTMLButtonElement>("button[aria-expanded]")!,
    );
    expect(foldOf(container, "user-t1")!.getAttribute("data-collapsed")).toBe("true");
    rerender(
      <ChatView
        items={list}
        threadId="t1"
        collapsibleTurnProcess
        turnActive={false}
        query="播报"
        activeHit={{ itemId: "mid1", offset: 0 }}
      />,
    );
    expect(foldOf(container, "user-t1")!.getAttribute("data-collapsed")).toBe("true");
    expect(container.querySelector('[data-item-id="mid1"]')).toBeNull();

    // 命中切换到另一条过程项时重新展开并标亮新的命中。
    rerender(
      <ChatView
        items={list}
        threadId="t1"
        collapsibleTurnProcess
        turnActive={false}
        query="依赖关系"
        activeHit={{ itemId: "th1", offset: 0 }}
      />,
    );
    await waitFor(() =>
      expect(foldOf(container, "user-t1")!.getAttribute("data-collapsed")).toBe("false"),
    );
    expect(container.querySelector('[data-item-id="th1"]')).not.toBeNull();
  });

  it("anchor inside collapsed process auto-expands that turn fold", async () => {
    const list = processTurn();
    const { container } = render(
      <ChatView
        items={list}
        threadId="t1"
        collapsibleTurnProcess
        turnActive={false}
        anchor={{ itemId: "mid1", offset: 0 }}
      />,
    );
    // 锚点指向被折叠的过程项：自动展开后该行挂载，阅读位置才有节点可对。
    await waitFor(() =>
      expect(foldOf(container, "user-t1")!.getAttribute("data-collapsed")).toBe("false"),
    );
    expect(container.querySelector('[data-item-id="mid1"]')).not.toBeNull();
  });

  it("manual overrides are isolated per thread", () => {
    const list = processTurn();
    const renderFor = (threadId: string) => (
      <ChatView
        items={list}
        threadId={threadId}
        collapsibleTurnProcess
        turnActive={false}
      />
    );
    const { container, rerender } = render(renderFor("A"));
    expect(foldOf(container, "user-t1")!.getAttribute("data-collapsed")).toBe("true");
    fireEvent.click(
      foldOf(container, "user-t1")!.querySelector<HTMLButtonElement>("button[aria-expanded]")!,
    );
    expect(foldOf(container, "user-t1")!.getAttribute("data-collapsed")).toBe("false");

    // 换会话：上一条会话的手动展开不带过去（同一个 groupKey 也回到默认收起）。
    rerender(renderFor("B"));
    expect(foldOf(container, "user-t1")!.getAttribute("data-collapsed")).toBe("true");
    expect(container.querySelector('[data-item-id="mid1"]')).toBeNull();
  });

  it("switching into an active thread still auto-collapses it when the turn finishes", () => {
    const list = processTurn();
    const { container, rerender } = render(
      <ChatView items={list} threadId="A" collapsibleTurnProcess turnActive={false} />,
    );
    expect(foldOf(container, "user-t1")!.getAttribute("data-collapsed")).toBe("true");

    // 切进一条执行中的会话：该回合默认展开。
    rerender(
      <ChatView
        items={list}
        threadId="B"
        collapsibleTurnProcess
        turnActive
        activeTurnId="t1"
      />,
    );
    const fold = () => foldOf(container, "user-t1")!;
    expect(fold().getAttribute("data-collapsed")).toBe("false");

    // 用户在执行中手动收起再展开（留下 `expanded=true` 的显式覆盖）。
    const toggle = () => fireEvent.click(fold().querySelector<HTMLButtonElement>("button[aria-expanded]")!);
    toggle();
    expect(fold().getAttribute("data-collapsed")).toBe("true");
    toggle();
    expect(fold().getAttribute("data-collapsed")).toBe("false");

    // 回合结束：显式覆盖被清掉，按「已完结 → 收起」自动折叠。
    rerender(
      <ChatView items={list} threadId="B" collapsibleTurnProcess turnActive={false} />,
    );
    expect(fold().getAttribute("data-collapsed")).toBe("true");
    expect(container.querySelector('[data-item-id="th1"]')).toBeNull();
  });

  it("windowing only mounts the trailing window with the fold grouping active", () => {
    // 1500 个简单问答回合（3000 条）：分组渲染必须沿用既有窗口化，不能一次全挂。
    const list = Array.from({ length: 1500 }, (_, i) => [
      { type: "userMessage", id: `user-t${i}`, text: `q${i}` },
      { type: "agentMessage", id: `a${i}`, text: `r${i}` },
    ]).flat() as AnyItem[];
    const { container } = render(
      <ChatView items={list} threadId="t1" collapsibleTurnProcess turnActive={false} />,
    );
    const ids = mountedIds(container);
    expect(ids).toHaveLength(60);
    expect(ids[ids.length - 1]).toBe("a1499");
    expect(new Set(ids).size).toBe(ids.length);
    // 上方 spacer 撑起未挂载区间，下方为 0（贴底冷启动）。
    const top = container.querySelector("[data-spacer='top']") as HTMLElement;
    expect(parseFloat(top.style.height)).toBeGreaterThan(0);
    // 过程项为空，不产生任何折叠外壳（不制造视觉噪音）。
    expect(container.querySelectorAll("[data-turn-process-fold]").length).toBe(0);
  });

  it("collapses an expanded turn from the bottom button and restores scroll to the turn user message when not following", () => {
    const items: Item[] = [
      { type: "userMessage", id: "user-t1", text: "first turn" },
      { type: "agentMessage", id: "a1", text: "first reply" },
      { type: "userMessage", id: "user-t2", text: "second long turn" },
      { type: "thinking", id: "th2", text: "deep thinking", redacted: false },
      { type: "toolCall", id: "tc2", call_id: "c2", name: "bash", input: {}, status: "completed" },
      { type: "agentMessage", id: "a2", text: "second final report" },
      { type: "userMessage", id: "user-t3", text: "third turn" },
      { type: "agentMessage", id: "a3", text: "third reply" },
    ];
    const { container } = render(
      <ChatView
        items={items}
        error={null}
        threadId="t-bottom-collapse"
        collapsibleTurnProcess={true}
        turnActive={false}
      />,
    );

    const scroller = container.querySelector<HTMLDivElement>("[data-transcript-scroller]")!;
    // Expand turn 2 first
    const fold2 = container.querySelector<HTMLElement>('[data-turn-process-fold="user-t2"]')!;
    fireEvent.click(fold2.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
    expect(fold2.getAttribute("data-collapsed")).toBe("false");

    // Simulate user scrolled to the middle (not following bottom)
    Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 400 });
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 2400 });
    scroller.scrollTop = 1200;
    fireEvent.scroll(scroller);

    // Mock geometry for remaining rows so user-t2 sits at content top 300
    const user2Row = scroller.querySelector<HTMLElement>('[data-item-id="user-t2"]')!;
    scroller.getBoundingClientRect = () =>
      ({
        top: 0,
        bottom: 400,
        height: 400,
        left: 0,
        right: 600,
        width: 600,
        x: 0,
        y: 0,
        toJSON: () => {},
      }) as DOMRect;
    user2Row.getBoundingClientRect = () =>
      ({
        top: 300 - scroller.scrollTop,
        bottom: 340 - scroller.scrollTop,
        height: 40,
        left: 0,
        right: 600,
        width: 600,
        x: 0,
        y: 300 - scroller.scrollTop,
        toJSON: () => {},
      }) as DOMRect;

    // Click bottom collapse button
    const bottomBtn = fold2.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;
    expect(bottomBtn).toBeTruthy();
    fireEvent.click(bottomBtn);

    expect(fold2.getAttribute("data-collapsed")).toBe("true");
    expect(fold2.querySelector("[data-turn-process-bottom-toggle]")).toBeNull();
    // Viewport anchored to user-t2 top (300) minus 12px breathing offset = 288
    expect(scroller.scrollTop).toBe(288);
  });

  it("can re-expand from top button after collapsing from bottom button", () => {
    const items: Item[] = [
      { type: "userMessage", id: "user-t1", text: "question" },
      { type: "thinking", id: "th1", text: "thinking", redacted: false },
      { type: "agentMessage", id: "a1", text: "answer" },
    ];
    const { container } = render(
      <ChatView
        items={items}
        error={null}
        threadId="t-reexpand"
        collapsibleTurnProcess={true}
        turnActive={false}
      />,
    );

    const fold = container.querySelector<HTMLElement>('[data-turn-process-fold="user-t1"]')!;
    fireEvent.click(fold.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
    expect(fold.getAttribute("data-collapsed")).toBe("false");

    fireEvent.click(fold.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!);
    expect(fold.getAttribute("data-collapsed")).toBe("true");

    fireEvent.click(fold.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
    expect(fold.getAttribute("data-collapsed")).toBe("false");
  });

  it("keeps following at the bottom when an active turn is collapsed from the bottom button", () => {
    const { container } = render(
      <ChatView
        items={processTurn()}
        error={null}
        threadId="t-bottom-follow"
        collapsibleTurnProcess={true}
        turnActive
        activeTurnId="t1"
      />,
    );

    const scroller = container.querySelector<HTMLDivElement>("[data-transcript-scroller]")!;
    const fold = foldOf(container, "user-t1")!;
    expect(fold.getAttribute("data-collapsed")).toBe("false");
    const bottomBtn = fold.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;
    expect(bottomBtn).not.toBeNull();

    const writes: number[] = [];
    const state = { scrollTop: 0, scrollHeight: 2400, clientHeight: 400 };
    Object.defineProperty(scroller, "scrollHeight", {
      configurable: true,
      get: () => state.scrollHeight,
    });
    Object.defineProperty(scroller, "clientHeight", {
      configurable: true,
      get: () => state.clientHeight,
    });
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => state.scrollTop,
      set: (v: number) => {
        writes.push(v);
        state.scrollTop = Math.min(Math.max(0, v), state.scrollHeight - state.clientHeight);
      },
    });

    // User is following at the bottom (active stream output).
    state.scrollTop = state.scrollHeight - state.clientHeight;
    fireEvent.scroll(scroller);
    writes.length = 0;

    fireEvent.click(bottomBtn);

    expect(fold.getAttribute("data-collapsed")).toBe("true");
    expect(fold.querySelector("[data-turn-process-bottom-toggle]")).toBeNull();
    // Keep-bottom path writes scrollHeight through the coordinator's following write.
    expect(writes).toContain(state.scrollHeight);
    expect(state.scrollTop).toBe(state.scrollHeight - state.clientHeight);
  });

  it("requestFocus-remounts the turn user message when bottom collapse finds it clipped out of the window", async () => {
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const savedRect = proto.getBoundingClientRect;
    const rect = (top: number, height = 0) =>
      ({ top, left: 0, bottom: top + height, right: 0, width: 0, height, x: 0, y: top, toJSON() {} }) as DOMRect;
    const state = { scrollTop: 500, scrollHeight: 3000, clientHeight: 400 };
    let scroller: HTMLElement | null = null;
    proto.getBoundingClientRect = function (this: HTMLElement) {
      if (this === scroller || this.hasAttribute("data-transcript-scroller")) return rect(0, 400);
      if (this.dataset.itemId === "user-t0") return rect(300 - state.scrollTop, 40);
      return rect(0, 0);
    };
    try {
      const items: Item[] = [
        { type: "userMessage", id: "user-t0", text: "very long turn" },
        ...Array.from({ length: 70 }, (_, i) => ({
          type: "agentMessage" as const,
          id: `mid-${i}`,
          text: `progress ${i}`,
        })),
        { type: "agentMessage", id: "final-t0", text: "final report" },
      ];
      const { container, rerender } = render(
        <ChatView
          items={items}
          error={null}
          threadId="t-bottom-focus"
          collapsibleTurnProcess={true}
          turnActive={false}
        />,
      );
      scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
      Object.defineProperty(scroller, "scrollHeight", {
        configurable: true,
        get: () => state.scrollHeight,
      });
      Object.defineProperty(scroller, "clientHeight", {
        configurable: true,
        get: () => state.clientHeight,
      });
      Object.defineProperty(scroller, "scrollTop", {
        configurable: true,
        get: () => state.scrollTop,
        set: (v: number) => {
          state.scrollTop = Math.min(Math.max(0, v), state.scrollHeight - state.clientHeight);
        },
      });

      const settleFrame = () =>
        act(async () => {
          await new Promise((r) => setTimeout(r, 10));
        });

      // Settled turn starts collapsed (visible: user-t0 + final-t0). Expand it from
      // the top button so the bottom collapse button exists, then append 60 trailing
      // turns: the visible count becomes 72 + 120 = 192 > maxMounted (160), so the
      // tail-trimmed window [32, 192) clips user-t0 out while the fold's process
      // items (visible positions 32..70) remain mounted.
      const fold = foldOf(container, "user-t0")!;
      expect(fold).not.toBeNull();
      expect(fold.getAttribute("data-collapsed")).toBe("true");
      await settleFrame();
      fireEvent.click(fold.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
      expect(fold.getAttribute("data-collapsed")).toBe("false");
      // Let the window settle on the 72-item expanded visible projection first, so
      // the 192-item trim below happens from a real prior window rather than a
      // cold-start trailing 60.
      await settleFrame();
      for (let i = 0; i < 60; i += 1) {
        items.push(
          { type: "userMessage", id: `ut-${i}`, text: `turn ${i}` },
          { type: "agentMessage", id: `at-${i}`, text: `reply ${i}` },
        );
      }
      rerender(
        <ChatView
          items={items}
          error={null}
          threadId="t-bottom-focus"
          structuralVersion={1}
          collapsibleTurnProcess={true}
          turnActive={false}
        />,
      );
      await waitFor(() => expect(container.querySelector('[data-item-id="user-t0"]')).toBeNull(), {
        timeout: 3000,
      });
      expect(foldOf(container, "user-t0")!.getAttribute("data-collapsed")).toBe("false");

      // Reader scrolled away from the bottom (layout writes have already parked
      // scrollTop at maxTop, so move away explicitly before dispatching scroll).
      state.scrollTop = 500;
      fireEvent.scroll(scroller);
      await act(async () => {
        await new Promise((r) => setTimeout(r, 10));
      });

      // Bottom collapse hides the 70 process items: visible count drops to 122 and
      // the window stays at [32, 122), so user-t0 (and with it the fold shell) is
      // clipped out; the collapse handler falls back to hostApi.requestFocus (raw
      // index 0) because the anchor user message is not mounted.
      const liveFold = foldOf(container, "user-t0")!;
      fireEvent.click(liveFold.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!);
      expect(foldOf(container, "user-t0")).toBeNull();
      expect(container.querySelector('[data-item-id="user-t0"]')).toBeNull();

      // requestFocus maps raw index 0 -> visible 0, opens the focus window [0, 61),
      // remounts the turn's opening user message, and pendingJump restores the
      // viewport to it (top 300 minus the shared 12px focus offset).
      await waitFor(
        () => {
          expect(container.querySelector('[data-item-id="user-t0"]')).not.toBeNull();
          expect(state.scrollTop).toBe(288);
        },
        { timeout: 3000 },
      );
      expect(foldOf(container, "user-t0")!.getAttribute("data-collapsed")).toBe("true");
      // The focus window is `[0, 61)` (after = 3*buffer): after expanding the fold
      // the mounted history is user-t0 + mid-0..mid-59 (mid-60 excluded), so an
      // unrelated upward page-fill cannot satisfy this test.
      fireEvent.click(foldOf(container, "user-t0")!.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
      expect(mountedIds(container)).toContain("user-t0");
      expect(mountedIds(container)).toContain("mid-59");
      expect(mountedIds(container)).not.toContain("mid-60");
    } finally {
      proto.getBoundingClientRect = savedRect;
      vi.unstubAllGlobals();
    }
  });

  it("collapsing a long active turn leaves zero blank spacerTop/spacerBottom and mounts userMessage", () => {
    // 复现看板运行中长会话：1 条 userMessage + 200 条过程项（共 201 条 > initialSize 60）。
    const items: AnyItem[] = [
      { type: "userMessage", id: "user-t1", text: "implement sidebar file drag drop" },
      ...Array.from({ length: 200 }, (_, i) => ({
        type: "toolCall" as const,
        id: `tc-${i}`,
        call_id: `call-${i}`,
        name: "bash",
        input: { cmd: `step ${i}` },
        status: "completed" as const,
      })),
    ];

    const { container, rerender } = render(
      <ChatView
        items={items}
        error={null}
        threadId="t-kanban-running"
        collapsibleTurnProcess={true}
        turnActive={true}
        activeTurnId="t1"
      />,
    );

    const topSpacer = () => container.querySelector<HTMLElement>('[data-spacer="top"]')!;
    const bottomSpacer = () => container.querySelector<HTMLElement>('[data-spacer="bottom"]')!;
    const fold = () => foldOf(container, "user-t1")!;

    // 展开态：末尾窗口挂 60 条，上方 spacerTop 非零（代表前面 141 条可见过程项）。
    expect(fold().getAttribute("data-collapsed")).toBe("false");
    expect(parseFloat(topSpacer().style.height)).toBeGreaterThan(0);

    // 点击底部收起按钮：所有 200 条过程项隐藏，可见条目只剩 user-t1（1 条）。
    fireEvent.click(fold().querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!);
    expect(fold().getAttribute("data-collapsed")).toBe("true");
    expect(parseFloat(topSpacer().style.height)).toBe(0);
    expect(parseFloat(bottomSpacer().style.height)).toBe(0);
    expect(container.querySelector('[data-item-id="user-t1"]')).not.toBeNull();

    // 收起期间服务端继续追加过程项：spacer 仍保持 0px，不重新长出空白。
    items.push({
      type: "toolCall",
      id: "tc-200",
      call_id: "call-200",
      name: "bash",
      input: { cmd: "step 200" },
      status: "running",
    });
    rerender(
      <ChatView
        items={items}
        error={null}
        threadId="t-kanban-running"
        structuralVersion={1}
        collapsibleTurnProcess={true}
        turnActive={true}
        activeTurnId="t1"
      />,
    );
    expect(fold().getAttribute("data-collapsed")).toBe("true");
    expect(parseFloat(topSpacer().style.height)).toBe(0);
    expect(parseFloat(bottomSpacer().style.height)).toBe(0);
    expect(container.querySelector('[data-item-id="user-t1"]')).not.toBeNull();

    // 再次点击顶部展开：重新挂载末尾窗口，spacerTop 恢复为非零。
    fireEvent.click(fold().querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
    expect(fold().getAttribute("data-collapsed")).toBe("false");
    expect(parseFloat(topSpacer().style.height)).toBeGreaterThan(0);
  });

  it("collapsing the active turn in a multi-turn session with long collapsed history leaves zero blank spacerTop", () => {
    const items: AnyItem[] = [
      { type: "userMessage", id: "user-t1", text: "turn 1" },
      ...Array.from({ length: 100 }, (_, i) => ({
        type: "reasoning" as const,
        id: `r1-${i}`,
        text: `r1 ${i}`,
      })),
      { type: "agentMessage", id: "a1", text: "report 1" },
      { type: "userMessage", id: "user-t2", text: "turn 2" },
      ...Array.from({ length: 100 }, (_, i) => ({
        type: "reasoning" as const,
        id: `r2-${i}`,
        text: `r2 ${i}`,
      })),
      { type: "agentMessage", id: "a2", text: "report 2" },
      { type: "userMessage", id: "user-t3", text: "turn 3" },
      ...Array.from({ length: 80 }, (_, i) => ({
        type: "reasoning" as const,
        id: `r3-${i}`,
        text: `r3 ${i}`,
      })),
    ];

    const { container } = render(
      <ChatView
        items={items}
        error={null}
        threadId="t-multi-turn"
        collapsibleTurnProcess={true}
        turnActive={true}
        activeTurnId="t3"
      />,
    );

    const fold3 = foldOf(container, "user-t3")!;
    fireEvent.click(fold3.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
    expect(fold3.getAttribute("data-collapsed")).toBe("true");

    const topSpacer = container.querySelector<HTMLElement>('[data-spacer="top"]')!;
    const bottomSpacer = container.querySelector<HTMLElement>('[data-spacer="bottom"]')!;
    expect(parseFloat(topSpacer.style.height)).toBe(0);
    expect(parseFloat(bottomSpacer.style.height)).toBe(0);
    // 全部 3 个回合的用户消息与已完结报告均已挂载，无空白占位。
    expect(container.querySelector('[data-item-id="user-t1"]')).not.toBeNull();
    expect(container.querySelector('[data-item-id="a1"]')).not.toBeNull();
    expect(container.querySelector('[data-item-id="user-t2"]')).not.toBeNull();
    expect(container.querySelector('[data-item-id="a2"]')).not.toBeNull();
    expect(container.querySelector('[data-item-id="user-t3"]')).not.toBeNull();
  });
});

describe("ChatView incoming session messages", () => {
  it("renders peer incoming userMessage as IncomingSessionBubble and forwards click to onOpenThread", () => {
    const onOpenThread = vi.fn();
    render(
      <ChatView
        items={[
          {
            type: "userMessage",
            id: "u-peer",
            text: "[来自会话 thread-src | 前端联调 @ desktop] 麻烦看下按钮样式",
          },
          { type: "userMessage", id: "u-normal", text: "好的，我马上看" },
        ]}
        onOpenThread={onOpenThread}
      />,
    );

    const bubble = screen.getByTestId("incoming-session-bubble");
    expect(bubble.getAttribute("data-incoming-kind")).toBe("peer");
    expect(bubble.textContent).toContain("前端联调");
    expect(bubble.textContent).toContain("@ desktop");
    expect(bubble.textContent).toContain("麻烦看下按钮样式");
    expect(bubble.textContent).not.toContain("[来自会话");

    fireEvent.click(screen.getByTestId("incoming-session-jump"));
    expect(onOpenThread).toHaveBeenCalledWith("thread-src", undefined);

    // 普通用户消息仍按普通气泡渲染（不套 incoming-session 外壳）。
    expect(screen.getByText("好的，我马上看")).toBeTruthy();
    expect(screen.queryAllByTestId("incoming-session-bubble")).toHaveLength(1);
  });

  it("renders project lead userMessage as lead bubble without jump button", () => {
    render(
      <ChatView
        items={[
          { type: "userMessage", id: "u-lead", text: "[来自项目组长] 优先修这个回归" },
        ]}
        onOpenThread={vi.fn()}
      />,
    );
    const bubble = screen.getByTestId("incoming-session-bubble");
    expect(bubble.getAttribute("data-incoming-kind")).toBe("lead");
    expect(bubble.textContent).toContain("优先修这个回归");
    expect(screen.queryByTestId("incoming-session-jump")).toBeNull();
  });

  it("also renders incoming bubble in collapsibleTurnProcess mode", () => {
    const onOpenThread = vi.fn();
    render(
      <ChatView
        items={[
          { type: "userMessage", id: "u-peer-fold", text: "[来自会话 t-9] 跑一下单测" },
          { type: "agentMessage", id: "a-1", text: "已完成" },
        ]}
        collapsibleTurnProcess
        turnActive={false}
        onOpenThread={onOpenThread}
      />,
    );
    fireEvent.click(screen.getByTestId("incoming-session-jump"));
    expect(onOpenThread).toHaveBeenCalledWith("t-9", undefined);
  });

  it("forwards the source environment and renders its label for cross-environment messages", () => {
    const onOpenThread = vi.fn();
    render(
      <ChatView
        items={[
          {
            type: "userMessage",
            id: "u-peer-env",
            text: "[来自会话 srv-gpu:t-42 | 训练任务 @ trainer] loss 降了",
          },
        ]}
        onOpenThread={onOpenThread}
        environmentLabelOf={(env) => (env === "srv-gpu" ? "GPU 机器" : env)}
      />,
    );

    expect(screen.getByTestId("incoming-session-environment").textContent).toBe("GPU 机器");
    fireEvent.click(screen.getByTestId("incoming-session-jump"));
    expect(onOpenThread).toHaveBeenCalledWith("t-42", "srv-gpu");
  });
});

describe("ChatView transcript window flicker & echo guard", () => {
  // 本地别名：本 describe 位于文件顶层（不在 `collapsibleTurnProcess` 块内），
  // 不复用那里的 `AnyItem`，也不从实现模块导入内部类型。
  type TranscriptItem = Item | NoticeItem | ReasoningItem;

  const ROW = 100;

  const tailItems = (n: number): TranscriptItem[] =>
    Array.from({ length: n }, (_, i) => ({
      type: "agentMessage" as const,
      id: `m${i}`,
      text: `row ${i}`,
    }));

  /** 等一拍：让 rAF 桩 / jsdom 的 rAF（setTimeout）回调跑完。 */
  const settle = async (ms = 60) => {
    await act(async () => {
      await new Promise((r) => setTimeout(r, ms));
    });
  };

  /**
   * jsdom 没有布局引擎：给滚动容器与每条已挂载行装上可读写的度量。
   *
   * 装到 **原型** 上而不是单个节点：窗口翻页会重挂载行节点，按节点安装的话
   * 翻页之后新挂载的行一律 0 高度，`measureTranscript` 会把它们全过滤掉。
   */
  function installScrollGeometry(init: {
    scrollHeight: number;
    clientHeight: number;
    scrollTop: number;
  }) {
    const state = { ...init };
    const rect = (top: number, height: number) =>
      ({
        top,
        left: 0,
        bottom: top + height,
        right: 0,
        width: 0,
        height,
        x: 0,
        y: top,
        toJSON() {},
      }) as DOMRect;
    const isScroller = (el: HTMLElement) => el.hasAttribute("data-transcript-scroller");
    const proto = HTMLElement.prototype as unknown as Record<string, unknown>;
    const saved = {
      rect: proto.getBoundingClientRect,
      sh: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight"),
      ch: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
      st: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop"),
    };
    proto.getBoundingClientRect = function (this: HTMLElement) {
      if (isScroller(this)) return rect(0, state.clientHeight);
      const raw = this.dataset.itemIndex;
      if (raw !== undefined) {
        // 行在视口坐标系里的位置 = 内容坐标 - scrollTop；行的内容坐标按其绝对序号。
        return rect(Number(raw) * ROW - state.scrollTop, ROW);
      }
      return rect(0, 0);
    };
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get(this: HTMLElement) {
        return isScroller(this) ? state.scrollHeight : 0;
      },
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get(this: HTMLElement) {
        return isScroller(this) ? state.clientHeight : 0;
      },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollTop", {
      configurable: true,
      get(this: HTMLElement) {
        return isScroller(this) ? state.scrollTop : 0;
      },
      set(this: HTMLElement, v: number) {
        if (!isScroller(this)) return;
        state.scrollTop = Math.max(0, Math.min(v, state.scrollHeight - state.clientHeight));
      },
    });
    const restore = () => {
      proto.getBoundingClientRect = saved.rect;
      for (const [name, desc] of [
        ["scrollHeight", saved.sh],
        ["clientHeight", saved.ch],
        ["scrollTop", saved.st],
      ] as const) {
        if (desc) Object.defineProperty(HTMLElement.prototype, name, desc);
        else delete proto[name];
      }
    };
    return { state, restore };
  }

  it("stays anchored at tail without ping-pong when collapsibleTurnProcess collapses older turns", async () => {
    // 构造 248 条原始消息（可见条目 76 条 = 2 个已收起回合各 1 条用户消息/报告 +
    // 活跃回合 1 条用户消息 + 70 条过程项 + 尾部最终消息）：前 2 个回合已完结并
    // 折叠，第 3 个回合在尾部且仍在执行。可见条数 76 > initialSize(60) 才让 Turn 0
    // 真正落在尾部 60 条可见窗口之外。
    const items: TranscriptItem[] = [];
    items.push({ type: "userMessage", id: "u0", text: "turn 0" });
    for (let i = 1; i <= 153; i += 1) {
      items.push({ type: "reasoning", id: `r0-${i}`, text: `step ${i}` });
    }
    items.push({ type: "agentMessage", id: "a0", text: "turn 0 done" });
    items.push({ type: "userMessage", id: "u1", text: "turn 1" });
    for (let i = 1; i <= 18; i += 1) {
      items.push({ type: "reasoning", id: `r1-${i}`, text: `step1 ${i}` });
    }
    items.push({ type: "agentMessage", id: "a1", text: "turn 1 done" });
    items.push({ type: "userMessage", id: "u2", text: "turn 2" });
    for (let i = 1; i <= 70; i += 1) {
      items.push({ type: "reasoning", id: `r2-${i}`, text: `step2 ${i}` });
    }
    items.push({ type: "agentMessage", id: "a2", text: "latest tail message" });

    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));
    try {
      const { container } = render(
        <ChatView items={items} threadId="t-flicker" turnActive collapsibleTurnProcess />,
      );
      const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
      expect(scroller).toBeTruthy();

      // 尾部 60 条可见窗口 [16, 76) 里 Turn 0 的用户消息（可见位置 0）确实被裁掉。
      expect(container.querySelector('[data-item-id="u0"]')).toBeNull();

      // 仅渲染层演练（未安装 `installScrollGeometry`）：连发几次 scroll，走真实
      // 的回声过滤与尾部锚定路径；带布局度量的回归覆盖由后面两个用例承担。
      for (let i = 0; i < 4; i += 1) {
        fireEvent.scroll(scroller);
        await act(async () => {
          await new Promise((r) => setTimeout(r, 15));
        });
      }

      // 渲染层断言：尾部最新消息仍在 DOM 中，且未回退到 Turn 0 用户消息
      expect(screen.getByText("latest tail message")).toBeTruthy();
      expect(screen.queryByText("turn 0")).toBeNull();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("does not nudge the window on the echo of a programmatic scrollTop write", async () => {
    // 程序化贴底写入 `el.scrollTop` 之后，浏览器会异步派发一条 `scroll` 回声。
    // 这条回声**不得**调用 `nudge()` 触发 `recompute("user")`：那会清空窗口收敛
    // 预算并与窗口裁剪互相驱动，形成 60fps 乒乓。`measureTranscript` 是每次窗口
    // 重算的唯一测量入口，用它判断有没有发生过一次重算。
    const api = { current: null as TranscriptWindowApi | null };
    const list = tailItems(300);
    const { container, rerender } = render(
      <ChatView items={list} threadId="t-echo" windowApiRef={api} structuralVersion={1} />,
    );
    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
    const geo = installScrollGeometry({ scrollHeight: 300 * ROW, clientHeight: 800, scrollTop: 0 });
    try {
      // 在真实度量下重新布局：跟随态把 scrollTop 程序化写到 300*ROW - 800。
      rerender(<ChatView items={list} threadId="t-echo" windowApiRef={api} structuralVersion={2} />);
      await settle();
      expect(geo.state.scrollTop).toBe(300 * ROW - 800);

      // 此刻派发的 scroll 就落在程序化写入的那个位置上 = 回声。
      const measureSpy = vi.mocked(measureTranscript);
      measureSpy.mockClear();
      fireEvent.scroll(scroller);
      await settle();

      expect(measureSpy).not.toHaveBeenCalled();
      // 回声不得翻转跟随意图：窗口仍在尾部。
      expect(api.current?.window.following).toBe(true);
      expect(api.current?.window.end).toBe(300);
    } finally {
      geo.restore();
    }
  });

  it("pages older history up on a real user scroll away from the bottom", async () => {
    // 回声过滤不能把真实用户滚动也吞掉：用户把 scrollTop 移离底部（与程序化写入
    // 的值不同）并派发 scroll，`onUserScroll` → `nudge()` 必须把窗口向上翻一页。
    const api = { current: null as TranscriptWindowApi | null };
    const list = tailItems(300);
    const maxTop = 300 * ROW - 800;
    const { container, rerender } = render(
      <ChatView items={list} threadId="t-paging" windowApiRef={api} structuralVersion={1} />,
    );
    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
    const geo = installScrollGeometry({
      scrollHeight: 300 * ROW,
      clientHeight: 800,
      scrollTop: maxTop,
    });
    try {
      rerender(
        <ChatView items={list} threadId="t-paging" windowApiRef={api} structuralVersion={2} />,
      );
      await settle();
      const before = api.current!.window.start;
      // 冷启动跟随尾部只挂最后 60 条。
      expect(before).toBe(300 - 60);

      // 真实用户上翻：顶边正好落在挂载区顶行（gapTopPx = 0），离开底部。
      geo.state.scrollTop = 240 * ROW;
      fireEvent.scroll(scroller);
      await waitFor(() => expect(api.current!.window.start).toBeLessThan(before));
      // 一页 = DEFAULT_LIMITS.pageSize (100)。
      expect(api.current!.window.start).toBeLessThanOrEqual(before - 100);
    } finally {
      geo.restore();
    }
  });
});

describe("ChatView text selection quotes", () => {
  const quoteItems = (): (Item | NoticeItem | ReasoningItem)[] => [
    { type: "userMessage", id: "u1", text: "do the thing" },
    {
      type: "toolCall",
      id: "tc1",
      call_id: "c1",
      name: "bash",
      input: { cmd: "ls" },
      status: "completed",
      result: "ok",
    },
    { type: "reasoning", id: "r1", text: "let me think" },
    {
      type: "notice",
      id: "n1",
      text: "",
      body: {
        kind: "config",
        data: { model: "claude-sonnet-4", sandbox: "WorkspaceWrite" },
        error: null,
      },
    },
    { type: "agentMessage", id: "a1", text: "hello world" },
  ];

  it("marks only AgentMessage and UserMessage text wrappers as quotable", () => {
    const { container } = render(<ChatView items={quoteItems()} />);
    expect(container.querySelector('[data-item-id="a1"] [data-quotable="true"]')).not.toBeNull();
    expect(container.querySelector('[data-item-id="u1"] [data-quotable="true"]')).not.toBeNull();
    expect(container.querySelector('[data-item-id="tc1"] [data-quotable="true"]')).toBeNull();
    expect(container.querySelector('[data-item-id="r1"] [data-quotable="true"]')).toBeNull();
    expect(container.querySelector('[data-item-id="n1"] [data-quotable="true"]')).toBeNull();
  });

  it("renders UserMessageQuotes above the user message text", () => {
    const list: (Item | NoticeItem | ReasoningItem)[] = [
      {
        type: "userMessage",
        id: "u1",
        text: "message body",
        quotes: [{ id: "q1", itemId: "a1", text: "quoted excerpt", comment: "my note" }],
      },
      { type: "agentMessage", id: "a1", text: "hello world" },
    ];
    const { container } = render(<ChatView items={list} />);
    const itemEl = container.querySelector('[data-item-id="u1"]') as HTMLElement;
    const excerpt = itemEl.querySelector('[data-testid="user-message-quotes"]');
    const body = screen.getByText("message body");
    expect(excerpt).not.toBeNull();
    expect(excerpt?.textContent).toContain("quoted excerpt");
    expect(excerpt?.textContent).toContain("my note");
    // The quote card sits before the message body in document order.
    expect(
      excerpt!.compareDocumentPosition(body) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("highlights pending quotes and opens the comment popover wired to callbacks", async () => {
    const rects: DOMRect[] = [
      { left: 10, top: 20, width: 50, height: 16 } as DOMRect,
    ];
    const origGetClientRects = Range.prototype.getClientRects;
    Range.prototype.getClientRects = vi.fn(() => rects as unknown as DOMRectList);
    const onUpdate = vi.fn();
    const onClose = vi.fn();
    const onDelete = vi.fn();
    try {
      render(
        <ChatView
          items={quoteItems()}
          pendingQuotes={[{ id: "q1", itemId: "a1", text: "hello world", textOffset: 0 }]}
          activeQuoteId="q1"
          onUpdateQuoteComment={onUpdate}
          onDeleteQuote={onDelete}
          onCloseQuoteComment={onClose}
        />,
      );
      await waitFor(() => {
        expect(screen.getAllByTestId("quote-highlight-rect").length).toBeGreaterThan(0);
      });
      const popover = screen.getByTestId("quote-comment-popover");
      expect(popover).toBeTruthy();
      const textarea = popover.querySelector("textarea") as HTMLTextAreaElement;
      fireEvent.change(textarea, { target: { value: "check this" } });
      fireEvent.click(screen.getByText("保存"));
      expect(onUpdate).toHaveBeenCalledWith("q1", "check this");
      expect(onClose).toHaveBeenCalled();

      // Cancel and delete wire through as well.
      onClose.mockClear();
      fireEvent.click(screen.getByText("取消"));
      expect(onClose).toHaveBeenCalled();

      fireEvent.click(screen.getByLabelText("删除引用"));
      expect(onDelete).toHaveBeenCalledWith("q1");
    } finally {
      Range.prototype.getClientRects = origGetClientRects;
    }
  });

  it("keeps the comment popover anchored to the highlight after the transcript scrolls", async () => {
    const rects: DOMRect[] = [
      { left: 10, top: 20, width: 50, height: 16 } as DOMRect,
    ];
    const origGetClientRects = Range.prototype.getClientRects;
    Range.prototype.getClientRects = vi.fn(() => rects as unknown as DOMRectList);
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));
    try {
      const { container } = render(
        <ChatView
          items={quoteItems()}
          pendingQuotes={[{ id: "q1", itemId: "a1", text: "hello world", textOffset: 0 }]}
          activeQuoteId="q1"
        />,
      );
      await waitFor(() => {
        expect(screen.getAllByTestId("quote-highlight-rect").length).toBeGreaterThan(0);
      });
      const popover = screen.getByTestId("quote-comment-popover");
      const initialTop = popover.style.top;
      const initialLeft = popover.style.left;

      // jsdom 没有布局：用可变的 content rect 模拟滚动后正文层在视口中上移。
      const contentEl = container.querySelector("[data-transcript-content]") as HTMLElement;
      const scroller = container.querySelector("[data-transcript-scroller]") as HTMLElement;
      contentEl.getBoundingClientRect = () =>
        ({
          left: 100,
          top: -120,
          width: 600,
          height: 2000,
          right: 700,
          bottom: 1880,
          x: 100,
          y: -120,
          toJSON() {},
        }) as DOMRect;
      fireEvent.scroll(scroller);

      await waitFor(() => {
        const moved = screen.getByTestId("quote-comment-popover");
        expect(moved.style.top).not.toBe(initialTop);
        expect(moved.style.left).not.toBe(initialLeft);
      });
    } finally {
      Range.prototype.getClientRects = origGetClientRects;
      vi.unstubAllGlobals();
    }
  });

  it("captures a selection on mouseUp and offers add-to-chat / ask-in-side-chat", () => {
    const onAdd = vi.fn();
    const onAskSide = vi.fn();
    const { container } = render(
      <ChatView
        items={quoteItems()}
        enableTextSelection
        canAskSide
        onAddQuote={onAdd}
        onAskSideQuote={onAskSide}
      />,
    );
    const scroller = container.querySelector('[data-transcript-scroller]') as HTMLElement;
    const quotable = container.querySelector('[data-item-id="a1"] [data-quotable="true"]') as HTMLElement;
    const textNode = quotable.querySelector("div")?.firstChild ?? quotable.firstChild;
    expect(textNode).not.toBeNull();
    const range = document.createRange();
    range.setStart(textNode as Node, 0);
    range.setEnd(textNode as Node, 5);
    const origGetSelection = window.getSelection;
    window.getSelection = (() =>
      ({
        rangeCount: 1,
        isCollapsed: false,
        getRangeAt: () => range,
        removeAllRanges: () => {},
      }) as unknown as Selection) as typeof window.getSelection;
    try {
      fireEvent.mouseUp(scroller);
      const popover = screen.getByTestId("selection-popover");
      expect(popover).toBeTruthy();
      fireEvent.click(screen.getByText("添加到对话"));
      expect(onAdd).toHaveBeenCalledTimes(1);
      const added = onAdd.mock.calls[0][0];
      expect(added.itemId).toBe("a1");
      expect(added.text).toBe("hello");
      expect(added.textOffset).toBe(0);

      // Re-open and exercise the side-chat action.
      fireEvent.mouseUp(scroller);
      fireEvent.click(screen.getByText("在侧边聊天中提问"));
      expect(onAskSide).toHaveBeenCalledWith({ itemId: "a1", text: "hello" });
      expect(screen.queryByTestId("selection-popover")).toBeNull();
    } finally {
      window.getSelection = origGetSelection;
    }
  });

  it("disables ask-in-side-chat when the host does not support it", () => {
    render(
      <ChatView items={quoteItems()} enableTextSelection canAskSide={false} />,
    );
    const scroller = document.querySelector('[data-transcript-scroller]') as HTMLElement;
    const quotable = document.querySelector('[data-item-id="a1"] [data-quotable="true"]') as HTMLElement;
    const textNode = quotable.querySelector("div")?.firstChild ?? quotable.firstChild;
    const range = document.createRange();
    range.setStart(textNode as Node, 0);
    range.setEnd(textNode as Node, 5);
    const origGetSelection = window.getSelection;
    window.getSelection = (() =>
      ({
        rangeCount: 1,
        isCollapsed: false,
        getRangeAt: () => range,
        removeAllRanges: () => {},
      }) as unknown as Selection) as typeof window.getSelection;
    try {
      fireEvent.mouseUp(scroller);
      const askButton = screen.getByText("在侧边聊天中提问").closest("button") as HTMLButtonElement;
      expect(askButton.disabled).toBe(true);
    } finally {
      window.getSelection = origGetSelection;
    }
  });

  it("does not show selection popover when text selection is disabled", () => {
    const { container } = render(<ChatView items={quoteItems()} />);
    const scroller = container.querySelector('[data-transcript-scroller]') as HTMLElement;
    const quotable = container.querySelector(
      '[data-item-id="a1"] [data-quotable="true"]',
    ) as HTMLElement;
    const textNode = quotable.querySelector("div")?.firstChild ?? quotable.firstChild;
    // 用一个合法的非折叠选区：若没有 `enableTextSelection` 守卫，它本会弹出气泡。
    const range = document.createRange();
    range.setStart(textNode as Node, 0);
    range.setEnd(textNode as Node, 5);
    const origGetSelection = window.getSelection;
    window.getSelection = (() =>
      ({
        rangeCount: 1,
        isCollapsed: false,
        getRangeAt: () => range,
        removeAllRanges: () => {},
      }) as unknown as Selection) as typeof window.getSelection;
    try {
      fireEvent.mouseUp(scroller);
      expect(screen.queryByTestId("selection-popover")).toBeNull();
    } finally {
      window.getSelection = origGetSelection;
    }
  });
});

describe("ChatView floating scroll-to-bottom button", () => {
  it("hides at bottom or < 1 viewport up, appears >= 1 viewport up, and smoothly scrolls to bottom on click", () => {
    const list: Item[] = Array.from({ length: 20 }, (_, i) => ({
      type: "agentMessage",
      id: `m-${i}`,
      text: `message ${i}`,
    }));
    const remembered: Array<[string, ViewAnchor | null]> = [];
    const { container, queryByTestId } = render(
      <ChatView
        items={list}
        threadId="t-scroll-btn"
        onRememberView={(id, anchor) => remembered.push([id, anchor])}
      />,
    );
    const scroller = getScroller(container);

    Object.defineProperty(scroller, "scrollHeight", { value: 2400, configurable: true });
    Object.defineProperty(scroller, "clientHeight", { value: 600, configurable: true });
    let top = 1800;
    Object.defineProperty(scroller, "scrollTop", {
      get: () => top,
      set: (v: number) => { top = v; },
      configurable: true,
    });
    const scrollToSpy = vi.fn();
    scroller.scrollTo = scrollToSpy;

    // At bottom -> hidden
    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();

    // Scrolled up less than 1 viewport (distance = 1800 - 1201 = 599 < 600) -> hidden
    top = 1201;
    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();

    // Scrolled up 1 full viewport (distance = 1800 - 1200 = 600 >= 600) -> visible
    top = 1200;
    fireEvent.scroll(scroller);
    const btn = queryByTestId("scroll-to-bottom-button")!;
    expect(btn).not.toBeNull();

    // Clicking button hides it immediately, triggers smooth scroll, and clears view anchor
    fireEvent.click(btn);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();
    expect(scrollToSpy).toHaveBeenCalledWith({ top: 2400, behavior: "smooth" });
    expect(remembered[remembered.length - 1]).toEqual(["t-scroll-btn", null]);
  });

  it("hides button when switching to a different thread at bottom", () => {
    const list: Item[] = Array.from({ length: 10 }, (_, i) => ({
      type: "agentMessage",
      id: `m-${i}`,
      text: `msg ${i}`,
    }));
    const { container, queryByTestId, rerender } = render(
      <ChatView items={list} threadId="t-a" />,
    );
    const scroller = getScroller(container);
    Object.defineProperty(scroller, "scrollHeight", { value: 2400, configurable: true });
    Object.defineProperty(scroller, "clientHeight", { value: 600, configurable: true });
    let top = 200;
    Object.defineProperty(scroller, "scrollTop", {
      get: () => top,
      set: (v: number) => { top = v; },
      configurable: true,
    });

    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).not.toBeNull();

    top = 1800;
    rerender(<ChatView items={list} threadId="t-b" />);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();
  });

  it("keeps the button hidden during smooth scroll's downward scroll events and resumes after arrival or interruption", () => {
    // 真实浏览器在 `scrollTo({ behavior: "smooth" })` 期间连续派发向下的 scroll
    // 事件；若把它们当作普通位置变化求值，视口离底仍 >= 1 屏时按钮会在动画途中
    // 重新弹出（点击后立刻闪回来）。jsdom 下 `scrollTo` 只是 spy，必须手动补
    // 这些中间事件才能钉住这条行为（Spec §2.2 即时隐藏）。
    //
    // 从离底 3 屏处点击：动画前段的中间事件（top=800/1500）仍离底 >= 1 屏，
    // 去掉平滑守卫时它们会把按钮重新算成可见 —— 本用例因此有判别力。
    const list: Item[] = Array.from({ length: 20 }, (_, i) => ({
      type: "agentMessage",
      id: `m-${i}`,
      text: `message ${i}`,
    }));
    const { container, queryByTestId } = render(
      <ChatView items={list} threadId="t-smooth-btn" />,
    );
    const scroller = getScroller(container);
    Object.defineProperty(scroller, "scrollHeight", { value: 3000, configurable: true });
    Object.defineProperty(scroller, "clientHeight", { value: 600, configurable: true });
    let top = 600;
    Object.defineProperty(scroller, "scrollTop", {
      get: () => top,
      set: (v: number) => {
        top = v;
      },
      configurable: true,
    });
    const scrollToSpy = vi.fn();
    scroller.scrollTo = scrollToSpy;

    fireEvent.scroll(scroller);
    const btn = queryByTestId("scroll-to-bottom-button")!;
    expect(btn).not.toBeNull();

    fireEvent.click(btn);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();
    expect(scrollToSpy).toHaveBeenCalledWith({ top: 3000, behavior: "smooth" });

    // 动画前段的向下 scroll 事件：此时离底仍有 1600 / 900px（>= 600），
    // 但用户刚点了按钮 —— 必须保持隐藏。
    top = 800;
    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();
    top = 1500;
    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();

    // 到达底部（maxTop = 3000 - 600 = 2400）：动画收尾，仍保持隐藏。
    top = 2400;
    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();

    // 动画已结束：用户再次上翻满一屏，按钮照常重新出现（同步没有被永久冻结）。
    top = 600;
    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).not.toBeNull();

    // 用户中途以滚轮向上打断平滑动画：清掉动画后按钮立即按真实位置重新求值。
    const again = queryByTestId("scroll-to-bottom-button")!;
    fireEvent.click(again);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();
    top = 1200;
    fireEvent.scroll(scroller);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();
    fireEvent.wheel(scroller, { deltaY: -40 });
    fireEvent.scroll(scroller);
    // 中断后离底 = 3000 - 600 - 1200 = 1200 >= 600：动画已让位，按钮恢复显示。
    expect(queryByTestId("scroll-to-bottom-button")).not.toBeNull();
  });

  it("jumps to the tail and bottom without smooth scroll when bottomSpacerCount > 0", async () => {
    // Spec §5：超长虚拟化会话里尾部窗口被卸载（`bottomSpacerCount > 0`）时，
    // 点击按钮必须把窗口直接拉回尾部并瞬时贴底（不走跨 spacer 的平滑动画），
    // 同时清掉持久化的阅读锚点。
    const list: Item[] = Array.from({ length: 3000 }, (_, i) => ({
      type: "agentMessage",
      id: `m${i}`,
      text: `row ${i}`,
    }));
    const remembered: Array<[string, ViewAnchor | null]> = [];
    const { container, queryByTestId } = render(
      <ChatView
        items={list}
        threadId="t-spacer-btn"
        structuralVersion={1}
        query=""
        anchor={{ itemId: "m1500", offset: 0 }}
        onRememberView={(id, anchor) => remembered.push([id, anchor])}
      />,
    );
    const scroller = getScroller(container);
    const mountedIds = () =>
      Array.from(container.querySelectorAll("[data-item-id]")).map((n) =>
        n.getAttribute("data-item-id"),
      );
    const bottomSpacerHeight = () =>
      parseFloat(
        (container.querySelector("[data-spacer='bottom']") as HTMLElement | null)?.style.height ??
          "0",
      ) || 0;

    // 锚点开窗走 rAF，等 m1500 挂载、窗口落在中段（尾部下方有 spacer 占位）。
    await waitFor(() => expect(mountedIds()).toContain("m1500"));
    expect(bottomSpacerHeight()).toBeGreaterThan(0);
    expect(mountedIds()).not.toContain("m2998");

    // 装几何让按钮可见：离底 >= 1 屏。
    Object.defineProperty(scroller, "scrollHeight", { value: 100_000, configurable: true });
    Object.defineProperty(scroller, "clientHeight", { value: 600, configurable: true });
    let top = 0;
    Object.defineProperty(scroller, "scrollTop", {
      get: () => top,
      set: (v: number) => {
        top = v;
      },
      configurable: true,
    });
    const scrollToSpy = vi.fn();
    scroller.scrollTo = scrollToSpy;
    fireEvent.scroll(scroller);
    const btn = queryByTestId("scroll-to-bottom-button")!;
    expect(btn).not.toBeNull();

    fireEvent.click(btn);
    expect(queryByTestId("scroll-to-bottom-button")).toBeNull();
    expect(remembered[remembered.length - 1]).toEqual(["t-spacer-btn", null]);

    // 窗口被拉回尾部：底部 spacer 清零，尾部历史行重新挂载，且没有走平滑
    // `scrollTo`（瞬时贴底路径写的是 scrollTop）。
    await waitFor(() => expect(bottomSpacerHeight()).toBe(0));
    expect(mountedIds()).toContain("m2998");
    expect(scrollToSpy).not.toHaveBeenCalled();
  });
});

describe("ChatView subtle scrollbar", () => {
  it("主会话转录滚动容器带有 subtle-scrollbar 且保留非 flex 块级与稳定滚动槽契约", () => {
    const { container } = render(
      <ChatView items={[]} threadId="t-scrollbar" />,
    );
    const scroller = getScroller(container);
    expect(scroller).not.toBeNull();
    expect(scroller.className).toContain("subtle-scrollbar");
    expect(scroller.className).toContain("overflow-y-auto");
    expect(scroller.className).toContain("@[520px]/main:[scrollbar-gutter:stable_both-edges]");
    expect(scroller.className).not.toContain("md:[scrollbar-gutter:stable_both-edges]");
    expect(scroller.classList.contains("flex")).toBe(false);
    expect(scroller.classList.contains("flex-col")).toBe(false);
  });
});

describe("ChatView narrow layout wrap guards", () => {
  it("user bubble wraps long words and paths without clipping", () => {
    const { container } = render(
      <ChatView items={[{ type: "userMessage", id: "u-narrow", text: "总结一下" }]} />,
    );
    const bubble = container.querySelector<HTMLElement>(".bg-blue-600");
    expect(bubble).not.toBeNull();
    expect(bubble!.className).toContain("break-words");
    expect(bubble!.className).toContain("[overflow-wrap:anywhere]");
    expect(bubble!.className).toContain("min-w-0");
  });

  it("user bubble attachment chip caps width and truncates", () => {
    render(
      <ChatView
        items={[
          {
            type: "userMessage",
            id: "u-narrow-att",
            text: "看看",
            attachments: [
              { name: "very-long-attachment-name-that-overflows.pdf", path: "a/b/c.pdf", size: 1 },
            ],
          },
        ]}
      />,
    );
    const chip = screen.getByTestId("bubble-attachment");
    expect(chip.className).toContain("max-w-full");
    expect(chip.className).toContain("truncate");
  });

  it("notice pill caps width and wraps long words", () => {
    render(
      <ChatView
        items={[{ type: "notice", id: "n-narrow", text: "一条很长很长的提示" }] as unknown as (
          | Item
          | NoticeItem
        )[]}
      />,
    );
    const notice = screen.getByTestId("notice");
    expect(notice.className).toContain("max-w-full");
    expect(notice.className).toContain("break-words");
  });

  it("transcript scroller uses container-query padding and gutter, stays a block scroller", () => {
    const { container } = render(<ChatView items={[]} threadId="t-narrow" />);
    const scroller = getScroller(container);
    expect(scroller.className).toContain("@[520px]/main:px-4");
    expect(scroller.className).toContain("px-2.5");
    expect(scroller.className).not.toContain("md:[scrollbar-gutter:stable_both-edges]");
    expect(scroller.classList.contains("flex")).toBe(false);
    expect(scroller.classList.contains("flex-col")).toBe(false);

    const content = container.querySelector<HTMLElement>("[data-transcript-content]");
    expect(content).not.toBeNull();
    expect(content!.className).toContain("pb-10");
  });
});

describe("ChatView transcript row width guards", () => {
  it("constrains every transcript item row with min-w-0 and max-w-full so expanded tool cards cannot widen the column", () => {
    const items: Item[] = [
      {
        type: "toolCall",
        id: "tc-wide",
        call_id: "c-wide",
        name: "bash",
        input: { command: "echo " + "x".repeat(300) },
        result: "y".repeat(300),
        status: "completed",
      },
    ];
    const { container } = render(
      <ChatView items={items} threadId="t-wide" structuralVersion={1} />,
    );
    const row = container.querySelector<HTMLElement>('[data-item-id="tc-wide"]');
    expect(row).not.toBeNull();
    const classes = row!.className.split(/\s+/);
    expect(classes).toContain("min-w-0");
    expect(classes).toContain("max-w-full");
  });
});
