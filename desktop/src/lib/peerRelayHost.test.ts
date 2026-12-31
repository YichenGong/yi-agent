import { describe, expect, it } from "vitest";
import {
  LOCAL_SLOT_LABEL,
  peerRelayConnectedSlots,
  peerRelaySlotLabel,
} from "./peerRelayHost";

describe("peerRelaySlotLabel", () => {
  it("labels the local slot as 本机", () => {
    expect(LOCAL_SLOT_LABEL).toBe("本机");
    expect(peerRelaySlotLabel("local", [])).toBe("本机");
  });

  it("prefers the remote profile label, then the host, then the slot id", () => {
    const profiles = [
      { id: "gpu", label: "GPU 机器", host: "u@gpu.example" },
      { id: "blank", label: "   ", host: "u@build.example" },
      { id: "nohost", label: "", host: "" },
    ];
    expect(peerRelaySlotLabel("gpu", profiles)).toBe("GPU 机器");
    expect(peerRelaySlotLabel("blank", profiles)).toBe("u@build.example");
    expect(peerRelaySlotLabel("nohost", profiles)).toBe("nohost");
  });

  it("falls back to the slot id when the profile is unknown (deleted config)", () => {
    expect(peerRelaySlotLabel("gone", [])).toBe("gone");
  });
});

describe("peerRelayConnectedSlots", () => {
  it("includes local only when its own handshake is done and remote slots reported connected", () => {
    expect(
      peerRelayConnectedSlots({
        localConnected: true,
        remoteStatuses: {
          gpu: { status: "connected" },
          offline: { status: "disconnected" },
          installing: { status: "installing" },
        },
      }),
    ).toEqual(["local", "gpu"]);
  });

  it("omits local while its own connection has not finished handshaking", () => {
    expect(
      peerRelayConnectedSlots({
        localConnected: false,
        remoteStatuses: { gpu: { status: "connected" } },
      }),
    ).toEqual(["gpu"]);
  });

  it("returns an empty list when nothing is connected", () => {
    expect(
      peerRelayConnectedSlots({ localConnected: false, remoteStatuses: {} }),
    ).toEqual([]);
  });
});
