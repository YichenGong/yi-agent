#!/usr/bin/env node
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

/// Fail fast when the app config has no updater public key.
///
/// `.sig` files produced by `tauri signer sign` are only verifiable against the
/// pubkey embedded in the app (`tauri.conf.json` -> `plugins.updater.pubkey`).
/// Emitting `latest.json` while that key is empty ships an update every client
/// will reject (and advertises an unverifiable artifact). Accepts the parsed
/// tauri config object; throws with operator instructions otherwise.
export function assertUpdaterPubkeyConfigured(tauriConf) {
  const pubkey = tauriConf?.plugins?.updater?.pubkey;
  if (typeof pubkey !== "string" || pubkey.trim() === "") {
    throw new Error(
      "desktop/src-tauri/tauri.conf.json plugins.updater.pubkey is empty; " +
        "refusing to emit an unverifiable latest.json. Mint a minisign keypair " +
        "with `npx tauri signer generate`, store the private key in GitHub " +
        "Actions secret TAURI_SIGNING_PRIVATE_KEY, and paste the base64 public " +
        "key into plugins.updater.pubkey."
    );
  }
  return pubkey.trim();
}

export function buildUpdaterManifest({ version, repo, pubDate, notes, platforms }) {
  const entries = Object.entries(platforms ?? {});
  if (entries.length === 0) {
    throw new Error("buildUpdaterManifest requires at least one platform entry");
  }
  const tag = `v${version.replace(/^v/, "")}`;
  const outPlatforms = {};
  for (const [target, info] of entries) {
    const signature = String(info?.signature ?? "").trim();
    if (!signature) {
      throw new Error(`empty signature for platform ${target}`);
    }
    const assetName = String(info?.assetName ?? "").trim();
    if (!assetName) {
      throw new Error(`empty assetName for platform ${target}`);
    }
    outPlatforms[target] = {
      signature,
      url: `https://github.com/${repo}/releases/download/${tag}/${assetName}`,
    };
  }
  return {
    version: version.replace(/^v/, ""),
    notes,
    pub_date: pubDate,
    platforms: outPlatforms,
  };
}

function parseArgs(argv) {
  const args = {};
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i];
    if (key.startsWith("--")) {
      args[key.slice(2)] = argv[i + 1];
      i += 1;
    }
  }
  return args;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const version = String(args.version ?? "").replace(/^v/, "");
  const distDir = resolve(args.dist ?? "yi-agent-rs/dist");
  const outFile = resolve(args.out ?? join(distDir, "latest.json"));
  const tauriConfPath = resolve(
    args["tauri-conf"] ?? "desktop/src-tauri/tauri.conf.json"
  );
  const repo = args.repo ?? "YichenGong/yi-agent";
  if (!version) {
    throw new Error("--version is required");
  }

  const candidates = [
    ["darwin-aarch64", `yi-agent_${version}_aarch64.app.tar.gz`],
    ["windows-x86_64", `yi-agent_${version}_x64-setup.exe`],
  ];

  const platforms = {};
  for (const [target, assetName] of candidates) {
    const sigPath = join(distDir, `${assetName}.sig`);
    if (existsSync(sigPath)) {
      platforms[target] = {
        assetName,
        signature: readFileSync(sigPath, "utf8"),
      };
    }
  }

  // Gate: never write a latest.json whose signatures cannot be verified by the
  // pubkey shipped in the app. Checked whenever at least one platform entry
  // (i.e. a `.sig`) was collected above.
  if (Object.keys(platforms).length > 0) {
    let tauriConf = {};
    try {
      tauriConf = JSON.parse(readFileSync(tauriConfPath, "utf8"));
    } catch (e) {
      throw new Error(`cannot read ${tauriConfPath}: ${e.message}`);
    }
    assertUpdaterPubkeyConfigured(tauriConf);
  }

  const manifest = buildUpdaterManifest({
    version,
    repo,
    pubDate: new Date().toISOString(),
    notes: `See GitHub Release v${version}`,
    platforms,
  });

  writeFileSync(outFile, `${JSON.stringify(manifest, null, 2)}\n`, "utf8");
  console.log(`wrote ${outFile} (${Object.keys(platforms).join(", ")})`);
}

const invokedDirectly =
  process.argv[1] &&
  import.meta.url === pathToFileURL(resolve(process.argv[1])).href;

if (invokedDirectly) {
  main();
}
