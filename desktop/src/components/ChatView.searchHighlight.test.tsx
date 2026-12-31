/** @vitest-environment jsdom */
import { describe, it, expect, afterEach, vi } from "vitest";
import { render, cleanup } from "@testing-library/react";
import { ChatView } from "./ChatView";
import type { Item } from "../lib/protocol";
import type { NoticeItem, ReasoningItem } from "../lib/session";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const noopCall = vi.fn(async () => ({})) as unknown as Parameters<typeof ChatView>[0]["call"];

describe("ChatView 主会话搜索高亮与视口定位", () => {
  it("普通 notice 文本接入 HighlightText 高亮", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      { type: "notice", id: "n1", text: "检测到 needle 提示" },
    ];
    const { container } = render(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "n1", offset: 0 }}
      />,
    );
    const marks = container.querySelectorAll("mark.search-hit");
    expect(marks.length).toBe(1);
    expect(marks[0]?.textContent).toBe("needle");
    expect(marks[0]?.getAttribute("data-search-active")).toBe("true");
  });

  it("activeHit 指向思考块时自动展开并高亮当前命中", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      {
        type: "reasoning",
        id: "r1",
        text: "第一行\n第二行\n第三行\n第四行包含 needle 内容",
      },
    ];
    const { container } = render(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "r1", offset: 0 }}
      />,
    );
    const btn = container.querySelector('[data-testid="reasoning-block"] button');
    expect(btn?.getAttribute("aria-expanded")).toBe("true");
    const activeMark = container.querySelector('mark.search-hit[data-search-active="true"]');
    expect(activeMark?.textContent).toBe("needle");
  });

  it("offset 越界时回退到行内最后一个 mark", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      { type: "agentMessage", id: "a1", text: "只有一个 needle 命中" } as Item,
    ];
    const { container } = render(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "a1", offset: 9 }}
      />,
    );
    const activeMarks = container.querySelectorAll('mark.search-hit[data-search-active="true"]');
    expect(activeMarks.length).toBe(1);
    expect(activeMarks[0]?.textContent).toBe("needle");
  });

  it("行内没有任何 mark（如 redacted 思考块）时打上 data-search-active-row 兜底", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      { type: "thinking", id: "th1", text: "secret needle", redacted: true },
    ];
    const { container } = render(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "th1", offset: 0 }}
      />,
    );
    const row = container.querySelector('[data-item-id="th1"]');
    expect(row?.getAttribute("data-search-active-row")).toBe("true");
  });

  it("长消息中后段命中与同消息多命中切换时，通过滚动协调器将对应 mark 滚入视口", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      {
        type: "agentMessage",
        id: "long1",
        text: "前段 needle 命中\n\n中段填充文本\n\n末段 needle 命中",
      } as Item,
    ];

    const { container, rerender } = render(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "long1", offset: 0 }}
      />,
    );

    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
    const row = container.querySelector<HTMLElement>('[data-item-id="long1"]')!;
    const marks = row.querySelectorAll<HTMLElement>("mark.search-hit");
    expect(marks.length).toBe(2);

    // 模拟长消息几何：视口高 400，总内容高 2400，第 2 个 mark 位于行顶下方 1500px 处。
    // jsdom 的原生 `scrollTop` 不做布局夹紧，协调器的写入必须能读回真实值，
    // 所以像 ChatView.test.tsx 一样装一个可读写的状态桩。
    const scroll = { top: 0 };
    Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 400 });
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 2400 });
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => scroll.top,
      set: (v: number) => {
        scroll.top = v;
      },
    });
    scroller.scrollTop = 0;

    vi.spyOn(scroller, "getBoundingClientRect").mockReturnValue({
      top: 0,
      bottom: 400,
      left: 0,
      right: 600,
      width: 600,
      height: 400,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    vi.spyOn(row, "getBoundingClientRect").mockImplementation(() => ({
      top: 12 - scroller.scrollTop,
      bottom: 2212 - scroller.scrollTop,
      left: 0,
      right: 600,
      width: 600,
      height: 2200,
      x: 0,
      y: 12 - scroller.scrollTop,
      toJSON: () => ({}),
    }));
    vi.spyOn(marks[1]!, "getBoundingClientRect").mockImplementation(() => ({
      top: 1512 - scroller.scrollTop,
      bottom: 1532 - scroller.scrollTop,
      left: 0,
      right: 100,
      width: 100,
      height: 20,
      x: 0,
      y: 1512 - scroller.scrollTop,
      toJSON: () => ({}),
    }));

    // 切换到同一条长消息里的第 2 个命中（offset: 1）
    rerender(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "long1", offset: 1 }}
      />,
    );

    expect(marks[1]?.getAttribute("data-search-active")).toBe("true");
    // 期望 scrollTop 滚到约 1512 - round(400 * 0.35) = 1372，将第 2 个 mark 送入视口。
    expect(scroller.scrollTop).toBeGreaterThan(1000);
    expect(scroller.scrollTop).toBeLessThan(1600);
  });

  it("切换 query 且新旧命中同为 offset 0 时，仍按新命中位置重新对位视口", () => {
    const items: (Item | NoticeItem | ReasoningItem)[] = [
      {
        type: "agentMessage",
        id: "long1",
        text: "前段 alpha 命中\n\n中段填充文本\n\n末段 needle 命中",
      } as Item,
    ];

    // 先不指定 activeHit 渲染，拿到滚动容器与行节点后装几何桩，
    // 这样两次真正带 activeHit 的渲染都处在同一套几何之上。
    const { container, rerender } = render(
      <ChatView items={items} threadId="t1" call={noopCall} query="alpha" />,
    );

    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
    const row = container.querySelector<HTMLElement>('[data-item-id="long1"]')!;

    const scroll = { top: 0 };
    Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 400 });
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 2400 });
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => scroll.top,
      set: (v: number) => {
        scroll.top = v;
      },
    });
    scroller.scrollTop = 0;

    const rect = (top: number, height: number) => ({
      top,
      bottom: top + height,
      left: 0,
      right: 600,
      width: 600,
      height,
      x: 0,
      y: top,
      toJSON: () => ({}),
    });
    // `<mark>` 随 query 变化会被整体替换，逐个 spy 节点必然失效，
    // 因此按元素类型在原型上给出几何：alpha 命中在行顶下方 800px，needle 在 1500px。
    vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (
      this: Element,
    ) {
      if (this === scroller) return rect(0, 400);
      if (this === row) return rect(12 - scroller.scrollTop, 2200);
      if (this instanceof HTMLElement && this.matches("mark.search-hit")) {
        const markTop = this.textContent === "alpha" ? 812 : 1512;
        return rect(markTop - scroller.scrollTop, 20);
      }
      return rect(0, 0);
    });

    // 第一次：query=alpha，唯一命中在 offset 0 -> 对位到约 812 - 140 = 672。
    rerender(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="alpha"
        activeHit={{ itemId: "long1", offset: 0 }}
      />,
    );
    expect(scroller.scrollTop).toBeGreaterThan(600);
    expect(scroller.scrollTop).toBeLessThan(900);
    const alphaScrollTop = scroller.scrollTop;

    // 换 query=needle：新命中同样落在 (long1, offset 0)，但纵向位置更低，必须重新对位。
    rerender(
      <ChatView
        items={items}
        threadId="t1"
        call={noopCall}
        query="needle"
        activeHit={{ itemId: "long1", offset: 0 }}
      />,
    );

    const activeMark = row.querySelector('mark.search-hit[data-search-active="true"]');
    expect(activeMark?.textContent).toBe("needle");
    expect(scroller.scrollTop).toBeGreaterThan(alphaScrollTop + 300);
    // 期望滚到约 1512 - round(400 * 0.35) = 1372。
    expect(scroller.scrollTop).toBeGreaterThan(1200);
    expect(scroller.scrollTop).toBeLessThan(1600);
  });
});
