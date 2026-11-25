import { describe, expect, it } from "vitest";
import {
  buildIslandModel,
  islandModelIsEmpty,
  type IslandInput,
} from "./model";

/** 一条「在跑」的输入。 */
const running = (id: string): IslandInput => ({
  threadId: id,
  title: `title-${id}`,
  status: "running",
  unread: false,
  outcome: null,
  completedAt: 0,
});

/** 一条「跑完且未读」的输入。 */
const finished = (id: string, completedAt: number, outcome: IslandInput["outcome"] = "completed"): IslandInput => ({
  threadId: id,
  title: `title-${id}`,
  status: "idle",
  unread: true,
  outcome,
  completedAt,
});

describe("buildIslandModel", () => {
  it("returns an empty model when nothing is running and nothing is unread", () => {
    const m = buildIslandModel([], null);
    expect(m).toEqual({ running: [], finished: [], finishedOverflow: 0 });
    expect(islandModelIsEmpty(m)).toBe(true);
  });

  it("reports only running threads when nothing finished", () => {
    const m = buildIslandModel([running("b"), running("a")], null);
    expect(m.running.map((r) => r.threadId)).toEqual(["a", "b"]);
    expect(m.finished).toEqual([]);
  });

  it("reports only finished threads when nothing is running", () => {
    const m = buildIslandModel([finished("a", 100)], null);
    expect(m.running).toEqual([]);
    expect(m.finished).toHaveLength(1);
    expect(islandModelIsEmpty(m)).toBe(false);
  });

  // 设计文档 §4.2：awaiting_approval 在等人，不算在跑。
  it("does not treat awaiting_approval as running", () => {
    const waiting: IslandInput = { ...running("a"), status: "awaiting_approval" };
    expect(buildIslandModel([waiting], null).running).toEqual([]);
  });

  // 设计文档 §4.2：当前正在看的会话跑完不该提示。store.select 已清 unread，
  // 这里再钉一次，防止将来有人改 select 语义时把岛带坏。
  it("excludes the currently selected thread from finished", () => {
    const m = buildIslandModel([finished("a", 100)], "a");
    expect(m.finished).toEqual([]);
    expect(islandModelIsEmpty(m)).toBe(true);
  });

  it("still reports the current thread as running", () => {
    const m = buildIslandModel([running("a")], "a");
    expect(m.running.map((r) => r.threadId)).toEqual(["a"]);
  });

  it("sorts finished newest first", () => {
    const m = buildIslandModel(
      [finished("old", 100), finished("new", 300), finished("mid", 200)],
      null,
    );
    expect(m.finished.map((f) => f.threadId)).toEqual(["new", "mid", "old"]);
  });

  it("caps finished at three and counts the overflow", () => {
    const m = buildIslandModel(
      [finished("a", 100), finished("b", 200), finished("c", 300), finished("d", 400), finished("e", 500)],
      null,
    );
    expect(m.finished.map((f) => f.threadId)).toEqual(["e", "d", "c"]);
    expect(m.finishedOverflow).toBe(2);
  });

  it("reports zero overflow at exactly three", () => {
    const m = buildIslandModel([finished("a", 1), finished("b", 2), finished("c", 3)], null);
    expect(m.finishedOverflow).toBe(0);
  });

  // 服务端没给 outcome 时不能谎报失败：按完成显示。
  it("falls back to completed when outcome is unknown", () => {
    const m = buildIslandModel([finished("a", 100, null)], null);
    expect(m.finished[0].outcome).toBe("completed");
  });

  it("carries the three outcomes through unchanged", () => {
    const m = buildIslandModel(
      [finished("a", 100, "failed"), finished("b", 200, "interrupted")],
      null,
    );
    expect(m.finished.map((f) => f.outcome)).toEqual(["interrupted", "failed"]);
  });

  it("does not mutate the input array", () => {
    const input = [finished("a", 100), finished("b", 200)];
    buildIslandModel(input, null);
    expect(input.map((i) => i.threadId)).toEqual(["a", "b"]);
  });
});

import { ISLAND_WIDTH_PX } from "./model";

describe("ISLAND_WIDTH_PX", () => {
  it("is the fixed island width agreed in the spec", () => {
    // 472 是实测的「混合形态 + 长标题」最大宽度。改这个数字必须同时改
    // island.html 的 #root 与 island.rs 的 INITIAL_WIDTH（见 spec §3.1/§3.3）。
    expect(ISLAND_WIDTH_PX).toBe(472);
  });
});
