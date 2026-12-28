import { describe, expect, it, vi } from "vitest";
import {
  applyHostDataset,
  applyPlatformAttribute,
  detectPlatform,
  isIos,
  isMacOS,
  isRemoteClient,
  isTauriRuntime,
  isWindows,
  modKeyLabel,
  openExternalLink,
} from "./platform";
import { REMOTE_STORAGE_KEY, type StorageLike } from "./remoteConfig";

function storages(entries: Record<string, string> = {}): StorageLike {
  const map = new Map(Object.entries(entries));
  return {
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => void map.set(k, v),
    removeItem: (k: string) => void map.delete(k),
  };
}

describe("isTauriRuntime", () => {
  it("is true when window exposes __TAURI_INTERNALS__", () => {
    expect(isTauriRuntime({ __TAURI_INTERNALS__: {} })).toBe(true);
  });

  it("is false without __TAURI_INTERNALS__ or a window", () => {
    expect(isTauriRuntime({})).toBe(false);
    expect(isTauriRuntime({ __TAURI_INTERNALS__: undefined })).toBe(false);
    expect(isTauriRuntime(undefined)).toBe(false);
  });
});

describe("isRemoteClient", () => {
  it("decides remote client from runtime and persisted config", () => {
    const persisted = storages({
      [REMOTE_STORAGE_KEY]: JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    });
    const malformed = storages({ [REMOTE_STORAGE_KEY]: "{nope" });
    const cases: Array<[string, () => boolean, boolean]> = [
      ["is true in a plain browser even with no persisted remote config", () => isRemoteClient(storages(), false), true],
      ["is false on the Tauri desktop with no persisted remote config", () => isRemoteClient(storages(), true), false],
      ["is true once a remote url+token is persisted, on Tauri", () => isRemoteClient(persisted, true), true],
      ["is true once a remote url+token is persisted, in a browser", () => isRemoteClient(persisted, false), true],
      // ignores malformed persisted json on the Tauri desktop (never throws)
      ["ignores malformed persisted json on the Tauri desktop (never throws)", () => isRemoteClient(malformed, true), false],
    ];
    for (const [label, actual, expected] of cases) {
      expect(actual(), label).toBe(expected);
    }
  });
});

describe("applyHostDataset", () => {
  it("writes data-host to the dataset (or is safe without a document)", () => {
    const cases: Array<[string, boolean, string]> = [
      ['writes data-host="web" when not in a Tauri runtime', false, "web"],
      ['writes data-host="tauri" when in a Tauri runtime', true, "tauri"],
    ];
    for (const [label, tauri, expected] of cases) {
      const root = { documentElement: { dataset: {} as Record<string, string | undefined> } };
      expect(applyHostDataset(root, tauri), label).toBe(expected);
      expect(root.documentElement.dataset.host, label).toBe(expected);
    }
    expect(applyHostDataset(undefined, false), "does not throw when there is no document (node tests / SSR)").toBe("web");
  });
});

describe("isIos", () => {
  it("is true for the iPhone/iPad/iPod user agents the Tauri iOS build reports", () => {
    expect(isIos("Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X)")).toBe(true);
    expect(isIos("Mozilla/5.0 (iPad; CPU OS 17_0 like Mac OS X)")).toBe(true);
    expect(isIos("Mozilla/5.0 (iPod touch; CPU iPhone OS 15_0 like Mac OS X)")).toBe(true);
    // iPadOS 桌面版 UA：漏认会被当成普通 Mac，首启就不弹配对表单。
    expect(
      isIos(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.0 Mobile/15E148 Safari/604.1",
      ),
    ).toBe(true);
  });

  it("is false on the desktop webviews the same bundle runs in", () => {
    expect(isIos("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15")).toBe(false);
    expect(isIos("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")).toBe(false);
    expect(isIos("")).toBe(false);
  });
});

describe("detectPlatform", () => {
  it("recognizes desktop webview UAs", () => {
    const cases: Array<{
      label: string;
      ua: string;
      platform: string;
      modKey: string;
      isMac: boolean;
      isWin: boolean;
    }> = [
      {
        label: "recognizes macOS desktop webviews",
        ua: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15",
        platform: "macos",
        modKey: "⌘",
        isMac: true,
        isWin: false,
      },
      {
        label: "recognizes Windows webviews",
        ua: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
        platform: "windows",
        modKey: "Ctrl+",
        isMac: false,
        isWin: true,
      },
      {
        label: "falls back to linux for other desktop UAs",
        ua: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36",
        platform: "linux",
        modKey: "Ctrl+",
        isMac: false,
        isWin: false,
      },
    ];
    for (const { label, ua, platform, modKey, isMac, isWin } of cases) {
      expect(detectPlatform(ua), `${label}: detectPlatform`).toBe(platform);
      expect(isMacOS(ua), `${label}: isMacOS`).toBe(isMac);
      expect(isWindows(ua), `${label}: isWindows`).toBe(isWin);
      expect(modKeyLabel(ua), `${label}: modKeyLabel`).toBe(modKey);
    }
  });

  it("writes the detected platform onto <html data-platform>", () => {
    const root = { documentElement: { dataset: {} as Record<string, string> } };
    applyPlatformAttribute(root);
    // vitest 的 node 环境里没有完整 DOM，这里只验写入行为本身。
    expect(root.documentElement.dataset.platform).toMatch(/^(macos|windows|linux)$/);
    // 没有 document 时也不能抛错（SSR / 纯 node 脚本）。
    expect(() => applyPlatformAttribute(undefined)).not.toThrow();
  });
});

describe("openExternalLink", () => {
  it("delegates to the native opener when not a remote client (desktop)", async () => {
    const native = vi.fn().mockResolvedValue(undefined);
    await openExternalLink("https://example.com", { remote: false, native });
    expect(native).toHaveBeenCalledWith("https://example.com");
  });

  it("uses the webview window.open on the remote (iOS) client, not the native opener", async () => {
    const native = vi.fn().mockResolvedValue(undefined);
    const open = vi.fn();
    await openExternalLink("https://example.com", { remote: true, native, open });
    expect(native).not.toHaveBeenCalled();
    expect(open).toHaveBeenCalledWith("https://example.com", "_blank", "noopener");
  });
});
