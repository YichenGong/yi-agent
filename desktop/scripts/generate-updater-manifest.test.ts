import { describe, expect, it } from "vitest";
import {
  assertUpdaterPubkeyConfigured,
  buildUpdaterManifest,
} from "./generate-updater-manifest.mjs";

describe("buildUpdaterManifest", () => {
  it("builds standard Tauri v2 latest.json for macOS arm64 and Windows x64", () => {
    const manifest = buildUpdaterManifest({
      version: "0.1.26",
      repo: "YichenGong/yi-agent",
      pubDate: "2026-12-23T00:00:00Z",
      notes: "Release v0.1.26",
      platforms: {
        "darwin-aarch64": {
          assetName: "yi-agent_0.1.26_aarch64.app.tar.gz",
          signature: "SIG_MAC\n",
        },
        "windows-x86_64": {
          assetName: "yi-agent_0.1.26_x64-setup.exe",
          signature: "SIG_WIN\n",
        },
      },
    });

    expect(manifest).toEqual({
      version: "0.1.26",
      notes: "Release v0.1.26",
      pub_date: "2026-12-23T00:00:00Z",
      platforms: {
        "darwin-aarch64": {
          signature: "SIG_MAC",
          url: "https://github.com/YichenGong/yi-agent/releases/download/v0.1.26/yi-agent_0.1.26_aarch64.app.tar.gz",
        },
        "windows-x86_64": {
          signature: "SIG_WIN",
          url: "https://github.com/YichenGong/yi-agent/releases/download/v0.1.26/yi-agent_0.1.26_x64-setup.exe",
        },
      },
    });
  });

  it("throws when platforms is empty or a signature is blank", () => {
    expect(() =>
      buildUpdaterManifest({
        version: "0.1.26",
        repo: "YichenGong/yi-agent",
        pubDate: "2026-12-23T00:00:00Z",
        notes: "Release",
        platforms: {},
      }),
    ).toThrow(/at least one platform/i);

    expect(() =>
      buildUpdaterManifest({
        version: "0.1.26",
        repo: "YichenGong/yi-agent",
        pubDate: "2026-12-23T00:00:00Z",
        notes: "Release",
        platforms: {
          "darwin-aarch64": {
            assetName: "yi-agent_0.1.26_aarch64.app.tar.gz",
            signature: "   ",
          },
        },
      }),
    ).toThrow(/empty signature/i);
  });
});

describe("assertUpdaterPubkeyConfigured", () => {
  it("accepts a non-empty updater pubkey", () => {
    expect(
      assertUpdaterPubkeyConfigured({
        plugins: { updater: { pubkey: "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWdu" } },
      }),
    ).toBe("dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWdu");
  });

  it("throws when pubkey is empty or whitespace, or the config is missing", () => {
    for (const conf of [
      { plugins: { updater: { pubkey: "" } } },
      { plugins: { updater: { pubkey: "  \t\n" } } },
      { plugins: { updater: {} } },
      {},
      null,
    ]) {
      expect(() => assertUpdaterPubkeyConfigured(conf)).toThrow(/pubkey/i);
    }
  });
});
