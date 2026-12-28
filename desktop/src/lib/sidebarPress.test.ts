/** @vitest-environment jsdom */
import { describe, it, expect, afterEach } from "vitest";
import { resolveSidebarPressTarget } from "./sidebarPress";

afterEach(() => {
  document.body.innerHTML = "";
});

/** 造一棵与侧栏同构的迷你 DOM：组头 + 一条会话行（含一个按钮）+ 一条组长行。 */
function tree(): {
  header: HTMLElement;
  row: HTMLElement;
  pin: HTMLElement;
  blank: HTMLElement;
  leadText: HTMLElement;
} {
  document.body.innerHTML = `
    <aside>
      <div data-ws-header=""><span id="h-text">projA</span></div>
      <div data-lead-row="" data-thread-row="lead-1"><span id="lead-text">lead</span></div>
      <div data-thread-row="t1"><span id="r-text">alpha</span><button id="pin">pin</button></div>
      <div data-linked-child="/b"><span id="c-text">childB</span></div>
      <div id="blank">footer</div>
    </aside>
  `;
  return {
    header: document.querySelector("[data-ws-header]")!,
    row: document.querySelector("#r-text")!.closest("[data-thread-row]")!,
    pin: document.querySelector("#pin")!,
    blank: document.querySelector("#blank")!,
    leadText: document.querySelector("#lead-text")!,
  };
}

describe("resolveSidebarPressTarget", () => {
  it("resolves presses to their owning row, header, or null", () => {
    const cases: Array<{
      label: string;
      target: string | null;
      expected: string | null;
    }> = [
      {
        label: "resolves a press inside a thread row to that row",
        target: "#r-text",
        expected: "[data-thread-row]:not([data-lead-row])",
      },
      {
        label: "still resolves a press inside a normal thread row to that row",
        target: "#r-text",
        expected: "[data-thread-row]:not([data-lead-row])",
      },
      { label: "returns null for a press on the lead row (no session menu)", target: "#lead-text", expected: null },
      { label: "resolves a press inside a workspace header to that header", target: "#h-text", expected: "[data-ws-header]" },
      {
        label: "resolves a press inside a linked-child section header to that header",
        target: "#c-text",
        expected: "[data-linked-child]",
      },
      { label: "returns null for a press on an interactive child (pin / delete button)", target: "#pin", expected: null },
      { label: "returns null for a press outside any row or header", target: "#blank", expected: null },
    ];
    for (const { label, target, expected } of cases) {
      tree();
      expect(
        resolveSidebarPressTarget(target === null ? null : document.querySelector(target)),
        label,
      ).toBe(expected === null ? null : document.querySelector(expected));
    }
    expect(resolveSidebarPressTarget(null), "returns null for a null target").toBeNull();
  });
});
