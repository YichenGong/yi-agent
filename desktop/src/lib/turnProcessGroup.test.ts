import { describe, expect, it } from "vitest";
import type { Item, ToolStatus } from "./protocol";
import type { NoticeItem, ReasoningItem } from "./session";
import {
  groupTranscriptByTurn,
  projectVisibleTranscript,
  type TranscriptBlock,
} from "./turnProcessGroup";

type TranscriptItem = Item | NoticeItem | ReasoningItem;

const user = (id: string): Item => ({ type: "userMessage", id, text: "build it" });
const agent = (id: string, text = "reply"): Item => ({ type: "agentMessage", id, text });
const thinking = (id: string): Item => ({
  type: "thinking",
  id,
  text: "hmm",
  redacted: false,
});
const toolCall = (id: string, status: ToolStatus = "completed"): Item => ({
  type: "toolCall",
  id,
  call_id: `call-${id}`,
  name: "bash",
  input: { command: "ls" },
  status,
});
const notice = (id: string, text = "/compact finished"): NoticeItem => ({
  type: "notice",
  id,
  text,
});
const reasoning = (id: string): ReasoningItem => ({ type: "reasoning", id, text: "stream" });

const idle = { turnActive: false, activeTurnId: null as string | null };
const active = (turnId: string) => ({ turnActive: true, activeTurnId: turnId });

function turnBlock(block: TranscriptBlock) {
  if (block.kind !== "turn") {
    throw new Error(`expected a turn block, got ${block.kind}`);
  }
  return block;
}

describe("groupTranscriptByTurn", () => {
  it("returns no blocks for an empty transcript", () => {
    expect(groupTranscriptByTurn([], idle)).toEqual([]);
  });

  it("keeps items before the first user message as standalone blocks", () => {
    const items = [agent("a0"), notice("n0"), user("user-t1"), agent("a1")];
    expect(groupTranscriptByTurn(items, idle)).toEqual([
      { kind: "standalone", index: 0 },
      { kind: "standalone", index: 1 },
      {
        kind: "turn",
        groupKey: "user-t1",
        userIndex: 2,
        turnId: "t1",
        processIndices: [],
        finalReportIndex: 3,
        trailingIndices: [],
        isActive: false,
        toolCallCount: 0,
      },
    ]);
  });

  it("emits standalone blocks when there is no user message at all", () => {
    const items = [thinking("th"), agent("a1")];
    expect(groupTranscriptByTurn(items, idle)).toEqual([
      { kind: "standalone", index: 0 },
      { kind: "standalone", index: 1 },
    ]);
  });

  it("groups a simple question-answer turn with no process items", () => {
    const items = [user("user-t1"), agent("a1")];
    expect(groupTranscriptByTurn(items, idle)).toEqual([
      {
        kind: "turn",
        groupKey: "user-t1",
        userIndex: 0,
        turnId: "t1",
        processIndices: [],
        finalReportIndex: 1,
        trailingIndices: [],
        isActive: false,
        toolCallCount: 0,
      },
    ]);
  });

  it("folds the process of a completed development turn and keeps the final report", () => {
    const items = [
      user("user-t9"),
      thinking("th1"),
      agent("mid", "interim update"),
      toolCall("tc1"),
      agent("final", "final report"),
    ];
    expect(groupTranscriptByTurn(items, idle)).toEqual([
      {
        kind: "turn",
        groupKey: "user-t9",
        userIndex: 0,
        turnId: "t9",
        processIndices: [1, 2, 3],
        finalReportIndex: 4,
        trailingIndices: [],
        isActive: false,
        toolCallCount: 1,
      },
    ]);
  });

  it("puts every body item of the active turn into the process", () => {
    const items = [
      user("user-t9"),
      thinking("th1"),
      agent("mid", "interim"),
      toolCall("tc1"),
      agent("final", "still streaming"),
    ];
    expect(groupTranscriptByTurn(items, active("t9"))).toEqual([
      {
        kind: "turn",
        groupKey: "user-t9",
        userIndex: 0,
        turnId: "t9",
        processIndices: [1, 2, 3, 4],
        finalReportIndex: null,
        trailingIndices: [],
        isActive: true,
        toolCallCount: 1,
      },
    ]);
  });

  it("marks only the last turn as active while a turn is running", () => {
    const items = [
      user("user-t1"),
      thinking("th1"),
      agent("final1"),
      user("user-t2"),
      toolCall("tc2"),
    ];
    const blocks = groupTranscriptByTurn(items, active("t2"));
    expect(blocks).toHaveLength(2);
    expect(turnBlock(blocks[0]).isActive).toBe(false);
    expect(turnBlock(blocks[0]).finalReportIndex).toBe(2);
    const second = turnBlock(blocks[1]);
    expect(second.isActive).toBe(true);
    expect(second.turnId).toBe("t2");
    expect(second.processIndices).toEqual([4]);
    expect(second.finalReportIndex).toBeNull();
  });

  it("keeps tool calls as the process when an interrupted turn has no agent message", () => {
    const items = [user("user-t2"), toolCall("tc1", "failed"), toolCall("tc2", "running")];
    expect(groupTranscriptByTurn(items, idle)).toEqual([
      {
        kind: "turn",
        groupKey: "user-t2",
        userIndex: 0,
        turnId: "t2",
        processIndices: [1, 2],
        finalReportIndex: null,
        trailingIndices: [],
        isActive: false,
        toolCallCount: 2,
      },
    ]);
  });

  it("keeps a thinking-only turn as process with no final report", () => {
    const items = [user("user-t4"), thinking("th")];
    const block = turnBlock(groupTranscriptByTurn(items, idle)[0]);
    expect(block.processIndices).toEqual([1]);
    expect(block.finalReportIndex).toBeNull();
    expect(block.trailingIndices).toEqual([]);
  });

  it("puts items after the final report into trailingIndices", () => {
    const items = [
      user("user-t3"),
      thinking("th"),
      agent("final", "report"),
      notice("n1", "compacted"),
      notice("n2", "tip"),
    ];
    expect(groupTranscriptByTurn(items, idle)).toEqual([
      {
        kind: "turn",
        groupKey: "user-t3",
        userIndex: 0,
        turnId: "t3",
        processIndices: [1],
        finalReportIndex: 2,
        trailingIndices: [3, 4],
        isActive: false,
        toolCallCount: 0,
      },
    ]);
  });

  it("keeps trailing notices out of the process for a simple question-answer turn", () => {
    const items = [user("user-t4"), agent("final"), notice("n1")];
    const block = turnBlock(groupTranscriptByTurn(items, idle)[0]);
    expect(block.processIndices).toEqual([]);
    expect(block.finalReportIndex).toBe(1);
    expect(block.trailingIndices).toEqual([2]);
  });

  it("does not count trailing tool calls towards the fold's toolCallCount", () => {
    const items = [user("user-t6"), thinking("th"), agent("final"), toolCall("tc1")];
    const block = turnBlock(groupTranscriptByTurn(items, idle)[0]);
    expect(block.trailingIndices).toEqual([3]);
    expect(block.toolCallCount).toBe(0);
  });

  it("treats reasoning blocks as process items", () => {
    const items = [user("user-t5"), reasoning("r1"), agent("mid"), agent("final")];
    const block = turnBlock(groupTranscriptByTurn(items, idle)[0]);
    expect(block.processIndices).toEqual([1, 2]);
    expect(block.finalReportIndex).toBe(3);
    expect(block.toolCallCount).toBe(0);
  });

  it("binds a local optimistic user bubble to activeTurnId while the turn is active", () => {
    const items = [user("local-7"), thinking("th"), toolCall("tc")];
    const block = turnBlock(groupTranscriptByTurn(items, active("t-abc"))[0]);
    expect(block.groupKey).toBe("local-7");
    expect(block.turnId).toBe("t-abc");
    expect(block.isActive).toBe(true);
    expect(block.processIndices).toEqual([1, 2]);
    expect(block.finalReportIndex).toBeNull();
    expect(block.toolCallCount).toBe(1);
  });

  it("leaves turnId null for a settled local bubble", () => {
    const items = [user("local-7"), agent("a1")];
    const block = turnBlock(groupTranscriptByTurn(items, idle)[0]);
    expect(block.turnId).toBeNull();
  });

  it("does not bind an earlier local bubble to the active turn id", () => {
    const items = [user("local-1"), agent("a1"), user("user-t2"), thinking("th")];
    const blocks = groupTranscriptByTurn(items, active("t2"));
    expect(turnBlock(blocks[0]).turnId).toBeNull();
    expect(turnBlock(blocks[0]).isActive).toBe(false);
    expect(turnBlock(blocks[1]).turnId).toBe("t2");
    expect(turnBlock(blocks[1]).isActive).toBe(true);
  });

  it("starts a new turn for an interjected user message and never folds it", () => {
    const items = [user("local-1"), agent("a1"), agent("final"), user("local-2"), agent("a2")];
    const blocks = groupTranscriptByTurn(items, idle);
    expect(blocks.map((block) => block.kind)).toEqual(["turn", "turn"]);
    const first = turnBlock(blocks[0]);
    expect(first.userIndex).toBe(0);
    expect(first.processIndices).toEqual([1]);
    expect(first.finalReportIndex).toBe(2);
    const second = turnBlock(blocks[1]);
    expect(second.userIndex).toBe(3);
    expect(second.processIndices).toEqual([]);
    expect(second.finalReportIndex).toBe(4);
  });

  it("handles back-to-back user messages with an empty first turn body", () => {
    const items = [user("user-t1"), user("local-2"), thinking("th")];
    const blocks = groupTranscriptByTurn(items, idle);
    expect(blocks).toHaveLength(2);
    expect(turnBlock(blocks[0])).toEqual({
      kind: "turn",
      groupKey: "user-t1",
      userIndex: 0,
      turnId: "t1",
      processIndices: [],
      finalReportIndex: null,
      trailingIndices: [],
      isActive: false,
      toolCallCount: 0,
    });
    const second = turnBlock(blocks[1]);
    expect(second.userIndex).toBe(1);
    expect(second.processIndices).toEqual([2]);
    expect(second.finalReportIndex).toBeNull();
  });

  it("leaves turnId null when the user message id does not carry a server turn", () => {
    const items = [user("user-"), agent("a1")];
    const block = turnBlock(groupTranscriptByTurn(items, idle)[0]);
    expect(block.turnId).toBeNull();
    expect(block.groupKey).toBe("user-");
  });

  it("never mutates the input array", () => {
    const items: TranscriptItem[] = [user("user-t1"), thinking("th"), agent("final")];
    const snapshot = items.map((item) => item.id);
    const frozen = Object.freeze(items);
    const blocks = groupTranscriptByTurn(frozen, idle);
    expect(blocks).toHaveLength(1);
    expect(items.map((item) => item.id)).toEqual(snapshot);
  });
});

describe("projectVisibleTranscript", () => {
  it("returns empty projection for empty transcript", () => {
    const proj = projectVisibleTranscript([], new Map(), 0);
    expect(proj.visibleRawIndices).toEqual([]);
    expect(proj.rawToVisible.length).toBe(0);
  });

  it("includes standalone items and excludes collapsed settled process items", () => {
    const items = [
      { type: "notice" as const, id: "n0", text: "banner" },
      { type: "userMessage" as const, id: "user-t1", text: "q1" },
      { type: "thinking" as const, id: "th1", text: "hmm", redacted: false },
      { type: "toolCall" as const, id: "tc1", call_id: "c1", name: "bash", input: {}, status: "completed" as const },
      { type: "agentMessage" as const, id: "a1", text: "done" },
      { type: "notice" as const, id: "n1", text: "after" },
    ];
    const blocks = groupTranscriptByTurn(items, { turnActive: false, activeTurnId: null });
    const proj = projectVisibleTranscript(blocks, new Map(), items.length);

    expect(proj.visibleRawIndices).toEqual([0, 1, 4, 5]);
    expect(Array.from(proj.rawToVisible)).toEqual([0, 1, -1, -1, 2, 3]);
  });

  it("includes active turn process items by default and hides them when manually collapsed", () => {
    const items = [
      { type: "userMessage" as const, id: "user-t1", text: "run kanban" },
      { type: "thinking" as const, id: "th1", text: "step 1", redacted: false },
      { type: "toolCall" as const, id: "tc1", call_id: "c1", name: "read", input: {}, status: "completed" as const },
      { type: "agentMessage" as const, id: "a1", text: "working..." },
    ];
    const blocks = groupTranscriptByTurn(items, { turnActive: true, activeTurnId: "t1" });

    const expandedProj = projectVisibleTranscript(blocks, new Map(), items.length);
    expect(expandedProj.visibleRawIndices).toEqual([0, 1, 2, 3]);
    expect(Array.from(expandedProj.rawToVisible)).toEqual([0, 1, 2, 3]);

    const collapsedProj = projectVisibleTranscript(
      blocks,
      new Map([["user-t1", false]]),
      items.length,
    );
    expect(collapsedProj.visibleRawIndices).toEqual([0]);
    expect(Array.from(collapsedProj.rawToVisible)).toEqual([0, -1, -1, -1]);
  });

  it("includes manually expanded settled turn process items in ascending order", () => {
    const items = [
      { type: "userMessage" as const, id: "user-t1", text: "q1" },
      { type: "thinking" as const, id: "th1", text: "t1", redacted: false },
      { type: "agentMessage" as const, id: "a1", text: "r1" },
      { type: "userMessage" as const, id: "user-t2", text: "q2" },
      { type: "thinking" as const, id: "th2", text: "t2", redacted: false },
      { type: "agentMessage" as const, id: "a2", text: "r2" },
    ];
    const blocks = groupTranscriptByTurn(items, { turnActive: false, activeTurnId: null });
    const proj = projectVisibleTranscript(blocks, new Map([["user-t1", true]]), items.length);

    expect(proj.visibleRawIndices).toEqual([0, 1, 2, 3, 5]);
    expect(Array.from(proj.rawToVisible)).toEqual([0, 1, 2, 3, -1, 4]);
  });
});
