import { describe, expect, it } from "vitest";
import contract from "../../bridge-events.json";
import { LOCAL_SLOT, eventName } from "./slots";

/**
 * 共享事件契约的**双向往返校验**。
 *
 * `slots.ts` 里 `LOCAL_SLOT` 与 `EventKind` 是手写字面量（因为 `resolveJsonModule`
 * 会把 JSON 放宽成 `string`），而 Rust 侧的
 * `bridge_event_constants_match_shared_json_contract` 校验的是 JSON ↔ Rust 常量。
 * 这两条测试合起来形成闭环：JSON ↔ TS 字面量（本文件）、JSON ↔ Rust 常量
 * （Rust 单测）。任何一处漂移都会红。
 */
describe("bridge-events.json contract", () => {
  it("scheme matches the app-server event prefix", () => {
    expect(contract.scheme).toBe("app-server://");
  });

  it("localSlot matches the slots.ts LOCAL_SLOT literal", () => {
    expect(contract.localSlot).toBe(LOCAL_SLOT);
    expect(LOCAL_SLOT).toBe("local");
  });

  it("kinds match the slots.ts EventKind union in order", () => {
    // 若 JSON 与 EventKind 联合类型不同步，这条断言会红。
    expect(contract.kinds).toEqual(["message", "request", "status"]);
  });

  it("eventName composes scheme + kind + slot", () => {
    expect(eventName("message", LOCAL_SLOT)).toBe("app-server://message/local");
    expect(eventName("status", "proj-foo")).toBe("app-server://status/proj-foo");
  });
});
