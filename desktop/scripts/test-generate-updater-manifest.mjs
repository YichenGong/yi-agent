// Unit tests for generate-updater-manifest.mjs (updater pubkey gate).
// Runs on any platform with node builtins only:
//   node --test desktop/scripts/test-generate-updater-manifest.mjs
import test from "node:test";
import assert from "node:assert/strict";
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

test("assertUpdaterPubkeyConfigured passes when plugins.updater.pubkey is non-empty", () => {
  assert.doesNotThrow(() =>
    assertUpdaterPubkeyConfigured({
      plugins: { updater: { pubkey: "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWdu" } },
    })
  );
});

test("assertUpdaterPubkeyConfigured throws when pubkey is empty or whitespace", () => {
  assert.throws(
    () => assertUpdaterPubkeyConfigured({ plugins: { updater: { pubkey: "" } } }),
    /pubkey/i
  );
  assert.throws(
    () => assertUpdaterPubkeyConfigured({ plugins: { updater: { pubkey: "   \t\n" } } }),
    /pubkey/i
  );
  assert.throws(
    () => assertUpdaterPubkeyConfigured({ plugins: { updater: {} } }),
    /pubkey/i
  );
  assert.throws(() => assertUpdaterPubkeyConfigured({}), /pubkey/i);
  assert.throws(() => assertUpdaterPubkeyConfigured(null), /pubkey/i);
});

test("assertUpdaterPubkeyConfigured error names tauri.conf.json and the signer step", () => {
  assert.throws(
    () => assertUpdaterPubkeyConfigured({ plugins: { updater: { pubkey: "" } } }),
    /tauri\.conf\.json[\s\S]*plugins\.updater\.pubkey[\s\S]*tauri signer generate/
  );
});

test("buildUpdaterManifest still requires signed platform entries", () => {
  assert.throws(
    () =>
      buildUpdaterManifest({
        version: "0.1.26",
        repo: "YichenGong/yi-agent",
        pubDate: "2026-12-23T00:00:00Z",
        notes: "Release",
        platforms: {},
      }),
    /at least one platform/i
  );
});

function makeFixture(pubkey) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "yi-agent-updater-gate-"));
  const dist = path.join(root, "dist");
  fs.mkdirSync(dist, { recursive: true });
  fs.writeFileSync(
    path.join(dist, "yi-agent_0.1.26_x64-setup.exe.sig"),
    "UPDATER_SIG\n"
  );
  const tauriConf = path.join(root, "tauri.conf.json");
  fs.writeFileSync(
    tauriConf,
    JSON.stringify({ plugins: { updater: { pubkey } } }, null, 2)
  );
  const out = path.join(dist, "latest.json");
  return { root, dist, tauriConf, out };
}

function runCli({ dist, tauriConf, out }) {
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
    { encoding: "utf8" }
  );
}

test("CLI refuses to emit latest.json when .sig exists but pubkey is empty", () => {
  const fx = makeFixture("");
  try {
    const res = runCli(fx);
    assert.notEqual(res.status, 0, `stdout: ${res.stdout}\nstderr: ${res.stderr}`);
    assert.match(res.stderr, /pubkey/i);
    assert.equal(fs.existsSync(fx.out), false, "latest.json must not be written");
  } finally {
    fs.rmSync(fx.root, { recursive: true, force: true });
  }
});

test("CLI emits latest.json when .sig exists and pubkey is configured", () => {
  const fx = makeFixture("dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWdu");
  try {
    const res = runCli(fx);
    assert.equal(res.status, 0, `stdout: ${res.stdout}\nstderr: ${res.stderr}`);
    const manifest = JSON.parse(fs.readFileSync(fx.out, "utf8"));
    assert.equal(manifest.version, "0.1.26");
    assert.equal(manifest.platforms["windows-x86_64"].signature, "UPDATER_SIG");
  } finally {
    fs.rmSync(fx.root, { recursive: true, force: true });
  }
});
