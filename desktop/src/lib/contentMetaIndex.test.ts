import { describe, expect, it } from "vitest";
import type { StorageLike } from "./remoteConfig";
import {
  CONTENT_META_INDEX_KEY,
  CONTENT_META_INDEX_MAX_ENTRIES,
  DESKTOP_CONTENT_META_INDEX_KEY,
  contentMetaKeyFor,
  readContentMetaIndex,
  removeContentMetaIndex,
  writeContentMetaIndex,
  type ContentMetaItem,
} from "./contentMetaIndex";

function memStorage(): StorageLike & { map: Map<string, string> } {
  const map = new Map<string, string>();
  return {
    map,
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => void map.set(k, v),
    removeItem: (k) => void map.delete(k),
  };
}

describe("contentMetaIndex", () => {
  it("selects distinct keys for remote and desktop caches", () => {
    expect(contentMetaKeyFor(false)).toBe(CONTENT_META_INDEX_KEY);
    expect(contentMetaKeyFor(true)).toBe(DESKTOP_CONTENT_META_INDEX_KEY);
  });

  it("round-trips entries sorted by savedAt desc and capped at 20", () => {
    const s = memStorage();
    const input: ContentMetaItem[] = Array.from({ length: 25 }, (_, i) => ({
      threadId: `t-${i}`,
      savedAt: 1000 + i,
      lastServerItemId: `item-${i}`,
      trimmed: i % 2 === 0,
      contentEpoch: i,
    }));
    writeContentMetaIndex(s, input);
    const out = readContentMetaIndex(s);
    expect(out).toHaveLength(CONTENT_META_INDEX_MAX_ENTRIES);
    expect(out[0].threadId).toBe("t-24");
    expect(out[out.length - 1].threadId).toBe("t-5");
    expect(out[0]).toEqual({
      threadId: "t-24",
      savedAt: 1024,
      lastServerItemId: "item-24",
      trimmed: true,
      contentEpoch: 24,
    });
  });

  it("degrades to empty array on corrupt json, wrong version, or bad items", () => {
    const s = memStorage();
    s.setItem(CONTENT_META_INDEX_KEY, "{broken");
    expect(readContentMetaIndex(s)).toEqual([]);

    s.setItem(CONTENT_META_INDEX_KEY, JSON.stringify({ version: 99, entries: [] }));
    expect(readContentMetaIndex(s)).toEqual([]);

    s.setItem(
      CONTENT_META_INDEX_KEY,
      JSON.stringify({
        version: 1,
        entries: [
          null,
          { threadId: "", savedAt: 1 },
          {
            threadId: "ok",
            savedAt: 42,
            lastServerItemId: null,
            trimmed: false,
            contentEpoch: null,
          },
        ],
      }),
    );
    expect(readContentMetaIndex(s)).toEqual([
      {
        threadId: "ok",
        savedAt: 42,
        lastServerItemId: null,
        trimmed: false,
        contentEpoch: null,
      },
    ]);
  });

  it("swallows storage errors on read, write, and remove", () => {
    const broken: StorageLike = {
      getItem: () => {
        throw new Error("denied");
      },
      setItem: () => {
        throw new Error("quota");
      },
      removeItem: () => {
        throw new Error("denied");
      },
    };
    expect(readContentMetaIndex(broken)).toEqual([]);
    expect(() =>
      writeContentMetaIndex(broken, [
        {
          threadId: "t1",
          savedAt: 1,
          lastServerItemId: null,
          trimmed: false,
          contentEpoch: null,
        },
      ]),
    ).not.toThrow();
    expect(() => removeContentMetaIndex(broken)).not.toThrow();
  });
});
