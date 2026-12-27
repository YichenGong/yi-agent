'use strict';

const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const {
  shouldInstall,
  pickInstaller,
  installerArgs,
  run,
} = require('./install-desktop.js');

const INSTALL_DESKTOP = path.resolve(__dirname, 'install-desktop.js');

function makeTempDir(prefix = 'yi-agent-install-desktop-') {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

// 在子进程里强制 process.platform / process.arch，再按需替换 readdir 与
// execFileSync。用来守「真实入口永不非零退出」这条硬性不变量——我们跑在
// macOS 上，没法用本机平台触发 win32 分支。
function writePreload(dir, { entries, execThrows }) {
  const preload = path.join(dir, 'preload.js');
  const body = `'use strict';
Object.defineProperty(process, 'platform', { value: 'win32', configurable: true });
Object.defineProperty(process, 'arch', { value: 'x64', configurable: true });
const fs = require('fs');
const cp = require('child_process');
fs.readdirSync = (p) => (String(p).endsWith('installer') ? ${JSON.stringify(entries)} : []);
cp.execFileSync = () => { throw new Error(${JSON.stringify(execThrows)}); };
`;
  fs.writeFileSync(preload, body);
  return preload;
}

function spawnInstallDesktop(env, preload, cwd) {
  return spawnSync(
    process.execPath,
    ['-r', preload, INSTALL_DESKTOP],
    { encoding: 'utf8', env, cwd }
  );
}

// --- 纯函数 ---

test('非全局安装时不安装', () => {
  const r = shouldInstall({}, 'win32', 'x64');
  assert.equal(r.ok, false);
  assert.match(r.reason, /not a global install/);
});

test('全局安装但不是 win32 时不安装', () => {
  const r = shouldInstall({ npm_config_global: 'true' }, 'darwin', 'arm64');
  assert.equal(r.ok, false);
  assert.match(r.reason, /not win32/);
});

test('全局安装但不是 x64 时不安装', () => {
  const r = shouldInstall({ npm_config_global: 'true' }, 'win32', 'arm64');
  assert.equal(r.ok, false);
  assert.match(r.reason, /not x64/);
});

test('全局安装且 win32/x64 时安装', () => {
  const r = shouldInstall({ npm_config_global: 'true' }, 'win32', 'x64');
  assert.equal(r.ok, true);
});

test('pickInstaller 只挑 NSIS 安装器，忽略 msi 与 sha256', () => {
  assert.equal(
    pickInstaller([
      'yi-agent_0.1.8_x64-setup.exe',
      'yi-agent_0.1.8_x64.msi',
      'yi-agent_0.1.8_x64-setup.exe.sha256',
    ]),
    'yi-agent_0.1.8_x64-setup.exe'
  );
});

test('pickInstaller 有多个版本时取版本号最大者', () => {
  assert.equal(
    pickInstaller([
      'yi-agent_0.1.7_x64-setup.exe',
      'yi-agent_0.1.8_x64-setup.exe',
    ]),
    'yi-agent_0.1.8_x64-setup.exe'
  );
});

test('pickInstaller 按数值比较 semver：0.1.10 > 0.1.9', () => {
  assert.equal(
    pickInstaller([
      'yi-agent_0.1.9_x64-setup.exe',
      'yi-agent_0.1.10_x64-setup.exe',
    ]),
    'yi-agent_0.1.10_x64-setup.exe'
  );
  // 与数组顺序无关。
  assert.equal(
    pickInstaller([
      'yi-agent_0.1.10_x64-setup.exe',
      'yi-agent_0.1.9_x64-setup.exe',
    ]),
    'yi-agent_0.1.10_x64-setup.exe'
  );
  // major/minor 也按数值比。
  assert.equal(
    pickInstaller([
      'yi-agent_0.10.0_x64-setup.exe',
      'yi-agent_0.2.0_x64-setup.exe',
    ]),
    'yi-agent_0.10.0_x64-setup.exe'
  );
});

test('pickInstaller 没有安装器时返回 null', () => {
  assert.equal(pickInstaller([]), null);
  assert.equal(pickInstaller(['yi-agent_0.1.8_x64.msi']), null);
  assert.equal(pickInstaller(null), null);
});

test('installerArgs 是 NSIS 静默参数 /S', () => {
  assert.deepEqual(installerArgs(), ['/S']);
});

// --- run()：依赖注入，验证跳过与失败路径 ---

test('run: 非 win32 跳过，不触碰安装器', () => {
  let called = false;
  const r = run({
    env: { npm_config_global: 'true' },
    platform: 'darwin',
    arch: 'arm64',
    readdir: () => assert.fail('readdir must not be called'),
    exec: () => {
      called = true;
    },
  });
  assert.equal(r.action, 'skipped');
  assert.equal(r.silent, true);
  assert.equal(called, false);
});

test('run: 安装器不存在时跳过，标记非静默（会 warn）', () => {
  let called = false;
  const r = run({
    env: { npm_config_global: 'true' },
    platform: 'win32',
    arch: 'x64',
    pkgDir: '/tmp/does-not-matter',
    readdir: () => [],
    exec: () => {
      called = true;
    },
  });
  assert.equal(r.action, 'skipped');
  assert.equal(r.silent, false);
  assert.match(r.reason, /no NSIS installer found/);
  assert.equal(called, false);
});

test('run: 安装器执行失败时返回 failed 而不是抛出', () => {
  let seenArgs = null;
  let seenPath = null;
  let seenOptions = null;
  const r = run({
    env: { npm_config_global: 'true' },
    platform: 'win32',
    arch: 'x64',
    pkgDir: '/tmp/pkg',
    readdir: () => ['yi-agent_0.1.8_x64-setup.exe'],
    exec: (p, args, options) => {
      seenPath = p;
      seenArgs = args;
      seenOptions = options;
      throw new Error('injected installer failure');
    },
  });
  assert.equal(r.action, 'failed');
  assert.match(r.reason, /injected installer failure/);
  assert.equal(seenArgs[0], '/S');
  assert.equal(path.basename(seenPath), 'yi-agent_0.1.8_x64-setup.exe');
  // 超时防止安装器卡死拖挂 npm i -g；windowsHide 不弹黑窗。
  assert.deepEqual(seenOptions, {
    stdio: 'ignore',
    timeout: 120_000,
    windowsHide: true,
  });
});

test('run: 安装成功时返回 installed 并带上安装器路径', () => {
  let seenArgs = null;
  let seenOptions = null;
  const r = run({
    env: { npm_config_global: 'true' },
    platform: 'win32',
    arch: 'x64',
    pkgDir: '/tmp/pkg',
    readdir: () => ['yi-agent_0.1.8_x64-setup.exe'],
    exec: (_p, args, options) => {
      seenArgs = args;
      seenOptions = options;
    },
  });
  assert.equal(r.action, 'installed');
  assert.deepEqual(seenArgs, ['/S']);
  assert.deepEqual(seenOptions, {
    stdio: 'ignore',
    timeout: 120_000,
    windowsHide: true,
  });
  assert.equal(
    r.installer,
    path.join('/tmp/pkg', 'installer', 'yi-agent_0.1.8_x64-setup.exe')
  );
});

// --- exit-0 不变量：spawn 真实入口 ---

test('invariant: 非全局安装时静默退出 0', () => {
  const root = makeTempDir();
  try {
    const preload = writePreload(root, {
      entries: ['yi-agent_0.1.8_x64-setup.exe'],
      execThrows: 'should not run',
    });
    const env = { ...process.env };
    delete env.npm_config_global;
    const res = spawnInstallDesktop(env, preload, root);
    assert.equal(res.status, 0, `stderr: ${res.stderr}`);
    assert.equal(res.stderr, '');
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('invariant: 安装器失败时 warn 并退出 0', () => {
  const root = makeTempDir();
  try {
    const preload = writePreload(root, {
      entries: ['yi-agent_0.1.8_x64-setup.exe'],
      execThrows: 'injected installer failure',
    });
    const env = { ...process.env, npm_config_global: 'true' };
    const res = spawnInstallDesktop(env, preload, root);
    assert.equal(res.status, 0, `stderr: ${res.stderr}`);
    assert.match(res.stderr, /desktop app installer failed/);
    assert.match(res.stderr, /injected installer failure/);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('invariant: 安装器缺失时 warn 并退出 0', () => {
  const root = makeTempDir();
  try {
    const preload = writePreload(root, {
      entries: [],
      execThrows: 'should not run',
    });
    const env = { ...process.env, npm_config_global: 'true' };
    const res = spawnInstallDesktop(env, preload, root);
    assert.equal(res.status, 0, `stderr: ${res.stderr}`);
    assert.match(res.stderr, /installer skipped/);
    assert.match(res.stderr, /no NSIS installer found/);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
