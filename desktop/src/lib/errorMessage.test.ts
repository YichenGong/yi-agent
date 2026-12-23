import { describe, expect, it } from "vitest";
import {
  THREAD_BUSY_RPC_CODE,
  formatActivationError,
  formatError,
  isThreadBusyError,
} from "./errorMessage";

describe("formatError", () => {
  it("prefers the message field of an object", () => {
    expect(formatError({ message: "unknown thread" })).toBe("unknown thread");
    expect(formatError({ code: -32011, message: "unknown thread" })).toBe("unknown thread");
  });

  it("falls back to String() for anything else", () => {
    expect(formatError("plain")).toBe("plain");
    expect(formatError(42)).toBe("42");
    // A non-string `message` is not a usable message, so String() on the object
    // wins - this mirrors the original App.tsx behaviour exactly.
    expect(formatError({ message: 7 })).toBe("[object Object]");
    expect(formatError(null)).toBe("null");
  });
});

describe("isThreadBusyError", () => {
  it("recognizes structured data.code === 'thread_busy'", () => {
    expect(
      isThreadBusyError({
        code: THREAD_BUSY_RPC_CODE,
        message: "会话 t1 正被另一个 yi-agent 实例使用",
        data: { code: "thread_busy" },
      }),
    ).toBe(true);
  });

  it("recognizes numeric code -32028 even without data", () => {
    expect(isThreadBusyError({ code: -32028, message: "busy" })).toBe(true);
  });

  it("falls back to legacy -32603 message for older servers", () => {
    expect(
      isThreadBusyError({
        code: -32603,
        message: "会话 t1 正被另一个 yi-agent 实例使用",
      }),
    ).toBe(true);
  });

  it("returns false for unrelated errors and primitives", () => {
    expect(isThreadBusyError({ code: -1, message: "rootcap1:private-failure" })).toBe(false);
    expect(isThreadBusyError(new Error("timeout"))).toBe(false);
    expect(isThreadBusyError(null)).toBe(false);
    expect(isThreadBusyError("random failure")).toBe(false);
  });
});

describe("formatActivationError", () => {
  const tr = (key: string, params?: Record<string, string | number>) =>
    key === "app.runtimeNotReady"
      ? `运行环境未就绪：${params?.reason}；请重新选择此会话以重试`
      : key;

  it("returns reason verbatim for thread_busy without runtimeNotReady wrapper", () => {
    expect(formatActivationError(tr, "此会话正在其他渠道或窗口中使用", "thread_busy")).toBe(
      "此会话正在其他渠道或窗口中使用",
    );
  });

  it("wraps generic activation failures with app.runtimeNotReady", () => {
    expect(formatActivationError(tr, "激活失败")).toBe(
      "运行环境未就绪：激活失败；请重新选择此会话以重试",
    );
    expect(formatActivationError(tr, "激活失败", null)).toBe(
      "运行环境未就绪：激活失败；请重新选择此会话以重试",
    );
  });
});
