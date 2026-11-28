import { describe, it, expect } from "vitest";
import { derivePaginationFromRead } from "./remoteHistory";

describe("derivePaginationFromRead", () => {
  it("adopts the server's hasOlder and oldestItemId for a tail window", () => {
    const res = {
      items: [
        { type: "userMessage" as const, id: "i-41", text: "a" },
        { type: "agentMessage" as const, id: "i-42", text: "b" },
      ],
      hasOlder: true,
      oldestItemId: "i-41",
      totalCount: 1420,
    };
    expect(derivePaginationFromRead(res, null)).toEqual({
      hasOlder: true,
      oldestItemId: "i-41",
    });
  });

  it("reports no older history when the server's window covers everything", () => {
    const res = {
      items: [{ type: "userMessage" as const, id: "i-1", text: "a" }],
      hasOlder: false,
      oldestItemId: "i-1",
      totalCount: 1,
    };
    expect(derivePaginationFromRead(res, null)).toEqual({
      hasOlder: false,
      oldestItemId: "i-1",
    });
  });

  it("degrades to no paging when an old server omits hasOlder", () => {
    // 第一阶段的服务端：既没有 hasOlder 也没有 oldestItemId，只有全量 items。
    // 此时绝不能凭 items 猜「还有更早历史」——猜错会让顶部永远挂一个点了
    // 什么都不加的按钮，并且发出老服务端不认识的 beforeItemId 请求。
    const res = { items: [{ type: "userMessage" as const, id: "i-1", text: "a" }] };
    expect(derivePaginationFromRead(res, "i-1")).toEqual({
      hasOlder: false,
      oldestItemId: null,
    });
  });

  it("falls back to the caller's oldest id when hasOlder but no anchor returned", () => {
    // 服务端说是还有更早的，却没给 oldestItemId（异常/半实现）。用调用方
    // 手里已知的最旧 id 兜底，否则翻页会因为没有游标而永远发不出去。
    const res = {
      items: [{ type: "userMessage" as const, id: "i-9", text: "a" }],
      hasOlder: true,
    };
    expect(derivePaginationFromRead(res, "i-9")).toEqual({
      hasOlder: true,
      oldestItemId: "i-9",
    });
  });

  it("disables paging when hasOlder is set but the window is empty", () => {
    // 防死循环：空数组 + hasOlder 会让滚动触发回调无限重发同一个请求
    // （拿到空结果、hasOlder 仍为 true、再触发）。宁可显示「没有更早」。
    const res = { items: [], hasOlder: true, oldestItemId: null };
    expect(derivePaginationFromRead(res, "i-1")).toEqual({
      hasOlder: false,
      oldestItemId: null,
    });
  });

  it("treats an empty window with no flags as no older history", () => {
    expect(derivePaginationFromRead({ items: [] }, null)).toEqual({
      hasOlder: false,
      oldestItemId: null,
    });
  });
});
