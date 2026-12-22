import { describe, expect, it, vi } from "vitest";
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { readFileSync } from "node:fs";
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
  it("is true in a plain browser even with no persisted remote config", () => {
    expect(isRemoteClient(storages(), false)).toBe(true);
  });

  it("is false on the Tauri desktop with no persisted remote config", () => {
    expect(isRemoteClient(storages(), true)).toBe(false);
  });

  it("is true once a remote url+token is persisted, in either runtime", () => {
    const s = storages({
      [REMOTE_STORAGE_KEY]: JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    });
    expect(isRemoteClient(s, true)).toBe(true);
    expect(isRemoteClient(s, false)).toBe(true);
  });

  it("ignores malformed persisted json on the Tauri desktop (never throws)", () => {
    expect(isRemoteClient(storages({ [REMOTE_STORAGE_KEY]: "{nope" }), true)).toBe(false);
  });
});

describe("applyHostDataset", () => {
  it('writes data-host="web" when not in a Tauri runtime', () => {
    const root = { documentElement: { dataset: {} as Record<string, string | undefined> } };
    expect(applyHostDataset(root, false)).toBe("web");
    expect(root.documentElement.dataset.host).toBe("web");
  });

  it('writes data-host="tauri" when in a Tauri runtime', () => {
    const root = { documentElement: { dataset: {} as Record<string, string | undefined> } };
    expect(applyHostDataset(root, true)).toBe("tauri");
    expect(root.documentElement.dataset.host).toBe("tauri");
  });

  it("does not throw when there is no document (node tests / SSR)", () => {
    expect(applyHostDataset(undefined, false)).toBe("web");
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
  it("recognizes macOS desktop webviews", () => {
    const ua = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15";
    expect(detectPlatform(ua)).toBe("macos");
    expect(isMacOS(ua)).toBe(true);
    expect(isWindows(ua)).toBe(false);
    expect(modKeyLabel(ua)).toBe("⌘");
  });

  it("recognizes Windows webviews", () => {
    const ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";
    expect(detectPlatform(ua)).toBe("windows");
    expect(isWindows(ua)).toBe(true);
    expect(isMacOS(ua)).toBe(false);
    expect(modKeyLabel(ua)).toBe("Ctrl+");
  });

  it("falls back to linux for other desktop UAs", () => {
    const ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36";
    expect(detectPlatform(ua)).toBe("linux");
    expect(isMacOS(ua)).toBe(false);
    expect(isWindows(ua)).toBe(false);
    expect(modKeyLabel(ua)).toBe("Ctrl+");
  });

  it("writes the detected platform onto <html data-platform>", () => {
    const root = { documentElement: { dataset: {} as Record<string, string> } };
    applyPlatformAttribute(root);
    // vitest 的 node 环境里没有完整 DOM，这里只验写入行为本身。
    expect(root.documentElement.dataset.platform).toMatch(/^(macos|windows|linux)$/);
    // 没有 document 时也不能抛错（SSR / 纯 node 脚本）。
    expect(() => applyPlatformAttribute(undefined)).not.toThrow();
  });

  it("hides the self-drawn titlebar via CSS on Windows", () => {
    // 规则必须真在打包的 index.css 里：Windows 有系统标题栏，自绘那条会多占 36px。
    const dir = String((import.meta as unknown as { dirname: string }).dirname);
    const css = readFileSync(`${dir}/../index.css`, "utf8");
    expect(css).toMatch(/\[data-platform="windows"\]\s+\.app-titlebar\s*\{[^}]*display:\s*none/);
    // 非 macOS 的主区顶栏不带 `.app-titlebar`，移动端要靠单独一条规则把它整条收起。
    expect(css).toMatch(/\[data-mobile="true"\]\s+\[data-main-topbar\]\s*\{[^}]*display:\s*none/);
  });

  it("drops the macOS traffic-light padding and drag strip in the browser host", () => {
    const dir = String((import.meta as unknown as { dirname: string }).dirname);
    const css = readFileSync(`${dir}/../index.css`, "utf8");
    // 浏览器 Web UI 不是 Tauri 壳：主区顶栏不再给 macOS 红绿灯留 76px。
    expect(css).toMatch(
      /\[data-host="web"\]\s+\[data-main-topbar\]\s*\{[^}]*padding-left:\s*0/,
    );
    // 侧栏顶部那条空的拖拽标题栏占位（h-9）整条收起；选择器必须限定在
    // `[data-sidebar-top]` 内——主区顶栏在 macOS 上同样带 `.app-titlebar`，
    // 若被放宽成 `[data-host="web"] .app-titlebar` 会把顶栏按钮整条隐藏。
    expect(css).toMatch(
      /\[data-host="web"\][^{]*\[data-sidebar-top\][^{]*\.app-titlebar[^{]*\{[^}]*display:\s*none/,
    );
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
