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
// Windows 控制台下按 Ctrl+C 时，node.exe 与 yi-agent.exe 会各自收到
// CTRL_C_EVENT。先忽略 SIGINT，Node 就不会抢在子进程之前退出；等子进程
// 处理完并退出后，下面的 close 事件再以子进程的退出码结束本进程。
// 仅 Windows 需要：Unix 保持默认行为，不安装监听。
if (process.platform === 'win32') {
  process.on('SIGINT', () => {});
}
const child = spawn(binPath, process.argv.slice(2), { stdio: 'inherit' });
child.on('close', (code) => process.exit(code ?? 1));
child.on('error', (e) => {
  console.error(`Failed to launch yi-agent: ${e.message}`);
  process.exit(1);
});
