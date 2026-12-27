import { describe, expect, it } from "vitest";
import type { Item } from "./generated/Item";
import type { NoticeItem, ReasoningItem } from "./session";
import { extractTurnMilestones, sampleRailIndices } from "./turnMilestones";

type AnyItem = Item | NoticeItem | ReasoningItem;

describe("extractTurnMilestones", () => {
  it("returns empty array when there are no user messages", () => {
    const items: AnyItem[] = [
      { type: "notice", id: "n1", text: "system notice" },
      { type: "agentMessage", id: "a1", text: "hello" },
    ];
    expect(extractTurnMilestones(items)).toEqual([]);
  });

  it("returns empty array for an empty item list", () => {
    expect(extractTurnMilestones([])).toEqual([]);
  });

  it("extracts user messages with 1-based ordinal, absolute index, cleaned preview, and isLatest", () => {
    const items: AnyItem[] = [
      { type: "userMessage", id: "user-t1", text: "  第一行\n\n  第二行  " },
      { type: "agentMessage", id: "a1", text: "reply 1" },
      { type: "toolCall", id: "tc1", call_id: "c1", name: "bash", input: {}, status: "completed" },
      { type: "userMessage", id: "user-t2", text: "a".repeat(80) },
      { type: "agentMessage", id: "a2", text: "reply 2" },
    ];
    const timings = new Map([
      ["t1", { turnId: "t1", startedAt: 1000, completedAt: 6000, durationMs: 5000 }],
    ]);

    const result = extractTurnMilestones(items, { turnTimings: timings });
    expect(result).toHaveLength(2);
    expect(result[0]).toEqual({
      id: "user-t1",
      index: 0,
      ordinal: 1,
      preview: "第一行 第二行",
      turnId: "t1",
      startedAt: 1000,
      durationMs: 5000,
      isLatest: false,
    });
    expect(result[1]).toEqual({
      id: "user-t2",
      index: 3,
      ordinal: 2,
      preview: `${"a".repeat(59)}…`,
      turnId: "t2",
      startedAt: null,
      durationMs: null,
      isLatest: true,
    });
  });

  it("handles a single turn as latest with no fabricated timings", () => {
    const items: AnyItem[] = [
      { type: "agentMessage", id: "a0", text: "preamble" },
      { type: "userMessage", id: "user-only", text: "only question" },
      { type: "toolCall", id: "tc1", call_id: "c1", name: "bash", input: {}, status: "running" },
    ];
    const result = extractTurnMilestones(items);
    expect(result).toEqual([
      {
        id: "user-only",
        index: 1,
        ordinal: 1,
        preview: "only question",
        turnId: "only",
        startedAt: null,
        durationMs: null,
        isLatest: true,
      },
    ]);
  });

  it("respects a custom maxPreviewChars option", () => {
    const items: AnyItem[] = [
      { type: "userMessage", id: "user-t1", text: "0123456789abcdef" },
    ];
    const result = extractTurnMilestones(items, { maxPreviewChars: 10 });
    expect(result[0].preview).toBe(`${"0123456789".slice(0, 9)}…`);
  });

  it("falls back to activeTurnId for trailing local-* optimistic user message", () => {
    const items: AnyItem[] = [
      { type: "userMessage", id: "local-1", text: "just sent" },
    ];
    const timings = new Map([
      ["live-turn", { turnId: "live-turn", startedAt: 2000 }],
    ]);

    const result = extractTurnMilestones(items, {
      turnTimings: timings,
      activeTurnId: "live-turn",
    });
    expect(result[0]).toMatchObject({
      id: "local-1",
      turnId: "live-turn",
      startedAt: 2000,
      durationMs: null,
      isLatest: true,
    });
  });

  it("does not bind activeTurnId to a non-last local-* bubble or empty user- suffix", () => {
    const items: AnyItem[] = [
      { type: "userMessage", id: "local-1", text: "first" },
      { type: "userMessage", id: "user-", text: "second" },
    ];
    const result = extractTurnMilestones(items, { activeTurnId: "live-turn" });
    expect(result[0]).toMatchObject({ turnId: null, startedAt: null, durationMs: null });
    // `user-` 空后缀无效，但作为最后一条仍回退到 activeTurnId。
    expect(result[1]).toMatchObject({ turnId: "live-turn", isLatest: true });
  });

  it("derives durationMs from completedAt - startedAt when durationMs is absent", () => {
    const items: AnyItem[] = [
      { type: "userMessage", id: "user-t1", text: "one" },
      { type: "userMessage", id: "user-t2", text: "two" },
      { type: "userMessage", id: "user-t3", text: "three" },
    ];
    const timings = new Map([
      ["t1", { turnId: "t1", startedAt: 1000, completedAt: 4000 }],
      ["t2", { turnId: "t2", startedAt: 5000, completedAt: 4500 }],
      // t3 无记录：不得伪造。
    ]);

    const result = extractTurnMilestones(items, { turnTimings: timings });
    expect(result[0]).toMatchObject({ startedAt: 1000, durationMs: 3000 });
    expect(result[1]).toMatchObject({ startedAt: 5000, durationMs: 0 });
    expect(result[2]).toMatchObject({ turnId: "t3", startedAt: null, durationMs: null });
  });

  it("returns empty preview for whitespace-only user messages", () => {
    const items: AnyItem[] = [
      { type: "userMessage", id: "user-t1", text: "   \n  " },
    ];
    const result = extractTurnMilestones(items);
    expect(result[0].preview).toBe("");
  });

  it("returns empty preview for attachment-only or image-only user messages", () => {
    const items: AnyItem[] = [
      {
        type: "userMessage",
        id: "user-t1",
        text: "",
        attachments: [{ name: "a.pdf", path: "x/a.pdf", size: 10 }],
      },
      {
        type: "userMessage",
        id: "user-t2",
        text: " \n\t ",
        images: [{ path: "x/b.png", media_type: "image/png", size: 20 }],
      },
    ];
    const result = extractTurnMilestones(items);
    expect(result[0].preview).toBe("");
    expect(result[1].preview).toBe("");
  });
});

describe("sampleRailIndices", () => {
  it("returns empty array when there are no turns", () => {
    expect(sampleRailIndices(0, 32, null)).toEqual([]);
    expect(sampleRailIndices(-3, 32, 1)).toEqual([]);
  });

  it("returns all indices when total <= maxTicks", () => {
    expect(sampleRailIndices(5, 32, 2)).toEqual([0, 1, 2, 3, 4]);
    expect(sampleRailIndices(1, 32, null)).toEqual([0]);
  });

  it("caps at maxTicks and always keeps first, active, and last indices", () => {
    const sampled = sampleRailIndices(100, 10, 37);
    expect(sampled.length).toBeLessThanOrEqual(10);
    expect(sampled[0]).toBe(0);
    expect(sampled[sampled.length - 1]).toBe(99);
    expect(sampled).toContain(37);
    // Strictly increasing
    for (let i = 1; i < sampled.length; i++) {
      expect(sampled[i]).toBeGreaterThan(sampled[i - 1]);
    }
  });

  it("keeps first and last when activeOrdinalIndex is null or out of range", () => {
    for (const active of [null, -1, 100, 0, 99] as const) {
      const sampled = sampleRailIndices(100, 32, active);
      expect(sampled.length).toBeLessThanOrEqual(32);
      expect(sampled[0]).toBe(0);
      expect(sampled[sampled.length - 1]).toBe(99);
      for (let i = 1; i < sampled.length; i++) {
        expect(sampled[i]).toBeGreaterThan(sampled[i - 1]);
      }
    }
  });

  it("never exceeds maxTicks even for tiny maxTicks", () => {
    expect(sampleRailIndices(100, 1, 37)).toEqual([99]);
    expect(sampleRailIndices(100, 2, 37)).toEqual([0, 99]);
    expect(sampleRailIndices(100, 0, 37)).toEqual([]);
    expect(sampleRailIndices(100, 3, 37)).toEqual([0, 37, 99]);
  });
});
