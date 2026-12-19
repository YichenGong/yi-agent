#!/usr/bin/env node
// postinstall: ensure `yi-agent` is reachable in PATH after `npm i -g`.
//
// Invariant: NEVER exit non-zero. Any failure here must not break CLI installation.
'use strict';

// Bare specifiers, not `node:fs` etc.: this file runs as a postinstall on whatever
// Node the user has, and package.json declares `engines.node >= 14`. The `node:`
// protocol needs >= 14.18, and a throw here happens at module load — before
// main()'s try/catch — which would fail `npm install`. Bare requires load on every
// supported Node. entry.js uses bare requires for the same reason.
const fs = require('fs');
const os = require('os');
const path = require('path');

const BIN_NAME = 'yi-agent';
const NPM_PKG_MARKER = `${path.sep}@yi-agent${path.sep}yi-agent`;

function shouldRun(env, platform) {
  if (!env || env.npm_config_global !== 'true') {
    return { ok: false, reason: 'not a global install' };
  }
  if (platform === 'win32') {
    // npm 在 Windows 上会为 `bin` 字段原生生成 .cmd / .ps1 shim 并放进
    // 全局 prefix（与 PATH 一致），不需要也不兼容这里的 Unix 软链自愈。
    return {
      ok: false,
      reason: 'platform win32 uses npm-generated .cmd/.ps1 shims natively',
    };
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
  } catch (e) {
    // Only treat ENOENT (broken symlink via TOCTOU) as safe to replace;
    // EACCES / ELOOP / etc. mean ownership cannot be proven, so refuse.
    return Boolean(e && e.code === 'ENOENT');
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
  // Set the exit code rather than calling process.exit(0): the latter tears the
  // process down before stdio flushes, which silently swallows main()'s warning.
  // The invariant still holds — this script never exits non-zero.
  process.exitCode = 0;
}
