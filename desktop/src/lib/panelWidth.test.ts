import { afterEach, describe, expect, it, vi } from "vitest";
import {
  currentPanelDesiredWidth,
  DEFAULT_PANEL_WIDTH,
  publishPanelDesiredWidth,
  resetPanelDesiredWidthForTest,
  subscribePanelDesiredWidth,
} from "./panelWidth";

describe("panelWidth live desired broadcast", () => {
  afterEach(() => {
    resetPanelDesiredWidthForTest();
  });

  it("notifies subscribers when desired width changes and clamps bounds", () => {
    expect(currentPanelDesiredWidth()).toBe(DEFAULT_PANEL_WIDTH);
    const spy = vi.fn();
    const unsub = subscribePanelDesiredWidth(spy);

    publishPanelDesiredWidth(640);
    expect(currentPanelDesiredWidth()).toBe(640);
    expect(spy).toHaveBeenCalledTimes(1);

    publishPanelDesiredWidth(640);
    expect(spy).toHaveBeenCalledTimes(1);

    publishPanelDesiredWidth(2000);
    expect(currentPanelDesiredWidth()).toBe(960);
    expect(spy).toHaveBeenCalledTimes(2);

    unsub();
    publishPanelDesiredWidth(400);
    expect(spy).toHaveBeenCalledTimes(2);
  });
});
