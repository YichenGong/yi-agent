/** @vitest-environment jsdom */
import { describe, it, expect, afterEach } from "vitest";
import { render, cleanup } from "@testing-library/react";
import { ProcessStatusIcon } from "./ProcessStatusIcon";
import type { ProcessStatus } from "../lib/protocol";

afterEach(cleanup);

/** 渲染图标并取回它的根元素（所有变体都带 `data-process-status-icon`）。 */
function icon(
  status: ProcessStatus,
  props: { exitCode?: number | null; size?: "sm" | "md" } = {},
): HTMLElement {
  const { container } = render(<ProcessStatusIcon status={status} {...props} />);
  const el = container.querySelector("[data-process-status-icon]");
  expect(el).toBeTruthy();
  return el as HTMLElement;
}

describe("ProcessStatusIcon", () => {
  it("renders the ring / dot / check / cross / dash variants by state", () => {
    expect(icon({ state: "starting" }).getAttribute("data-variant")).toBe("ring");
    expect(icon({ state: "running" }).getAttribute("data-variant")).toBe("ring");
    expect(icon({ state: "ready" }).getAttribute("data-variant")).toBe("ready");
    expect(icon({ state: "exited" }, { exitCode: 0 }).getAttribute("data-variant")).toBe("check");
    expect(icon({ state: "exited" }, { exitCode: 1 }).getAttribute("data-variant")).toBe("cross");
    expect(icon({ state: "exited" }).getAttribute("data-variant")).toBe("check");
    expect(icon({ state: "exited" }, { exitCode: null }).getAttribute("data-variant")).toBe("check");
    expect(icon({ state: "failed_to_start", reason: "spawn ENOENT" }).getAttribute("data-variant")).toBe(
      "cross",
    );
    expect(icon({ state: "killed" }).getAttribute("data-variant")).toBe("dash");
    expect(icon({ state: "quantum_flux" }).getAttribute("data-variant")).toBe("dash");
  });

  it("treats status.code=0 like an explicit exitCode=0 when deciding check vs cross", () => {
    // 线协议里的 status.code=0 与显式 exitCode 同源，缺省时也要走同一判定。
    expect(icon({ state: "exited", code: 0 }).getAttribute("data-variant")).toBe("check");
  });

  it("exposes the raw state through data-state on every variant", () => {
    expect(icon({ state: "starting" }).getAttribute("data-state")).toBe("starting");
    expect(icon({ state: "quantum_flux" }).getAttribute("data-state")).toBe("quantum_flux");
  });

  it("hides every variant from screen readers", () => {
    const cases: Array<[ProcessStatus, number | null | undefined]> = [
      [{ state: "starting" }, undefined],
      [{ state: "running" }, undefined],
      [{ state: "ready" }, undefined],
      [{ state: "exited" }, 0],
      [{ state: "exited" }, 1],
      [{ state: "failed_to_start" }, undefined],
      [{ state: "killed" }, undefined],
      [{ state: "mystery" }, undefined],
    ];
    for (const [status, exitCode] of cases) {
      const el = icon(status, { exitCode });
      expect(el.getAttribute("aria-hidden")).toBe("true");
    }
  });

  it("scales to 14px for size=md and 12px by default", () => {
    const md = icon({ state: "exited" }, { exitCode: 0, size: "md" });
    expect(md.getAttribute("width")).toBe("14");
    expect(md.getAttribute("height")).toBe("14");

    const sm = icon({ state: "exited" }, { exitCode: 0 });
    expect(sm.getAttribute("width")).toBe("12");
    expect(sm.getAttribute("height")).toBe("12");

    // `ready` 的根是盒模型（span），尺寸走内联宽高。
    const readyMd = icon({ state: "ready" }, { size: "md" });
    expect(readyMd.style.width).toBe("14px");
    expect(readyMd.style.height).toBe("14px");
    const readySm = icon({ state: "ready" });
    expect(readySm.style.width).toBe("12px");
    expect(readySm.style.height).toBe("12px");
  });
});
