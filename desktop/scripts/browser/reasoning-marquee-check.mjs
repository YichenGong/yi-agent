// Collapsed CoT card geometry: does the 3-line preview really occupy exactly 3lh
// while streaming, keep its height when the turn settles, and expand cleanly?
//
// These questions are pure layout and therefore unanswerable in jsdom: `1lh` is a
// layout-dependent unit and `overflow`/mask geometry does not exist there. This
// script uses the same Node-native WebSocket + CDP harness as the other
// `*-check.mjs` regressions: it renders the real `ChatView` with the project's own
// `index.css` in headless Chrome and asserts against measured pixel boxes.
//
// Asserted, in dark AND light:
//   1. history (settled, <= 3 lines): static preview, no spinner/cursor, unmasked;
//   2. streaming + collapsed (> 3 lines): preview height === 3lh, masked, every
//      track row === 1lh, spinner + cursor present, no horizontal overflow, no
//      history card animating;
//   3. settled + collapsed: preview kept, spinner/cursor gone, still masked, card
//      height unchanged from (2) — the zero-layout-shift requirement;
//   4. expanded: preview gone and the full CoT text is rendered;
//   5. re-collapsed: back to the exact settled height;
//   6. collapsed and expanded cards share the same width: min(100%, 38rem) = 608px
//      in the 760px fixture, and the preview spans the card content box.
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
// The fixture column is 760px wide and the card cap is 38rem (608px at the
// standard 16px root font). A collapsed preview card must hit this same cap.
const EXPECTED_CARD_WIDTH = 38 * 16;
// Horizontal border (1px × 2) + px-2.5 padding (10px × 2) of the card.
const CARD_CHROME_X = 22;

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
  // rAF reveals characters over multiple frames; give it time to drain the
  // backlog so the preview has fully wrapped into > 3 lines before measuring.
  const reveal = () => delay(650);

  for (const theme of ["dark", "light"]) {
    console.log(`\n=== ${theme} ===`);
    await evaluate(`probe.setTheme(${JSON.stringify(theme)})`);

    // --- 1. streaming + collapsed (preview overflows to > 3 lines) ----------
    await evaluate("probe.startTurn('看一下这个实现。')");
    await evaluate("probe.cot()");
    await reveal();
    const streaming = await measure();
    console.log("streaming:", JSON.stringify(streaming));
    assert.equal(streaming.previewPresent, true, "the open CoT block must show the 3-line preview");
    assert.ok(
      Math.abs(streaming.previewHeight - streaming.oneLh * 3) <= TOLERANCE,
      `preview must be exactly 3lh (got ${streaming.previewHeight}px, 3lh = ${streaming.oneLh * 3}px)`,
    );
    assert.equal(streaming.previewMasked, "true", "a > 3 line preview must apply the top fog mask");
    assert.ok(streaming.rowHeights.length >= 3, "the >3-line track must render at least 3 rows");
    for (const h of streaming.rowHeights) {
      assert.ok(
        Math.abs(h - streaming.oneLh) <= TOLERANCE,
        `every preview row must be one line tall (got ${h}px, 1lh = ${streaming.oneLh}px)`,
      );
    }
    assert.equal(streaming.spinner, true, "a streaming block must show the spinner");
    assert.equal(streaming.cursor, true, "a streaming block must show the thin cursor");
    assert.equal(streaming.expanded, "false", "the block must default to collapsed");
    assert.equal(streaming.historyAnimating, 0, "a settled history block must never animate");
    assert.ok(streaming.historyPreviews >= 1, "a settled history block must show its static preview");
    assert.equal(streaming.historyMasked, "false", "a <= 3 line history preview must not be masked");
    assert.ok(
      streaming.historyPreviewHeight <= streaming.oneLh * 3 + TOLERANCE,
      `a short history preview must not exceed 3lh (got ${streaming.historyPreviewHeight}px)`,
    );
    assert.ok(
      streaming.historyPreviewHeight >= streaming.oneLh - TOLERANCE,
      `a short history preview must not collapse below 1lh (got ${streaming.historyPreviewHeight}px)`,
    );
    assert.equal(streaming.overflowsX, false, "the card must not overflow horizontally");
    assert.ok(
      Math.abs(streaming.cardWidth - EXPECTED_CARD_WIDTH) <= TOLERANCE,
      `a collapsed CoT card must span the 38rem width cap (got ${streaming.cardWidth}px, expected ${EXPECTED_CARD_WIDTH}px)`,
    );
    assert.ok(
      Math.abs(streaming.previewWidth - (streaming.cardWidth - CARD_CHROME_X)) <= TOLERANCE,
      `the collapsed preview must span the full card content box (preview ${streaming.previewWidth}px, card ${streaming.cardWidth}px)`,
    );
    assert.ok(
      streaming.previewText && streaming.previewText.length > 0,
      "the preview must actually contain text",
    );

    // --- 2. settled + collapsed: preview kept, same height, mask kept ------
    await evaluate("probe.endTurn()");
    await settle();
    const settled = await measure();
    console.log("settled:  ", JSON.stringify(settled));
    assert.equal(settled.previewPresent, true, "settling must keep the static 3-line preview");
    assert.equal(settled.spinner, false, "settling must remove the spinner");
    assert.equal(settled.cursor, false, "settling must remove the thin cursor");
    assert.equal(settled.previewMasked, "true", "a > 3 line settled preview must keep the mask as a fold hint");
    assert.equal(settled.expanded, "false", "settling must not expand the block");
    assert.ok(
      Math.abs(settled.cardHeight - streaming.cardHeight) <= TOLERANCE,
      `settling must not shift the layout (streaming ${streaming.cardHeight}px, settled ${settled.cardHeight}px)`,
    );
    assert.equal(settled.overflowsX, false, "the settled card must not overflow horizontally");
    assert.ok(
      Math.abs(settled.cardWidth - EXPECTED_CARD_WIDTH) <= TOLERANCE,
      `a settled CoT card must keep the 38rem width cap (got ${settled.cardWidth}px, expected ${EXPECTED_CARD_WIDTH}px)`,
    );
    assert.ok(
      Math.abs(settled.previewWidth - (settled.cardWidth - CARD_CHROME_X)) <= TOLERANCE,
      `the settled preview must span the full card content box (preview ${settled.previewWidth}px, card ${settled.cardWidth}px)`,
    );
    assert.ok(settled.bodyText.includes("思考"), "the settled pill must keep the 思考 label");

    // --- 3. expanded: full text, no duplicate preview window ---------------
    await evaluate("probe.expand()");
    await settle();
    const expanded = await measure();
    console.log("expanded: ", JSON.stringify(expanded));
    assert.equal(expanded.expanded, "true", "clicking the header must expand the block");
    assert.equal(expanded.previewPresent, false, "the preview must be hidden while expanded");
    assert.ok(
      expanded.cardHeight > settled.cardHeight,
      "an expanded block must be taller than the collapsed preview",
    );
    assert.ok(expanded.bodyText.includes("session.ts"), "the expanded body must render the full CoT text");
    assert.ok(
      expanded.bodyText.includes("turn/completed"),
      "the expanded body must render the tail of the CoT text",
    );
    assert.ok(
      Math.abs(expanded.cardWidth - EXPECTED_CARD_WIDTH) <= TOLERANCE,
      `an expanded CoT card must keep the 38rem width cap (got ${expanded.cardWidth}px, expected ${EXPECTED_CARD_WIDTH}px)`,
    );
    assert.ok(
      Math.abs(expanded.cardWidth - settled.cardWidth) <= TOLERANCE,
      `expanding must not change the card width (collapsed ${settled.cardWidth}px, expanded ${expanded.cardWidth}px)`,
    );

    // Restore the collapsed state for the next theme, so each pass starts clean.
    await evaluate("probe.collapse()");
    await settle();
    const recollapsed = await measure();
    assert.equal(recollapsed.expanded, "false", "collapse must return to the preview");
    assert.ok(
      Math.abs(recollapsed.cardHeight - settled.cardHeight) <= TOLERANCE,
      "collapsing an expanded block must return to the same preview height",
    );
    assert.ok(
      Math.abs(recollapsed.cardWidth - settled.cardWidth) <= TOLERANCE,
      `collapsing must return to the settled card width (settled ${settled.cardWidth}px, recollapsed ${recollapsed.cardWidth}px)`,
    );
  }

  console.log("\nPASS collapsed CoT card shows a 3lh preview, keeps its height when the turn settles," +
    " aligns its width with the expanded 38rem card, and expands without a duplicate preview (dark + light)");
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
