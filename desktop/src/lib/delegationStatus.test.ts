import { describe, expect, it } from "vitest";
import { delegationWarningFor, describeDelegationFailure } from "./delegationStatus";

describe("describeDelegationFailure", () => {
  it("turns a stop_unrecorded code into an actionable sentence", () => {
    const text = describeDelegationFailure({
      code: "stop_unrecorded",
      reason: "this turn's stop could not be reported to the daemon: timeout",
    });
    expect(text).toContain("上一轮收尾");
    expect(text).not.toContain("stop_unrecorded");
  });

  it("explains that a stop_unproven block survives a restart", () => {
    const text = describeDelegationFailure({ code: "stop_unproven", reason: "raw daemon text" });
    expect(text).toContain("重启");
    expect(text).not.toContain("raw daemon text");
  });

  it("falls back to the reason for an unknown code", () => {
    expect(describeDelegationFailure({ code: "other", reason: "boom" })).toBe("boom");
  });
});

describe("delegationWarningFor", () => {
  it("says nothing when the turn is ready", () => {
    expect(delegationWarningFor(true, undefined)).toBeNull();
  });

  it("says nothing when a refusal carries no failure payload", () => {
    expect(delegationWarningFor(false, null)).toBeNull();
  });

  it("shows the described sentence when not ready with a failure", () => {
    expect(delegationWarningFor(false, { code: "stop_unproven", reason: "x" })).toContain("重启");
  });
});
