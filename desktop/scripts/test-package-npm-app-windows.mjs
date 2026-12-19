// Unit tests for the pure helpers in package-npm-app-windows.mjs.
// Runs on any platform (the script itself only runs on Windows):
//   node --test desktop/scripts/test-package-npm-app-windows.mjs
import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

import {
  normalizeVersion,
  isValidVersion,
  readCargoVersion,
  resolveVersion,
  mergeWindowsConfig,
  selectBundleArtifact,
  versionsMatch,
  sha256Hex,
  buildAzureSignToolArgs,
  buildSigntoolArgs,
  planSigning,
  productVersionScript,
  parseProductVersionOutput,
  verifySignatureScript,
  stageArtifacts,
} from "./package-npm-app-windows.mjs";

test("normalizeVersion strips v prefix and whitespace", () => {
  assert.equal(normalizeVersion(" v0.1.23 "), "0.1.23");
  assert.equal(normalizeVersion("0.1.23"), "0.1.23");
  assert.equal(normalizeVersion(undefined), "");
});

test("isValidVersion accepts semver and prerelease, rejects garbage", () => {
  assert.equal(isValidVersion("0.1.23"), true);
  assert.equal(isValidVersion("1.0.0-rc.1"), true);
  assert.equal(isValidVersion("not-a-version"), false);
  assert.equal(isValidVersion("v0.1.23"), false);
});

test("readCargoVersion reads the workspace version line", () => {
  assert.equal(
    readCargoVersion('[workspace]\nresolver = "2"\n\n[workspace.package]\nversion = "0.1.23"\n'),
    "0.1.23"
  );
  assert.equal(readCargoVersion(""), null);
});

test("resolveVersion uses argv and checks it against Cargo.toml", () => {
  const toml = 'version = "0.1.23"\n';
  assert.equal(resolveVersion(["0.1.23"], toml), "0.1.23");
  assert.equal(resolveVersion(["v0.1.23"], toml), "0.1.23");
  assert.equal(resolveVersion([], toml), "0.1.23");
});

test("resolveVersion rejects mismatched or invalid versions", () => {
  const toml = 'version = "0.1.23"\n';
  assert.throws(() => resolveVersion(["0.1.22"], toml), /does not match/);
  assert.throws(() => resolveVersion(["nope"], toml), /invalid version/);
});

test("mergeWindowsConfig injects version and nsis/msi targets, keeps other fields", () => {
  const base = {
    app: { windows: [{ label: "main", decorations: true }] },
    bundle: {
      windows: { webviewInstallMode: { type: "downloadBootstrapper" } },
      nsis: { installMode: "currentUser" },
    },
  };
  const merged = mergeWindowsConfig(base, "0.1.23");
  assert.equal(merged.version, "0.1.23");
  assert.deepEqual(merged.bundle.targets, ["nsis", "msi"]);
  assert.equal(merged.bundle.nsis.installMode, "currentUser");
  assert.equal(merged.app.windows[0].label, "main");
});

test("mergeWindowsConfig tolerates a missing or non-object base", () => {
  const merged = mergeWindowsConfig(null, "0.1.23");
  assert.equal(merged.version, "0.1.23");
  assert.deepEqual(merged.bundle.targets, ["nsis", "msi"]);
});

test("selectBundleArtifact picks the version-matching nsis and msi files", () => {
  const files = [
    "yi-agent_0.1.22_x64-setup.exe",
    "yi-agent_0.1.23_x64-setup.exe",
    "yi-agent_0.1.23_x64-setup.exe.sha256",
    "yi-agent_0.1.23_x64_en-US.msi",
    "notes.txt",
  ];
  assert.equal(
    selectBundleArtifact(files, "nsis", "0.1.23"),
    "yi-agent_0.1.23_x64-setup.exe"
  );
  assert.equal(selectBundleArtifact(files, "msi", "0.1.23"), "yi-agent_0.1.23_x64_en-US.msi");
});

test("selectBundleArtifact refuses a stale artifact from another version", () => {
  const files = ["yi-agent_0.1.22_x64-setup.exe", "yi-agent_0.1.22_x64_en-US.msi"];
  assert.equal(selectBundleArtifact(files, "nsis", "0.1.23"), null);
  assert.equal(selectBundleArtifact(files, "msi", "0.1.23"), null);
  assert.equal(selectBundleArtifact([], "nsis", "0.1.23"), null);
  assert.equal(selectBundleArtifact(null, "msi", "0.1.23"), null);
});

test("versionsMatch tolerates PowerShell padding trailing zeros", () => {
  assert.equal(versionsMatch("0.1.23", "0.1.23"), true);
  assert.equal(versionsMatch("0.1.23.0", "0.1.23"), true);
  assert.equal(versionsMatch("0.1.23", "0.1.23.0.0"), true);
  assert.equal(versionsMatch("0.1.22", "0.1.23"), false);
  assert.equal(versionsMatch("", "0.1.23"), false);
});

test("sha256Hex matches a known digest", () => {
  assert.equal(
    sha256Hex(Buffer.from("abc")),
    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
  );
});

test("buildAzureSignToolArgs returns null unless all Azure env vars are set", () => {
  assert.equal(buildAzureSignToolArgs({}, ["a.exe"]), null);
  assert.equal(
    buildAzureSignToolArgs({ AZURE_SIGNING_ENDPOINT: "https://x" }, ["a.exe"]),
    null
  );
});

test("buildAzureSignToolArgs builds sign args including account and files", () => {
  const args = buildAzureSignToolArgs(
    {
      AZURE_SIGNING_ENDPOINT: "https://weu.codesigning.azure.net",
      AZURE_SIGNING_ACCOUNT: "acct",
      AZURE_SIGNING_PROFILE: "prof",
      AZURE_TENANT_ID: "t",
      AZURE_CLIENT_ID: "c",
      AZURE_CLIENT_SECRET: "s",
    },
    ["a.exe", "b.msi"]
  );
  assert.equal(args[0], "sign");
  assert.ok(args.includes("-kvu"));
  assert.ok(args.includes("https://weu.codesigning.azure.net"));
  assert.ok(args.includes("-kvc"));
  assert.ok(args.includes("prof"));
  assert.ok(args.includes("-kau"));
  assert.ok(args.includes("acct"));
  assert.deepEqual(args.slice(-2), ["a.exe", "b.msi"]);
});

test("buildSigntoolArgs supports pfx+password and thumbprint", () => {
  const pfx = buildSigntoolArgs(
    { WINDOWS_SIGN_CERT_PFX: "cert.pfx", WINDOWS_SIGN_CERT_PASSWORD: "pw" },
    ["a.exe"]
  );
  assert.equal(pfx[0], "sign");
  assert.ok(pfx.includes("/f"));
  assert.ok(pfx.includes("cert.pfx"));
  assert.ok(pfx.includes("/p"));
  assert.ok(pfx.includes("pw"));
  assert.equal(pfx[pfx.length - 1], "a.exe");

  const thumb = buildSigntoolArgs(
    { WINDOWS_SIGN_CERT_THUMBPRINT: "ABC123" },
    ["a.exe"]
  );
  assert.ok(thumb.includes("/sha1"));
  assert.ok(thumb.includes("ABC123"));
  assert.equal(buildSigntoolArgs({}, ["a.exe"]), null);
});

test("planSigning prefers Azure over signtool and reports none when unconfigured", () => {
  const azureEnv = {
    AZURE_SIGNING_ENDPOINT: "https://x",
    AZURE_SIGNING_PROFILE: "p",
    AZURE_TENANT_ID: "t",
    AZURE_CLIENT_ID: "c",
    AZURE_CLIENT_SECRET: "s",
    WINDOWS_SIGN_CERT_THUMBPRINT: "ABC",
  };
  assert.equal(planSigning(azureEnv, ["a.exe"]).tool, "azure");
  assert.equal(
    planSigning({ WINDOWS_SIGN_CERT_THUMBPRINT: "ABC" }, ["a.exe"]).tool,
    "signtool"
  );
  assert.equal(planSigning({}, ["a.exe"]).tool, null);
});

test("productVersionScript produces a readable PS probe and parser round-trips", () => {
  const script = productVersionScript(["C:\\a b\\yi-agent-setup.exe"]);
  assert.match(script, /Get-Item -LiteralPath 'C:\\a b\\yi-agent-setup\.exe'/);
  assert.match(script, /VersionInfo\.ProductVersion/);

  const parsed = parseProductVersionOutput(
    "C:\\a\\setup.exe\t0.1.23\r\nC:\\b.msi\t0.1.23\r\n"
  );
  assert.equal(parsed.get("C:\\a\\setup.exe"), "0.1.23");
  assert.equal(parsed.get("C:\\b.msi"), "0.1.23");
});

test("verifySignatureScript checks Authenticode status for every file", () => {
  const script = verifySignatureScript(["C:\\a.exe", "C:\\b'c.msi"]);
  assert.match(script, /Get-AuthenticodeSignature/);
  assert.match(script, /Status -ne 'Valid'/);
  assert.match(script, /C:\\b''c\.msi/);
  assert.match(script, /exit 1/);
});

test("stageArtifacts copies files and .sha256 into release and npm installer dirs", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "yi-agent-stage-"));
  try {
    const srcDir = path.join(root, "src");
    fs.mkdirSync(srcDir, { recursive: true });
    const nsis = path.join(srcDir, "yi-agent_0.1.23_x64-setup.exe");
    const msi = path.join(srcDir, "yi-agent_0.1.23_x64_en-US.msi");
    fs.writeFileSync(nsis, "nsis-bytes");
    fs.writeFileSync(msi, "msi-bytes");

    const releaseDir = path.join(root, "dist");
    const npmInstallerDir = path.join(root, "platforms", "win32-x64", "installer");
    const staged = stageArtifacts({
      sources: [nsis, msi],
      releaseDir,
      npmInstallerDir,
    });

    assert.equal(staged.length, 4);
    for (const dir of [releaseDir, npmInstallerDir]) {
      assert.equal(
        fs.readFileSync(path.join(dir, "yi-agent_0.1.23_x64-setup.exe"), "utf8"),
        "nsis-bytes"
      );
      assert.equal(
        fs.readFileSync(path.join(dir, "yi-agent_0.1.23_x64_en-US.msi"), "utf8"),
        "msi-bytes"
      );
      const sha = fs
        .readFileSync(
          path.join(dir, "yi-agent_0.1.23_x64-setup.exe.sha256"),
          "utf8"
        )
        .trim();
      assert.equal(sha, sha256Hex(Buffer.from("nsis-bytes")));
    }
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
