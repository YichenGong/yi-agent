import { describe, expect, it } from "vitest";
import {
  LIVE_STAGE_GUIDE_STORAGE_KEY,
  LIVE_STAGE_GUIDE_VERSION,
  hasSeenLiveStageGuide,
  markLiveStageGuideSeen,
  type StorageLike,
} from "./liveStageGuide";

function makeMemoryStorage(initial: Record<string, string> = {}): StorageLike {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => {
      map.set(k, v);
    },
  };
}

describe("liveStageGuide storage", () => {
  it("returns false when unseen and true after marking seen", () => {
    const storage = makeMemoryStorage();
    expect(hasSeenLiveStageGuide(storage)).toBe(false);
    markLiveStageGuideSeen(storage);
    expect(storage.getItem(LIVE_STAGE_GUIDE_STORAGE_KEY)).toBe(LIVE_STAGE_GUIDE_VERSION);
    expect(hasSeenLiveStageGuide(storage)).toBe(true);
  });

  it("treats mismatched version values as unseen", () => {
    const storage = makeMemoryStorage({ [LIVE_STAGE_GUIDE_STORAGE_KEY]: "v0" });
    expect(hasSeenLiveStageGuide(storage)).toBe(false);
  });

  it("degrades safely when storage is null or throws", () => {
    expect(hasSeenLiveStageGuide(null)).toBe(false);
    expect(() => markLiveStageGuideSeen(null)).not.toThrow();

    const broken: StorageLike = {
      getItem: () => {
        throw new Error("SecurityError");
      },
      setItem: () => {
        throw new Error("QuotaExceededError");
      },
    };
    expect(hasSeenLiveStageGuide(broken)).toBe(false);
    expect(() => markLiveStageGuideSeen(broken)).not.toThrow();
  });
});
