# CLI PATH Self-Heal & Cross-Channel Guard Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ensure `yi-agent` is usable immediately after `npm install -g @yi-agent/yi-agent` when `<npm prefix>/bin` is missing from `PATH`, prevent cross-channel clobbering across npm/Homebrew/local dev binaries, add Homebrew `caveats` guidance, and document PATH troubleshooting.

**Architecture:** Add a zero-dependency CommonJS `postinstall` script (`link-bin.js`) to the top-level npm package `@yi-agent/yi-agent` with pure decision helpers and strict ownership guards; extract a testable `render_formula` function in `.github/scripts/update-homebrew-tap.sh` to emit `def caveats`; wire bash/Node tests into `yi-agent-rs/justfile` and update installation docs.

**Tech Stack:** Node.js CommonJS (`node:test`, `node:assert`, `fs`, `path`, `os`), Bash, Homebrew Ruby Formula DSL, `just`.

## Global Constraints

- **Fail-safe npm postinstall:** `yi-agent-rs/yi-agent-cli/link-bin.js` MUST catch all errors and exit `0` under all circumstances; it must never fail `npm install`.
- **No shell rc mutation:** Never modify `~/.zshrc`, `~/.bashrc`, `~/.profile`, or any shell init file.
- **Cross-channel non-clobbering:** Never overwrite real binaries, Homebrew Cellar symlinks, cargo binaries, or local dev symlinks (e.g. `yi-agent-dev`); only create when absent or replace when broken symlink or clearly pointing to `@yi-agent/yi-agent`.
- **Homebrew sandbox compliance:** Formula must not write outside `HOMEBREW_PREFIX`; guidance is delivered via official `def caveats`.
- **CI runner constraint:** `yi-agent-rs/justfile` `ci:` target runs on `rust:latest` (no Node.js). Bash-only checks go into `ci:`; Node.js tests go into a dedicated recipe (`npm-link-bin-check`) following the same convention as `desktop-check` and `magpie-agent-yi-agent-check`.
- **Branch & commit rules:** Do not commit on `main`. Do not include `Co-Authored-By: Claude ...`. Update `docs/project-management/ci-cd.md` and `docs/project-management/README.md` counters in the same PR.

---

### Task 1: Implement npm `link-bin.js` with TDD and wire main `package.json`

**Files:**
- Create: `yi-agent-rs/yi-agent-cli/link-bin.js`
- Create: `yi-agent-rs/yi-agent-cli/test-link-bin.js`
- Modify: `yi-agent-rs/yi-agent-cli/package.json`

**Interfaces:**
- Consumes: Node built-ins (`fs`, `path`, `os`) and npm environment variables (`npm_config_global`, `npm_config_prefix`, `PATH`).
- Produces: `yi-agent-rs/yi-agent-cli/link-bin.js` exporting `{ shouldRun, resolveNpmBinDir, normalizeDir, isDirInPath, isNpmOwnedLink, findExistingInPath, pickWritableCandidateDir, ensureSymlink, run }`; `yi-agent-rs/yi-agent-cli/package.json` with `"scripts": { "postinstall": "node link-bin.js", "test": "node --test test-link-bin.js" }` and `"files": ["entry.js", "link-bin.js"]`.

- [ ] **Step 1: Write the failing test suite `yi-agent-rs/yi-agent-cli/test-link-bin.js`**

```js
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
```

- [ ] **Step 2: Run test to verify it fails**

Run: `node --test yi-agent-rs/yi-agent-cli/test-link-bin.js`
Expected: FAIL with `Cannot find module './link-bin.js'`.

- [ ] **Step 3: Implement `yi-agent-rs/yi-agent-cli/link-bin.js`**

```js
#!/usr/bin/env node
// postinstall: ensure `yi-agent` is reachable in PATH after `npm i -g`.
//
// Invariant: NEVER exit non-zero. Any failure here must not break CLI installation.
'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const BIN_NAME = 'yi-agent';
const NPM_PKG_MARKER = `${path.sep}@yi-agent${path.sep}yi-agent`;

function shouldRun(env, platform) {
  if (!env || env.npm_config_global !== 'true') {
    return { ok: false, reason: 'not a global install' };
  }
  if (platform === 'win32') {
    return { ok: false, reason: 'platform win32 is unsupported' };
  }
  return { ok: true, reason: 'ok' };
}

function normalizeDir(dir) {
  if (!dir) return '';
  const resolved = path.resolve(dir);
  try {
    return fs.realpathSync(resolved);
  } catch (_) {
    return resolved;
  }
}

function isWritableDir(dir) {
  if (!dir) return false;
  try {
    const stat = fs.statSync(dir);
    if (!stat.isDirectory()) return false;
    fs.accessSync(dir, fs.constants.W_OK);
    return true;
  } catch (_) {
    return false;
  }
}

function resolveNpmBinDir(env, pkgDir) {
  if (env && env.npm_config_prefix) {
    return path.join(env.npm_config_prefix, 'bin');
  }
  if (pkgDir) {
    // <prefix>/lib/node_modules/@yi-agent/yi-agent -> <prefix>/bin
    const inferred = path.resolve(pkgDir, '..', '..', '..', '..', 'bin');
    if (fs.existsSync(path.join(inferred, BIN_NAME))) {
      return inferred;
    }
    const inferredAlt = path.resolve(pkgDir, '..', '..', '..', 'bin');
    if (fs.existsSync(path.join(inferredAlt, BIN_NAME))) {
      return inferredAlt;
    }
  }
  return null;
}

function splitPath(pathEnv) {
  if (!pathEnv) return [];
  return pathEnv.split(path.delimiter).filter(Boolean);
}

function isDirInPath(targetDir, pathEnv) {
  const normTarget = normalizeDir(targetDir);
  if (!normTarget) return false;
  for (const dir of splitPath(pathEnv)) {
    if (normalizeDir(dir) === normTarget) {
      return true;
    }
  }
  return false;
}

function isNpmOwnedLink(linkPath) {
  let stat;
  try {
    stat = fs.lstatSync(linkPath);
  } catch (_) {
    return false;
  }
  if (!stat.isSymbolicLink()) {
    return false;
  }
  let rawTarget;
  try {
    rawTarget = fs.readlinkSync(linkPath);
  } catch (_) {
    return false;
  }
  const absTarget = path.resolve(path.dirname(linkPath), rawTarget);
  if (!fs.existsSync(absTarget)) {
    // Broken symlink: safe to replace.
    return true;
  }
  if (absTarget.includes(NPM_PKG_MARKER)) {
    return true;
  }
  try {
    const real = fs.realpathSync(absTarget);
    if (real.includes(NPM_PKG_MARKER)) {
      return true;
    }
  } catch (_) {
    return true;
  }
  return false;
}

function findExistingInPath(pathEnv, excludeDir) {
  const normExclude = excludeDir ? normalizeDir(excludeDir) : '';
  for (const dir of splitPath(pathEnv)) {
    if (normExclude && normalizeDir(dir) === normExclude) continue;
    const candidate = path.join(dir, BIN_NAME);
    let stat;
    try {
      stat = fs.lstatSync(candidate);
    } catch (_) {
      continue;
    }
    if (stat.isSymbolicLink()) {
      let rawTarget;
      try {
        rawTarget = fs.readlinkSync(candidate);
      } catch (_) {
        continue;
      }
      const absTarget = path.resolve(dir, rawTarget);
      if (!fs.existsSync(absTarget)) {
        // Broken symlink does not count as a usable existing command.
        continue;
      }
      return {
        path: candidate,
        ownedByNpm: isNpmOwnedLink(candidate),
        broken: false,
      };
    }
    return {
      path: candidate,
      ownedByNpm: false,
      broken: false,
    };
  }
  return null;
}

function isInsideDir(child, parent) {
  if (!child || !parent) return false;
  const rel = path.relative(parent, child);
  return rel !== '' && !rel.startsWith('..') && !path.isAbsolute(rel);
}

function pickWritableCandidateDir(pathEnv, homeDir, excludeDir) {
  const normExclude = excludeDir ? normalizeDir(excludeDir) : '';
  const normHome = homeDir ? normalizeDir(homeDir) : '';
  const pathEntries = [];
  const seen = new Set();

  for (const rawDir of splitPath(pathEnv)) {
    const norm = normalizeDir(rawDir);
    if (!norm || norm === normExclude || seen.has(norm)) continue;
    seen.add(norm);
    if (!isWritableDir(rawDir)) continue;
    pathEntries.push({ raw: rawDir, norm });
  }

  const preferred = [];
  if (homeDir) preferred.push(normalizeDir(path.join(homeDir, '.local', 'bin')));
  preferred.push(normalizeDir('/opt/homebrew/bin'));
  preferred.push(normalizeDir('/usr/local/bin'));

  for (const pref of preferred) {
    const hit = pathEntries.find((e) => e.norm === pref);
    if (hit) return hit.raw;
  }

  for (const entry of pathEntries) {
    if (entry.norm.split(path.sep).includes('node_modules')) continue;
    if (normHome && isInsideDir(entry.norm, normHome)) {
      return entry.raw;
    }
  }

  return null;
}

function ensureSymlink(sourceBin, targetDir) {
  const dest = path.join(targetDir, BIN_NAME);
  let exists = false;
  try {
    fs.lstatSync(dest);
    exists = true;
  } catch (e) {
    if (e.code !== 'ENOENT') {
      return { action: 'skipped', target: dest, reason: `lstat failed: ${e.code}` };
    }
  }

  if (!exists) {
    fs.symlinkSync(sourceBin, dest);
    return { action: 'linked', target: dest, reason: 'created symlink' };
  }

  if (!isNpmOwnedLink(dest)) {
    return { action: 'skipped', target: dest, reason: 'existing non-npm entry' };
  }

  const tmp = path.join(targetDir, `.${BIN_NAME}.tmp-${process.pid}-${Date.now()}`);
  try {
    fs.symlinkSync(sourceBin, tmp);
    fs.renameSync(tmp, dest);
  } catch (e) {
    try {
      fs.unlinkSync(tmp);
    } catch (_) {}
    throw e;
  }
  return { action: 'updated', target: dest, reason: 'updated symlink' };
}

function run(options = {}) {
  const env = options.env || process.env;
  const platform = options.platform || process.platform;
  const homeDir = options.homeDir !== undefined ? options.homeDir : os.homedir();
  const pkgDir = options.pkgDir || __dirname;

  const verdict = shouldRun(env, platform);
  if (!verdict.ok) {
    return { action: 'skipped', reason: verdict.reason };
  }

  const npmBinDir = resolveNpmBinDir(env, pkgDir);
  if (!npmBinDir) {
    return { action: 'skipped', reason: 'unable to resolve npm bin dir' };
  }

  const sourceBin = path.join(npmBinDir, BIN_NAME);
  if (!fs.existsSync(sourceBin)) {
    return { action: 'skipped', reason: `source bin not found: ${sourceBin}` };
  }

  if (isDirInPath(npmBinDir, env.PATH)) {
    return { action: 'skipped', reason: 'npm bin already in PATH' };
  }

  const existing = findExistingInPath(env.PATH, npmBinDir);
  if (existing && !existing.ownedByNpm) {
    return {
      action: 'skipped',
      target: existing.path,
      reason: 'another yi-agent already in PATH',
    };
  }
  if (existing && existing.ownedByNpm) {
    const existingDir = path.dirname(existing.path);
    if (isWritableDir(existingDir)) {
      return ensureSymlink(sourceBin, existingDir);
    }
  }

  const candidateDir = pickWritableCandidateDir(env.PATH, homeDir, npmBinDir);
  if (!candidateDir) {
    return { action: 'skipped', reason: 'no writable candidate dir in PATH' };
  }

  return ensureSymlink(sourceBin, candidateDir);
}

function main() {
  try {
    run();
  } catch (e) {
    console.warn(`[yi-agent] PATH link skipped: ${e.message}`);
  }
}

module.exports = {
  shouldRun,
  resolveNpmBinDir,
  normalizeDir,
  isDirInPath,
  isNpmOwnedLink,
  findExistingInPath,
  pickWritableCandidateDir,
  ensureSymlink,
  run,
};

if (require.main === module) {
  main();
  process.exit(0);
}
```

- [ ] **Step 4: Wire `link-bin.js` into `yi-agent-rs/yi-agent-cli/package.json`**

Update `yi-agent-rs/yi-agent-cli/package.json` to add `scripts` and include `"link-bin.js"` in `files`:

```json
{
  "name": "@yi-agent/yi-agent",
  "version": "0.1.0",
  "description": "A coding agent CLI",
  "license": "MIT",
  "engines": {
    "node": ">=14"
  },
  "repository": {
    "type": "git",
    "url": "https://github.com/YichenGong/yi-agent"
  },
  "bin": {
    "yi-agent": "entry.js"
  },
  "scripts": {
    "postinstall": "node link-bin.js",
    "test": "node --test test-link-bin.js"
  },
  "optionalDependencies": {
    "@yi-agent/yi-agent-darwin-x64": "0.1.0",
    "@yi-agent/yi-agent-darwin-arm64": "0.1.0",
    "@yi-agent/yi-agent-linux-x64": "0.1.0"
  },
  "files": ["entry.js", "link-bin.js"]
}
```

- [ ] **Step 5: Run tests to verify pass and verify `sync-npm-versions.sh` compatibility**

Run:
```bash
node --test yi-agent-rs/yi-agent-cli/test-link-bin.js && bash yi-agent-rs/scripts/test_sync_npm_versions.sh
```
Expected: All `test-link-bin.js` tests pass and all 22 `test_sync_npm_versions.sh` assertions pass.

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/yi-agent-cli/link-bin.js yi-agent-rs/yi-agent-cli/test-link-bin.js yi-agent-rs/yi-agent-cli/package.json
git commit -m "feat(npm): self-heal PATH symlink on global install with cross-channel guard"
```

---

### Task 2: Add Homebrew Formula `caveats` and automated formula rendering test

**Files:**
- Modify: `.github/scripts/update-homebrew-tap.sh`
- Create: `yi-agent-rs/scripts/test_homebrew_formula.sh`

**Interfaces:**
- Produces: `render_formula <version> <repo> <base_url> <intel_sha> <arm_sha> <linux_sha>` inside `.github/scripts/update-homebrew-tap.sh` (callable when sourced without executing network calls, guarded by `if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then ... fi`).
- Consumes: `yi-agent-rs/scripts/test_homebrew_formula.sh` sources `.github/scripts/update-homebrew-tap.sh` and asserts rendered Ruby Formula contents.

- [ ] **Step 1: Write the failing test `yi-agent-rs/scripts/test_homebrew_formula.sh`**

```bash
#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
TAP_SCRIPT="$ROOT_DIR/.github/scripts/update-homebrew-tap.sh"

pass=0
fail=0

assert_contains() {
  local label="$1"
  local haystack="$2"
  local needle="$3"
  if printf '%s' "$haystack" | grep -Fq -- "$needle"; then
    pass=$((pass + 1))
  else
    echo "FAIL: $label (expected to contain: $needle)" >&2
    fail=$((fail + 1))
  fi
}

# Sourcing the script must not require TAP_REPO_TOKEN or run main.
# shellcheck source=/dev/null
source "$TAP_SCRIPT"

out="$(render_formula \
  "0.1.18" \
  "YichenGong/yi-agent" \
  "https://github.com/YichenGong/yi-agent/releases/download/v0.1.18" \
  "sha_intel_111" \
  "sha_arm_222" \
  "sha_linux_333")"

assert_contains "formula class header" "$out" 'class YiAgent < Formula'
assert_contains "formula version" "$out" 'version "0.1.18"'
assert_contains "intel sha256" "$out" 'sha256 "sha_intel_111"'
assert_contains "arm sha256" "$out" 'sha256 "sha_arm_222"'
assert_contains "linux sha256" "$out" 'sha256 "sha_linux_333"'
assert_contains "def caveats block" "$out" 'def caveats'
assert_contains "shellenv instruction preserved literally" "$out" 'eval "$(#{HOMEBREW_PREFIX}/bin/brew shellenv)"'
assert_contains "brew link overwrite instruction" "$out" 'brew link --overwrite yi-agent'

if command -v ruby >/dev/null 2>&1; then
  tmp_rb="$(mktemp /tmp/yi-agent-formula-test.XXXXXX.rb)"
  trap 'rm -f "$tmp_rb"' EXIT
  printf '%s\n' "$out" > "$tmp_rb"
  if ruby -c "$tmp_rb" >/dev/null 2>&1; then
    pass=$((pass + 1))
  else
    echo "FAIL: ruby -c syntax check failed" >&2
    fail=$((fail + 1))
  fi
fi

echo "homebrew-formula-check: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
```

- [ ] **Step 2: Run test to verify it fails**

Run: `bash yi-agent-rs/scripts/test_homebrew_formula.sh`
Expected: FAIL because `.github/scripts/update-homebrew-tap.sh` currently executes top-level code on source and has no `render_formula` or `def caveats`.

- [ ] **Step 3: Refactor `.github/scripts/update-homebrew-tap.sh` to extract `render_formula`, add `def caveats`, and guard main**

In `.github/scripts/update-homebrew-tap.sh`:
1. Define `render_formula()` taking `version repo base_url intel_sha arm_sha linux_sha`, emitting the exact Ruby formula including:
```ruby
  def caveats
    <<~EOS
      If `yi-agent` is not found in your shell, ensure Homebrew is in your PATH:
        eval "\$(#{HOMEBREW_PREFIX}/bin/brew shellenv)"

      If `brew link` skipped linking because another `yi-agent` (e.g. from npm or a local build) already exists at #{HOMEBREW_PREFIX}/bin/yi-agent, switch to the Homebrew-managed binary with:
        brew link --overwrite yi-agent
    EOS
  end
```
(Note: escape `\$(...)` inside the unquoted heredoc so the rendered `.rb` contains literal `$(#{HOMEBREW_PREFIX}/bin/brew shellenv)` and escape backticks `` \` `` so bash does not execute command substitution on `` `yi-agent` `` or `` `brew link` ``.)
2. Move top-level execution into `main()` and call `render_formula "$VERSION" "$REPO" "$BASE_URL" "$INTEL_MAC_SHA" "$ARM_MAC_SHA" "$LINUX_SHA" > "$FORMULA_FILE"`.
3. Guard execution at the bottom with:
```bash
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
```

- [ ] **Step 4: Run test to verify it passes**

Run: `bash yi-agent-rs/scripts/test_homebrew_formula.sh`
Expected: `homebrew-formula-check: 9 passed, 0 failed` (8 if `ruby` absent).

- [ ] **Step 5: Commit**

```bash
chmod +x yi-agent-rs/scripts/test_homebrew_formula.sh
git add .github/scripts/update-homebrew-tap.sh yi-agent-rs/scripts/test_homebrew_formula.sh
git commit -m "feat(homebrew): add PATH and link-conflict caveats to formula"
```

---

### Task 3: Wire CI recipes in `justfile`, update installation docs, and sync project management docs

**Files:**
- Modify: `yi-agent-rs/justfile`
- Modify: `README.md`
- Modify: `README.en.md`
- Modify: `docs/guide.md`
- Modify: `docs/project-management/ci-cd.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: `yi-agent-rs/scripts/test_homebrew_formula.sh` (Task 2) and `yi-agent-rs/yi-agent-cli/test-link-bin.js` (Task 1).
- Produces: `just homebrew-formula-check` (included in `just ci`) and `just npm-link-bin-check` (standalone Node recipe).

- [ ] **Step 1: Add recipes to `yi-agent-rs/justfile`**

Add `homebrew-formula-check` (bash-only) and include it in `ci:` dependency list, and add standalone `npm-link-bin-check` (Node.js, not in `ci:` due to `rust:latest` MR image):

```just
# Homebrew Formula 渲染与 caveats 门禁：确保生成的 Formula 包含 PATH/冲突指引且语法有效。
homebrew-formula-check:
    bash scripts/test_homebrew_formula.sh

# npm 全局安装 PATH 自愈脚本单测（需 Node，不进 ci: 依赖列表，同 desktop-check）。
npm-link-bin-check:
    node --test yi-agent-cli/test-link-bin.js
```

Update `ci:` line in `yi-agent-rs/justfile` to include `homebrew-formula-check` right after `npm-version-check`.

- [ ] **Step 2: Update `README.md`, `README.en.md`, and `docs/guide.md`**

In `README.md` right after the Homebrew / registry note under `## 安装`:
```markdown
> 若安装后提示 `command not found: yi-agent`：npm 渠道执行
> `export PATH="$(npm prefix -g)/bin:$PATH"`（并写入 `~/.zshrc` / `~/.bashrc`）；
> Homebrew 渠道执行 `eval "$(brew shellenv)"`，若路径被占用则执行
> `brew link --overwrite yi-agent`。
```

In `README.en.md` under `## Install`:
```markdown
> If `yi-agent` is not found after install: for npm, run
> `export PATH="$(npm prefix -g)/bin:$PATH"` (and add it to `~/.zshrc` / `~/.bashrc`);
> for Homebrew, run `eval "$(brew shellenv)"`, or `brew link --overwrite yi-agent`
> if an existing binary blocks linking.
```

In `docs/guide.md` under `## 其余安装方式`, add a brief `### 安装后找不到 yi-agent 命令` subsection covering the same two commands plus reminding that omitting `-g` installs locally into `./node_modules/.bin`.

- [ ] **Step 3: Update `docs/project-management/ci-cd.md` and `docs/project-management/README.md`**

Record the completed feature in `docs/project-management/ci-cd.md` with verifiable criteria (`just npm-link-bin-check`, `just homebrew-formula-check`, file paths) and update the completed/total count in `docs/project-management/README.md`.

- [ ] **Step 4: Run verification commands**

Run:
```bash
cd yi-agent-rs && just homebrew-formula-check && just npm-link-bin-check && just npm-version-check && just ci
```
Expected: All checks and `just ci` pass with exit code 0.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/justfile README.md README.en.md docs/guide.md docs/project-management/ci-cd.md docs/project-management/README.md
git commit -m "docs(install): add PATH troubleshooting and wire formula/link-bin checks"
```
