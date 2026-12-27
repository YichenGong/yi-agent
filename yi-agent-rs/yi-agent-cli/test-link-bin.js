'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const { spawnSync } = require('node:child_process');

const {
  shouldRun,
  resolveNpmBinDir,
  isDirInPath,
  isNpmOwnedLink,
  pickWritableCandidateDir,
  run,
} = require('./link-bin.js');

const LINK_BIN = path.resolve(__dirname, 'link-bin.js');

// Run the real entry point (`require.main === module` path) in a child process so
// the exit-0 invariant — the task's single hard constraint — is actually guarded.
function spawnLinkBin(env, extraNodeArgs = [], cwd) {
  return spawnSync(
    process.execPath,
    [...extraNodeArgs, LINK_BIN],
    { encoding: 'utf8', env, cwd: cwd || path.dirname(LINK_BIN) }
  );
}

function makeTempDir(prefix = 'yi-agent-link-bin-') {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function setupFakeNpmPrefix(root, prefixName = 'npm-global') {
  const prefix = path.join(root, prefixName);
  const binDir = path.join(prefix, 'bin');
  const pkgDir = path.join(prefix, 'lib', 'node_modules', '@yi-agent', 'yi-agent');
  fs.mkdirSync(binDir, { recursive: true });
  fs.mkdirSync(pkgDir, { recursive: true });
  const entry = path.join(pkgDir, 'entry.js');
  fs.writeFileSync(entry, '#!/usr/bin/env node\n', { mode: 0o755 });
  const binLink = path.join(binDir, 'yi-agent');
  fs.symlinkSync(entry, binLink);
  return { prefix, binDir, pkgDir, entry, binLink };
}

test('shouldRun: skips non-global install', () => {
  const r = shouldRun({}, 'darwin');
  assert.equal(r.ok, false);
  assert.match(r.reason, /global/i);
});

test('shouldRun: skips win32 (npm generates .cmd/.ps1 shims natively)', () => {
  const r = shouldRun({ npm_config_global: 'true' }, 'win32');
  assert.equal(r.ok, false);
  assert.match(r.reason, /win32/);
  assert.match(r.reason, /\.cmd\/\.ps1 shims/);
  assert.doesNotMatch(r.reason, /unsupported/);
});

test('shouldRun: allows global install on darwin and linux', () => {
  assert.equal(shouldRun({ npm_config_global: 'true' }, 'darwin').ok, true);
  assert.equal(shouldRun({ npm_config_global: 'true' }, 'linux').ok, true);
});

test('resolveNpmBinDir: derives from npm_config_prefix and falls back to pkgDir', () => {
  const root = makeTempDir();
  try {
    const { prefix, binDir, pkgDir } = setupFakeNpmPrefix(root);
    assert.equal(resolveNpmBinDir({ npm_config_prefix: prefix }, pkgDir), binDir);
    assert.equal(resolveNpmBinDir({}, pkgDir), binDir);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('isDirInPath: matches normalized symlinked directories', () => {
  const root = makeTempDir();
  try {
    const realBin = path.join(root, 'real-bin');
    const aliasBin = path.join(root, 'alias-bin');
    fs.mkdirSync(realBin, { recursive: true });
    fs.symlinkSync(realBin, aliasBin);
    assert.equal(isDirInPath(realBin, `${aliasBin}${path.delimiter}/usr/bin`), true);
    assert.equal(isDirInPath(realBin, `/usr/bin${path.delimiter}/bin`), false);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('run: skips when npm bin is already in PATH', () => {
  const root = makeTempDir();
  try {
    const { prefix, binDir, pkgDir } = setupFakeNpmPrefix(root);
    const home = path.join(root, 'home');
    const localBin = path.join(home, '.local', 'bin');
    fs.mkdirSync(localBin, { recursive: true });

    const res = run({
      env: {
        npm_config_global: 'true',
        npm_config_prefix: prefix,
        PATH: `${binDir}${path.delimiter}${localBin}`,
      },
      platform: 'darwin',
      homeDir: home,
      pkgDir,
    });

    assert.equal(res.action, 'skipped');
    assert.equal(fs.existsSync(path.join(localBin, 'yi-agent')), false);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('run: links into ~/.local/bin when npm bin is not in PATH', () => {
  const root = makeTempDir();
  try {
    const { prefix, binLink, pkgDir } = setupFakeNpmPrefix(root);
    const home = path.join(root, 'home');
    const localBin = path.join(home, '.local', 'bin');
    fs.mkdirSync(localBin, { recursive: true });

    const res = run({
      env: {
        npm_config_global: 'true',
        npm_config_prefix: prefix,
        PATH: `${localBin}${path.delimiter}/usr/bin`,
      },
      platform: 'darwin',
      homeDir: home,
      pkgDir,
    });

    assert.equal(res.action, 'linked');
    const dest = path.join(localBin, 'yi-agent');
    assert.equal(fs.lstatSync(dest).isSymbolicLink(), true);
    assert.equal(fs.readlinkSync(dest), binLink);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('run: refuses to clobber existing real binary in PATH', () => {
  const root = makeTempDir();
  try {
    const { prefix, pkgDir } = setupFakeNpmPrefix(root);
    const home = path.join(root, 'home');
    const localBin = path.join(home, '.local', 'bin');
    fs.mkdirSync(localBin, { recursive: true });
    const existing = path.join(localBin, 'yi-agent');
    fs.writeFileSync(existing, 'real-binary', { mode: 0o755 });

    const res = run({
      env: {
        npm_config_global: 'true',
        npm_config_prefix: prefix,
        PATH: localBin,
      },
      platform: 'darwin',
      homeDir: home,
      pkgDir,
    });

    assert.equal(res.action, 'skipped');
    assert.equal(fs.lstatSync(existing).isSymbolicLink(), false);
    assert.equal(fs.readFileSync(existing, 'utf8'), 'real-binary');
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('run: refuses to clobber existing Homebrew or local dev symlink in PATH', () => {
  const root = makeTempDir();
  try {
    const { prefix, pkgDir } = setupFakeNpmPrefix(root);
    const home = path.join(root, 'home');
    const localBin = path.join(home, '.local', 'bin');
    fs.mkdirSync(localBin, { recursive: true });
    const devBin = path.join(localBin, 'yi-agent-dev');
    fs.writeFileSync(devBin, 'dev-binary', { mode: 0o755 });
    const devLink = path.join(localBin, 'yi-agent');
    fs.symlinkSync(devBin, devLink);

    assert.equal(isNpmOwnedLink(devLink), false);

    const res = run({
      env: {
        npm_config_global: 'true',
        npm_config_prefix: prefix,
        PATH: localBin,
      },
      platform: 'darwin',
      homeDir: home,
      pkgDir,
    });

    assert.equal(res.action, 'skipped');
    assert.equal(fs.readlinkSync(devLink), devBin);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('run: updates broken symlink in candidate dir', () => {
  const root = makeTempDir();
  try {
    const { prefix, binLink, pkgDir } = setupFakeNpmPrefix(root);
    const home = path.join(root, 'home');
    const localBin = path.join(home, '.local', 'bin');
    fs.mkdirSync(localBin, { recursive: true });
    const dest = path.join(localBin, 'yi-agent');
    fs.symlinkSync(path.join(root, 'deleted-target'), dest);

    assert.equal(isNpmOwnedLink(dest), true);

    const res = run({
      env: {
        npm_config_global: 'true',
        npm_config_prefix: prefix,
        PATH: localBin,
      },
      platform: 'darwin',
      homeDir: home,
      pkgDir,
    });

    assert.equal(res.action, 'updated');
    assert.equal(fs.readlinkSync(dest), binLink);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('run: updates existing npm-owned symlink to new prefix', () => {
  const root = makeTempDir();
  try {
    const oldNpm = setupFakeNpmPrefix(root, 'old-npm');
    const newNpm = setupFakeNpmPrefix(root, 'new-npm');
    const home = path.join(root, 'home');
    const localBin = path.join(home, '.local', 'bin');
    fs.mkdirSync(localBin, { recursive: true });
    const dest = path.join(localBin, 'yi-agent');
    fs.symlinkSync(oldNpm.binLink, dest);

    assert.equal(isNpmOwnedLink(dest), true);

    const res = run({
      env: {
        npm_config_global: 'true',
        npm_config_prefix: newNpm.prefix,
        PATH: localBin,
      },
      platform: 'darwin',
      homeDir: home,
      pkgDir: newNpm.pkgDir,
    });

    assert.equal(res.action, 'updated');
    assert.equal(fs.readlinkSync(dest), newNpm.binLink);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('pickWritableCandidateDir: prefers ~/.local/bin and excludes node_modules', () => {
  const root = makeTempDir();
  try {
    const home = path.join(root, 'home');
    const nmBin = path.join(home, 'proj', 'node_modules', '.bin');
    const otherHomeBin = path.join(home, 'bin');
    const localBin = path.join(home, '.local', 'bin');
    fs.mkdirSync(nmBin, { recursive: true });
    fs.mkdirSync(otherHomeBin, { recursive: true });
    fs.mkdirSync(localBin, { recursive: true });

    const picked1 = pickWritableCandidateDir(
      [nmBin, otherHomeBin, localBin].join(path.delimiter),
      home,
      null
    );
    assert.equal(picked1, localBin);

    const picked2 = pickWritableCandidateDir(
      [nmBin, otherHomeBin].join(path.delimiter),
      home,
      null
    );
    assert.equal(picked2, otherHomeBin);

    const picked3 = pickWritableCandidateDir(nmBin, home, null);
    assert.equal(picked3, null);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('run: silently skips when no writable candidate dir exists in PATH', () => {
  const root = makeTempDir();
  try {
    const { prefix, pkgDir } = setupFakeNpmPrefix(root);
    const home = path.join(root, 'home');
    fs.mkdirSync(home, { recursive: true });

    const res = run({
      env: {
        npm_config_global: 'true',
        npm_config_prefix: prefix,
        PATH: path.join(root, 'does-not-exist'),
      },
      platform: 'darwin',
      homeDir: home,
      pkgDir,
    });

    assert.equal(res.action, 'skipped');
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('isNpmOwnedLink: refuses when realpathSync fails with non-ENOENT error', () => {
  const root = makeTempDir();
  try {
    const realTarget = path.join(root, 'real-bin');
    fs.writeFileSync(realTarget, 'x', { mode: 0o755 });
    const link = path.join(root, 'yi-agent');
    fs.symlinkSync(realTarget, link);

    const origRealpath = fs.realpathSync;
    fs.realpathSync = () => {
      const err = new Error('permission denied');
      err.code = 'EACCES';
      throw err;
    };
    try {
      assert.equal(isNpmOwnedLink(link), false);
    } finally {
      fs.realpathSync = origRealpath;
    }
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// --- exit-0 invariant: spawn the real entry point, never fail `npm install` ---

test('invariant: non-global install exits 0 with no output', () => {
  const root = makeTempDir();
  try {
    const env = { ...process.env };
    delete env.npm_config_global;
    delete env.npm_config_prefix;
    const res = spawnLinkBin(env, [], root);
    assert.equal(res.status, 0, `stderr: ${res.stderr}`);
    assert.equal(res.stderr, '');
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('invariant: injected internal failure exits 0 and warns on stderr', () => {
  const root = makeTempDir();
  try {
    const { prefix, pkgDir } = setupFakeNpmPrefix(root);
    const home = path.join(root, 'home');
    const localBin = path.join(home, '.local', 'bin');
    fs.mkdirSync(localBin, { recursive: true });

    // Preload forces `run()` to reach ensureSymlink (no existing yi-agent on PATH)
    // and then throw there, exercising main()'s catch-and-warn path.
    // Pin the platform to linux so the test exercises that fallback path on
    // Windows CI too (on win32 the real `shouldRun` would skip before symlinking).
    const preload = path.join(root, 'break-symlink.js');
    fs.writeFileSync(
      preload,
      "'use strict';\n" +
        "Object.defineProperty(process, 'platform', { value: 'linux' });\n" +
        "const fs = require('fs');\n" +
        "fs.symlinkSync = () => { throw new Error('injected symlink failure'); };\n" +
        "fs.renameSync = () => { throw new Error('injected rename failure'); };\n"
    );

    const env = {
      ...process.env,
      npm_config_global: 'true',
      npm_config_prefix: prefix,
      PATH: localBin,
      HOME: home,
      USERPROFILE: home,
    };
    const res = spawnLinkBin(env, ['-r', preload], root);

    assert.equal(res.status, 0, `stderr: ${res.stderr}`);
    assert.match(res.stderr, /PATH link skipped/);
    assert.match(res.stderr, /injected symlink failure/);
    // Nothing was written into the candidate dir (the symlink threw).
    assert.equal(fs.existsSync(path.join(localBin, 'yi-agent')), false);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// --- entry.js: platform package resolution ---

function runEntryWithFakePlatformPkg(root, {
  platform,
  arch = 'x64',
  binFileName,
}) {
  const pkgDir = path.join(root, 'node_modules', '@yi-agent', `yi-agent-${platform}-${arch}`);
  const binDir = path.join(pkgDir, 'binaries');
  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(
    path.join(pkgDir, 'package.json'),
    JSON.stringify({ name: `@yi-agent/yi-agent-${platform}-${arch}`, version: '0.0.0' })
  );
  const binPath = path.join(binDir, binFileName);
  fs.writeFileSync(binPath, 'fake-binary');

  const reportPath = path.join(root, 'spawn-report.json');
  const preload = path.join(root, 'entry-preload.js');
  fs.writeFileSync(
    preload,
    "'use strict';\n" +
      "const fs = require('fs');\n" +
      "const path = require('path');\n" +
      "const Module = require('module');\n" +
      "const cp = require('child_process');\n" +
      `const pkgDir = ${JSON.stringify(pkgDir)};\n` +
      `const reportPath = ${JSON.stringify(reportPath)};\n` +
      `Object.defineProperty(process, 'platform', { value: ${JSON.stringify(platform)} });\n` +
      `Object.defineProperty(process, 'arch', { value: ${JSON.stringify(arch)} });\n` +
      "const origResolve = Module._resolveFilename;\n" +
      "Module._resolveFilename = function (request, ...rest) {\n" +
      "  if (request === `@yi-agent/yi-agent-${process.platform}-${process.arch}/package.json`) {\n" +
      "    return path.join(pkgDir, 'package.json');\n" +
      "  }\n" +
      "  return origResolve.call(this, request, ...rest);\n" +
      "};\n" +
      "cp.spawn = function (file, args) {\n" +
      "  fs.writeFileSync(reportPath, JSON.stringify({ file, args, sigintListeners: process.listenerCount('SIGINT') }));\n" +
      "  const handlers = {};\n" +
      "  const child = {\n" +
      "    on(evt, fn) { handlers[evt] = fn; return child; },\n" +
      "  };\n" +
      "  setImmediate(() => { if (handlers.close) handlers.close(0); });\n" +
      "  return child;\n" +
      "};\n"
  );

  const ENTRY = path.resolve(__dirname, 'entry.js');
  const res = spawnSync(
    process.execPath,
    ['-r', preload, ENTRY, '--version', '--json'],
    { encoding: 'utf8', cwd: root }
  );
  return { res, reportPath, binPath };
}

test('entry.js: resolves binaries/yi-agent.exe on win32-x64', () => {
  const root = makeTempDir();
  try {
    const { res, reportPath, binPath } = runEntryWithFakePlatformPkg(root, {
      platform: 'win32',
      binFileName: 'yi-agent.exe',
    });
    assert.equal(res.status, 0, `stderr: ${res.stderr}`);
    const report = JSON.parse(fs.readFileSync(reportPath, 'utf8'));
    assert.equal(report.file, binPath);
    assert.match(report.file, /yi-agent\.exe$/);
    assert.deepEqual(report.args, ['--version', '--json']);
    // Windows 下 Node 必须在 spawn 之前忽略 SIGINT，等子进程处理 Ctrl+C 后
    // 通过 close 事件干净退出。
    assert.ok(
      report.sigintListeners >= 1,
      `expected a SIGINT listener installed before spawn, got ${report.sigintListeners}`
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('entry.js: resolves binaries/yi-agent (no suffix) on darwin-x64', () => {
  const root = makeTempDir();
  try {
    const { res, reportPath, binPath } = runEntryWithFakePlatformPkg(root, {
      platform: 'darwin',
      binFileName: 'yi-agent',
    });
    assert.equal(res.status, 0, `stderr: ${res.stderr}`);
    const report = JSON.parse(fs.readFileSync(reportPath, 'utf8'));
    assert.equal(report.file, binPath);
    assert.match(report.file, /yi-agent$/);
    // Unix 维持分支前默认行为：不安装 SIGINT 监听，让终端把信号照常交给子进程。
    assert.equal(
      report.sigintListeners,
      0,
      `expected no SIGINT listener on Unix, got ${report.sigintListeners}`
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
