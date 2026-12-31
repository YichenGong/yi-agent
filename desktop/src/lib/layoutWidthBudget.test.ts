import { describe, expect, it } from "vitest";
import { computeDesktopLayoutWidths, MIN_MAIN_WIDTH } from "./layoutWidthBudget";

describe("computeDesktopLayoutWidths", () => {
  it("returns desired widths unchanged when viewportWidth is invalid", () => {
    expect(
      computeDesktopLayoutWidths({
        viewportWidth: 0,
        sidebarOpen: true,
        desiredSidebarWidth: 256,
        detailOpen: true,
        desiredDetailWidth: 360,
      }),
    ).toEqual({ sidebarWidth: 256, detailWidth: 360, mainWidth: 0 });

    expect(
      computeDesktopLayoutWidths({
        viewportWidth: Number.NaN,
        sidebarOpen: true,
        desiredSidebarWidth: 256,
        detailOpen: false,
        desiredDetailWidth: 360,
      }),
    ).toEqual({ sidebarWidth: 256, detailWidth: 0, mainWidth: 0 });
  });

  it("keeps wide desktop layouts untouched when within budget", () => {
    const res = computeDesktopLayoutWidths({
      viewportWidth: 1280,
      sidebarOpen: true,
      desiredSidebarWidth: 256,
      detailOpen: true,
      desiredDetailWidth: 640,
    });
    expect(res).toEqual({ sidebarWidth: 256, detailWidth: 640, mainWidth: 384 });
  });

  it("protects MIN_MAIN_WIDTH=360 on 900px viewport with both default rails open", () => {
    const res = computeDesktopLayoutWidths({
      viewportWidth: 900,
      sidebarOpen: true,
      desiredSidebarWidth: 256,
      detailOpen: true,
      desiredDetailWidth: 360,
    });
    expect(res).toEqual({ sidebarWidth: 229, detailWidth: 311, mainWidth: MIN_MAIN_WIDTH });
    expect(res.sidebarWidth + res.detailWidth + res.mainWidth).toBe(900);
  });

  it("protects MIN_MAIN_WIDTH=360 on 900px viewport with auto-widened 640px detail panel", () => {
    const res = computeDesktopLayoutWidths({
      viewportWidth: 900,
      sidebarOpen: true,
      desiredSidebarWidth: 256,
      detailOpen: true,
      desiredDetailWidth: 640,
    });
    expect(res).toEqual({ sidebarWidth: 213, detailWidth: 327, mainWidth: MIN_MAIN_WIDTH });
  });

  it("prevents overflow when sidebar is dragged to 480px and detail is 640px on 900px", () => {
    const res = computeDesktopLayoutWidths({
      viewportWidth: 900,
      sidebarOpen: true,
      desiredSidebarWidth: 480,
      detailOpen: true,
      desiredDetailWidth: 640,
    });
    expect(res).toEqual({ sidebarWidth: 240, detailWidth: 300, mainWidth: MIN_MAIN_WIDTH });
  });

  it("scales both rails proportionally below 820px (e.g. 768px web viewport)", () => {
    const res = computeDesktopLayoutWidths({
      viewportWidth: 768,
      sidebarOpen: true,
      desiredSidebarWidth: 256,
      detailOpen: true,
      desiredDetailWidth: 640,
    });
    expect(res).toEqual({ sidebarWidth: 177, detailWidth: 231, mainWidth: MIN_MAIN_WIDTH });
    expect(res.sidebarWidth + res.detailWidth + res.mainWidth).toBe(768);
  });

  it("handles single-rail open and caps detail at 60% viewport", () => {
    expect(
      computeDesktopLayoutWidths({
        viewportWidth: 900,
        sidebarOpen: false,
        desiredSidebarWidth: 256,
        detailOpen: true,
        desiredDetailWidth: 640,
      }),
    ).toEqual({ sidebarWidth: 0, detailWidth: 540, mainWidth: 360 });

    expect(
      computeDesktopLayoutWidths({
        viewportWidth: 900,
        sidebarOpen: true,
        desiredSidebarWidth: 480,
        detailOpen: false,
        desiredDetailWidth: 360,
      }),
    ).toEqual({ sidebarWidth: 480, detailWidth: 0, mainWidth: 420 });
  });

  it("collapses rails to 0 when viewport is narrower than MIN_MAIN_WIDTH", () => {
    expect(
      computeDesktopLayoutWidths({
        viewportWidth: 320,
        sidebarOpen: true,
        desiredSidebarWidth: 256,
        detailOpen: true,
        desiredDetailWidth: 360,
      }),
    ).toEqual({ sidebarWidth: 0, detailWidth: 0, mainWidth: 320 });
  });
});
