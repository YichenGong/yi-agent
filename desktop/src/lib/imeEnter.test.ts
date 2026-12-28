import { describe, it, expect } from "vitest";
import { isImeCompositionKey, isImeEnter, type ImeKeyEvent } from "./imeEnter";

/** Minimal structural stand-in for a React.KeyboardEvent keydown. */
function keyEvent(overrides: Partial<ImeKeyEvent> = {}): ImeKeyEvent {
  return {
    key: "Enter",
    shiftKey: false,
    keyCode: 13,
    nativeEvent: { isComposing: false },
    ...overrides,
  };
}

describe("isImeCompositionKey", () => {
  it("flags IME-consumed keydowns and leaves a real Enter alone", () => {
    // macOS WebKit rebuilds the keydown after the IME already confirmed the
    // marked text, so isComposing is false and keyCode is forced to 229.
    const cases: Array<[string, ImeKeyEvent, boolean, boolean]> = [
      ["flags the keydown the IME consumed while a composition is live", keyEvent({ nativeEvent: { isComposing: true } }), false, true],
      ["flags the WKWebView commit Enter by its keyCode 229", keyEvent({ keyCode: 229 }), false, true],
      ["flags any keydown that arrives while we still hold a composition", keyEvent(), true, true],
      ["leaves a real Enter alone", keyEvent(), false, false],
    ];
    for (const [label, ev, composing, expected] of cases) {
      expect(isImeCompositionKey(ev, composing), label).toBe(expected);
    }
  });
});

describe("isImeEnter", () => {
  it("is true only for the IME commit Enter", () => {
    const cases: Array<[string, ImeKeyEvent, boolean, boolean]> = [
      ["is true for the IME commit Enter", keyEvent({ keyCode: 229 }), false, true],
      ["is false for Enter pressed with no composition", keyEvent(), false, false],
      ["is false for non-Enter keys even during a composition", keyEvent({ key: "a", nativeEvent: { isComposing: true } }), true, false],
    ];
    for (const [label, ev, composing, expected] of cases) {
      expect(isImeEnter(ev, composing), label).toBe(expected);
    }
  });
});
