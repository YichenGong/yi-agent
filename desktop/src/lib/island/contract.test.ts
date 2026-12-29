import { describe, expect, it } from "vitest";
import geometry from "./geometry.json";
import contract from "./model-contract.json";
import {
  COMPACT_MIN_HEIGHT_PX,
  COMPACT_NO_NOTCH_BODY_WIDTH_PX,
  COMPACT_WING_WIDTH_PX,
  EXPANDED_NO_NOTCH_TOP_PADDING_PX,
  ISLAND_BODY_WIDTH_PX,
  ISLAND_EAR_WIDTH_PX,
  ISLAND_EXPANDED_WIDTH_PX,
  computeCompactSize,
} from "./notch";
import { islandModelIsEmpty, type IslandModel } from "./model";

/**
 * 跨端契约夹具的双端校验（TS 半）：
 * 几何常量与 `geometry.json` 必须逐值相等；`model-contract.json` 的样本必须
 * 满足 `IslandModel` / `ScreenNotchInfo` 的 wire 形态与缺省语义。
 * Rust 半在 `desktop/src-tauri/src/island.rs` 的 `#[cfg(test)] mod tests` 里
 * 消费同一份 JSON，任何一边漂移都会红。
 */
describe("geometry.json contract", () => {
  it("matches the exported notch.ts constants value for value", () => {
    expect(ISLAND_EAR_WIDTH_PX).toBe(geometry.earWidth);
    expect(ISLAND_BODY_WIDTH_PX).toBe(geometry.bodyWidth);
    expect(ISLAND_EXPANDED_WIDTH_PX).toBe(geometry.bodyWidth + geometry.earWidth * 2);
    expect(COMPACT_WING_WIDTH_PX).toBe(geometry.compactWingWidth);
    expect(COMPACT_NO_NOTCH_BODY_WIDTH_PX).toBe(geometry.compactNoNotchBodyWidth);
    expect(COMPACT_MIN_HEIGHT_PX).toBe(geometry.compactMinHeight);
    expect(EXPANDED_NO_NOTCH_TOP_PADDING_PX).toBe(geometry.expandedNoNotchTopPadding);
  });

  it("keeps the exact numbers both Rust and TS rely on", () => {
    expect(geometry).toEqual({
      earWidth: 10,
      bodyWidth: 472,
      compactWingWidth: 84,
      compactNoNotchBodyWidth: 200,
      compactMinHeight: 32,
      expandedNoNotchTopPadding: 10,
    });
  });
});

describe("model-contract.json contract (TS side)", () => {
  // JSON import widens literals (e.g. `outcome` becomes `string`), so assert the
  // runtime shape and pin it to the TS type with a cast once the fields check out.
  const fullModel = contract.fullModel as unknown as IslandModel;
  const emptyModel = contract.emptyModel as unknown as IslandModel;

  it("fullModel carries every section with the wire field names", () => {
    expect(fullModel.awaiting).toHaveLength(1);
    expect(fullModel.awaiting[0]).toEqual({
      slot: "remote-a",
      threadId: "thread-await",
      title: "Approve the pending tool call",
      awaitingSince: 1700000000000,
    });
    expect(fullModel.running).toEqual([
      { slot: "local", threadId: "thread-run", title: "Refactor the island geometry" },
    ]);
    expect(fullModel.finished).toEqual([
      {
        slot: "remote-b",
        threadId: "thread-done",
        title: "Summarize the notes",
        outcome: "completed",
        completedAt: 1700000005000,
      },
    ]);
    expect(fullModel.finishedOverflow).toBe(2);
    expect(["completed", "failed", "interrupted"]).toContain(fullModel.finished[0].outcome);
  });

  it("legacyModelWithoutSlot keeps the shared wire shape (slot optional in older payloads)", () => {
    expect(contract.legacyModelWithoutSlot.awaiting).toHaveLength(1);
    expect(contract.legacyModelWithoutSlot.running).toHaveLength(1);
    expect(contract.legacyModelWithoutSlot.finished).toHaveLength(1);
    expect(contract.legacyModelWithoutSlot.finished[0].outcome).toBe("failed");
    expect("slot" in contract.legacyModelWithoutSlot.awaiting[0]).toBe(false);
  });

  it("islandModelIsEmpty is true only for emptyModel", () => {
    expect(islandModelIsEmpty(emptyModel)).toBe(true);
    expect(islandModelIsEmpty(fullModel)).toBe(false);
  });

  it("computeCompactSize returns the expected sizes for both screen samples", () => {
    expect(computeCompactSize(contract.notchScreen)).toEqual({
      bodyWidth: 180 + 84 * 2,
      totalWidth: 180 + 84 * 2 + 20,
      height: 32,
      notchSpacerWidth: 180,
    });
    expect(computeCompactSize(contract.noNotchScreen)).toEqual({
      bodyWidth: 200,
      totalWidth: 220,
      height: 32,
      notchSpacerWidth: 0,
    });
  });
});
