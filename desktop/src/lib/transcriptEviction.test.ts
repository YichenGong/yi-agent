import { describe, expect, it } from "vitest";
import {
  MAX_RESIDENT_TRANSCRIPTS,
  TranscriptResidencyTracker,
} from "./transcriptEviction";

function select(
  tracker: TranscriptResidencyTracker,
  residentIds: string[],
  protectedIds: string[] = [],
  maxResident?: number,
): string[] {
  return tracker.selectEvictions({
    residentIds,
    protectedIds: new Set(protectedIds),
    ...(maxResident === undefined ? {} : { maxResident }),
  });
}

describe("TranscriptResidencyTracker", () => {
  it("declares a budget of six resident transcripts", () => {
    expect(MAX_RESIDENT_TRANSCRIPTS).toBe(6);
  });

  it("evicts nothing while the resident count fits the budget", () => {
    const t = new TranscriptResidencyTracker();
    t.touch("a");
    t.touch("b");

    expect(select(t, ["a", "b"])).toEqual([]);
    expect(select(t, ["a", "b"], [], 2)).toEqual([]);
  });

  it("evicts the least recently used threads until the budget holds", () => {
    const t = new TranscriptResidencyTracker();
    for (const id of ["a", "b", "c", "d"]) t.touch(id);

    // 最旧的先走，返回顺序即淘汰顺序（旧 -> 新）。
    expect(select(t, ["a", "b", "c", "d"], [], 2)).toEqual(["a", "b"]);
  });

  it("stops at the first non-protected candidates when protection makes up the budget", () => {
    const t = new TranscriptResidencyTracker();
    for (const id of ["a", "b", "c"]) t.touch(id);

    // b、c 受保护且已占满 2 个名额：a 可淘汰，但淘汰后仍有 2 个驻留，到此为止。
    expect(select(t, ["a", "b", "c"], ["b", "c"], 2)).toEqual(["a"]);
  });

  it("never returns a protected thread even when protection alone exceeds the budget", () => {
    const t = new TranscriptResidencyTracker();
    t.touch("p1");
    t.touch("p2");
    t.touch("p3");
    t.touch("idle");

    // 三个受保护会话本身就超预算，也不能把它们塞进返回列表。
    expect(select(t, ["p1", "p2", "p3", "idle"], ["p1", "p2", "p3"], 2)).toEqual(["idle"]);
    expect(select(t, ["p1", "p2", "p3"], ["p1", "p2", "p3"], 2)).toEqual([]);
  });

  it("re-touching an old thread takes it out of the eviction front", () => {
    const t = new TranscriptResidencyTracker();
    t.touch("a");
    t.touch("b");
    t.touch("c");
    t.touch("a");

    expect(select(t, ["a", "b", "c"], [], 2)).toEqual(["b"]);
  });

  it("treats never-touched residents as the oldest, ahead of every touched one", () => {
    const t = new TranscriptResidencyTracker();
    t.touch("touched-old");
    t.touch("touched-new");

    // "untouched-a" 和 "untouched-b" 都没 touch 过（例如后台推送预取），按传入
    // 顺序视作最旧；它们必须先于任何 touch 过的会话被淘汰。
    const evicted = select(t, ["untouched-a", "touched-old", "untouched-b", "touched-new"], [], 2);
    expect(evicted).toEqual(["untouched-a", "untouched-b"]);
  });

  it("ranks touched threads for ids that are no longer resident without resurrecting them", () => {
    const t = new TranscriptResidencyTracker();
    t.touch("gone");
    t.touch("a");
    t.touch("b");
    t.touch("c");

    // "gone" 不在 resident 里：历史记录不影响当前选择，也不会被返回。
    expect(select(t, ["a", "b", "c"], [], 2)).toEqual(["a"]);
    expect(select(t, [], [], 0)).toEqual([]);
  });

  it("forgets a thread so its history no longer influences ordering", () => {
    const t = new TranscriptResidencyTracker();
    t.touch("a");
    t.touch("b");
    t.touch("c");
    t.forget("a");
    t.touch("a");

    // forget 之后重新 touch，a 现在是最新的；最旧的变成 b。
    expect(select(t, ["a", "b", "c"], [], 2)).toEqual(["b"]);
  });

  it("clears every remembered thread", () => {
    const t = new TranscriptResidencyTracker();
    t.touch("a");
    t.touch("b");
    t.clear();
    t.touch("b");

    // clear 后再 touch b：a、c 没有记录，按「未 touch」排在最前，b 反成最新。
    expect(select(t, ["a", "b", "c"], [], 1)).toEqual(["a", "c"]);
  });

  it("does not mutate the caller's resident list", () => {
    const t = new TranscriptResidencyTracker();
    t.touch("a");
    t.touch("b");
    t.touch("c");
    const resident = ["a", "b", "c"];

    select(t, resident, [], 1);

    expect(resident).toEqual(["a", "b", "c"]);
  });

  it("handles a single-pass Iterable without exhausting it on a second scan", () => {
    const t = new TranscriptResidencyTracker();
    t.touch("a");
    t.touch("b");
    function* ids() {
      yield "untouched";
      yield "a";
      yield "b";
    }

    const evicted = t.selectEvictions({
      residentIds: ids(),
      protectedIds: new Set(),
      maxResident: 1,
    });
    expect(evicted).toEqual(["untouched", "a"]);
  });
});
