// Collapsed CoT card geometry: does the marquee really take exactly one line, and
// does collapsing on `turn/completed` shift the layout by zero pixels?
//
// Both questions are pure layout and therefore unanswerable in jsdom: `1lh` is a
// layout-dependent unit and `truncate`/mask geometry does not exist there. This
// script uses the same Node-native WebSocket + CDP harness as the other
// `*-check.mjs` regressions: it renders the real `ChatView` with the project's own
// `index.css` in headless Chrome and asserts against measured pixel boxes.
//
// Asserted, in dark AND light:
//   1. streaming + collapsed: marquee present, height === 1lh, every track row ===
//      1lh, spinner present, no horizontal overflow, history cards never animate;
//   2. settled + collapsed: marquee gone, spinner gone, and the card height is
//      unchanged from (1) — the zero-layout-shift requirement;
//   3. expanded: marquee gone and the full CoT text is rendered (no duplicate
//      single-line window next to it).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const chrome = process.env.CHROME_BIN || (process.platform === "darwin"
  ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" : "/usr/bin/google-chrome");
const port = Number(process.env.REASONING_MARQUEE_PORT || 1459);
const debugPort = Number(process.env.REASONING_MARQUEE_DEBUG_PORT || 9369);
const profile = await mkdtemp(resolve(tmpdir(), "yi-reasoning-marquee-"));
const children = [];
let ws;

async function ready(url) {
  for (let n = 0; n < 100; n++) {
    try { const response = await fetch(url); if (response.ok) return response; } catch { /* starting */ }
    await delay(100);
  }
  throw new Error(`Timed out waiting for ${url}`);
}
function start(command, args) {
  const child = spawn(command, args, { cwd: root, stdio: ["ignore", "ignore", "pipe"] });
  children.push(child);
  child.on("error", (error) => console.error(error));
  child.stderr.on("data", () => {});
  return child;
}

/** Sub-pixel slack for the box measurements: fractional layout, not a real gap. */
const TOLERANCE = 0.5;

try {
  // `--strictPort`: if something already holds the port, fail loudly instead of
  // silently testing another checkout's modules (a stale Vite would answer
  // `ready()` and the whole run would be a false pass).
  start(process.execPath, [resolve(root, "node_modules/vite/bin/vite.js"),
    "--port", String(port), "--strictPort", "--host", "127.0.0.1"]);
  const pageUrl = `http://127.0.0.1:${port}/scripts/browser/reasoning-marquee.html`;
  await ready(pageUrl);
  start(chrome, ["--headless=new", "--no-first-run", "--no-default-browser-check",
    `--remote-debugging-port=${debugPort}`, `--user-data-dir=${profile}`, pageUrl]);
  let page;
  for (let n = 0; n < 100 && !page; n++) {
    const pages = await (await ready(`http://127.0.0.1:${debugPort}/json/list`)).json();
    page = pages.find((target) => target.type === "page" && target.url === pageUrl);
    if (!page) await delay(100);
  }
  assert.ok(page, "Chrome must open the fixture page");
  ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((resolveOpen, reject) => {
    ws.addEventListener("open", resolveOpen, { once: true });
    ws.addEventListener("error", reject, { once: true });
  });
  let seq = 0;
  const pending = new Map();
  ws.addEventListener("message", (event) => {
    const message = JSON.parse(event.data);
    if (message.method === "Runtime.exceptionThrown") {
      console.error("PAGE ERROR", JSON.stringify(message.params));
    }
    if (message.id) { pending.get(message.id)?.(message); pending.delete(message.id); }
  });
  const call = (method, params = {}) => new Promise((resolveCall, reject) => {
    const id = ++seq;
    const timeout = setTimeout(() => { pending.delete(id); reject(new Error(`CDP timeout: ${method}`)); }, 10000);
    pending.set(id, (result) => {
      clearTimeout(timeout);
      // Surface page exceptions instead of failing later on a confusing undefined.
      if (result.result?.exceptionDetails) {
        reject(new Error(`page exception: ${JSON.stringify(result.result.exceptionDetails)}`));
      } else if (result.error) {
        reject(new Error(JSON.stringify(result.error)));
      } else {
        resolveCall(result);
      }
    });
    ws.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async (expression) => {
    const result = await call("Runtime.evaluate", {
      expression, awaitPromise: true, returnByValue: true,
    });
    return result.result.result.value;
  };
  await call("Runtime.enable");
  await call("Page.enable");
  for (let n = 0; n < 100; n++) {
    if (await evaluate("Boolean(window.probe)")) break;
    await delay(100);
  }
  assert.equal(await evaluate("Boolean(window.probe)"), true, "the probe must be installed");

  const measure = () => evaluate("probe.measure()");
  const settle = () => delay(250);

  for (const theme of ["dark", "light"]) {
    console.log(`\n=== ${theme} ===`);
    await evaluate(`probe.setTheme(${JSON.stringify(theme)})`);

    // --- 1. streaming + collapsed -------------------------------------------
    await evaluate("probe.startTurn('看一下这个实现。')");
    await evaluate("probe.cot()");
    await settle();
    const streaming = await measure();
    console.log("streaming:", JSON.stringify(streaming));
    assert.equal(streaming.marqueePresent, true, "the open CoT block must show the marquee");
    assert.ok(Math.abs(streaming.marqueeHeight - streaming.oneLh) <= TOLERANCE,
      `marquee must be exactly 1lh (got ${streaming.marqueeHeight}px, 1lh = ${streaming.oneLh}px)`);
    assert.ok(streaming.rowHeights.length >= 1, "the track must render at least one row");
    for (const h of streaming.rowHeights) {
      assert.ok(Math.abs(h - streaming.oneLh) <= TOLERANCE,
        `every marquee row must be one line tall (got ${h}px, 1lh = ${streaming.oneLh}px)`);
    }
    assert.equal(streaming.spinner, true, "a streaming block must show the spinner");
    assert.equal(streaming.expanded, "false", "the block must default to collapsed");
    assert.equal(streaming.historyMarquees, 0, "a settled history block must never animate");
    assert.equal(streaming.overflowsX, false, "the card must not overflow horizontally");
    assert.ok(streaming.marqueeText && streaming.marqueeText.length > 0,
      "the marquee must actually contain text");

    // --- 2. settled + collapsed: same height, no marquee --------------------
    await evaluate("probe.endTurn()");
    await settle();
    const settled = await measure();
    console.log("settled:  ", JSON.stringify(settled));
    assert.equal(settled.marqueePresent, false, "settling must remove the marquee window");
    assert.equal(settled.spinner, false, "settling must remove the spinner");
    assert.equal(settled.expanded, "false", "settling must not expand the block");
    assert.ok(Math.abs(settled.cardHeight - streaming.cardHeight) <= TOLERANCE,
      `collapsing must not shift the layout (streaming ${streaming.cardHeight}px, settled ${settled.cardHeight}px)`);
    assert.equal(settled.overflowsX, false, "the settled card must not overflow horizontally");
    assert.ok(settled.bodyText.includes("思考"), "the settled pill must keep the 思考 label");

    // --- 3. expanded: full text, no duplicate marquee window ----------------
    await evaluate("probe.expand()");
    await settle();
    const expanded = await measure();
    console.log("expanded: ", JSON.stringify(expanded));
    assert.equal(expanded.expanded, "true", "clicking the header must expand the block");
    assert.equal(expanded.marqueePresent, false,
      "the marquee must be hidden while expanded (no duplicated line)");
    assert.ok(expanded.cardHeight > settled.cardHeight,
      "an expanded block must be taller than the collapsed pill");
    assert.ok(expanded.bodyText.includes("session.ts"),
      "the expanded body must render the full CoT text");
    assert.ok(expanded.bodyText.includes("turn/completed"),
      "the expanded body must render the tail of the CoT text");

    // Restore the collapsed state for the next theme, so each pass starts clean.
    await evaluate("probe.collapse()");
    await settle();
    const recollapsed = await measure();
    assert.equal(recollapsed.expanded, "false", "collapse must return to the pill");
    assert.ok(Math.abs(recollapsed.cardHeight - settled.cardHeight) <= TOLERANCE,
      "collapsing an expanded block must return to the same pill height");
  }

  console.log("\nPASS collapsed CoT card is one line tall, keeps its height when the turn settles," +
    " and expands without a duplicate marquee (dark + light)");
} finally {
  ws?.close();
  for (const child of children) child.kill("SIGTERM");
  await Promise.all(children.map((child) => child.exitCode !== null || child.signalCode !== null
    ? Promise.resolve()
    : new Promise((resolveExit) => {
      // A wedged Chrome would otherwise hang teardown forever; escalate once.
      const timer = setTimeout(() => child.kill("SIGKILL"), 5000);
      child.once("exit", () => { clearTimeout(timer); resolveExit(); });
    })));
  await rm(profile, { recursive: true, force: true, maxRetries: 3, retryDelay: 200 });
}
