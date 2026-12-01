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

describe("SideCapabilityRegistry.set/get", () => {
  it("returns undefined for an unregistered client", () => {
    const reg = new SideCapabilityRegistry();
    expect(reg.get(fakeClient())).toBeUndefined();
  });

  it("reads back the capability registered for a client, keyed per client", () => {
    const reg = new SideCapabilityRegistry();
    const adminClient = fakeClient();
    const observeClient = fakeClient();
    reg.set(adminClient, { supported: true, canControl: true });
    reg.set(observeClient, { supported: true, canControl: false });

    expect(reg.get(adminClient)).toEqual({ supported: true, canControl: true });
    expect(reg.get(observeClient)).toEqual({ supported: true, canControl: false });
  });
});
