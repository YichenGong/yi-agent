#!/usr/bin/env node
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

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
