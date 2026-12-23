#!/usr/bin/env node
// 跨平台构建 sidecar CLI 并复制到 src-tauri/binaries，附上 Tauri externalBin
// 要求的 target-triple 后缀。用 Node 22 原生 API，不依赖 bash/awk（Windows 可用）。
//
// target 目录不假定是 yi-agent-rs/target：CI 为复用缓存把 CARGO_TARGET_DIR
// 指到 $HOME/cargo-target/github，写死路径会让 cp 找不到刚编出来的二进制
// （v0.1.10 实现在 1m05s 编译成功后 `cp: ... No such file or directory` 退 1）。
// cargo metadata 是唯一真源——它同时认 CARGO_TARGET_DIR 与 .cargo/config 里的
// build.target-dir。metadata 失败/解析空串时退回默认目录。
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = resolve(dirname(fileURLToPath(import.meta.url)), ".."); // desktop/
const repoRoot = resolve(here, "..");
const rustDir = join(repoRoot, "yi-agent-rs");
const profile = process.argv[2] === "release" ? "release" : "debug";

const rustcOut = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
const tripleMatch = rustcOut.match(/^host:\s+(\S+)/m);
if (!tripleMatch) throw new Error("Failed to detect rustc host triple");
const triple = tripleMatch[1];
// Windows 产物带 .exe 后缀（Tauri externalBin 与 rustc 一致带后缀）。
const ext = triple.includes("windows") ? ".exe" : "";

// Desktop `.app` 已经通过 Tauri `frontendDist` 打包了一份前端，sidecar 只需提供
// `app-server` 等后端能力，传 `--no-default-features` 关闭 `embed-web-ui` 避免重复打包。
const cargoArgs = ["build", "-p", "yi-agent", "--no-default-features"];
if (profile === "release") cargoArgs.push("--release");
execFileSync("cargo", cargoArgs, { cwd: rustDir, stdio: "inherit" });

let targetDir = "";
try {
  const metaRaw = execFileSync(
    "cargo",
    ["metadata", "--format-version", "1", "--no-deps"],
    { cwd: rustDir, encoding: "utf8" },
  );
  targetDir = JSON.parse(metaRaw).target_directory || "";
} catch {
  targetDir = "";
}
// 兜底：解析失败时退回默认 target，而不是得到空串拼出 "/debug/yi-agent"。
if (!targetDir) targetDir = join(rustDir, "target");

const src = join(targetDir, profile, `yi-agent${ext}`);
const binDir = join(here, "src-tauri", "binaries");
mkdirSync(binDir, { recursive: true });
const dest = join(binDir, `yi-agent-${triple}${ext}`);
copyFileSync(src, dest);
console.log(`sidecar ready: ${dest}`);
