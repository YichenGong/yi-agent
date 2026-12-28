import { describe, expect, it } from "vitest";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import {
  assertUpdaterPubkeyConfigured,
  buildUpdaterManifest,
} from "./generate-updater-manifest.mjs";

const SCRIPT = fileURLToPath(new URL("./generate-updater-manifest.mjs", import.meta.url));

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

  it("names tauri.conf.json and the signer step in the error", () => {
    expect(() => assertUpdaterPubkeyConfigured({ plugins: { updater: { pubkey: "" } } })).toThrow(
      /tauri\.conf\.json[\s\S]*plugins\.updater\.pubkey[\s\S]*tauri signer generate/,
    );
  });
});

function makeFixture(pubkey: string) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "yi-agent-updater-gate-"));
  const dist = path.join(root, "dist");
  fs.mkdirSync(dist, { recursive: true });
  fs.writeFileSync(path.join(dist, "yi-agent_0.1.26_x64-setup.exe.sig"), "UPDATER_SIG\n");
  const tauriConf = path.join(root, "tauri.conf.json");
  fs.writeFileSync(tauriConf, JSON.stringify({ plugins: { updater: { pubkey } } }, null, 2));
  const out = path.join(dist, "latest.json");
  return { root, dist, tauriConf, out };
}

function runCli({ dist, tauriConf, out }: ReturnType<typeof makeFixture>) {
  return spawnSync(
    process.execPath,
    [
      SCRIPT,
      "--version",
      "0.1.26",
      "--dist",
      dist,
      "--out",
      out,
      "--tauri-conf",
      tauriConf,
    ],
    { encoding: "utf8" },
  );
}

describe("generate-updater-manifest CLI", () => {
  it("refuses to emit latest.json when .sig exists but pubkey is empty", () => {
    const fx = makeFixture("");
    try {
      const res = runCli(fx);
      expect(res.status, `stdout: ${res.stdout}\nstderr: ${res.stderr}`).not.toBe(0);
      expect(res.stderr).toMatch(/pubkey/i);
      expect(fs.existsSync(fx.out), "latest.json must not be written").toBe(false);
    } finally {
      fs.rmSync(fx.root, { recursive: true, force: true });
    }
  });

  it("emits latest.json when .sig exists and pubkey is configured", () => {
    const fx = makeFixture("dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWdu");
    try {
      const res = runCli(fx);
      expect(res.status, `stdout: ${res.stdout}\nstderr: ${res.stderr}`).toBe(0);
      const manifest = JSON.parse(fs.readFileSync(fx.out, "utf8"));
      expect(manifest.version).toBe("0.1.26");
      expect(manifest.platforms["windows-x86_64"].signature).toBe("UPDATER_SIG");
    } finally {
      fs.rmSync(fx.root, { recursive: true, force: true });
    }
  });
});
