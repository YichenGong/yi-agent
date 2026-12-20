#!/usr/bin/env node
const { existsSync } = require('fs');
const { join, dirname } = require('path');

const platform = process.platform;
const arch = process.arch;

const platformMap = {
  'darwin-x64': '@yi-agent/yi-agent-darwin-x64',
  'darwin-arm64': '@yi-agent/yi-agent-darwin-arm64',
  'linux-x64': '@yi-agent/yi-agent-linux-x64',
  'win32-x64': '@yi-agent/yi-agent-win32-x64',
};

// Windows 的二进制带 .exe 后缀（cargo 在 Windows 上产出的文件名）。
const binName = process.platform === 'win32' ? 'yi-agent.exe' : 'yi-agent';

const key = `${platform}-${arch}`;
const pkgName = platformMap[key];

if (!pkgName) {
  console.error(`Unsupported platform: ${key}`);
  process.exit(1);
}

let binPath;
try {
  const pkgJsonPath = require.resolve(`${pkgName}/package.json`);
  binPath = join(dirname(pkgJsonPath), 'binaries', binName);
} catch (e) {
  console.error(`Platform package ${pkgName} not installed.`);
  process.exit(1);
}

if (!existsSync(binPath)) {
  console.error(`Binary not found at ${binPath}`);
  process.exit(1);
}

const { spawn } = require('child_process');
const child = spawn(binPath, process.argv.slice(2), { stdio: 'inherit' });
child.on('close', (code) => process.exit(code ?? 1));
child.on('error', (e) => {
  console.error(`Failed to launch yi-agent: ${e.message}`);
  process.exit(1);
});
