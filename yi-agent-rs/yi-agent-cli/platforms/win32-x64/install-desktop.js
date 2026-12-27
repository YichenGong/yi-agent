#!/usr/bin/env node
// postinstall：Windows 全局安装时静默拉起随包分发的 NSIS 安装器。
//
// 硬性要求：任何情况下都退出 0。桌面 App 装不上不能拖垮 CLI 安装——
// 用户敲 `npm i -g` 的首要目的是拿到 yi-agent 命令。
//
// 只在 `npm i -g`（npm_config_global === 'true'）时动手，避免本包被当作
// 依赖装进别人的 node_modules 时顺手弹出安装程序。与
// platforms/darwin-arm64/install-app.js 同一套约定：bare require
//（engines.node >= 14，`node:` 协议需要 >= 14.18），纯函数导出供
// `node --test` 驱动，main() 里 catch 一切异常。
'use strict';

const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');

const INSTALLER_DIR = 'installer';
const SETUP_SUFFIX = '-setup.exe';

/// 判断是否该在本机安装桌面 App。
/// 返回 { ok, reason }；ok 为 false 时 reason 说明原因（便于日志排查）。
function shouldInstall(env, platform, arch) {
  if (!env || env.npm_config_global !== 'true') {
    return { ok: false, reason: 'not a global install' };
  }
  if (platform !== 'win32') {
    return { ok: false, reason: `platform ${platform} is not win32` };
  }
  if (arch !== 'x64') {
    return { ok: false, reason: `arch ${arch} is not x64` };
  }
  return { ok: true, reason: 'ok' };
}

/// 从 installer/ 的文件名里挑出 NSIS 安装器。
/// 只认 `-setup.exe`（Tauri 的默认命名是
/// `yi-agent_<version>_x64-setup.exe`）；同名多版本时按 semver 数值比较
/// （`0.1.10 > 0.1.9`），解析不出语义化版本时回退字典序。忽略 `.sha256`
/// 校验文件与 `.msi`。
function parseInstallerSemver(name) {
  const m = /^yi-agent_(\d+)\.(\d+)\.(\d+)(?:[-+][0-9A-Za-z.-]+)?_/.exec(name);
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : null;
}

function compareInstallerNames(a, b) {
  const va = parseInstallerSemver(a);
  const vb = parseInstallerSemver(b);
  if (va && vb) {
    for (let i = 0; i < 3; i++) {
      if (va[i] !== vb[i]) return va[i] - vb[i];
    }
  }
  return a < b ? -1 : a > b ? 1 : 0;
}

function pickInstaller(fileNames) {
  if (!Array.isArray(fileNames)) return null;
  const setups = fileNames
    .filter((n) => typeof n === 'string')
    .filter((n) => n.toLowerCase().endsWith(SETUP_SUFFIX))
    .sort(compareInstallerNames);
  return setups.length ? setups[setups.length - 1] : null;
}

/// NSIS 静默安装参数（/S = silent，不弹 UI）。
function installerArgs() {
  return ['/S'];
}

function readInstallerEntries(dir) {
  try {
    return fs.readdirSync(dir);
  } catch (e) {
    return [];
  }
}

/// 执行安装。options 仅供测试注入（exec / readdir），生产走默认值。
/// 返回 { action, reason, installer?, silent? }，**永不抛异常**。
function run(options = {}) {
  const env = options.env || process.env;
  const platform = options.platform || process.platform;
  const arch = options.arch || process.arch;
  const pkgDir = options.pkgDir || __dirname;

  const verdict = shouldInstall(env, platform, arch);
  if (!verdict.ok) {
    // 非全局安装 / 非目标平台：静默跳过，本地开发安装不该有输出噪音。
    return { action: 'skipped', reason: verdict.reason, silent: true };
  }

  const installerDir = path.join(pkgDir, INSTALLER_DIR);
  const entries = options.readdir
    ? options.readdir(installerDir)
    : readInstallerEntries(installerDir);
  const installer = pickInstaller(entries);
  if (!installer) {
    return {
      action: 'skipped',
      reason: `no NSIS installer found in ${installerDir}`,
      silent: false,
    };
  }

  const installerPath = path.join(installerDir, installer);
  const exec = options.exec || execFileSync;
  try {
    // 超时防止安装器卡死拖挂 `npm i -g`；windowsHide 让闪窗不打断用户。
    exec(installerPath, installerArgs(), {
      stdio: 'ignore',
      timeout: 120_000,
      windowsHide: true,
    });
  } catch (e) {
    return {
      action: 'failed',
      installer: installerPath,
      reason: e && e.message ? e.message : String(e),
      silent: false,
    };
  }
  return { action: 'installed', installer: installerPath, reason: 'ok' };
}

function main() {
  try {
    const res = run();
    if (res.action === 'installed') {
      console.log(`[yi-agent] desktop app installed from ${res.installer}`);
    } else if (res.action === 'failed') {
      console.warn(
        `[yi-agent] desktop app installer failed (CLI is still installed): ${res.reason}`
      );
    } else if (res.action === 'skipped' && !res.silent) {
      console.warn(`[yi-agent] desktop app installer skipped: ${res.reason}`);
    }
  } catch (e) {
    // 兜底：绝不因装饰性功能让 install 失败。
    console.warn(`[yi-agent] desktop app install skipped: ${e.message}`);
  }
}

module.exports = {
  shouldInstall,
  pickInstaller,
  installerArgs,
  run,
};

if (require.main === module) {
  main();
  // exitCode 而不是 process.exit(0)：后者在 stdio flush 前就结束进程，
  // 会把 main() 的警告静默吞掉。不变量不变——永不非零退出。
  process.exitCode = 0;
}
