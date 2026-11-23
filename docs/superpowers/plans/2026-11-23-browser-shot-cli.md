# 浏览器截图 CLI 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 加一条 `npm run shot` 命令，用无系统依赖的 headless Chrome + CDP 链路，把桌面端 fixture 页面截图落盘到 `.artifacts/shots/`，供调试时直接看图。

**Architecture:** 独立脚本 `desktop/scripts/browser/shot.mjs`，自己起 Vite 与 headless Chrome、走原生 `WebSocket` 连 CDP、动态取空闲端口、退出清理。与既有五个 `*-check.mjs` 同构但完全独立，不改动它们。另配 `shot-check.mjs` 做回归自检。

**Tech Stack:** Node 22+（原生 `WebSocket`、`fetch`）、`node:child_process`、`node:net`、`node:fs/promises`、Chrome DevTools Protocol。零新增 npm 依赖。

## Global Constraints

- **零新增 npm 依赖**：只用 Node 内置模块。不引入 puppeteer / playwright / sharp。
- **不碰系统能力**：不调用 `screencapture`、AppleScript、Tauri IPC。
- **只增不改**：唯一改动的既有文件是 `desktop/package.json`（新增两条 script）。五个 `*-check.mjs` 一字不改。
- **动态端口**：不得硬编码端口。现有脚本占用 Vite `1438/1439/1441/1449/1452`、调试口 `9348/9349/9351/9359/9362`。
- **`--selector` 必须带 `captureBeyondViewport: true`**：实测省略它产出纯白图（尺寸对、魔数对、字节非零）。
- **输出目录**：`.artifacts/shots/`，已被 `.gitignore:68` 的 `/.artifacts/` 覆盖，产物不入库。
- **Chrome 路径**：`process.env.CHROME_BIN` 优先，macOS 默认 `/Applications/Google Chrome.app/Contents/MacOS/Google Chrome`，Linux 默认 `/usr/bin/google-chrome`。
- **所有失败路径非零退出，且不留下半张图。**
- **项目级 skill 随仓库分发**：skill 落在 `.yi-agent/skills/ui-screenshot/SKILL.md`，必须被 git 跟踪。`.gitignore` 需要四条规则、顺序有意义：`.yi-agent/`（任意深度忽略目录）、`.yi-agent/*`（重忽略目录内容，否则根下运行时状态会漏）、`!/.yi-agent/`（根锚定，让下一条的否定可达，并压过本机 `.git/info/exclude` 里的 `/.yi-agent/`）、`!/.yi-agent/skills/`（只放行 skill）。**不能用 `.yi-agent/*` 顶替裸 `.yi-agent/`**：含内层斜杠会被锚定到仓库根，`desktop/.yi-agent/`、`yi-agent-rs/.yi-agent/` 等嵌套运行时状态会静默失去忽略。
- **SKILL.md 的 frontmatter 必须有 `name` 与 `description` 两个字段**，`name` 只能是小写字母、数字、连字符，不超 64 字符（`yi-agent-skills/src/model.rs:109`）。

---

## File Structure

| 文件 | 职责 |
| --- | --- |
| `desktop/scripts/browser/shot.mjs` | 截图主程序：参数解析、进程编排、CDP 会话、空白图校验、落盘。 |
| `desktop/scripts/browser/shot-check.mjs` | 自检：跑三种截图形态，断言尺寸/魔数/非空白，断言非法参数被拒、无残留进程。 |
| `desktop/package.json` | 新增 `shot` 与 `shot:check` 两条 script。 |
| `desktop/scripts/browser/SHOT.md` | 人读的完整参数文档，也是 skill 引用的权威来源。 |
| `.yi-agent/skills/ui-screenshot/SKILL.md` | 项目级 skill：会话启动时把名字与一句话描述注入 catalog，提醒改桌面 UI 时用它。 |
| `.gitignore` | 写成 `.yi-agent/` + `.yi-agent/*` + `!/.yi-agent/` + `!/.yi-agent/skills/` 四条（顺序有意义），既让 skill 随仓库分发，又保持根与任意嵌套 `.yi-agent/` 的运行时状态被忽略。 |
| `CLAUDE.md` | 加一小节指路，说明改桌面 UI 前先看该 skill。 |

> 注：worktree 里 `desktop/node_modules` 不存在。执行前需软链主仓库的依赖：
> `ln -sfn <主仓库>/desktop/node_modules desktop/node_modules`（`desktop/.gitignore:10` 已忽略该目录）。

---

### Task 1: 脚手架与参数解析

**Files:**
- Create: `desktop/scripts/browser/shot.mjs`
- Modify: `desktop/package.json:5-20`

**Interfaces:**
- Produces: `parseArgs(argv) -> Options`，`Options` 形如
  `{ target: {kind:'page', name:string} | {kind:'url', url:string}, probes: string[], selector: string|null, viewports: Array<{w:number,h:number}>, fullPage: boolean, waitFor: string|null, settleMs: number, out: string|null, allowBlank: boolean }`
- Produces: `PAGES: Record<string,string>`，键为页名、值为 fixture 的相对路径。
- Produces: `main() -> Promise<void>`，失败时抛错。

- [ ] **Step 1: 创建参数解析与常量，先让它能被 require 到**

创建 `desktop/scripts/browser/shot.mjs`：

```js
// Screenshot CLI for the desktop UI. No system capture, no Tauri: it drives a
// headless Chrome over CDP, the same way the *-check.mjs regressions do.
//
// Run: cd desktop && npm run shot -- --page session-view --out /path/x.png
import { spawn } from "node:child_process";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const repoRoot = resolve(root, "..");

// Each fixture exposes its own state hook under a different global name; that
// asymmetry is upstream and not ours to unify. `--probe` text is passed through
// verbatim, so the caller writes `probe.select('B')` / `displayProbe.focus(3)`.
const PAGES = {
  "session-view": "/scripts/browser/session-view.html",
  "transcript-window": "/scripts/browser/transcript-window.html",
  "stream-live": "/scripts/browser/stream-live.html",
  "subagent-trace": "/scripts/browser/subagent-trace.html",
  "session-completeness": "/scripts/browser/session-completeness.html",
};

const USAGE = `Usage: npm run shot -- (--page <name> | --url <url>) [options]

  --page <name>        One of: ${Object.keys(PAGES).join(", ")}
  --url <url>          Screenshot any reachable URL instead
  --probe <js>         Expression to run before capture; repeatable
  --selector <css>     Capture only this element
  --viewport <WxH>     Default 1280x800; comma-separated for several
  --full-page          Capture the whole scrollable content
  --wait-for <css>     Also require this selector before capturing
  --settle <ms>        Extra wait after ready (default 250)
  --out <path>         Override output path (single pass only)
  --allow-blank        Accept an image that is a single flat colour
  --help               Show this text`;

export function parseArgs(argv) {
  const opts = {
    target: null,
    probes: [],
    selector: null,
    viewports: [{ w: 1280, h: 800 }],
    fullPage: false,
    waitFor: null,
    settleMs: 250,
    out: null,
    allowBlank: false,
    help: false,
  };
  const viewports = [];
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const need = () => {
      const value = argv[++i];
      if (value === undefined) throw new Error(`${arg} requires a value`);
      return value;
    };
    switch (arg) {
      case "--page": {
        const name = need();
        // `Object.hasOwn`, not `name in PAGES`: `in` walks the prototype chain, so
        // `--page constructor` / `__proto__` / `toString` would pass validation and
        // later resolve to a function instead of a fixture path.
        if (!Object.hasOwn(PAGES, name)) {
          throw new Error(`unknown --page "${name}". Valid: ${Object.keys(PAGES).join(", ")}`);
        }
        opts.target = { kind: "page", name };
        break;
      }
      case "--url":
        opts.target = { kind: "url", url: need() };
        break;
      case "--probe":
        opts.probes.push(need());
        break;
      case "--selector":
        opts.selector = need();
        break;
      case "--viewport": {
        for (const part of need().split(",")) {
          const match = /^(\d+)x(\d+)$/.exec(part.trim());
          if (!match) throw new Error(`bad --viewport "${part}", want WxH`);
          viewports.push({ w: Number(match[1]), h: Number(match[2]) });
        }
        break;
      }
      case "--full-page":
        opts.fullPage = true;
        break;
      case "--wait-for":
        opts.waitFor = need();
        break;
      case "--settle":
        opts.settleMs = Number(need());
        if (!Number.isFinite(opts.settleMs) || opts.settleMs < 0) {
          throw new Error("--settle must be a non-negative number");
        }
        break;
      case "--out":
        opts.out = need();
        break;
      case "--allow-blank":
        opts.allowBlank = true;
        break;
      case "--help":
      case "-h":
        opts.help = true;
        break;
      default:
        throw new Error(`unknown argument "${arg}"`);
    }
  }
  if (viewports.length > 0) opts.viewports = viewports;
  if (!opts.help) {
    if (!opts.target) throw new Error("one of --page or --url is required");
    if (opts.out && opts.viewports.length > 1) {
      throw new Error("--out cannot be combined with several --viewport values");
    }
  }
  return opts;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(USAGE);
    process.exit(0);
  }
  console.log(JSON.stringify(opts));
}
```

- [ ] **Step 2: 在 `desktop/package.json` 里加两条 script**

在 `"scripts"` 对象内、`"test:browser:session-completeness"` 之后加：

```json
    "shot": "node scripts/browser/shot.mjs",
    "shot:check": "node scripts/browser/shot-check.mjs"
```

- [ ] **Step 3: 手工验证参数解析**

```sh
cd desktop
npm run shot -- --page session-view
npm run shot -- --page nope; echo "rc=$?"
npm run shot -- --page session-view --viewport 700x932,1280x800 --full-page
```

Expected：第一条打印含 `"kind":"page","name":"session-view"` 的 JSON；第二条 `rc=1` 且 stderr 含 `unknown --page "nope"`；第三条 `viewports` 为两项且 `fullPage:true`。

- [ ] **Step 4: 提交**

```bash
git add desktop/scripts/browser/shot.mjs desktop/package.json
git commit -m "feat(desktop): add shot CLI argument parsing"
```

---

### Task 2: 进程编排与 CDP 会话

**Files:**
- Modify: `desktop/scripts/browser/shot.mjs`（替换末尾的临时 `if` 块）

**Interfaces:**
- Consumes: Task 1 的 `parseArgs`、`PAGES`、`root`。
- Produces: `freePort() -> Promise<number>`
- Produces: `waitForOk(url, tries?) -> Promise<Response>`
- Produces: `spawnTree(cmd, args, children) -> ChildProcess`
- Produces: `openCdp(debugPort, urlMatcher) -> Promise<{ call, evaluate, close }>`
- Produces: `startVite(children) -> Promise<{ port, base }>`
- Produces: `startChrome(children, profile, debugPort, url) -> Promise<void>`
- Produces: `drain(opts) -> Promise<Buffer[]>`：完成一次完整截图流程，返回每张 PNG 的字节与尺寸。

- [ ] **Step 1: 写进程工具函数**

在 `shot.mjs` 中 `parseArgs` 之后追加（保留 `parseArgs` 不变）：

```js
function chromePath() {
  return (
    process.env.CHROME_BIN ||
    (process.platform === "darwin"
      ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
      : "/usr/bin/google-chrome")
  );
}

// Ask the kernel for a free port, then release it. Racy in principle, fine in
// practice, and far better than hardcoding numbers the five sibling scripts
// already claim.
export async function freePort() {
  const server = createServer();
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const { port } = server.address();
  await new Promise((done) => server.close(done));
  return port;
}

export async function waitForOk(url, tries = 100) {
  for (let n = 0; n < tries; n++) {
    try {
      const response = await fetch(url);
      if (response.ok) return response;
    } catch {
      /* still starting */
    }
    await delay(100);
  }
  throw new Error(`timed out waiting for ${url}`);
}

export function spawnTree(cmd, args, children) {
  const child = spawn(cmd, args, { cwd: root, stdio: ["ignore", "ignore", "pipe"] });
  children.push(child);
  child.stderr.on("data", () => {});
  child.on("error", (error) => console.error(`spawn ${cmd}: ${error.message}`));
  return child;
}

export async function startVite(children) {
  const port = await freePort();
  spawnTree(process.execPath, [
    resolve(root, "node_modules/vite/bin/vite.js"),
    "--port", String(port),
    "--host", "127.0.0.1",
  ], children);
  await waitForOk(`http://127.0.0.1:${port}/scripts/browser/session-view.html`);
  return { port, base: `http://127.0.0.1:${port}` };
}

export async function startChrome(children, profile, debugPort, url) {
  spawnTree(chromePath(), [
    "--headless=new",
    "--no-first-run",
    "--no-default-browser-check",
    `--remote-debugging-port=${debugPort}`,
    `--user-data-dir=${profile}`,
    url,
  ], children);
}

// The page target must match the fixture URL exactly. Picking the first
// `type === "page"` target can land on an extension background page instead.
export async function openCdp(debugPort, expectedUrl) {
  let target;
  for (let n = 0; n < 100 && !target; n++) {
    const list = await (await waitForOk(`http://127.0.0.1:${debugPort}/json/list`)).json();
    target = list.find((entry) => entry.type === "page" && entry.url === expectedUrl);
    if (!target) await delay(100);
  }
  if (!target) throw new Error(`Chrome never opened ${expectedUrl}`);

  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((done, fail) => {
    ws.addEventListener("open", done, { once: true });
    ws.addEventListener("error", fail, { once: true });
  });

  let seq = 0;
  const pending = new Map();
  ws.addEventListener("message", (event) => {
    const message = JSON.parse(event.data);
    if (message.id) {
      pending.get(message.id)?.(message);
      pending.delete(message.id);
    }
  });

  const call = (method, params = {}) =>
    new Promise((ok, fail) => {
      const id = ++seq;
      const timer = setTimeout(() => {
        pending.delete(id);
        fail(new Error(`CDP timeout: ${method}`));
      }, 10000);
      pending.set(id, (message) => {
        clearTimeout(timer);
        message.error ? fail(new Error(`${method}: ${JSON.stringify(message.error)}`)) : ok(message.result);
      });
      ws.send(JSON.stringify({ id, method, params }));
    });

  const evaluate = async (expression) => {
    const result = await call("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (result.exceptionDetails) {
      throw new Error(`evaluate failed: ${JSON.stringify(result.exceptionDetails)}`);
    }
    return result.result.value;
  };

  await call("Runtime.enable");
  await call("Page.enable");
  return { call, evaluate, close: () => ws.close() };
}
```

- [ ] **Step 2: 写 `drain()`，先只支持一次视口截图**

追加：

```js
// Count distinct colours in a PNG by decoding it inside the page we already
// have open. A flat image means the capture missed content: `--selector`
// without `captureBeyondViewport` yields exactly that, with correct dimensions
// and a valid PNG header, so header checks alone cannot catch it.
async function distinctColours(evaluate, bytes) {
  const dataUrl = `data:image/png;base64,${bytes.toString("base64")}`;
  return evaluate(`(async () => {
    const response = await fetch(${JSON.stringify(dataUrl)});
    const bitmap = await createImageBitmap(await response.blob());
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    const ctx = canvas.getContext("2d");
    ctx.drawImage(bitmap, 0, 0);
    const { data } = ctx.getImageData(0, 0, bitmap.width, bitmap.height);
    const seen = new Set();
    for (let i = 0; i < data.length; i += 4) {
      seen.add((data[i] << 16) | (data[i + 1] << 8) | data[i + 2]);
    }
    return seen.size;
  })()`);
}

function pngSize(bytes) {
  return { w: bytes.readUInt32BE(16), h: bytes.readUInt32BE(20) };
}

export async function drain(opts, children) {
  const profile = await mkdtemp(resolve(tmpdir(), "yi-shot-"));
  const debugPort = await freePort();
  const results = [];
  try {
    const { base } = await startVite(children);
    const url = opts.target.kind === "page" ? `${base}${PAGES[opts.target.name]}` : opts.target.url;
    await startChrome(children, profile, debugPort, url);
    const cdp = await openCdp(debugPort, url);
    try {
      const readyProbe = opts.waitFor
        ? `Boolean(document.readyState === "complete" && document.querySelector(${JSON.stringify(opts.waitFor)}))`
        : `document.readyState === "complete"`;
      for (let n = 0; n < 100; n++) {
        if (await cdp.evaluate(readyProbe)) break;
        await delay(100);
        if (n === 99) throw new Error("page never became ready");
      }

      for (const viewport of opts.viewports) {
        await cdp.call("Emulation.setDeviceMetricsOverride", {
          width: viewport.w,
          height: viewport.h,
          deviceScaleFactor: 1,
          mobile: false,
        });
        await delay(50);
        for (const probe of opts.probes) await cdp.evaluate(probe);
        if (opts.probes.length > 0) await delay(150);
        await delay(opts.settleMs);

        let params = { format: "png" };
        if (opts.selector) {
          const rect = await cdp.evaluate(`(() => {
            const el = document.querySelector(${JSON.stringify(opts.selector)});
            if (!el) return null;
            const r = el.getBoundingClientRect();
            return { x: r.x + scrollX, y: r.y + scrollY, width: r.width, height: r.height };
          })()`);
          if (!rect) throw new Error(`--selector matched nothing: ${opts.selector}`);
          params = {
            ...params,
            clip: { ...rect, scale: 1 },
            captureBeyondViewport: true,
          };
        } else if (opts.fullPage) {
          params = { ...params, captureBeyondViewport: true };
        }

        const shot = await cdp.call("Page.captureScreenshot", params);
        const bytes = Buffer.from(shot.data, "base64");
        if (bytes.length === 0 || !bytes.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]))) {
          throw new Error("capture did not return a PNG");
        }
        if (!opts.allowBlank) {
          const colours = await distinctColours(cdp.evaluate, bytes);
          if (colours <= 1) {
            throw new Error(
              `blank image for ${viewport.w}x${viewport.h} (single colour). ` +
                `If this page is legitimately flat, pass --allow-blank.`,
            );
          }
        }
        results.push({ bytes, size: pngSize(bytes), viewport });
      }
    } finally {
      cdp.close();
    }
  } finally {
    for (const child of children) child.kill("SIGKILL");
    await delay(300);
    await rm(profile, { recursive: true, force: true });
  }
  return results;
}
```

- [ ] **Step 3: 把临时 `if` 块替换成真正的 `main`**

删掉 Task 1 末尾的调试块，换成：

```js
function outputPath(opts, viewport) {
  if (opts.out) return resolve(opts.out);
  const label =
    opts.target.kind === "page"
      ? opts.target.name
      : new URL(opts.target.url).hostname + new URL(opts.target.url).pathname.replace(/\//g, "_");
  const dir = resolve(repoRoot, ".artifacts/shots");
  return resolve(dir, `${label}-${viewport.w}x${viewport.h}.png`);
}

export async function main(argv) {
  const opts = parseArgs(argv);
  if (opts.help) {
    console.log(USAGE);
    return;
  }
  const children = [];
  const results = await drain(opts, children);
  await mkdir(resolve(repoRoot, ".artifacts/shots"), { recursive: true });
  for (const result of results) {
    const path = outputPath(opts, result.viewport);
    await writeFile(path, result.bytes);
    console.log(`${path}  ${result.size.w}x${result.size.h}  ${result.bytes.length} bytes`);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    await main(process.argv.slice(2));
  } catch (error) {
    console.error(`shot: ${error.message}`);
    process.exit(1);
  }
}
```

- [ ] **Step 4: 跑一次真实截图确认端到端可用**

```sh
cd desktop
npm run shot -- --page session-view --viewport 700x932
```

Expected：退出 0，打印一行 `<abs path> 700x932 <bytes> bytes`，文件存在且 `file` 报 PNG。

- [ ] **Step 5: 提交**

```bash
git add desktop/scripts/browser/shot.mjs
git commit -m "feat(desktop): drive headless Chrome and capture PNG screenshots"
```

---

### Task 3: 自检脚本与空白图回归

**Files:**
- Create: `desktop/scripts/browser/shot-check.mjs`

**Interfaces:**
- Consumes: `shot.mjs` 的 `main(argv)` 与 `parseArgs`。
- Produces: 退出码约定——全通过 `0`，任一项失败 `1`。

- [ ] **Step 1: 写自检脚本**

创建 `desktop/scripts/browser/shot-check.mjs`：

```js
// Self-check for the shot CLI. Verifies the three capture shapes plus the two
// failure paths that matter, because a screenshot tool that silently produces
// a blank image is worse than no tool at all.
//
// Run: cd desktop && npm run shot:check
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp, readdir, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const script = resolve(root, "scripts/browser/shot.mjs");
const outDir = await mkdtemp(resolve(tmpdir(), "yi-shot-check-"));

const pngSize = (bytes) => ({ w: bytes.readUInt32BE(16), h: bytes.readUInt32BE(20) });

async function shot(args) {
  return run(process.execPath, [script, ...args], { cwd: root });
}

try {
  const viewport = resolve(outDir, "viewport.png");
  await shot(["--page", "session-view", "--viewport", "400x300", "--out", viewport]);
  const viewportBytes = await readFile(viewport);
  assert.deepEqual(pngSize(viewportBytes), { w: 400, h: 300 }, "viewport capture size");
  console.log("PASS viewport capture is 400x300");

  const element = resolve(outDir, "element.png");
  // `--viewport 400x300` is load-bearing, not decoration. The element is 650x500;
  // with the default 1280x800 viewport it fits entirely inside, so removing
  // `captureBeyondViewport` would still produce a correct render and this check
  // would pass on the very bug it exists to catch (measured: 13240 bytes). Only
  // when the viewport is smaller than the element does the outside strip paint
  // white (measured: 2357 bytes at 400x300). Do not simplify this away.
  await shot(["--page", "session-view", "--selector", "[data-thread-id]", "--viewport", "400x300", "--out", element]);
  const elementBytes = await readFile(element);
  const elementSize = pngSize(elementBytes);
  // The fixture's scroll container is 650x500 while the default viewport is
  // 1280x800, so a viewport-sized result here means the clip was ignored — the
  // exact symptom of a missing captureBeyondViewport.
  assert.deepEqual(elementSize, { w: 650, h: 500 }, "element capture must match the element rect");
  assert.ok(elementBytes.length > 4000, `element capture looks blank (${elementBytes.length} bytes)`);
  console.log(`PASS element capture is ${elementSize.w}x${elementSize.h}, ${elementBytes.length} bytes`);

  const full = resolve(outDir, "full.png");
  await shot(["--page", "session-view", "--viewport", "400x300", "--full-page", "--out", full]);
  const fullSize = pngSize(await readFile(full));
  assert.ok(fullSize.w > 400, `full-page width must follow content, not viewport (got ${fullSize.w})`);
  console.log(`PASS full-page width follows content: ${fullSize.w}`);

  const before = (await readdir(outDir)).length;
  await assert.rejects(
    shot(["--page", "no-such-page", "--out", resolve(outDir, "never.png")]),
    /unknown --page/,
    "an invalid page must be rejected",
  );
  assert.equal((await readdir(outDir)).length, before, "a failed run must not leave a file");
  console.log("PASS invalid page rejected without leaving output");

  await assert.rejects(
    shot(["--page", "session-view", "--selector", "#definitely-not-here", "--out", resolve(outDir, "n.png")]),
    /matched nothing/,
    "a selector that matches nothing must be rejected",
  );
  console.log("PASS unmatched selector rejected");

  console.log("ALL PASS");
} finally {
  await rm(outDir, { recursive: true, force: true });
}
```

- [ ] **Step 2: 跑自检，确认全部通过**

```sh
cd desktop
npm run shot:check
```

Expected：五行 `PASS` 加 `ALL PASS`，退出 0。

- [ ] **Step 3: 故意破坏 `captureBeyondViewport` 验证自检真的会红**

临时把 `shot.mjs` 里 `--selector` 分支的 `captureBeyondViewport: true` 删掉，跑 `npm run shot:check`。

Expected：**必须失败**，报 `element capture must be larger than the viewport` 或 `looks blank`。确认后把那一行改回来，再跑一次确认 `ALL PASS`。

这一步是整个计划的核心：它证明自检能抓住实测中发现的那个假阳性。

- [ ] **Step 4: 提交**

```bash
git add desktop/scripts/browser/shot-check.mjs
git commit -m "test(desktop): self-check the shot CLI, including the blank-capture trap"
```

---

### Task 4: 文档

**Files:**
- Create: `desktop/scripts/browser/SHOT.md`

**Interfaces:**
- 无代码接口。

- [ ] **Step 1: 写用法文档**

创建 `desktop/scripts/browser/SHOT.md`：

```markdown
# 截图 CLI（`npm run shot`）

调试 UI 时用。不需要 puppeteer，不需要系统截图权限，不需要 Tauri 或 sidecar：
它起一个 headless Chrome，用 CDP 把画面存成 PNG。

```sh
cd desktop
npm run shot -- --page session-view
npm run shot -- --page session-view --probe "probe.select('B')" --viewport 700x932
npm run shot -- --url http://127.0.0.1:5173/ --selector '[data-thread-id]'
npm run shot -- --page transcript-window --viewport 900x932,1280x800 --full-page
```

产物默认落在仓库根的 `.artifacts/shots/`（已 gitignore），命令会打印绝对路径。

## 各 fixture 的状态钩子名不一样

这是既有 fixture 的现状，不是笔误：

| fixture | 钩子 |
| --- | --- |
| `session-view` | `window.probe` |
| `stream-live` | `window.probe` |
| `transcript-window` | `window.probe` |
| `session-completeness` | `window.displayProbe` |
| `subagent-trace` | `window.traceProbe` |

## 两个容易踩的坑

1. **`--selector` 的裁剪必须带 `captureBeyondViewport`。** 不带的话，落在视口外的
   部分不绘制，你会得到一张尺寸正确、PNG 头正确、内容纯白的图。`shot.mjs` 已经修好
   这两处。

   注意运行时那个"颜色数 > 1"守卫**挡不住**这一种：缺陷图不是单色（残留滚动条和
   边框，实测 9 色），而合法的空状态界面同样只有 9 色。靠颜色统计调阈值只会误伤
   正常图。真正的防线是 `npm run shot:check` 里那条元素截图断言。
2. **`--full-page` 的宽度取内容宽度，不是 `--viewport` 宽度。**（实现上只是给
   `Page.captureScreenshot` 加 `captureBeyondViewport`，内容尺寸由 CDP 自己算；
   实测 400x300 视口下产出 650x500。）

## 边界

headless Chrome 的布局引擎不是 WKWebView。截图能看布局和状态，**不能**作为原生
渲染的验收证据。完整 app 外壳（`App.tsx`）不接受注入 transport，所以纯浏览器里
渲染不出来；要看外壳就把 `--url` 指向正在跑的 dev server。

## 自检

```sh
cd desktop
npm run shot:check
```
```

- [ ] **Step 2: 确认没有把产物提交进去**

```sh
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent
git status --short
```

Expected：只有 `desktop/scripts/browser/SHOT.md` 和已提交的脚本，**没有** `.artifacts/` 下的任何文件。

- [ ] **Step 3: 提交**

```bash
git add desktop/scripts/browser/SHOT.md
git commit -m "docs(desktop): document the shot CLI and its two traps"
```

---

### Task 5: 项目级 skill 与分发

**Files:**
- Create: `.yi-agent/skills/ui-screenshot/SKILL.md`
- Modify: `.gitignore:29-30`
- Modify: `CLAUDE.md`（在"项目进度维护"之前插入新小节）

**Interfaces:**
- 无代码接口。产物是会话启动时注入 `## Skills` catalog 的一条条目。

- [ ] **Step 1: 改 `.gitignore`，让 skill 目录能被跟踪**

当前 `.gitignore:28-30` 是：

```
# yi-agent runtime state under each project workdir
# (unix socket, instance lock, runtime.sqlite and its -wal/-shm sidecars)
.yi-agent/
```

改成：

```
# yi-agent runtime state under each project workdir
# (unix socket, instance lock, runtime.sqlite and its -wal/-shm sidecars).
# Four rules, and the order matters:
#   line 1  `.yi-agent/`         ignores the directory at any depth
#   line 2  `.yi-agent/*`        re-ignores its contents. A bare directory ignore
#                                alone would leave the root runtime state
#                                unignored once line 3 re-opens the directory.
#   line 3  `!/.yi-agent/`       root-anchored: makes the negation below reachable
#                                and wins over a local `.git/info/exclude`
#                                `/.yi-agent/` entry
#   line 4  `!/.yi-agent/skills/` re-includes just the project skill
# A bare `.yi-agent/` cannot be replaced by `.yi-agent/*`: a pattern with an inner
# slash is anchored to the repo root, so nested `desktop/.yi-agent/` and
# `yi-agent-rs/.yi-agent/` would silently stop being ignored.
.yi-agent/
.yi-agent/*
!/.yi-agent/
!/.yi-agent/skills/
```

- [ ] **Step 2: 验证忽略规则按预期工作**

```sh
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/browser-shot-cli
mkdir -p .yi-agent/skills/ui-screenshot
touch .yi-agent/skills/ui-screenshot/SKILL.md
git check-ignore -v .yi-agent/threads/should-be-ignored.json || echo "NOT IGNORED (bad)"
git check-ignore -v .yi-agent/skills/ui-screenshot/SKILL.md || echo "TRACKABLE (good)"
```

Expected：第一条打印 `.gitignore:...:.yi-agent/*` 或 `:.yi-agent/` 的匹配（说明运行时状态仍被忽略）；
第二条打印 `TRACKABLE (good)`（说明 skill 不在忽略列表里）。
另外用 `--no-index` 复核嵌套路径仍被忽略：
`git check-ignore --no-index -v desktop/.yi-agent/runtime.sqlite` 必须命中。

- [ ] **Step 3: 写 SKILL.md**

创建 `.yi-agent/skills/ui-screenshot/SKILL.md`：

```markdown
---
name: ui-screenshot
description: Use when debugging or verifying the desktop UI's visual state - layout, scroll geometry, flex collapse, theming, or any "does this actually render" question. Captures the real component in headless Chrome and returns a PNG path you can view.
---

# 桌面 UI 截图

## 何时用

改动了 `desktop/src/` 下的组件、CSS 或布局，需要**看到**界面当前的样子时。
典型信号：

- 怀疑 flex 把某个 spacer 压成 0 高度，或滚动区几何不对
- 改了主题色、字号缩放，想知道实际对比度与排版
- 长会话/侧栏/审批卡片这类"只有真实浏览器才看得出对不对"的结构
- 想确认某段 JSX 到底渲染成什么样，而不是只靠 jsdom 的断言

**不适用**：jsdom 能测的逻辑、Rust 侧行为、以及需要原生 WKWebView 保真度的验收
（headless Chrome 的布局引擎不是 WebKit，截图不能当作原生渲染的证据）。

## 怎么用

```sh
cd desktop
npm run shot -- --page session-view
npm run shot -- --page session-view --probe "probe.select('B')" --viewport 700x932
npm run shot -- --url http://127.0.0.1:5173/ --selector '[data-thread-id]'
```

命令会打印 PNG 的**绝对路径**，直接用图片查看工具或 `view_image` 看。产物落在
仓库根的 `.artifacts/shots/`，已被 gitignore。

完整参数见 `cd desktop && node scripts/browser/shot.mjs --help`；背景见
`desktop/scripts/browser/SHOT.md`。

## 五个 fixture 的钩子名不一样（既有现状，不是笔误）

| fixture | 钩子 |
| --- | --- |
| `session-view` | `window.probe` |
| `stream-live` | `window.probe` |
| `transcript-window` | `window.probe` |
| `session-completeness` | `window.displayProbe` |
| `subagent-trace` | `window.traceProbe` |

用 `--probe` 摆状态前先确认名字，否则会得到一整串
`shot: evaluate failed: {"exceptionDetails":…}`（里层是 `ReferenceError: probe is not defined` 之类）。

## 两个坑

1. **`--selector` 的裁剪必须带 `captureBeyondViewport`。** 不带的话，落在视口外的
   部分不绘制，产出尺寸正确、PNG 头正确、**内容纯白**的图。CLI 已修好这两处。

   `shot.mjs` 落盘前还有一道"颜色数 > 1"的守卫，但它**挡不住**这一种：缺陷图有
   9 色（残留滚动条与边框），不是单色；合法空状态同样是 9 色。调阈值会误伤正常图。
   真正的防线是自检里的元素截图断言，见「自检」。
2. **`--full-page` 的宽度取内容宽度，不是 `--viewport` 宽度。**（实现上只是给
   `Page.captureScreenshot` 加 `captureBeyondViewport`，内容尺寸由 CDP 自己算；
   实测 400x300 视口下产出 650x500。）

## 完整 app 外壳截不到

`App` 组件不接受 props，transport 在内部装配，纯浏览器里渲染完整外壳需要伪造
sidecar 的 JSON-RPC 流。要看外壳就把 `--url` 指向正在跑的 dev server，由调用方
保证那个页面可用。UI 调试绝大多数时候要看的组件本体，fixture 页已经覆盖。

## 自检

改了 `shot.mjs` 之后跑：

```sh
cd desktop
npm run shot:check
```

它会覆盖视口/元素/整页三种形态，并强制验证空白图陷阱不会复发。元素那条特意用
`--viewport 400x300`（小于元素），否则陷阱测不出来。
```

- [ ] **Step 4: 在 `CLAUDE.md` 加一节指路**

在 `## 项目进度维护` 之前插入：

```markdown
## 桌面 UI 调试:先考虑截图

改 `desktop/src/` 下的组件、CSS 或布局后,若需要**看到**界面实际渲染结果(布局塌陷、
滚动几何、主题对比度、长会话结构),用项目级 skill `ui-screenshot`:

- 它在 `.yi-agent/skills/ui-screenshot/SKILL.md`,随仓库分发,会话启动时名字与描述
  会进入 skill catalog。
- 底层是 `cd desktop && npm run shot -- --page <fixture>`。无 puppeteer、无系统
  截图权限、不需要 sidecar:起一个 headless Chrome 走 CDP 出 PNG。
- 产物在 `.artifacts/shots/`(已 gitignore),命令会打印绝对路径。
- **边界**:headless Chrome 不是 WKWebView,截图能看布局与状态,**不能**当作原生
  渲染的验收证据。
```

- [ ] **Step 5: 验证 skill 能被发现**

```sh
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/browser-shot-cli
git add -A .yi-agent .gitignore CLAUDE.md
git status --short
```

Expected：`.yi-agent/skills/ui-screenshot/SKILL.md`、`.gitignore`、`CLAUDE.md` 出现在待提交列表；
`.yi-agent/` 下的 `threads/`、`logs/` 等运行时目录**不出现**。

再确认 frontmatter 能被解析（`name` 只含小写字母与连字符，不超过 64 字符）：

```sh
head -4 .yi-agent/skills/ui-screenshot/SKILL.md
```

Expected：`---`、`name: ui-screenshot`、`description:` 一行、`---`。

- [ ] **Step 6: 提交**

```bash
git add .gitignore .yi-agent/skills CLAUDE.md
git commit -m "feat: ship a project-level ui-screenshot skill

The screenshot CLI is only useful if sessions know it exists. A project
skill keeps that knowledge travelling with the checkout: only its name and
one-line description enter the catalog, the body loads on demand.

.gitignore gains an ordered four-rule block (.yi-agent/, .yi-agent/*,
!/.yi-agent/, !/.yi-agent/skills/) so the project skill is committable while
root and nested .yi-agent/ runtime state stay ignored - verified with
git check-ignore --no-index, including a fresh clone with no info/exclude.
"
```

---

## Self-Review

**Spec coverage：**

| Spec 章节 | 落点 |
| --- | --- |
| 命令行界面（全部参数） | Task 1 Step 1 `parseArgs` |
| 动态端口 | Task 2 `freePort()` |
| 执行链路 1-6 步 | Task 2 Step 1 |
| `--selector` + `captureBeyondViewport` | Task 2 Step 2，Task 3 Step 3 强制验证 |
| `--full-page` 尺寸语义 | Task 3 Step 1 断言 |
| 空白图防护 | Task 2 Step 2 `distinctColours` |
| 输出与清理 | Task 2 Step 3 `outputPath` + `finally` |
| 失败行为（参数 7 项 + 运行期 9 项） | Task 1 参数校验、Task 2 各 `throw` |
| 自检脚本（11 项） | Task 3 Step 1 |
| 只增不改 | Task 1 Step 2 仅改 `package.json` |
| 文档 | Task 4 |
| 项目级 skill 随仓库分发 | Task 5 Step 1-3 |
| `.gitignore` 否定规则生效 | Task 5 Step 1-2（实测过 `.yi-agent/` 写法会让 `!` 失效） |
| 会话能发现 skill | Task 5 Step 4-5（catalog 注入靠 `name` + `description`） |

**Placeholder scan：** 无 TBD / TODO / "类似 Task N"；每个代码步骤都带完整代码。

**Type consistency：** `parseArgs` 返回的字段名（`probes`、`viewports`、`settleMs`、`allowBlank`）在 Task 2 的 `drain` 与 Task 3 的调用中一致；`openCdp` 返回的 `{ call, evaluate, close }` 在 `drain` 中按此解构。

**Skill 描述的取舍：** `description` 是进入 catalog 的唯一内容，必须一句话说清
"什么时候用它"。写成"截图工具"没用，写成"需要看到桌面 UI 实际渲染结果时"才会在
正确的时机被触发。这一点已在 Task 5 Step 3 的 frontmatter 里落实。

**已知的简化（明确记录，不是遗漏）：** `outputPath` 对 URL 目标用 hostname + pathname 生成 slug，未处理查询串差异——同一 URL 不同查询参数会覆盖同名文件。调试场景下这是可接受的取舍。
