import { describe, expect, it } from "vitest";
import { delegationWarningFor, describeDelegationFailure } from "./delegationStatus";

import { setActiveLocale } from "./i18n";
describe("describeDelegationFailure", () => {
  it("maps known failure codes to concise Chinese copy while preserving raw detail", () => {
    expect(
      describeDelegationFailure({ code: "unavailable", reason: "this conversation has no delegation root" }),
    ).toEqual({
      code: "unavailable",
      message: "当前会话暂无法委派子 agent",
      detail: "unavailable: this conversation has no delegation root",
    });

    expect(
      describeDelegationFailure({ code: "authority_denied", reason: "refused by guardian" }),
    ).toEqual({
      code: "authority_denied",
      message: "运行环境拒绝了当前会话的委派权限",
      detail: "authority_denied: refused by guardian",
    });

    expect(
      describeDelegationFailure({ code: "session_identity_required", reason: "missing secret" }),
    ).toEqual({
      code: "session_identity_required",
      message: "运行环境拒绝了当前会话的委派权限",
      detail: "session_identity_required: missing secret",
    });

    for (const code of ["session_closed", "admission_closed"]) {
      expect(describeDelegationFailure({ code, reason: "closed" })).toEqual({
        code,
        message: "当前会话已关闭，无法委派子 agent",
        detail: `${code}: closed`,
      });
    }

    for (const code of ["owner_conflict", "stale_generation", "stale_binding", "stale_turn"]) {
      expect(describeDelegationFailure({ code, reason: "stale" })).toEqual({
        code,
        message: "当前会话的委派连接已失效，将在下一回合重试",
        detail: `${code}: stale`,
      });
    }

    for (const code of ["stop_unproven", "protocol_mismatch", "corrupt_attachment", "unknown_future_code"]) {
      expect(describeDelegationFailure({ code, reason: "raw daemon text" })).toEqual({
        code,
        message: "子 agent 委派状态异常",
        detail: `${code}: raw daemon text`,
      });
    }
  });

  it("falls back to bare code when reason is blank", () => {
    expect(describeDelegationFailure({ code: "unavailable", reason: "   " })).toEqual({
      code: "unavailable",
      message: "当前会话暂无法委派子 agent",
      detail: "unavailable",
    });
  });
});

describe("delegationWarningFor", () => {
  it("returns null when ready or without failure payload", () => {
    expect(delegationWarningFor(true, undefined)).toBeNull();
    expect(delegationWarningFor(false, null)).toBeNull();
  });

  it("returns structured warning when not ready with a failure", () => {
    expect(
      delegationWarningFor(false, { code: "session_closed", reason: "session is closed" }),
    ).toEqual({
      code: "session_closed",
      message: "当前会话已关闭，无法委派子 agent",
      detail: "session_closed: session is closed",
    });
  });
});

describe("delegationStatus (en)", () => {
  it("localizes the message while keeping the raw code:reason detail", () => {
    setActiveLocale("en");
    try {
      const warning = describeDelegationFailure({ code: "unavailable", reason: "boom" });
      expect(warning.message).toBe("This conversation cannot delegate to a subagent right now");
      // detail 是排查用的原文，永不翻译。
      expect(warning.detail).toBe("unavailable: boom");
      expect(warning.code).toBe("unavailable");
      expect(
        describeDelegationFailure({ code: "session_closed", reason: "" }).message,
      ).toBe("This conversation is closed and cannot delegate to a subagent");
      expect(
        describeDelegationFailure({ code: "something_new", reason: "" }).message,
      ).toBe("Subagent delegation is in an unexpected state");
    } finally {
      setActiveLocale("zh-CN");
    }
  });
});

