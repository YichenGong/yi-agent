'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const {
  shouldRun,
  resolveNpmBinDir,
  isDirInPath,
  isNpmOwnedLink,
  pickWritableCandidateDir,
  run,
} = require('./link-bin.js');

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

test('shouldRun: skips win32', () => {
  const r = shouldRun({ npm_config_global: 'true' }, 'win32');
  assert.equal(r.ok, false);
  assert.match(r.reason, /win32/i);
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
