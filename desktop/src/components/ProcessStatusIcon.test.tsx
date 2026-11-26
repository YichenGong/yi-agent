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

/** SVG 元素的 `className` 是 `SVGAnimatedString` 而非字符串，统一走 class 属性。 */
function cls(el: Element): string {
  return el.getAttribute("class") ?? "";
}

describe("ProcessStatusIcon", () => {
  it("renders a spinning ring for starting with a warning-tinted top edge", () => {
    const el = icon({ state: "starting" });
    expect(el.getAttribute("data-variant")).toBe("ring");
    expect(el.getAttribute("data-state")).toBe("starting");
    expect(cls(el)).toContain("border-t-trace-warning");
    // jsdom 没有 WAAPI，必须退回 CSS 动画。
    expect(cls(el)).toContain("animate-spin");
  });

  it("renders a spinning ring for running with the primary foreground top edge", () => {
    const el = icon({ state: "running" });
    expect(el.getAttribute("data-variant")).toBe("ring");
    expect(cls(el)).toContain("border-t-fg");
    expect(cls(el)).not.toContain("border-t-trace-warning");
  });

  it("renders a solid success dot with a soft halo when ready", () => {
    const el = icon({ state: "ready" });
    expect(el.getAttribute("data-variant")).toBe("ready");
    expect(cls(el)).toContain("inline-flex");
    const dot = el.querySelector(".bg-trace-success");
    expect(dot).toBeTruthy();
    expect(cls(dot!)).toContain("ring-2");
    expect(cls(dot!)).toContain("ring-trace-success/25");
  });

  it("renders a check when exited cleanly with exitCode 0", () => {
    const el = icon({ state: "exited" }, { exitCode: 0 });
    expect(el.getAttribute("data-variant")).toBe("check");
    expect(cls(el)).toContain("text-fg-subtle");
    expect(el.tagName.toLowerCase()).toBe("svg");
  });

  it("renders a check when exited without an exit code", () => {
    expect(icon({ state: "exited" }, { exitCode: null }).getAttribute("data-variant")).toBe(
      "check",
    );
    // 线协议里的 status.code=0 与显式 exitCode 同源，缺省时也要走同一判定。
    expect(icon({ state: "exited", code: 0 }).getAttribute("data-variant")).toBe("check");
  });

  it("renders a cross when exited abnormally", () => {
    const el = icon({ state: "exited" }, { exitCode: 1 });
    expect(el.getAttribute("data-variant")).toBe("cross");
    expect(cls(el)).toContain("text-trace-danger");
    expect(el.tagName.toLowerCase()).toBe("svg");
  });

  it("renders a cross when the process failed to start", () => {
    const el = icon({ state: "failed_to_start", reason: "spawn ENOENT" });
    expect(el.getAttribute("data-variant")).toBe("cross");
    expect(cls(el)).toContain("text-trace-danger");
  });

  it("renders a neutral dash for killed and unknown states", () => {
    const killed = icon({ state: "killed" });
    expect(killed.getAttribute("data-variant")).toBe("dash");
    expect(cls(killed)).toContain("text-fg-faint");

    const unknown = icon({ state: "quantum_flux" });
    expect(unknown.getAttribute("data-variant")).toBe("dash");
    expect(unknown.getAttribute("data-state")).toBe("quantum_flux");
    expect(cls(unknown)).toContain("text-fg-faint");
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
