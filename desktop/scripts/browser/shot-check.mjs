// Self-check for the shot CLI. Verifies the three capture shapes plus the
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

// Each invocation runs a real Chrome session, so give it room: the CLI's own
// caps are 10s per CDP call and 10s for page readiness, plus Vite and Chrome
// start-up. A short timeout here would report a slow machine as a broken CLI.
async function shot(args) {
  return run(process.execPath, [script, ...args], { cwd: root, timeout: 180_000 });
}

try {
  const viewport = resolve(outDir, "viewport.png");
  await shot(["--page", "session-view", "--viewport", "400x300", "--out", viewport]);
  const viewportBytes = await readFile(viewport);
  assert.deepEqual(pngSize(viewportBytes), { w: 400, h: 300 }, "viewport capture size");
  console.log("PASS viewport capture is 400x300");

  const element = resolve(outDir, "element.png");
  // The viewport MUST be smaller than the element (650x500). At the default
  // 1280x800 the element fits entirely inside the viewport, so
  // `captureBeyondViewport` makes no difference and this test passes even with
  // that flag deleted — measured: 13240 bytes either way. Shrinking the viewport
  // to 400x300 puts 250px of the element outside it, which is the only condition
  // under which the missing flag actually paints white (measured: 2357 bytes).
  // Do not "simplify" this back to the default viewport; the trap disappears.
  await shot(["--page", "session-view", "--selector", "[data-thread-id]", "--viewport", "400x300", "--out", element]);
  const elementBytes = await readFile(element);
  const elementSize = pngSize(elementBytes);
  // The clip is honoured regardless of the flag, so dimensions always match the
  // element rect. This asserts the clip itself was not ignored.
  assert.deepEqual(elementSize, { w: 650, h: 500 }, "element capture must match the element rect");
  // Correct dimensions are not enough: without `captureBeyondViewport` Chrome
  // paints the out-of-viewport region white and still reports 650x500. That
  // white frame measured 2357 bytes against 13263 for the real render, so a byte
  // floor is the cheap, deterministic guard.
  assert.ok(elementBytes.length > 4000, `element capture looks blank (${elementBytes.length} bytes)`);
  console.log(`PASS element capture is ${elementSize.w}x${elementSize.h}, ${elementBytes.length} bytes`);

  const full = resolve(outDir, "full.png");
  await shot(["--page", "session-view", "--viewport", "400x300", "--full-page", "--out", full]);
  const fullSize = pngSize(await readFile(full));
  assert.ok(fullSize.w > 400, `full-page width must follow content, not viewport (got ${fullSize.w})`);
  console.log(`PASS full-page width follows content: ${fullSize.w}`);

  // `--theme` is applied by the CLI, so it must work on any fixture without that
  // page exposing a theme hook. The filename has to carry the theme as well:
  // otherwise a dark and a light capture of the same page and viewport write to
  // the same path and the second silently replaces the first.
  const darkOut = resolve(outDir, "dark.png");
  await shot(["--page", "process-panel", "--theme", "dark", "--viewport", "400x300", "--out", darkOut]);
  const lightOut = resolve(outDir, "light.png");
  await shot(["--page", "process-panel", "--theme", "light", "--viewport", "400x300", "--out", lightOut]);
  const darkBytes = await readFile(darkOut);
  const lightBytes = await readFile(lightOut);
  assert.ok(darkBytes.length > 4000 && lightBytes.length > 4000, "themed captures must not be blank");
  assert.ok(!darkBytes.equals(lightBytes), "--theme must actually change what is captured");

  const named = await run(process.execPath, [
    script, "--page", "process-panel", "--theme", "light", "--viewport", "400x300",
  ], { cwd: root, timeout: 180_000 });
  assert.match(named.stdout, /process-panel-light-400x300\.png/, "output name must include the theme");
  await rm(resolve(root, "..", ".artifacts/shots/process-panel-light-400x300.png"), { force: true });
  console.log("PASS --theme changes the capture and the output name");

  await assert.rejects(
    shot(["--page", "process-panel", "--theme", "solarized", "--out", resolve(outDir, "bad-theme.png")]),
    /bad --theme/,
    "an unknown theme must be rejected",
  );
  console.log("PASS unknown --theme rejected");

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

  // `--out` into a directory that does not exist yet must still work: the CLI
  // creates the parent before launching Chrome. It previously ran a whole Chrome
  // session and only then failed with ENOENT, which reads like a capture failure.
  const nested = resolve(outDir, "a/b/deep.png");
  await shot(["--page", "session-view", "--out", nested]);
  assert.ok((await readFile(nested)).length > 4000, "nested --out must be created and written");
  console.log("PASS nested --out directory is created");

  // Chrome clamps a zero viewport to its default window, so `0x0` used to
  // "succeed" with a 756x469 image. A wrong screenshot reported as a success is
  // the worst failure mode here, so zero dimensions must be rejected outright.
  await assert.rejects(
    shot(["--page", "session-view", "--viewport", "0x0", "--out", resolve(outDir, "zero.png")]),
    /want positive WxH/,
    "a zero viewport must be rejected, not clamped by Chrome",
  );
  console.log("PASS zero viewport rejected");

  // A hidden or collapsed element reports 0x0, and Chrome refuses such a clip
  // with an opaque CDP error ("Cannot take screenshot with 0 width"). Fail early
  // with a message that names the selector instead.
  await assert.rejects(
    shot([
      "--page", "session-view",
      "--probe", '(() => { const d = document.createElement("div"); d.id = "zero-probe"; d.style.display = "none"; document.body.appendChild(d); })()',
      "--selector", "#zero-probe",
      "--out", resolve(outDir, "zsel.png"),
    ]),
    /zero-size element/,
    "a zero-size selector match must be rejected",
  );
  console.log("PASS zero-size selector rejected");

  // Both targets given used to let the last one win silently, which is a
  // coin-flip over which page you get when a command line is edited in place.
  await assert.rejects(
    shot(["--page", "session-view", "--url", "http://127.0.0.1:1/", "--out", resolve(outDir, "both.png")]),
    /either --page or --url/,
    "--page and --url together must be rejected",
  );
  console.log("PASS --page with --url rejected");

  // Ordered after the rejection cases so a warning can never be mistaken for a
  // failure. A narrow viewport on a fixed-width fixture exits 0 with an almost
  // empty image (2787 bytes for all four fixed-width fixtures, versus 13263 for a
  // real render) and the single-colour guard cannot see it. The warning is the
  // only signal, so pin both halves: it must appear when content overflows.
  const narrow = await run(process.execPath, [
    script, "--page", "session-view", "--viewport", "430x932", "--out", resolve(outDir, "narrow.png"),
  ], { cwd: root, timeout: 180_000 });
  assert.match(narrow.stderr, /wider than the 430px viewport/, "narrow viewport must warn");
  assert.ok((await readFile(resolve(outDir, "narrow.png"))).length > 0, "warning must not block the write");
  console.log("PASS narrow viewport warns instead of passing silently");

  // The same viewport with --full-page scrolls to the content, so no warning:
  // this keeps the guard from becoming noise on the legitimate workaround.
  const scrolled = await run(process.execPath, [
    script, "--page", "session-view", "--viewport", "430x932", "--full-page", "--out", resolve(outDir, "scrolled.png"),
  ], { cwd: root, timeout: 180_000 });
  assert.doesNotMatch(scrolled.stderr, /wider than/, "--full-page must not warn");
  console.log("PASS --full-page clears the warning");

  console.log("ALL PASS");
} finally {
  await rm(outDir, { recursive: true, force: true });
}
