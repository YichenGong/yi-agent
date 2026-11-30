import { describe, expect, it } from "vitest";
import type { RpcClient } from "./rpc";
import { parseSideCapability, SideCapabilityRegistry } from "./sideCapability";

function fakeClient(): RpcClient {
  return {} as RpcClient;
}

describe("parseSideCapability", () => {
  it("treats missing capabilities as unsupported while preserving scope", () => {
    expect(parseSideCapability({}, "admin")).toEqual({
      supported: false,
      canControl: true,
    });
    expect(parseSideCapability({}, "observe")).toEqual({
      supported: false,
      canControl: false,
    });
  });

  it("enables supported only when side_conversation_v2 is strictly true", () => {
    expect(
      parseSideCapability({ capabilities: { side_conversation_v2: true } }, "control"),
    ).toEqual({ supported: true, canControl: true });
    expect(
      parseSideCapability({ capabilities: { side_conversation_v2: "true" } }, "control"),
    ).toEqual({ supported: false, canControl: true });
  });
});

describe("SideCapabilityRegistry.updateSupported", () => {
  it("returns false and does not invent an entry for an unregistered client", () => {
    const reg = new SideCapabilityRegistry();
    const client = fakeClient();

    expect(reg.updateSupported(client, true)).toBe(false);
    expect(reg.get(client)).toBeUndefined();
  });

  it("returns false when supported is unchanged", () => {
    const reg = new SideCapabilityRegistry();
    const client = fakeClient();
    reg.set(client, { supported: false, canControl: true });

    expect(reg.updateSupported(client, false)).toBe(false);
    expect(reg.get(client)).toEqual({ supported: false, canControl: true });
  });

  it("updates supported in place while preserving canControl", () => {
    const reg = new SideCapabilityRegistry();
    const adminClient = fakeClient();
    const observeClient = fakeClient();
    reg.set(adminClient, { supported: false, canControl: true });
    reg.set(observeClient, { supported: true, canControl: false });

    expect(reg.updateSupported(adminClient, true)).toBe(true);
    expect(reg.get(adminClient)).toEqual({ supported: true, canControl: true });

    expect(reg.updateSupported(observeClient, false)).toBe(true);
    expect(reg.get(observeClient)).toEqual({ supported: false, canControl: false });
  });
});
