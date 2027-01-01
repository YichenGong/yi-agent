import { describe, expect, it } from "vitest";
import {
  buildIslandModel,
  islandModelIsEmpty,
  type IslandInput,
} from "./model";

/** 一条「在跑」的输入。 */
const running = (id: string): IslandInput => ({
  slot: "local", threadId: id,
  title: `title-${id}`,
  status: "running",
  unread: false,
  outcome: null,
  completedAt: 0,
  awaitingSince: null,
});

/** 一条「跑完且未读」的输入。 */
const finished = (id: string, completedAt: number, outcome: IslandInput["outcome"] = "completed"): IslandInput => ({
  slot: "local", threadId: id,
  title: `title-${id}`,
  status: "idle",
  unread: true,
  outcome,
  completedAt,
  awaitingSince: null,
});

/** 一条「在等审批」的输入：状态是 awaiting_approval，且带审批到达时刻。 */
const awaiting = (id: string, awaitingSince: number): IslandInput => ({
  slot: "local", threadId: id,
  title: `title-${id}`,
  status: "awaiting_approval",
  unread: false,
  outcome: null,
  completedAt: 0,
  awaitingSince,
});

describe("buildIslandModel", () => {
  it("returns an empty model when nothing is running and nothing is unread", () => {
    const m = buildIslandModel([], null);
    expect(m).toEqual({ awaiting: [], running: [], finished: [], finishedOverflow: 0 });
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

  it("reports awaiting threads in their own bucket", () => {
    const m = buildIslandModel([awaiting("a", 1000)], null);
    expect(m.awaiting.map((x) => x.threadId)).toEqual(["a"]);
    expect(m.running).toEqual([]);
    expect(m.finished).toEqual([]);
    expect(islandModelIsEmpty(m)).toBe(false);
  });

  it("does not also report an awaiting thread as finished", () => {
    // 上一轮跑完没读 + 新一轮卡在审批：只能出现在等审批里（决策 8）。
    const m = buildIslandModel(
      [{ ...awaiting("a", 1000), unread: true, completedAt: 500 }],
      null,
    );
    expect(m.awaiting.map((x) => x.threadId)).toEqual(["a"]);
    expect(m.finished).toEqual([]);
  });

  it("does not also report a running thread as finished", () => {
    // 正在跑（含重启后 auto-resume 续跑）的会话不能同时落入 finished 桶。
    const m = buildIslandModel(
      [{ ...running("a"), unread: true, completedAt: 500 }],
      null,
    );
    expect(m.running.map((x) => x.threadId)).toEqual(["a"]);
    expect(m.finished).toEqual([]);
  });

  it("does not also report an awaiting thread as running", () => {
    const m = buildIslandModel([{ ...awaiting("a", 1000), status: "running" }], null);
    expect(m.awaiting).toHaveLength(1);
    expect(m.running).toEqual([]);
  });

  it("still shows the current thread while it awaits approval", () => {
    // 决策 7：选中不等于正在看，任务此刻确实停着等你。
    const m = buildIslandModel([awaiting("a", 1000)], "a");
    expect(m.awaiting.map((x) => x.threadId)).toEqual(["a"]);
  });

  it("ignores the awaiting_approval status when no approval request arrived", () => {
    // 决策 9：以收到的审批请求为准，否则点进去会没有审批框。
    const m = buildIslandModel(
      [{ ...awaiting("a", 1000), awaitingSince: null }],
      null,
    );
    expect(m.awaiting).toEqual([]);
    expect(islandModelIsEmpty(m)).toBe(true);
  });

  it("sorts awaiting longest-waiting first", () => {
    const m = buildIslandModel([awaiting("b", 2000), awaiting("a", 1000)], null);
    expect(m.awaiting.map((x) => x.threadId)).toEqual(["a", "b"]);
  });

  it("sorts awaiting by id when the timestamps tie", () => {
    const m = buildIslandModel([awaiting("b", 1000), awaiting("a", 1000)], null);
    expect(m.awaiting.map((x) => x.threadId)).toEqual(["a", "b"]);
  });

  it("gives awaiting priority within the shared three-row quota", () => {
    const m = buildIslandModel(
      [
        awaiting("a1", 1000),
        awaiting("a2", 2000),
        awaiting("a3", 3000),
        finished("f1", 500),
      ],
      null,
    );
    expect(m.awaiting).toHaveLength(3);
    expect(m.finished).toEqual([]);
    expect(m.finishedOverflow).toBe(1);
  });

  it("counts awaiting and finished together against the quota", () => {
    const m = buildIslandModel(
      [awaiting("a1", 1000), finished("f1", 500), finished("f2", 400), finished("f3", 300)],
      null,
    );
    expect(m.awaiting).toHaveLength(1);
    expect(m.finished).toHaveLength(2);
    expect(m.finishedOverflow).toBe(1);
  });

  it("does not mutate the input array when awaiting is present", () => {
    const inputs = [awaiting("b", 2000), awaiting("a", 1000)];
    buildIslandModel(inputs, null);
    expect(inputs.map((i) => i.threadId)).toEqual(["b", "a"]);
  });

  it("only excludes the current thread when both slot and threadId match", () => {
    const remoteFinished: IslandInput = {
      ...finished("a", 100),
      slot: "gpu-1",
    };
    const localFinished = finished("a", 100);

    // 当前打开 local:a 时，应排除 local:a，但不应误排除 gpu-1:a。
    const m = buildIslandModel([localFinished, remoteFinished], "a", "local");
    expect(m.finished).toHaveLength(1);
    expect(m.finished[0].slot).toBe("gpu-1");
    expect(m.finished[0].threadId).toBe("a");

    // 反向用非默认槽位：若第三参数被忽略或写死成 "local"，这里会误排除 local:a，
    // 只剩 gpu-1:a，下面的断言立刻失败（参数默认值的坑）。
    const mirrored = buildIslandModel([localFinished, remoteFinished], "a", "gpu-1");
    expect(mirrored.finished).toHaveLength(1);
    expect(mirrored.finished[0].slot).toBe("local");
    expect(mirrored.finished[0].threadId).toBe("a");
  });
});

