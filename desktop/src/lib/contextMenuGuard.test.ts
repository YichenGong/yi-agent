/** @vitest-environment jsdom */
import { describe, expect, it, vi } from "vitest";
import { allowsNativeContextMenu, installContextMenuGuard } from "./contextMenuGuard";

/** 一条可检查 `defaultPrevented` 的右键事件。 */
function contextMenuOn(target: EventTarget): MouseEvent {
  const ev = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
  target.dispatchEvent(ev);
  return ev;
}

describe("allowsNativeContextMenu", () => {
  it("keeps the native menu inside text inputs and textareas", () => {
    const input = document.createElement("input");
    const textarea = document.createElement("textarea");
    expect(allowsNativeContextMenu(input, "")).toBe(true);
    expect(allowsNativeContextMenu(textarea, "")).toBe(true);
  });

  it("keeps the native menu inside contenteditable hosts, including descendants", () => {
    const editable = document.createElement("div");
    editable.setAttribute("contenteditable", "");
    const child = document.createElement("span");
    editable.appendChild(child);
    expect(allowsNativeContextMenu(editable, "")).toBe(true);
    expect(allowsNativeContextMenu(child, "")).toBe(true);
  });

  it("does not treat contenteditable=false as editable", () => {
    const locked = document.createElement("div");
    locked.setAttribute("contenteditable", "false");
    expect(allowsNativeContextMenu(locked, "")).toBe(false);
  });

  it("keeps the native menu while there is a non-empty text selection", () => {
    const plain = document.createElement("div");
    expect(allowsNativeContextMenu(plain, "selected words")).toBe(true);
    // 纯空白选区等同于没有选区（拖选过后的空选区不该放出整页右键菜单）。
    expect(allowsNativeContextMenu(plain, "  \n\t ")).toBe(false);
  });

  it("suppresses the native menu on plain chrome and on non-element targets", () => {
    const plain = document.createElement("div");
    expect(allowsNativeContextMenu(plain, "")).toBe(false);
    expect(allowsNativeContextMenu(null, "")).toBe(false);
  });
});

describe("installContextMenuGuard", () => {
  it("prevents the webview context menu on plain areas but leaves editable/selection alone", () => {
    const host = document.createElement("div");
    const plain = document.createElement("div");
    const input = document.createElement("input");
    host.append(plain, input);
    document.body.appendChild(host);

    const selection = { toString: () => "" };
    const win = { getSelection: () => selection as unknown as Selection };
    const uninstall = installContextMenuGuard(document, win);

    try {
      expect(contextMenuOn(plain).defaultPrevented).toBe(true);
      expect(contextMenuOn(input).defaultPrevented).toBe(false);

      selection.toString = () => "picked text";
      expect(contextMenuOn(plain).defaultPrevented).toBe(false);
    } finally {
      uninstall();
      host.remove();
    }
  });

  it("stops listening once uninstalled", () => {
    const plain = document.createElement("div");
    document.body.appendChild(plain);
    const win = { getSelection: () => ({ toString: () => "" }) as unknown as Selection };
    const uninstall = installContextMenuGuard(document, win);
    uninstall();
    try {
      expect(contextMenuOn(plain).defaultPrevented).toBe(false);
    } finally {
      plain.remove();
    }
  });

  it("tolerates a host whose getSelection throws or is missing", () => {
    const plain = document.createElement("div");
    document.body.appendChild(plain);
    const throwing = {
      getSelection: vi.fn(() => {
        throw new Error("not supported");
      }),
    };
    const uninstall = installContextMenuGuard(document, throwing);
    try {
      expect(contextMenuOn(plain).defaultPrevented).toBe(true);
    } finally {
      uninstall();
      plain.remove();
    }
  });
});
