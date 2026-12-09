// Real-browser geometry check: the chat-mode composer card must line up edge-to-edge
// with the transcript content column above it.
//
// The bug this guards against: the transcript column gets its 16px gutter from the
// scroller's `px-4` and its 768px cap from the inner `max-w-3xl`, while the composer
// used to put `max-w-3xl` on the outer wrapper AND `px-4` on its children. Same
// nominal width, but the padding landed on the opposite box-model layer, so the card
// rendered 736px inside a 768px column -- 16px inset on each side, invisible to jsdom
// (which asserts class strings, not geometry).
//
// Assertions are exact equalities on the rounded rect edges, not tolerances: the
// defect is exactly 16px, and a tolerance would swallow it.
//
// Not part of `just ci` (it needs a local Chrome). Run:
//   cd desktop && npm run test:browser:composer-alignment
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

import { openCdp, startChrome, startVite } from "./shot.mjs";

const children = [];
const profile = await mkdtemp(join(tmpdir(), "composer-alignment-"));

// Viewports from the spec: wide desktop (the 768px cap bites) and narrow (the cap
// never bites, so the gutter alone decides the width).
// `centered: true` means the 768px cap is narrower than the available column, so the
// content sits centered with slack on both sides. `centered: false` means the cap does
// not bite and the 16px gutter alone decides the width, which lets us pin the gutter to
// the exact layer that owns it.
const VIEWPORTS = [
  { name: "wide", width: 1280, height: 800, contentWidth: 768, centered: true },
  { name: "narrow", width: 420, height: 800, contentWidth: 420 - 32, centered: false },
];

// Reads both horizontal edges of the three elements this check cares about in one
// round trip. `Math.round` because fractional layout positions are not what the
// assertions are about.
const MEASURE = `(() => {
  const rect = (selector) => {
    const element = document.querySelector(selector);
    if (element === null) return null;
    const { left, right } = element.getBoundingClientRect();
    return { left: Math.round(left), right: Math.round(right) };
  };
  return {
    scroller: rect("[data-transcript-scroller]"),
    content: rect("[data-transcript-content]"),
    card: rect("[data-testid='composer-card']"),
  };
})()`;

let cdp;
try {
  const { base } = await startVite(children);
  const url = `${base}/scripts/browser/composer-alignment.html`;
  // `startVite` picks its own free port. The CDP port is fixed here, matching the
  // other `*-check.mjs` scripts, which also hard-code a distinct one each; 9371 is
  // unused by all of them.
  await startChrome(children, profile, 9371, url);
  cdp = await openCdp(9371, url);

  // Fixtures mount a frame or two after the module evaluates.
  for (let n = 0; n < 100; n++) {
    const ready = await cdp.evaluate(
      `Boolean(document.querySelector("[data-testid='composer-card']") && document.querySelector("[data-transcript-content]"))`,
    );
    if (ready) break;
    await delay(100);
    if (n === 99) throw new Error("fixture never rendered both the card and the transcript column");
  }

  for (const viewport of VIEWPORTS) {
    await cdp.call("Emulation.setDeviceMetricsOverride", {
      width: viewport.width,
      height: viewport.height,
      deviceScaleFactor: 1,
      mobile: false,
    });
    // Layout settles on the next frame after the metrics override; one short tick
    // is enough and keeps the run fast.
    await delay(150);

    const measured = await cdp.evaluate(MEASURE);
    const { scroller, content, card } = measured;
    assert.ok(content !== null, `${viewport.name}: [data-transcript-content] must exist`);
    assert.ok(card !== null, `${viewport.name}: [data-testid="composer-card"] must exist`);
    assert.ok(scroller !== null, `${viewport.name}: [data-transcript-scroller] must exist`);

    // The regression itself: both edges must match exactly.
    assert.equal(
      card.left,
      content.left,
      `${viewport.name}: composer card left (${card.left}) must equal transcript content left (${content.left})`,
    );
    console.log(`PASS ${viewport.name} left: card=${card.left} content=${content.left}`);

    assert.equal(
      card.right,
      content.right,
      `${viewport.name}: composer card right (${card.right}) must equal transcript content right (${content.right})`,
    );
    console.log(`PASS ${viewport.name} right: card=${card.right} content=${content.right}`);

    // Absolute geometry, so a change that shifts both together still fails.
    assert.equal(
      content.right - content.left,
      viewport.contentWidth,
      `${viewport.name}: transcript column width must be ${viewport.contentWidth}, got ${content.right - content.left}`,
    );
    console.log(
      `PASS ${viewport.name} content width: ${content.right - content.left} (expected ${viewport.contentWidth})`,
    );

    if (viewport.centered) {
      // Wide: the cap bites, so the content is centered inside the scroller's content
      // box with slack on both sides. Equal slack proves it is centered rather than
      // left-aligned, which is the half of the box model the edge equality cannot show
      // (both edges would still match if the whole column were left-aligned).
      const leftSlack = content.left - scroller.left;
      const rightSlack = scroller.right - content.right;
      assert.equal(
        leftSlack,
        rightSlack,
        `${viewport.name}: the centered column must have equal slack on both sides, got ${leftSlack} vs ${rightSlack}`,
      );
      console.log(
        `PASS ${viewport.name} centering: slack ${leftSlack} on each side`,
      );
    } else {
      // Narrow: the cap never bites, so the width is exactly `100% - 32px`. The gutter
      // is then measurable on its own: it must be exactly 16px per side, which pins it
      // to the scroller. If the padding ever drifts back inside the column, the card
      // and the content disagree by 32px and this is the assertion that catches it.
      assert.equal(
        content.left - scroller.left,
        16,
        `${viewport.name}: the 16px gutter must sit on [data-transcript-scroller], got ${content.left - scroller.left}px`,
      );
      assert.equal(
        content.left,
        16,
        `${viewport.name}: content left must be 16px from the viewport edge, got ${content.left}`,
      );
      assert.equal(
        content.right,
        viewport.width - 16,
        `${viewport.name}: content right must be 16px inside the viewport edge, got ${content.right}`,
      );
      console.log(
        `PASS ${viewport.name} gutter: 16px on each side (content ${content.left}..${content.right})`,
      );
    }
  }
} finally {
  cdp?.close();
  for (const child of children) {
    try {
      process.kill(-child.pid, "SIGKILL");
    } catch {
      try {
        child.kill("SIGKILL");
      } catch {
        /* already gone */
      }
    }
  }
  await rm(profile, { recursive: true, force: true });
}
