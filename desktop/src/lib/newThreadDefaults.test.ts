import { describe, expect, it } from "vitest";
import {
  patchNewThreadDefaults,
  readNewThreadDefaults,
  resolveDraftCwd,
} from "./newThreadDefaults";

function memoryStorage() {
  const m = new Map<string, string>();
  return {
    getItem: (k: string) => m.get(k) ?? null,
    setItem: (k: string, v: string) => {
      m.set(k, v);
    },
    removeItem: (k: string) => {
      m.delete(k);
    },
  };
}

describe("newThreadDefaults", () => {
  it("isolates defaults per slot and validates mode", () => {
    const s = memoryStorage();
    patchNewThreadDefaults(
      "local",
      { mode: "yolo", modelRef: "claude", reasoningEffort: "high", cwd: "/a" },
      s,
    );
    patchNewThreadDefaults(
      "remote:srv1",
      { mode: "normal", modelRef: "gpt", cwd: "/srv/b" },
      s,
    );

    expect(readNewThreadDefaults("local", s)).toEqual({
      mode: "yolo",
      modelRef: "claude",
      reasoningEffort: "high",
      cwd: "/a",
    });
    expect(readNewThreadDefaults("remote:srv1", s)).toEqual({
      mode: "normal",
      modelRef: "gpt",
      cwd: "/srv/b",
    });
  });

  it("ignores malformed JSON and invalid mode values", () => {
    const s = memoryStorage();
    s.setItem("yi-agent.newThreadDefaults:local", "{bad");
    expect(readNewThreadDefaults("local", s)).toEqual({});
    s.setItem(
      "yi-agent.newThreadDefaults:local",
      JSON.stringify({ mode: "bogus", modelRef: 123 }),
    );
    expect(readNewThreadDefaults("local", s)).toEqual({});
  });

  it("keeps previously remembered fields when a patch only updates one field", () => {
    const s = memoryStorage();
    patchNewThreadDefaults("local", { mode: "yolo", modelRef: "claude" }, s);
    patchNewThreadDefaults("local", { reasoningEffort: "high" }, s);
    expect(readNewThreadDefaults("local", s)).toEqual({
      mode: "yolo",
      modelRef: "claude",
      reasoningEffort: "high",
    });
  });

  it("allows clearing nullable fields with null while keeping mode strict", () => {
    const s = memoryStorage();
    patchNewThreadDefaults(
      "local",
      { mode: "yolo", cwd: "/a", modelRef: "claude", reasoningEffort: "high" },
      s,
    );
    const next = patchNewThreadDefaults(
      "local",
      { mode: "bogus" as never, reasoningEffort: null },
      s,
    );
    expect(next).toEqual({ mode: "yolo", cwd: "/a", modelRef: "claude", reasoningEffort: null });
    expect(readNewThreadDefaults("local", s)).toEqual(next);
  });

  it("resolves draft cwd in priority order: preferred -> current -> remembered -> first existing", () => {
    const workspaces = [
      { path: "/missing", exists: false },
      { path: "/w1", exists: true },
      { path: "/w2", exists: true },
    ];
    expect(resolveDraftCwd({ preferredCwd: "/w2", currentThreadCwd: "/w1", workspaces })).toBe("/w2");
    expect(resolveDraftCwd({ currentThreadCwd: "/w2", rememberedCwd: "/w1", workspaces })).toBe("/w2");
    expect(resolveDraftCwd({ currentThreadCwd: "/missing", rememberedCwd: "/w1", workspaces })).toBe("/w1");
    expect(resolveDraftCwd({ workspaces })).toBe("/w1");
    expect(resolveDraftCwd({ workspaces: [{ path: "/missing", exists: false }] })).toBeNull();
  });

  it("allows a preferred cwd that is not in workspaces yet, but ignores one marked missing", () => {
    const workspaces = [
      { path: "/missing", exists: false },
      { path: "/w1", exists: true },
    ];
    expect(resolveDraftCwd({ preferredCwd: "/brand-new", workspaces })).toBe("/brand-new");
    expect(resolveDraftCwd({ preferredCwd: "/missing", workspaces })).toBe("/w1");
  });

  it("does not throw when storage access throws", () => {
    const broken = {
      getItem: () => {
        throw new Error("blocked");
      },
      setItem: () => {
        throw new Error("quota");
      },
      removeItem: () => {
        throw new Error("blocked");
      },
    };
    expect(readNewThreadDefaults("local", broken)).toEqual({});
    expect(patchNewThreadDefaults("local", { mode: "yolo" }, broken)).toEqual({
      mode: "yolo",
    });
  });

  it("does not throw when touching the localStorage getter itself throws", () => {
    // 沙箱 iframe / 隐私模式下光读 `globalThis.localStorage` 就可能抛
    // SecurityError：默认 storage 的解析也必须吞掉。
    const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      get: () => {
        throw new Error("SecurityError");
      },
    });
    try {
      expect(readNewThreadDefaults("local")).toEqual({});
      expect(patchNewThreadDefaults("local", { mode: "yolo" })).toEqual({ mode: "yolo" });
    } finally {
      if (original) Object.defineProperty(globalThis, "localStorage", original);
      else delete (globalThis as { localStorage?: unknown }).localStorage;
    }
  });
});
