#!/usr/bin/env node
// Build the Windows desktop app (NSIS + MSI) and stage the installers for
// release: the GitHub Release output dir and the npm win32-x64 platform package.
//
// Usage (from anywhere; runs on Windows):
//   node desktop/scripts/package-npm-app-windows.mjs <version> [release-dir]
//
// Steps:
//   1. read/validate <version> against yi-agent-rs/Cargo.toml
//   2. merge version + bundle targets into a temporary tauri windows config
//   3. npm ci (unless YI_SKIP_NPM_CI=1), npm run sidecar:release, npm run build,
//      npx tauri build --config <tmp> --bundles nsis,msi
//   4. verify the NSIS installer's ProductVersion via PowerShell
//   5. sign with Azure Trusted Signing (signtool + Azure.CodeSigning.Dlib.dll)
//      or a local certificate (signtool) when signing env vars are present,
//      then verify the Authenticode signature
//   6. copy .exe/.msi + .sha256 to <release-dir> (default yi-agent-rs/dist)
//      and to yi-agent-rs/yi-agent-cli/platforms/win32-x64/installer/
//
// Pure helpers are exported so the logic can be unit-tested on macOS/Linux;
// the entry point only runs when this file is invoked directly.
//
// Env:
//   Signing (optional, either provider enables signing):
//     Azure Trusted Signing (signtool /dlib Azure.CodeSigning.Dlib.dll /dmdf metadata.json):
//       AZURE_SIGNING_ENDPOINT  e.g. https://weu.codesigning.azure.net
//       AZURE_SIGNING_ACCOUNT   trusted signing account name
//       AZURE_SIGNING_PROFILE   certificate profile name
//       AZURE_CODE_SIGNING_DLIB optional path to Azure.CodeSigning.Dlib.dll
//                               (default: resolved from PATH)
//       Authentication uses the Azure credential chain (DefaultAzureCredential):
//       either managed identity / az login, or AZURE_TENANT_ID + AZURE_CLIENT_ID +
//       AZURE_CLIENT_SECRET for a service principal.
//     Certificate file (signtool):
//       WINDOWS_SIGN_CERT_PFX, WINDOWS_SIGN_CERT_PASSWORD
//     Certificate in the Windows store (signtool):
//       WINDOWS_SIGN_CERT_THUMBPRINT
//   YI_SKIP_NPM_CI=1  skip `npm ci` (workflow already installed deps)

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { assertUpdaterPubkeyConfigured } from "./generate-updater-manifest.mjs";

export { assertUpdaterPubkeyConfigured };

const HERE = dirname(fileURLToPath(import.meta.url));
export const DESKTOP_DIR = resolve(HERE, "..");
export const REPO_ROOT = resolve(DESKTOP_DIR, "..");
export const CARGO_TOML = join(REPO_ROOT, "yi-agent-rs", "Cargo.toml");
export const TAURI_DIR = join(DESKTOP_DIR, "src-tauri");
export const WINDOWS_CONF = join(TAURI_DIR, "tauri.windows.conf.json");
export const TAURI_CONF = join(TAURI_DIR, "tauri.conf.json");
export const RELEASE_OUT_DEFAULT = join(REPO_ROOT, "yi-agent-rs", "dist");
export const NPM_INSTALLER_DIR = join(
  REPO_ROOT,
  "yi-agent-rs",
  "yi-agent-cli",
  "platforms",
  "win32-x64",
  "installer"
);

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested)
// ---------------------------------------------------------------------------

/// Strip an optional leading `v` and surrounding whitespace.
export function normalizeVersion(raw) {
  return String(raw ?? "")
    .trim()
    .replace(/^v/, "");
}

/// A semver-ish version with an optional prerelease suffix.
export function isValidVersion(v) {
  return /^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$/.test(v);
}

/// Read `version = "..."` from a Cargo.toml text (first match, top-level).
export function readCargoVersion(cargoTomlText) {
  const m = String(cargoTomlText ?? "").match(/^version\s*=\s*"([^"]+)"/m);
  return m ? m[1] : null;
}

/// Resolve the version from argv, falling back to Cargo.toml.
/// Throws when the explicit version is invalid or disagrees with Cargo.toml.
export function resolveVersion(argv, cargoTomlText) {
  const cargoVersion = readCargoVersion(cargoTomlText);
  const fromArg = argv && argv.length ? normalizeVersion(argv[0]) : "";
  const version = fromArg || cargoVersion;
  if (!version) {
    throw new Error("missing version: pass <version> or set version in Cargo.toml");
  }
  if (!isValidVersion(version)) {
    throw new Error(`invalid version: ${version}`);
  }
  if (cargoVersion && version !== cargoVersion) {
    throw new Error(
      `version ${version} does not match yi-agent-rs/Cargo.toml (${cargoVersion})`
    );
  }
  return version;
}

/// Merge the version and Windows bundle targets into the base Windows config.
/// Keeps any other settings (webview install mode, nsis install mode) intact.
export function mergeWindowsConfig(baseConfig, version) {
  const base =
    baseConfig && typeof baseConfig === "object" && !Array.isArray(baseConfig)
      ? baseConfig
      : {};
  const bundle =
    base.bundle && typeof base.bundle === "object" ? base.bundle : {};
  return {
    ...base,
    version,
    bundle: {
      ...bundle,
      targets: ["nsis", "msi"],
    },
  };
}

/// Pick one artifact file name from a directory listing.
/// kind: "nsis" (*-setup.exe) or "msi" (*.msi).
/// Prefers a name containing the expected version; requires a match so a stale
/// artifact from a previous build can never be shipped by accident.
export function selectBundleArtifact(fileNames, kind, version) {
  if (!Array.isArray(fileNames)) return null;
  const names = fileNames.filter((n) => typeof n === "string");
  let candidates;
  if (kind === "nsis") {
    candidates = names.filter((n) => n.toLowerCase().endsWith("-setup.exe"));
  } else if (kind === "msi") {
    candidates = names.filter((n) => n.toLowerCase().endsWith(".msi"));
  } else {
    throw new Error(`unknown artifact kind: ${kind}`);
  }
  const versionTag = `_${version}_`;
  const matching = candidates.filter((n) => n.includes(versionTag));
  const pool = matching.length ? matching : [];
  if (!pool.length) return null;
  pool.sort();
  return pool[pool.length - 1];
}

/// True when two version strings are equal, tolerating a trailing `.0`
/// (PowerShell ProductVersion sometimes pads to 4 components).
export function versionsMatch(actual, expected) {
  const a = normalizeVersion(actual);
  const e = normalizeVersion(expected);
  if (!a || !e) return false;
  if (a === e) return true;
  const pad = (v) => {
    const parts = v.split(".");
    while (parts.length < 4) parts.push("0");
    return parts.slice(0, 4).join(".");
  };
  const aCore = a.split("-")[0];
  const eCore = e.split("-")[0];
  if (a !== aCore || e !== eCore) return false;
  return pad(aCore) === pad(eCore);
}

/// SHA-256 hex digest of a buffer.
export function sha256Hex(buffer) {
  return createHash("sha256").update(buffer).digest("hex");
}

/// Azure Trusted Signing metadata for signtool's `/dmdf`. Returns null unless
/// all three Trusted Signing values are set. Authentication (tenant/client id/
/// client secret, OIDC, managed identity, az login) is handled by the Azure
/// credential chain via Azure.CodeSigning.Dlib.dll, not by these fields.
export function buildTrustedSigningMetadata(env) {
  const e = env || {};
  const endpoint = e.AZURE_SIGNING_ENDPOINT;
  const account = e.AZURE_SIGNING_ACCOUNT;
  const profile = e.AZURE_SIGNING_PROFILE;
  if (!endpoint || !account || !profile) return null;
  return {
    Endpoint: endpoint,
    CodeSigningAccountName: account,
    CertificateProfileName: profile,
  };
}

/// signtool arguments for Azure Trusted Signing:
///   signtool sign /v /debug /fd SHA256 /tr <ts> /td SHA256
///     /dlib <Azure.CodeSigning.Dlib.dll> /dmdf <metadata.json> <files...>
export function buildTrustedSigningArgs(metadataPath, dlibPath, files) {
  return [
    "sign",
    "/v",
    "/debug",
    "/fd",
    "SHA256",
    "/tr",
    "http://timestamp.acs.microsoft.com",
    "/td",
    "SHA256",
    "/dlib",
    dlibPath,
    "/dmdf",
    metadataPath,
  ].concat(files);
}

/// signtool arguments for a list of files. Returns null when no certificate
/// env vars are configured.
export function buildSigntoolArgs(env, files) {
  const e = env || {};
  const args = [
    "sign",
    "/fd",
    "sha256",
    "/tr",
    "http://timestamp.digicert.com",
    "/td",
    "sha256",
  ];
  if (e.WINDOWS_SIGN_CERT_PFX) {
    args.push("/f", e.WINDOWS_SIGN_CERT_PFX);
    if (e.WINDOWS_SIGN_CERT_PASSWORD) {
      args.push("/p", e.WINDOWS_SIGN_CERT_PASSWORD);
    }
  } else if (e.WINDOWS_SIGN_CERT_THUMBPRINT) {
    args.push("/sha1", e.WINDOWS_SIGN_CERT_THUMBPRINT);
  } else {
    return null;
  }
  return args.concat(files);
}

/// Decide how to sign. Azure Trusted Signing wins when configured, otherwise
/// signtool with a local certificate.
/// Returns { tool: "trusted-signing" | "signtool" | null, args, reason, ... }.
/// For "trusted-signing" the caller writes `metadata` to a JSON file and builds
/// the signtool args with `buildTrustedSigningArgs(metadataPath, dlibPath, files)`.
export function planSigning(env, files) {
  const metadata = buildTrustedSigningMetadata(env);
  if (metadata) {
    const dlibPath =
      (env && env.AZURE_CODE_SIGNING_DLIB) || "Azure.CodeSigning.Dlib.dll";
    return {
      tool: "trusted-signing",
      metadata,
      dlibPath,
      files: (files || []).slice(),
      args: [],
      reason: "Azure Trusted Signing env configured",
    };
  }
  const signtoolArgs = buildSigntoolArgs(env, files);
  if (signtoolArgs) {
    return {
      tool: "signtool",
      args: signtoolArgs,
      reason: "certificate env configured",
    };
  }
  return { tool: null, args: [], reason: "no signing env configured" };
}

/// Quotes one argument for a `cmd.exe /c` command line. Simple tokens are left
/// bare; anything with whitespace or cmd metacharacters is double-quoted.
/// `%` needs special handling: cmd.exe expands `%VAR%` even inside double
/// quotes, and a caret is literal inside quotes, so each `%` is emitted as `^%`
/// OUTSIDE the quotes (segments are quoted individually when needed).
export function quoteCmdArg(arg) {
  const s = String(arg);
  if (s.length > 0 && !/[\s"&|<>^()!%]/.test(s)) return s;
  if (!s.includes("%")) return `"${s.replace(/"/g, '""')}"`;
  const segments = s.split("%");
  let out = "";
  for (let i = 0; i < segments.length; i++) {
    if (i > 0) out += "^%";
    const seg = segments[i];
    if (seg.length === 0) continue;
    out += /[\s"&|<>^()!]/.test(seg)
      ? `"${seg.replace(/"/g, '""')}"`
      : seg;
  }
  return out;
}

/// Plan how to invoke a tool. `.exe` tools (cargo, powershell, signtool,
/// AzureSignTool) run directly with shell: false. On win32, npm/npx are `.cmd`
/// shims: Node refuses `.cmd` without a shell (EINVAL) and PATHEXT is not
/// resolved by execFileSync, so route them through `cmd.exe /d /s /c "<line>"`
/// with literal argument joining.
export function planCommand(cmd, args, options = {}) {
  const platform = options.platform || process.platform;
  const list = (args || []).map(String);
  const base = String(cmd);
  const isNpmLauncher =
    base === "npm" || base === "npx" || base === "npm.cmd" || base === "npx.cmd";
  if (platform === "win32" && isNpmLauncher) {
    const comspec = options.comspec || "cmd.exe";
    const line = [base, ...list].map(quoteCmdArg).join(" ");
    return {
      command: comspec,
      args: ["/d", "/s", "/c", `"${line}"`],
      windowsVerbatimArguments: true,
      shell: false,
    };
  }
  return { command: base, args: list, shell: false };
}

const SECRET_FLAGS = new Set(["/p", "/kp", "-kvs"]);

/// Replace values that follow a secret-bearing flag so logged command lines
/// never print passwords or client secrets.
export function redactArgs(args) {
  const list = (args || []).map(String);
  const out = [];
  for (let i = 0; i < list.length; i++) {
    const flag = list[i];
    out.push(flag);
    if (SECRET_FLAGS.has(flag.toLowerCase()) && i + 1 < list.length) {
      out.push("***");
      i++;
    }
  }
  return out;
}

function psQuote(value) {
  return `'${String(value).replace(/'/g, "''")}'`;
}

/// Preamble injected into every PowerShell probe so non-ASCII paths round-trip
/// as UTF-8 instead of PowerShell 5.1's OEM code page (garbled output).
export const PS_UTF8_PREAMBLE =
  "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; ";

/// Wrap a PowerShell script with the UTF-8 output preamble.
export function withUtf8Output(script) {
  return `${PS_UTF8_PREAMBLE}${String(script ?? "")}`;
}

/// PowerShell script that prints `<path>\t<ProductVersion>` for each PE file.
export function productVersionScript(paths) {
  const lines = ["$ErrorActionPreference = 'Stop'"];
  for (const p of paths) {
    lines.push(
      `$v = (Get-Item -LiteralPath ${psQuote(p)}).VersionInfo.ProductVersion; Write-Output (${psQuote(p)} + "\`t" + $v)`
    );
  }
  return lines.join("\n");
}

/// Parse productVersionScript output into a Map path -> version.
export function parseProductVersionOutput(stdout) {
  const out = new Map();
  for (const line of String(stdout ?? "").split(/\r?\n/)) {
    if (!line.trim()) continue;
    const idx = line.indexOf("\t");
    if (idx < 0) continue;
    const file = line.slice(0, idx).trim();
    const version = line.slice(idx + 1).trim();
    out.set(file, version);
  }
  return out;
}

/// PowerShell script that verifies Authenticode status for each file and
/// exits non-zero unless every signature is Valid.
export function verifySignatureScript(paths) {
  const lines = ["$ErrorActionPreference = 'Stop'", "$failed = $false"];
  for (const p of paths) {
    lines.push(
      `$s = Get-AuthenticodeSignature -LiteralPath ${psQuote(p)}`,
      `if ($s.Status -ne 'Valid') { Write-Output (${psQuote(p)} + " => " + $s.Status + " " + $s.StatusMessage); $failed = $true } else { Write-Output (${psQuote(p)} + " => Valid") }`
    );
  }
  lines.push("if ($failed) { exit 1 }");
  return lines.join("\n");
}

/// Remove installer payload files left over from a previous release so the npm
/// platform package never ships stale `*-setup.exe`, `*.msi`, `*.sha256` or
/// `*.sig` files alongside the freshly staged ones. Unrelated files are kept.
/// Returns the removed file names.
export function pruneStaleInstallers(
  dir,
  fsImpl = { readdirSync, rmSync }
) {
  const removed = [];
  let names = [];
  try {
    names = fsImpl.readdirSync(dir);
  } catch (_) {
    return removed;
  }
  for (const name of names) {
    if (
      !(
        /\.msi$/i.test(name) ||
        /-setup\.exe$/i.test(name) ||
        /\.sha256$/i.test(name) ||
        /\.sig$/i.test(name)
      )
    ) {
      continue;
    }
    try {
      fsImpl.rmSync(join(dir, name), { force: true });
      removed.push(name);
    } catch (_) {
      // best effort: a locked file must not abort staging
    }
  }
  return removed;
}

/// Compute the destination file paths and copy the artifacts plus their
/// `.sha256` sidecars into both the release dir and the npm installer dir.
/// Stale installers in `npmInstallerDir` are pruned first.
/// `sha256HexFn` is injectable for tests.
export function stageArtifacts({
  sources,
  releaseDir,
  npmInstallerDir,
  sha256HexFn = sha256Hex,
  fsImpl = {
    mkdirSync,
    copyFileSync,
    writeFileSync,
    readFileSync,
    readdirSync,
    rmSync,
  },
}) {
  const staged = [];
  for (const dir of [releaseDir, npmInstallerDir]) {
    fsImpl.mkdirSync(dir, { recursive: true });
  }
  pruneStaleInstallers(npmInstallerDir, fsImpl);
  for (const src of sources) {
    const name = src.split(/[\\/]/).pop();
    const digest = sha256HexFn(fsImpl.readFileSync(src));
    for (const dir of [releaseDir, npmInstallerDir]) {
      const dest = join(dir, name);
      fsImpl.copyFileSync(src, dest);
      fsImpl.writeFileSync(`${dest}.sha256`, `${digest}\n`);
      staged.push(dest);
    }
  }
  return staged;
}

// ---------------------------------------------------------------------------
// Side-effecting orchestration (only reachable from main())
// ---------------------------------------------------------------------------

function log(msg) {
  process.stdout.write(`>>> ${msg}\n`);
}

function run(cmd, args, opts = {}) {
  const plan = planCommand(cmd, args, {
    platform: process.platform,
    comspec: process.env.ComSpec,
  });
  log(
    `${plan.command} ${redactArgs(plan.args)
      .map((a) => `${a}`)
      .join(" ")}` +
      (plan.windowsVerbatimArguments ? " [windowsVerbatimArguments]" : "")
  );
  const execOpts = {
    shell: plan.shell,
    ...(plan.windowsVerbatimArguments
      ? { windowsVerbatimArguments: true }
      : {}),
    ...opts,
  };
  return execFileSync(plan.command, plan.args, {
    stdio: "inherit",
    ...execOpts,
  });
}

function capture(cmd, args, opts = {}) {
  return execFileSync(cmd, args, { encoding: "utf8", ...opts });
}

function resolveTauriTargetDir() {
  try {
    const raw = capture("cargo", [
      "metadata",
      "--manifest-path",
      join(TAURI_DIR, "Cargo.toml"),
      "--format-version",
      "1",
      "--no-deps",
    ]);
    const parsed = JSON.parse(raw);
    if (parsed && parsed.target_directory) return parsed.target_directory;
  } catch (_) {
    // fall through to CARGO_TARGET_DIR / default
  }
  if (process.env.CARGO_TARGET_DIR) {
    return resolve(process.env.CARGO_TARGET_DIR);
  }
  return join(TAURI_DIR, "target");
}

/// tauri-build copies the sidecar to `<target>/<profile>/build/yi-agent.exe`.
/// Remove a stale file from an interrupted build so the next build does not
/// trip over it (directories are build-script caches and must be kept).
export function clearStaleExternalBin(targetDir) {
  for (const candidate of [
    join(targetDir, "release", "build", "yi-agent.exe"),
    join(targetDir, "release", "build", "yi-agent"),
  ]) {
    try {
      if (existsSync(candidate) && statSync(candidate).isFile()) {
        rmSync(candidate, { force: true });
        log(`cleared stale externalBin target: ${candidate}`);
      }
    } catch (e) {
      log(`warning: could not clear ${candidate}: ${e.message}`);
    }
  }
}

export function runPowerShell(script) {
  const shell = process.platform === "win32" ? "powershell.exe" : "pwsh";
  return capture(shell, [
    "-NoProfile",
    "-NonInteractive",
    "-ExecutionPolicy",
    "Bypass",
    "-Command",
    withUtf8Output(script),
  ]);
}

function writeTempWindowsConfig(version) {
  let base = {};
  if (existsSync(WINDOWS_CONF)) {
    base = JSON.parse(readFileSync(WINDOWS_CONF, "utf8"));
  } else {
    log(
      "warning: src-tauri/tauri.windows.conf.json not found; using minimal Windows config"
    );
  }
  const merged = mergeWindowsConfig(base, version);
  // Write outside the repo so a failed run never leaves a dirty working tree.
  const tmp = join(tmpdir(), `yi-agent-tauri-windows-release-${process.pid}.conf.json`);
  writeFileSync(tmp, `${JSON.stringify(merged, null, 2)}\n`);
  return tmp;
}

function verifyProductVersions(exePaths, version) {
  if (!exePaths.length) return;
  const stdout = runPowerShell(productVersionScript(exePaths));
  const parsed = parseProductVersionOutput(stdout);
  for (const p of exePaths) {
    const actual = parsed.get(p);
    if (!actual) {
      throw new Error(`could not read ProductVersion from ${p}`);
    }
    if (!versionsMatch(actual, version)) {
      throw new Error(
        `ProductVersion mismatch for ${p}: got ${actual}, expected ${version}`
      );
    }
    log(`ProductVersion ok for ${p.split(/[\\/]/).pop()}: ${actual}`);
  }
}

function signAndVerify(files) {
  const plan = planSigning(process.env, files);
  if (!plan.tool) {
    log(`signing skipped: ${plan.reason}`);
    return;
  }
  if (plan.tool === "trusted-signing") {
    const metadataPath = join(
      tmpdir(),
      `yi-agent-trusted-signing-${process.pid}.json`
    );
    try {
      writeFileSync(metadataPath, `${JSON.stringify(plan.metadata, null, 2)}\n`);
      run(
        "signtool",
        buildTrustedSigningArgs(metadataPath, plan.dlibPath, files)
      );
    } finally {
      try {
        rmSync(metadataPath, { force: true });
      } catch (_) {
        // best effort cleanup
      }
    }
  } else {
    run("signtool", plan.args);
  }
  const out = runPowerShell(verifySignatureScript(files));
  if (out) process.stdout.write(out);
  log(`signature verified for ${files.length} file(s)`);
}

async function main() {
  if (process.platform !== "win32") {
    throw new Error(
      `package-npm-app-windows.mjs must run on Windows (current platform: ${process.platform})`
    );
  }
  const argv = process.argv.slice(2);
  if (argv[0] === "--help" || argv[0] === "-h") {
    process.stdout.write(
      "usage: node desktop/scripts/package-npm-app-windows.mjs <version> [release-dir]\n"
    );
    return;
  }

  const cargoToml = readFileSync(CARGO_TOML, "utf8");
  const version = resolveVersion(argv, cargoToml);
  const releaseDir = argv[1] ? resolve(argv[1]) : RELEASE_OUT_DEFAULT;
  log(`version ${version}; release dir ${releaseDir}`);

  const tmpConf = writeTempWindowsConfig(version);
  let staged = false;
  try {
    if (process.env.YI_SKIP_NPM_CI !== "1") {
      run("npm", ["ci"], { cwd: DESKTOP_DIR });
    }
    run("npm", ["run", "sidecar:release"], { cwd: DESKTOP_DIR });
    // The frontend build runs once via tauri.conf.json `build.beforeBuildCommand`
    // ("npm run build"); do not call `npm run build` here as well.

    const targetDir = resolveTauriTargetDir();
    clearStaleExternalBin(targetDir);
    run(
      "npx",
      [
        "tauri",
        "build",
        "--config",
        tmpConf,
        "--bundles",
        "nsis,msi",
      ],
      { cwd: DESKTOP_DIR }
    );

    const bundleDir = join(targetDir, "release", "bundle");
    const nsisDir = join(bundleDir, "nsis");
    const msiDir = join(bundleDir, "msi");
    const nsisName = selectBundleArtifact(
      existsSync(nsisDir) ? readdirSync(nsisDir) : [],
      "nsis",
      version
    );
    const msiName = selectBundleArtifact(
      existsSync(msiDir) ? readdirSync(msiDir) : [],
      "msi",
      version
    );
    if (!nsisName) {
      throw new Error(`no NSIS installer for version ${version} under ${nsisDir}`);
    }
    if (!msiName) {
      throw new Error(`no MSI installer for version ${version} under ${msiDir}`);
    }
    const nsisPath = join(nsisDir, nsisName);
    const msiPath = join(msiDir, msiName);

    // The NSIS setup exe carries the PE ProductVersion; verify it.
    verifyProductVersions([nsisPath], version);

    // Sign the installers before staging so their hashes cover signed bytes.
    // Signing is optional: CI without secrets still produces unsigned build.
    signAndVerify([nsisPath, msiPath]);

    // Tauri updater signature for the NSIS installer. `tauri signer sign`
    // writes `<nsisPath>.sig` next to the input; it is staged into the release
    // dir (only there — it is not part of the npm installer payload). Skipped
    // when no updater signing key is configured so unsigned builds still work.
    let updaterSigPath = null;
    if (process.env.TAURI_SIGNING_PRIVATE_KEY) {
      // Gate: a .sig signed with this key is only verifiable if the app ships
      // the matching pubkey. Check before spending time signing.
      const tauriConf = JSON.parse(readFileSync(TAURI_CONF, "utf8"));
      assertUpdaterPubkeyConfigured(tauriConf);
      run("npx", ["tauri", "signer", "sign", nsisPath], { cwd: DESKTOP_DIR });
      const sigPath = `${nsisPath}.sig`;
      if (!existsSync(sigPath)) {
        throw new Error(`tauri signer sign did not produce ${sigPath}`);
      }
      updaterSigPath = sigPath;
    } else {
      // Remove a stale signature from a previous signed build so an unsigned
      // build can never ship a mismatched .sig (mirrors package-npm-app.sh).
      rmSync(join(releaseDir, `${nsisName}.sig`), { force: true });
      log("updater signing skipped: TAURI_SIGNING_PRIVATE_KEY not set");
    }

    stageArtifacts({
      sources: [nsisPath, msiPath],
      releaseDir,
      npmInstallerDir: NPM_INSTALLER_DIR,
    });
    if (updaterSigPath) {
      const sigDest = join(releaseDir, `${nsisName}.sig`);
      copyFileSync(updaterSigPath, sigDest);
      log(`staged updater signature to ${sigDest}`);
    }
    staged = true;
    log(`staged installers to ${releaseDir} and ${NPM_INSTALLER_DIR}`);
  } finally {
    try {
      rmSync(tmpConf, { force: true });
    } catch (_) {
      // best effort cleanup
    }
    if (!staged) {
      log("packaging did not complete; no artifacts were staged");
    }
  }
}

const invokedDirectly =
  process.argv[1] &&
  import.meta.url === pathToFileURL(resolve(process.argv[1])).href;

if (invokedDirectly) {
  main().catch((e) => {
    console.error(`ERROR: ${e && e.message ? e.message : e}`);
    process.exit(1);
  });
}
