import { describe, expect, it } from "vitest";
import { delegationWarningFor, describeDelegationFailure } from "./delegationStatus";

describe("describeDelegationFailure", () => {
  it("returns the daemon reason directly", () => {
    expect(describeDelegationFailure({ code: "session_closed", reason: "session closed" })).toBe(
      "session closed",
    );
    expect(describeDelegationFailure({ code: "unavailable", reason: "daemon offline" })).toBe(
      "daemon offline",
    );
  });

  it("no longer rewrites the retired stop-proof codes", () => {
    for (const code of ["stop_unrecorded", "stop_unproven"]) {
      expect(describeDelegationFailure({ code, reason: "raw daemon text" })).toBe("raw daemon text");
    }
  });
});

describe("delegationWarningFor", () => {
  it("says nothing when the turn is ready", () => {
    expect(delegationWarningFor(true, undefined)).toBeNull();
  });

  it("says nothing when a refusal carries no failure payload", () => {
    expect(delegationWarningFor(false, null)).toBeNull();
  });

  it("shows the failure reason when not ready with a failure", () => {
    expect(
      delegationWarningFor(false, { code: "session_closed", reason: "session is closed" }),
    ).toBe("session is closed");
  });
});
