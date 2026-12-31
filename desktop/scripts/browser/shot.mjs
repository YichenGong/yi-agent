// Screenshot CLI for the desktop UI. No system capture, no Tauri: it drives a
// headless Chrome over CDP, the same way the *-check.mjs regressions do.
//
// Run: cd desktop && npm run shot -- --page session-view --out /path/x.png
import { spawn } from "node:child_process";
import { accessSync, constants, existsSync, rmSync, statSync } from "node:fs";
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
  "composer-alignment": "/scripts/browser/composer-alignment.html",
  "transcript-window": "/scripts/browser/transcript-window.html",
  "stream-live": "/scripts/browser/stream-live.html",
  "subagent-trace": "/scripts/browser/subagent-trace.html",
  "session-completeness": "/scripts/browser/session-completeness.html",
  "turn-milestone-rail": "/scripts/browser/turn-milestone-rail.html",
  "runtime-settings": "/scripts/browser/runtime-settings.html",
  "settings-dialog": "/scripts/browser/settings-dialog.html",
  "process-panel": "/scripts/browser/process-panel.html",
  workspace: "/scripts/browser/workspace.html",
  "inference-panel": "/scripts/browser/inference-panel.html",
  "live-stage": "/scripts/browser/live-stage.html",
  "compact-card": "/scripts/browser/compact-card.html",
  "home-page": "/scripts/browser/home-page.html",
  kanban: "/scripts/browser/kanban.html",
  "reasoning-marquee": "/scripts/browser/reasoning-marquee.html",
  "island": "/scripts/browser/island.html",
  "island-idle": "/scripts/browser/island.html",
  "island-running": "/scripts/browser/island.html",
  "island-mixed": "/scripts/browser/island.html",
  "quote-side-chat": "/scripts/browser/quote-side-chat.html",
  "turn-process-fold": "/scripts/browser/turn-process-fold.html",
  "remote-install-progress": "/scripts/browser/remote-install-progress.html",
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
  --theme <name>       Set document data-theme first (dark | light)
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
    theme: null,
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
        if (opts.target) throw new Error("pass either --page or --url, not both");
        opts.target = { kind: "page", name };
        break;
      }
      case "--url":
        if (opts.target) throw new Error("pass either --page or --url, not both");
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
          const w = Number(match[1]);
          const h = Number(match[2]);
          // Chrome silently clamps a zero dimension to its default window, so
          // `--viewport 0x0` used to succeed with a 756x469 image -- a wrong
          // screenshot reported as a success. Reject it at the argument layer.
          if (w < 1 || h < 1) {
            throw new Error(`bad --viewport "${part}", want positive WxH`);
          }
          if (w > 8192 || h > 8192) {
            throw new Error(`bad --viewport "${part}", max 8192x8192`);
          }
          viewports.push({ w, h });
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
      case "--theme": {
        const theme = need();
        if (theme !== "dark" && theme !== "light") {
          throw new Error(`bad --theme "${theme}", want dark or light`);
        }
        opts.theme = theme;
        break;
      }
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

// Set by `spawnTree` when a child cannot start at all. Polling loops check it
// so a dead child surfaces as its real cause instead of a generic timeout.
let spawnFailure = null;

// The temp Chrome profile currently on disk. `drain` removes it in a `finally`,
// but a signal handler calls `process.exit` and that `finally` never runs, so
// the handler needs its own handle to clean up synchronously.
let liveProfile = null;

// Children are spawned `detached`, so each is its own process-group leader.
// Signalling the negative pid reaches the whole group; a plain `child.kill()`
// would leave Chrome's helper processes and Vite's workers running.
export function killTree(child) {
  try {
    process.kill(-child.pid, "SIGKILL");
  } catch {
    // Group already gone, or the child never got a pid.
    try {
      child.kill("SIGKILL");
    } catch {
      /* nothing left to kill */
    }
  }
}

export async function waitForOk(url, tries = 100) {
  for (let n = 0; n < tries; n++) {
    if (spawnFailure) throw new Error(spawnFailure);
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
  // `detached` puts the child in its own process group so `killTree` can signal
  // the whole group. Without it, SIGKILL reaches only the direct child and Vite's
  // own workers or Chrome's helpers survive the run.
  const child = spawn(cmd, args, {
    cwd: root,
    stdio: ["ignore", "ignore", "pipe"],
    detached: true,
  });
  children.push(child);
  child.stderr.on("data", () => {});
  // Record the spawn failure rather than only logging it: the caller's polling
  // loop would otherwise report a timeout pointing at the wrong cause.
  child.on("error", (error) => {
    spawnFailure = `failed to start ${cmd}: ${error.message}`;
  });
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
  // Fail before spawning and before the CDP poll. Without this, a missing
  // binary is logged as a spawn error and then masked by a 10s "timed out
  // waiting for /json/list", which points the reader at the wrong thing.
  const binary = chromePath();
  try {
    accessSync(binary, constants.X_OK);
  } catch {
    throw new Error(`chrome not found at ${binary} (set CHROME_BIN)`);
  }
  spawnTree(binary, [
    "--headless=new",
    "--no-first-run",
    "--no-default-browser-check",
    `--remote-debugging-port=${debugPort}`,
    `--user-data-dir=${profile}`,
    url,
  ], children);
}

// Chrome normalises some URLs (it adds a trailing `/` to `http://host:port`),
// so an exact string compare is not enough for `--url` targets. Compare
// normalised forms as a fallback, but never match a foreign target: picking the
// wrong one silently screenshots the wrong page.
function samePage(actual, expected) {
  if (actual === expected) return true;
  const strip = (value) => value.replace(/\/+$/, "");
  return strip(actual) === strip(expected);
}

export async function openCdp(debugPort, expectedUrl) {
  let target;
  for (let n = 0; n < 100 && !target; n++) {
    const list = await (await waitForOk(`http://127.0.0.1:${debugPort}/json/list`)).json();
    target = list.find((entry) => entry.type === "page" && samePage(entry.url, expectedUrl));
    if (!target) await delay(100);
  }
  if (!target) throw new Error(`Chrome never opened ${expectedUrl}`);

  const ws = new WebSocket(target.webSocketDebuggerUrl);
  // Every other wait on this path is bounded; this one was not. A socket that
  // neither opens nor errors would hang the run with no diagnostic.
  await new Promise((done, fail) => {
    const timer = setTimeout(() => {
      fail(new Error(`timed out opening a CDP socket to ${target.webSocketDebuggerUrl}`));
    }, 10_000);
    const finish = (fn) => (event) => {
      clearTimeout(timer);
      fn(event);
    };
    ws.addEventListener("open", finish(done), { once: true });
    ws.addEventListener("error", finish(fail), { once: true });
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

// `readyState === "complete"` fires before React has mounted the fixture, and a
// capture taken that early is blank — which the colour guard would then reject
// as a false failure. Fixture pages all mount into `#root`, so require it to
// have children. `--url` targets may not have `#root`, so they keep the plain
// readiness check plus whatever `--wait-for` asks for.
function readyExpression(opts) {
  const parts = [`document.readyState === "complete"`];
  if (opts.target.kind === "page") {
    parts.push(`(document.querySelector("#root")?.childElementCount ?? 0) > 0`);
  }
  if (opts.waitFor) {
    parts.push(`Boolean(document.querySelector(${JSON.stringify(opts.waitFor)}))`);
  }
  return parts.join(" && ");
}

// Chrome opens an error page for an unreachable URL and that page screenshots
// fine, so a failed navigation would otherwise be reported as a success. The
// colour guard cannot catch it: the error page is not flat. Probe first.
export async function assertReachable(url) {
  let response;
  try {
    response = await fetch(url, { signal: AbortSignal.timeout(5000) });
  } catch (error) {
    // Node puts the useful text in `cause.message` for fetch failures; the
    // top-level `TypeError`/`fetch failed` alone tells the reader nothing.
    const reason = error.cause?.code ?? error.cause?.message ?? error.name;
    throw new Error(`target URL unreachable: ${url} (${reason})`);
  }
  if (!response.ok) {
    throw new Error(`target URL unreachable: ${url} (HTTP ${response.status})`);
  }
}

export async function drain(opts, children) {
  const profile = await mkdtemp(resolve(tmpdir(), "yi-shot-"));
  liveProfile = profile;
  const results = [];
  try {
    // Inside the try: if this throws, the finally below still removes the temp
    // profile. Outside it, the profile leaked on the ordinary throw path.
    const debugPort = await freePort();
    // Vite only serves fixture pages. A `--url` target is already someone
    // else's server, so starting Vite for it is pure overhead.
    let url;
    if (opts.target.kind === "page") {
      const { base } = await startVite(children);
      url = `${base}${PAGES[opts.target.name]}`;
    } else {
      await assertReachable(opts.target.url);
      url = opts.target.url;
    }
    await startChrome(children, profile, debugPort, url);
    const cdp = await openCdp(debugPort, url);
    try {
      const readyProbe = readyExpression(opts);
      let ready = false;
      for (let n = 0; n < 100 && !ready; n++) {
        ready = await cdp.evaluate(readyProbe);
        if (!ready) await delay(100);
      }
      if (!ready) throw new Error(`page never became ready: ${url}`);

      for (const viewport of opts.viewports) {
        await cdp.call("Emulation.setDeviceMetricsOverride", {
          width: viewport.w,
          height: viewport.h,
          deviceScaleFactor: 1,
          mobile: false,
        });
        await delay(50);
        // Theme is applied by the CLI (not handed to each fixture's probe) so the
        // same flag works for any page: a light capture on a dark fixture was
        // previously impossible without a page-specific hook.
        if (opts.theme !== null) {
          await cdp.evaluate(
            `document.documentElement.dataset.theme = ${JSON.stringify(opts.theme)}; true`,
          );
        }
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
          // A hidden or collapsed element reports width/height 0. Chrome then
          // rejects the clip with an opaque CDP error ("Cannot take screenshot
          // with 0 width") at the very end of the run; this names the selector
          // instead. Unlike --viewport 0x0, this one fails loudly either way.
          if (rect.width < 1 || rect.height < 1) {
            throw new Error(
              `--selector matched a zero-size element (${rect.width}x${rect.height}): ${opts.selector}`,
            );
          }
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
        // The single-colour guard misses the case that bit us first: four of the
        // five fixtures are fixed-width (650 or 900) and right-align their
        // bubbles, so a viewport narrower than the fixture puts the transcript
        // offscreen and leaves `body` blank. The scrollbars still contribute 8
        // off-white shades, so `colours` is 9 (> 1) and the run exits 0 with an
        // empty picture -- measured identical at 2787 bytes for all four.
        // Warn rather than throw: the self-check deliberately captures a
        // 650-wide element through a 400x300 viewport to prove the blank-frame
        // trap, and a narrow viewport is legitimate for `--selector` / `--full-page`
        // (either clips to the element or scrolls to the content).
        if (!opts.selector && !opts.fullPage) {
          const overflow = await cdp.evaluate(
            `document.documentElement.scrollWidth - window.innerWidth`,
          );
          if (overflow > 0) {
            const hint =
              opts.target.kind === "page"
                ? ` This fixture is a fixed-width component; try a viewport at least ${overflow + viewport.w} wide, or add --full-page.`
                : "";
            process.stderr.write(
              `shot: warning: content is ${overflow}px wider than the ${viewport.w}px viewport, ` +
                `so the right-hand side is not in the image.${hint}\n`,
            );
          }
        }
        results.push({ bytes, size: pngSize(bytes), viewport });
      }
    } finally {
      cdp.close();
    }
  } finally {
    for (const child of children) killTree(child);
    await delay(300);
    await rm(profile, { recursive: true, force: true });
    liveProfile = null;
  }
  return results;
}

function outputPath(opts, viewport) {
  if (opts.out) return resolve(opts.out);
  const label =
    opts.target.kind === "page"
      ? opts.target.name
      : new URL(opts.target.url).hostname + new URL(opts.target.url).pathname.replace(/\//g, "_");
  const dir = resolve(repoRoot, ".artifacts/shots");
  // Without the theme in the name, a dark and a light capture of the same page and
  // viewport would silently overwrite each other.
  const theme = opts.theme === null ? "" : `-${opts.theme}`;
  return resolve(dir, `${label}${theme}-${viewport.w}x${viewport.h}.png`);
}

// `children` is owned by the caller so a signal handler can kill whatever has
// been spawned so far; default to a private array for direct `main` calls.
export async function main(argv, children = []) {
  const opts = parseArgs(argv);
  if (opts.help) {
    console.log(USAGE);
    return;
  }
  // Create the destination before launching Chrome. Discovering a missing
  // directory only after a full capture wastes a whole Chrome session and
  // reports ENOENT at the very end, which reads like a capture failure.
  if (opts.out) {
    const dest = resolve(opts.out);
    await mkdir(dirname(dest), { recursive: true });
    // A directory here would only surface as EISDIR at the final writeFile,
    // after a whole Chrome session -- the same wasted-run shape as a missing
    // parent directory.
    if (existsSync(dest) && statSync(dest).isDirectory()) {
      throw new Error(`--out is a directory, want a file path: ${dest}`);
    }
  } else {
    await mkdir(resolve(repoRoot, ".artifacts/shots"), { recursive: true });
  }
  const results = await drain(opts, children);
  for (const result of results) {
    const path = outputPath(opts, result.viewport);
    await writeFile(path, result.bytes);
    console.log(`${path}  ${result.size.w}x${result.size.h}  ${result.bytes.length} bytes`);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  // Ctrl-C must not orphan the browser. `drain` cleans up in a `finally`, but an
  // unhandled SIGINT terminates the process before that runs, leaving Chrome and
  // Vite alive (measured: 10 Chrome processes still running 20s later).
  let children = [];
  const bail = (signal) => {
    for (const child of children) killTree(child);
    // `process.exit` skips pending `finally` blocks, so remove the temp Chrome
    // profile here. `rmSync` is used because the handler is synchronous and the
    // event loop is about to stop.
    if (liveProfile) {
      try {
        rmSync(liveProfile, { recursive: true, force: true });
      } catch {
        /* best effort: a partial profile is better than a dead handler */
      }
      liveProfile = null;
    }
    console.error(`shot: interrupted (${signal})`);
    process.exit(130);
  };
  process.on("SIGINT", () => bail("SIGINT"));
  process.on("SIGTERM", () => bail("SIGTERM"));
  try {
    await main(process.argv.slice(2), children);
  } catch (error) {
    console.error(`shot: ${error.message}`);
    process.exit(1);
  }
}
