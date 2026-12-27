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
  buildTrustedSigningMetadata,
  buildTrustedSigningArgs,
  buildSigntoolArgs,
  planSigning,
  planCommand,
  quoteCmdArg,
  redactArgs,
  productVersionScript,
  parseProductVersionOutput,
  verifySignatureScript,
  withUtf8Output,
  stageArtifacts,
  assertUpdaterPubkeyConfigured,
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

test("buildTrustedSigningMetadata returns null unless endpoint/account/profile are set", () => {
  assert.equal(buildTrustedSigningMetadata({}), null);
  assert.equal(
    buildTrustedSigningMetadata({
      AZURE_SIGNING_ENDPOINT: "https://weu.codesigning.azure.net",
      AZURE_SIGNING_ACCOUNT: "acct",
    }),
    null
  );
  assert.deepEqual(
    buildTrustedSigningMetadata({
      AZURE_SIGNING_ENDPOINT: "https://weu.codesigning.azure.net",
      AZURE_SIGNING_ACCOUNT: "acct",
      AZURE_SIGNING_PROFILE: "prof",
    }),
    {
      Endpoint: "https://weu.codesigning.azure.net",
      CodeSigningAccountName: "acct",
      CertificateProfileName: "prof",
    }
  );
});

test("buildTrustedSigningArgs builds signtool dlib+dmdf args ending with files", () => {
  const args = buildTrustedSigningArgs(
    "C:\\tmp\\meta.json",
    "Azure.CodeSigning.Dlib.dll",
    ["a.exe", "b.msi"]
  );
  assert.equal(args[0], "sign");
  assert.deepEqual(args.slice(-2), ["a.exe", "b.msi"]);
  const dlibIdx = args.indexOf("/dlib");
  assert.ok(dlibIdx >= 0);
  assert.equal(args[dlibIdx + 1], "Azure.CodeSigning.Dlib.dll");
  const dmdfIdx = args.indexOf("/dmdf");
  assert.ok(dmdfIdx >= 0);
  assert.equal(args[dmdfIdx + 1], "C:\\tmp\\meta.json");
  // No Azure Key Vault / nonexistent flags leaking in.
  for (const bad of ["-kau", "-kvu", "-kvc", "-kvt", "-kvi", "-kvs", "AzureSignTool"]) {
    assert.ok(!args.includes(bad), `unexpected flag ${bad}`);
  }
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

test("planSigning prefers Trusted Signing over signtool and reports none when unconfigured", () => {
  const azureEnv = {
    AZURE_SIGNING_ENDPOINT: "https://x",
    AZURE_SIGNING_ACCOUNT: "acct",
    AZURE_SIGNING_PROFILE: "p",
    WINDOWS_SIGN_CERT_THUMBPRINT: "ABC",
  };
  const azurePlan = planSigning(azureEnv, ["a.exe"]);
  assert.equal(azurePlan.tool, "trusted-signing");
  assert.equal(azurePlan.dlibPath, "Azure.CodeSigning.Dlib.dll");
  assert.deepEqual(azurePlan.files, ["a.exe"]);
  assert.deepEqual(azurePlan.metadata, {
    Endpoint: "https://x",
    CodeSigningAccountName: "acct",
    CertificateProfileName: "p",
  });
  // A custom dlib path overrides the PATH lookup.
  const custom = planSigning(
    { ...azureEnv, AZURE_CODE_SIGNING_DLIB: "C:\\tools\\Azure.CodeSigning.Dlib.dll" },
    ["a.exe"]
  );
  assert.equal(custom.dlibPath, "C:\\tools\\Azure.CodeSigning.Dlib.dll");

  assert.equal(
    planSigning({ WINDOWS_SIGN_CERT_THUMBPRINT: "ABC" }, ["a.exe"]).tool,
    "signtool"
  );
  assert.equal(planSigning({}, ["a.exe"]).tool, null);
});

test("planCommand routes npm/npx through cmd.exe on win32 only", () => {
  const npm = planCommand("npm", ["run", "build"], { platform: "win32" });
  assert.equal(npm.command, "cmd.exe");
  assert.deepEqual(npm.args, ["/d", "/s", "/c", '"npm run build"']);
  assert.equal(npm.windowsVerbatimArguments, true);
  assert.equal(npm.shell, false);

  const npx = planCommand(
    "npx",
    ["tauri", "build", "--config", "C:\\Users\\a b\\conf.json"],
    { platform: "win32" }
  );
  assert.equal(npx.command, "cmd.exe");
  assert.deepEqual(npx.args, [
    "/d",
    "/s",
    "/c",
    '"npx tauri build --config \"C:\\Users\\a b\\conf.json\""',
  ]);

  // .exe tools stay shell-free on win32.
  const signtool = planCommand("signtool", ["sign", "/fd", "SHA256"], {
    platform: "win32",
  });
  assert.equal(signtool.command, "signtool");
  assert.deepEqual(signtool.args, ["sign", "/fd", "SHA256"]);
  assert.equal(signtool.shell, false);
  assert.equal(signtool.windowsVerbatimArguments, undefined);

  // Non-Windows keeps the direct exec.
  const posix = planCommand("npm", ["ci"], { platform: "darwin" });
  assert.equal(posix.command, "npm");
  assert.deepEqual(posix.args, ["ci"]);
  assert.equal(posix.shell, false);

  // ComSpec override is honored.
  const withComspec = planCommand("npm", ["ci"], {
    platform: "win32",
    comspec: "C:\\Windows\\System32\\cmd.exe",
  });
  assert.equal(withComspec.command, "C:\\Windows\\System32\\cmd.exe");
});

test("quoteCmdArg quotes only tokens that need it", () => {
  assert.equal(quoteCmdArg("build"), "build");
  assert.equal(quoteCmdArg("C:\\a\\b.json"), "C:\\a\\b.json");
  assert.equal(quoteCmdArg("a b"), '"a b"');
  assert.equal(quoteCmdArg('a"b'), '"a""b"');
  assert.equal(quoteCmdArg("a&b"), '"a&b"');
});

test("quoteCmdArg escapes % so cmd.exe never expands %VAR%", () => {
  const quoted = quoteCmdArg("C:\\a%TEMP%b\\file");
  assert.equal(quoted.includes("%TEMP%"), false, `bare %TEMP% leaked: ${quoted}`);
  assert.equal(quoted, "C:\\a^%TEMP^%b\\file");
  // Carets are literal inside double quotes, so spaces force quoting of each
  // segment while the escaped `%` stays outside the quotes.
  assert.equal(quoteCmdArg("C:\\a b%TEMP%c"), '"C:\\a b"^%TEMP^%c');
  assert.equal(quoteCmdArg("a%TEMP%b"), "a^%TEMP^%b");
});

test("redactArgs masks password and client-secret values", () => {
  assert.deepEqual(
    redactArgs(["sign", "/f", "cert.pfx", "/p", "s3cr3t", "a.exe"]),
    ["sign", "/f", "cert.pfx", "/p", "***", "a.exe"]
  );
  assert.deepEqual(
    redactArgs(["sign", "-kvs", "topsecret", "-tr", "http://ts"]),
    ["sign", "-kvs", "***", "-tr", "http://ts"]
  );
  assert.deepEqual(redactArgs(["sign", "/P", "pw"]), ["sign", "/P", "***"]);
  // A trailing flag with no value is left alone (no crash).
  assert.deepEqual(redactArgs(["sign", "/p"]), ["sign", "/p"]);
  assert.deepEqual(redactArgs(["a", "b"]), ["a", "b"]);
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

test("withUtf8Output prepends UTF-8 PowerShell output encoding", () => {
  const script = withUtf8Output(productVersionScript(["C:\\a b\\setup.exe"]));
  assert.ok(
    script.includes("[Console]::OutputEncoding = [System.Text.Encoding]::UTF8"),
    `missing console encoding in: ${script}`
  );
  assert.ok(
    script.includes("$OutputEncoding = [System.Text.Encoding]::UTF8"),
    `missing pipeline encoding in: ${script}`
  );
  // The preamble must run before the probe so paths come back as UTF-8.
  assert.ok(
    script.indexOf("[Console]::OutputEncoding") < script.indexOf("Get-Item"),
    `encoding must precede the probe: ${script}`
  );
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

test("stageArtifacts removes stale installers from the npm installer dir", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "yi-agent-stage-stale-"));
  try {
    const srcDir = path.join(root, "src");
    fs.mkdirSync(srcDir, { recursive: true });
    const nsis = path.join(srcDir, "yi-agent_0.1.10_x64-setup.exe");
    const msi = path.join(srcDir, "yi-agent_0.1.10_x64_en-US.msi");
    fs.writeFileSync(nsis, "nsis-bytes");
    fs.writeFileSync(msi, "msi-bytes");

    const releaseDir = path.join(root, "dist");
    const npmInstallerDir = path.join(root, "platforms", "win32-x64", "installer");
    fs.mkdirSync(npmInstallerDir, { recursive: true });
    fs.mkdirSync(releaseDir, { recursive: true });
    const staleNames = [
      "yi-agent_0.1.9_x64-setup.exe",
      "yi-agent_0.1.9_x64_en-US.msi",
      "yi-agent_0.1.9_x64-setup.exe.sha256",
      "yi-agent_0.1.9_x64-setup.exe.sig",
    ];
    for (const name of staleNames) {
      fs.writeFileSync(path.join(npmInstallerDir, name), "stale");
      fs.writeFileSync(path.join(releaseDir, name), "release-kept");
    }
    // Unrelated files must survive the cleanup.
    fs.writeFileSync(path.join(npmInstallerDir, "README.md"), "keep me");

    stageArtifacts({
      sources: [nsis, msi],
      releaseDir,
      npmInstallerDir,
    });

    for (const name of staleNames) {
      assert.equal(
        fs.existsSync(path.join(npmInstallerDir, name)),
        false,
        `stale ${name} survived in npm installer dir`
      );
      assert.equal(
        fs.existsSync(path.join(releaseDir, name)),
        true,
        `release dir file ${name} should not be pruned`
      );
    }
    assert.equal(fs.readFileSync(path.join(npmInstallerDir, "README.md"), "utf8"), "keep me");
    assert.equal(
      fs.readFileSync(path.join(npmInstallerDir, "yi-agent_0.1.10_x64-setup.exe"), "utf8"),
      "nsis-bytes"
    );
    assert.equal(
      fs.readFileSync(
        path.join(npmInstallerDir, "yi-agent_0.1.10_x64-setup.exe.sha256"),
        "utf8"
      ).trim(),
      sha256Hex(Buffer.from("nsis-bytes"))
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("assertUpdaterPubkeyConfigured is re-exported and gates on plugins.updater.pubkey", () => {
  assert.doesNotThrow(() =>
    assertUpdaterPubkeyConfigured({
      plugins: { updater: { pubkey: "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWdu" } },
    })
  );
  assert.throws(
    () => assertUpdaterPubkeyConfigured({ plugins: { updater: { pubkey: "" } } }),
    /pubkey/i
  );
  assert.throws(
    () => assertUpdaterPubkeyConfigured({ plugins: { updater: { pubkey: "  " } } }),
    /pubkey/i
  );
});
