/** @vitest-environment jsdom */
import { describe, expect, it, vi } from "vitest";
import {
  consumePairCodeFromUrl,
  inferWebDeviceName,
  sameOriginWsUrl,
} from "./pairingUrl";
import {
  REMOTE_STORAGE_KEY,
  type StorageLike,
  storedRemoteConfig,
} from "./remoteConfig";
import { t } from "./i18n";

function storages(entries: Record<string, string> = {}): StorageLike {
  const map = new Map(Object.entries(entries));
  return {
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => void map.set(k, v),
    removeItem: (k: string) => void map.delete(k),
  };
}

function locationWith(
  overrides: Partial<{
    protocol: string;
    host: string;
    search: string;
    pathname: string;
    hash: string;
  }> = {},
) {
  return {
    protocol: "http:",
    host: "127.0.0.1:7292",
    search: "",
    pathname: "/",
    hash: "",
    ...overrides,
  };
}

const PAIRED = { device_id: "dev-1", token: "yia_tok", scope: "admin" };

describe("sameOriginWsUrl", () => {
  it("maps http to ws and https to wss on the same host", () => {
    expect(sameOriginWsUrl({ protocol: "http:", host: "127.0.0.1:7292" })).toBe(
      "ws://127.0.0.1:7292/ws",
    );
    expect(sameOriginWsUrl({ protocol: "https:", host: "example.test" })).toBe(
      "wss://example.test/ws",
    );
  });

  it("uses the global location when no location is injected", () => {
    expect(sameOriginWsUrl()).toBe(`ws://${location.host}/ws`);
  });

  it("returns an empty string when globalThis.location is undefined", () => {
    vi.stubGlobal("location", undefined);
    try {
      expect(sameOriginWsUrl()).toBe("");
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("inferWebDeviceName", () => {
  it("reuses the iOS family names for iPad and iPhone", () => {
    expect(inferWebDeviceName("Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X)")).toBe(
      "iPhone",
    );
    expect(inferWebDeviceName("Mozilla/5.0 (iPad; CPU OS 17_0 like Mac OS X)")).toBe("iPad");
    // iPadOS desktop-mode UA: Macintosh + Mobile (a real Mac browser has no Mobile).
    expect(inferWebDeviceName("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Mobile/15E148")).toBe(
      "iPad",
    );
  });

  it('falls back to "Web Browser" for ordinary desktop browsers', () => {
    expect(inferWebDeviceName("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)")).toBe(
      "Web Browser",
    );
    expect(inferWebDeviceName("Mozilla/5.0 (X11; Linux x86_64)")).toBe("Web Browser");
    expect(inferWebDeviceName("")).toBe("Web Browser");
  });
});

describe("consumePairCodeFromUrl", () => {
  it("returns none without redeeming when the URL has no pair parameter", async () => {
    const redeem = vi.fn();
    const replaceState = vi.fn();
    const storage = storages();
    const result = await consumePairCodeFromUrl({
      location: locationWith({ search: "?foo=bar", hash: "#top" }),
      replaceState,
      storage,
      redeem,
    });
    expect(result).toEqual({ status: "none" });
    expect(redeem).not.toHaveBeenCalled();
    expect(replaceState).not.toHaveBeenCalled();
    expect(storage.getItem(REMOTE_STORAGE_KEY)).toBeNull();
  });

  it("treats an empty ?pair= value as a no-op without side effects", async () => {
    const redeem = vi.fn();
    const replaceState = vi.fn();
    const storage = storages();
    const result = await consumePairCodeFromUrl({
      location: locationWith({ search: "?pair=&foo=bar", hash: "#top" }),
      replaceState,
      storage,
      redeem,
    });
    expect(result).toEqual({ status: "none" });
    expect(redeem).not.toHaveBeenCalled();
    expect(replaceState).not.toHaveBeenCalled();
    expect(storage.getItem(REMOTE_STORAGE_KEY)).toBeNull();
  });

  it("redeems ?pair= against the same-origin ws url and persists the token", async () => {
    const redeem = vi.fn().mockResolvedValue(PAIRED);
    const replaceState = vi.fn();
    const storage = storages();
    const result = await consumePairCodeFromUrl({
      location: locationWith({
        search: "?pair=ABC123&foo=bar",
        pathname: "/chat",
        hash: "#top",
      }),
      replaceState,
      storage,
      redeem,
      userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
    });

    expect(redeem).toHaveBeenCalledWith(
      "ws://127.0.0.1:7292/ws",
      "ABC123",
      "Web Browser",
    );
    expect(storedRemoteConfig(storage)).toEqual({
      url: "ws://127.0.0.1:7292/ws",
      token: "yia_tok",
      projects: [],
      scope: "admin",
    });
    expect(replaceState).toHaveBeenCalledWith(null, "", "/chat?foo=bar#top");
    expect(result).toEqual({ status: "paired" });
  });

  it("uses wss for an https page", async () => {
    const redeem = vi.fn().mockResolvedValue(PAIRED);
    await consumePairCodeFromUrl({
      location: locationWith({
        protocol: "https:",
        host: "example.test",
        search: "?pair=ABC123",
      }),
      replaceState: vi.fn(),
      storage: storages(),
      redeem,
    });
    expect(redeem).toHaveBeenCalledWith("wss://example.test/ws", "ABC123", "Web Browser");
  });

  it("still strips pair from the address bar when redemption fails", async () => {
    const redeem = vi
      .fn()
      .mockRejectedValue(new Error("pairing rejected: invalid or used code (4401)"));
    const replaceState = vi.fn();
    const storage = storages();
    const result = await consumePairCodeFromUrl({
      location: locationWith({
        search: "?pair=EXPIRED&keep=1",
        pathname: "/",
        hash: "#section",
      }),
      replaceState,
      storage,
      redeem,
    });

    expect(replaceState).toHaveBeenCalledWith(null, "", "/?keep=1#section");
    expect(storage.getItem(REMOTE_STORAGE_KEY)).toBeNull();
    expect(result).toEqual({
      status: "failed",
      message: t("pairing.invalidCode"),
    });
  });

  it("maps other transport failures to the connect-failed message", async () => {
    const redeem = vi.fn().mockRejectedValue(new Error("pairing socket error"));
    const replaceState = vi.fn();
    const result = await consumePairCodeFromUrl({
      location: locationWith({ search: "?pair=ABC123" }),
      replaceState,
      storage: storages(),
      redeem,
    });
    expect(replaceState).toHaveBeenCalledWith(null, "", "/");
    expect(result).toEqual({
      status: "failed",
      message: t("pairing.connectFailed"),
    });
  });

  it("accepts an injected history object instead of a bare replaceState", async () => {
    const history = { replaceState: vi.fn() };
    await consumePairCodeFromUrl({
      location: locationWith({ search: "?pair=ABC123" }),
      history,
      storage: storages(),
      redeem: vi.fn().mockResolvedValue(PAIRED),
    });
    expect(history.replaceState).toHaveBeenCalledWith(null, "", "/");
  });
});
