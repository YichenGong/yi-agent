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
// Second bug this guards against: a classic (layout-taking) vertical scrollbar on the
// scroller narrows its content box by the scrollbar width, which shifts the centered
// `max-w-3xl` column left by half that width while the scrollbar-free composer card
// below stays put -- 7.5px off with a 15px scrollbar. The `wide` case renders too little
// content to overflow, so it can never see this; `wide-overflow` forces overflow and
// asserts the edges still match, plus that the scroller really did overflow (otherwise
// the case would pass without ever engaging the scrollbar).
//
// Not part of `just ci` (it needs a local Chrome). Run:
//   cd desktop && npm run test:browser:composer-alignment
//
// Third bug this guards against: on desktop the main column is squeezed between the
// left session sidebar and the right detail panel, and with a running turn (extra
// Stop/queue affordances) plus a long-named model in the composer toolbar, a toolbar
// row without wrap/min-w-0 constraints pushes buttons past the composer card's edges.
// The `desktop-squeezed-*` cases pin the button rects inside the card on a 1280px
// viewport with fixed-width sibling asides.
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

import { openCdp, startChrome, startVite } from "./shot.mjs";

const children = [];
const profile = await mkdtemp(join(tmpdir(), "composer-alignment-"));

// Viewports from the spec: wide desktop without and with a vertical scrollbar (the
// 768px cap bites in both), and narrow (the cap never bites, so the gutter alone
// decides the width).
// `centered: true` means the 768px cap is narrower than the available column, so the
// content sits centered with slack on both sides. `centered: false` means the cap does
// not bite and the 16px gutter alone decides the width, which lets us pin the gutter to
// the exact layer that owns it.
// `overflow: true` injects a tall spacer into the transcript column so the scroller
// actually grows a vertical scrollbar; without it the fixture never overflows and the
// scrollbar-induced offset is invisible.
const VIEWPORTS = [
  { name: "wide", width: 1280, height: 800, contentWidth: 768, centered: true, overflow: false },
  {
    name: "wide-overflow",
    width: 1280,
    height: 800,
    contentWidth: 768,
    centered: true,
    overflow: true,
  },
  { name: "narrow", width: 420, height: 800, contentWidth: 420 - 20, centered: false, overflow: false },
];

// Reads both horizontal edges of the three elements this check cares about, plus
// whether the scroller is actually overflowing vertically, in one round trip.
// `Math.round` because fractional layout positions are not what the assertions are
// about; `overflows` is a raw comparison and must not be rounded.
const MEASURE = `(() => {
  const rect = (selector) => {
    const element = document.querySelector(selector);
    if (element === null) return null;
    const { left, right } = element.getBoundingClientRect();
    return { left: Math.round(left), right: Math.round(right) };
  };
  const scroller = document.querySelector("[data-transcript-scroller]");
  return {
    scroller: rect("[data-transcript-scroller]"),
    content: rect("[data-transcript-content]"),
    card: rect("[data-testid='composer-card']"),
    overflows: scroller !== null && scroller.scrollHeight > scroller.clientHeight,
  };
})()`;

// Adds or removes the overflow probe. Always removing first keeps cases independent
// of loop order: the `wide` case runs after nothing, but a reordered or re-run case
// must not inherit the previous case's spacer.
const setOverflow = (overflow) => `(() => {
  const content = document.querySelector("[data-transcript-content]");
  if (!content) return;
  content.querySelector("[data-overflow-probe]")?.remove();
  if (${JSON.stringify(overflow)}) {
    const probe = document.createElement("div");
    probe.setAttribute("data-overflow-probe", "");
    probe.style.height = "2000px";
    probe.style.flexShrink = "0";
    content.appendChild(probe);
  }
})()`;

// Measures the composer card and every toolbar button's rect. Shared by the wide
// single-row case and the desktop squeeze cases.
const MEASURE_TOOLBAR = `(() => {
  const card = document.querySelector("[data-testid='composer-card']");
  const toolbar = document.querySelector("[data-composer-toolbar]");
  if (!card || !toolbar) return null;
  const cr = card.getBoundingClientRect();
  const buttons = [...toolbar.querySelectorAll("button")].map((b) => {
    const r = b.getBoundingClientRect();
    return {
      label: b.getAttribute("aria-label") || b.textContent?.trim() || "",
      left: Math.round(r.left),
      right: Math.round(r.right),
      top: Math.round(r.top),
      bottom: Math.round(r.bottom),
    };
  });
  return {
    card: {
      left: Math.round(cr.left),
      right: Math.round(cr.right),
      top: Math.round(cr.top),
      bottom: Math.round(cr.bottom),
    },
    buttons,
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
    // Probe first, then settle: the spacer changes the scroll height, so the layout
    // must be allowed to re-run after it is attached.
    await cdp.evaluate(setOverflow(viewport.overflow));
    // Layout settles on the next frame after the metrics override; one short tick
    // is enough and keeps the run fast.
    await delay(150);

    const measured = await cdp.evaluate(MEASURE);
    const { scroller, content, card } = measured;
    assert.ok(content !== null, `${viewport.name}: [data-transcript-content] must exist`);
    assert.ok(card !== null, `${viewport.name}: [data-testid="composer-card"] must exist`);
    assert.ok(scroller !== null, `${viewport.name}: [data-transcript-scroller] must exist`);

    // Non-vacuity gate: the overflow case must really have a scrollbar, otherwise the
    // edge assertions below would pass without ever exercising the bug.
    if (viewport.overflow) {
      assert.equal(
        measured.overflows,
        true,
        `${viewport.name}: scroller must actually overflow vertically`,
      );
      console.log(`PASS ${viewport.name} overflows: scrollHeight > clientHeight`);
    }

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
      // Narrow: the cap never bites, so the width is exactly `100% - 20px`. The gutter
      // is then measurable on its own: it must be exactly 10px per side (`px-2.5`, the
      // `@container/main` < 520px compact gutter), which pins it to the scroller. If the
      // padding ever drifts back inside the column, the card and the content disagree by
      // 20px and this is the assertion that catches it.
      assert.equal(
        content.left - scroller.left,
        10,
        `${viewport.name}: the 10px gutter must sit on [data-transcript-scroller], got ${content.left - scroller.left}px`,
      );
      assert.equal(
        content.left,
        10,
        `${viewport.name}: content left must be 10px from the viewport edge, got ${content.left}`,
      );
      assert.equal(
        content.right,
        viewport.width - 10,
        `${viewport.name}: content right must be 10px inside the viewport edge, got ${content.right}`,
      );
      console.log(
        `PASS ${viewport.name} gutter: 10px on each side (content ${content.left}..${content.right})`,
      );
    }
  }

  // Wide desktop (1280x800, unsqueezed): the toolbar has room to spare, so all its
  // buttons must sit on one row inside the card, and the card/transcript alignment
  // above must not regress when the widest realistic toolbar (long model name + running
  // turn) is rendered. This runs before the squeeze cases because those leave the probe
  // in a squeezed state; it explicitly resets the side asides to zero via
  // `setDesktopSqueeze` while keeping the widest toolbar contents active.
  await cdp.call("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 800,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await cdp.evaluate(
    `window.probe.setDesktopSqueeze({ leftSidebarWidth: 0, rightPanelWidth: 0, turnActive: true, showModelPicker: true })`,
  );
  await delay(150);
  {
    const wide = await cdp.evaluate(MEASURE_TOOLBAR);
    assert.ok(wide !== null, "desktop-wide: card and toolbar must exist");
    assert.ok(
      wide.buttons.length >= 5,
      `desktop-wide: expected at least 5 toolbar buttons, got ${wide.buttons.length}`,
    );
    for (const btn of wide.buttons) {
      assert.ok(
        btn.left >= wide.card.left,
        `desktop-wide: button "${btn.label}" left (${btn.left}) overflowed card left (${wide.card.left})`,
      );
      assert.ok(
        btn.top >= wide.card.top,
        `desktop-wide: button "${btn.label}" top (${btn.top}) overflowed card top (${wide.card.top})`,
      );
      assert.ok(
        btn.right <= wide.card.right,
        `desktop-wide: button "${btn.label}" right (${btn.right}) overflowed card right (${wide.card.right})`,
      );
      assert.ok(
        btn.bottom <= wide.card.bottom,
        `desktop-wide: button "${btn.label}" bottom (${btn.bottom}) overflowed card bottom (${wide.card.bottom})`,
      );
    }
    const tops = wide.buttons.map((b) => b.top);
    const bottoms = wide.buttons.map((b) => b.bottom);
    const maxTop = Math.max(...tops);
    const minBottom = Math.min(...bottoms);
    assert.ok(
      maxTop < minBottom,
      `desktop-wide: all toolbar buttons must share one row (max top ${maxTop} vs min bottom ${minBottom})`,
    );
    console.log(
      `PASS desktop-wide: ${wide.buttons.length} toolbar buttons stay inside composer card and share one row (max top ${maxTop} < min bottom ${minBottom})`,
    );
  }

  // Desktop squeeze: a 1280px window minus a 256px left sidebar and a wide right detail
  // panel leaves a ~300px main column. A running turn and the long-named model picker
  // are the widest realistic toolbar contents, so if anything can escape the composer
  // card horizontally or vertically it happens here.
  const SQUEEZE_CASES = [
    { name: "desktop-squeezed-364", leftSidebarWidth: 256, rightPanelWidth: 660 },
    { name: "desktop-squeezed-304", leftSidebarWidth: 256, rightPanelWidth: 720 },
  ];

  await cdp.call("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 800,
    deviceScaleFactor: 1,
    mobile: false,
  });

  for (const sc of SQUEEZE_CASES) {
    await cdp.evaluate(
      `window.probe.setDesktopSqueeze({ leftSidebarWidth: ${sc.leftSidebarWidth}, rightPanelWidth: ${sc.rightPanelWidth}, turnActive: true, showModelPicker: true })`,
    );
    await delay(150);

    const bounds = await cdp.evaluate(MEASURE_TOOLBAR);

    assert.ok(bounds !== null, `${sc.name}: card and toolbar must exist`);
    assert.ok(bounds.buttons.length >= 4, `${sc.name}: expected at least 4 toolbar buttons, got ${bounds.buttons.length}`);
    for (const btn of bounds.buttons) {
      assert.ok(
        btn.left >= bounds.card.left,
        `${sc.name}: button "${btn.label}" left (${btn.left}) overflowed card left (${bounds.card.left})`,
      );
      assert.ok(
        btn.top >= bounds.card.top,
        `${sc.name}: button "${btn.label}" top (${btn.top}) overflowed card top (${bounds.card.top})`,
      );
      assert.ok(
        btn.right <= bounds.card.right,
        `${sc.name}: button "${btn.label}" right (${btn.right}) overflowed card right (${bounds.card.right})`,
      );
      assert.ok(
        btn.bottom <= bounds.card.bottom,
        `${sc.name}: button "${btn.label}" bottom (${btn.bottom}) overflowed card bottom (${bounds.card.bottom})`,
      );
    }
    console.log(`PASS ${sc.name}: all ${bounds.buttons.length} toolbar buttons stay inside composer card`);
  }
  // The squeeze cases run last and leave the probe squeezed; nothing measures after
  // them, so that residual state cannot leak into another assertion.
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
