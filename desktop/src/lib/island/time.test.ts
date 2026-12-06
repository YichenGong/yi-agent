import { describe, expect, it } from "vitest";
import { relativeTime } from "./time";
import { setActiveLocale } from "../i18n";

const NOW = 1_700_000_000_000;
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

describe("relativeTime", () => {
  it("says 刚刚 under a minute", () => {
    expect(relativeTime(NOW, NOW)).toBe("刚刚");
    expect(relativeTime(NOW - 59_000, NOW)).toBe("刚刚");
  });

  it("says 刚刚 when the clock went backwards", () => {
    // 服务端时间戳比本机时钟还新时不该显示「-2 分钟前」。
    expect(relativeTime(NOW + 5 * MINUTE, NOW)).toBe("刚刚");
  });

  it("counts minutes", () => {
    expect(relativeTime(NOW - MINUTE, NOW)).toBe("1 分钟前");
    expect(relativeTime(NOW - 59 * MINUTE, NOW)).toBe("59 分钟前");
  });

  it("switches to hours at exactly one hour", () => {
    expect(relativeTime(NOW - HOUR, NOW)).toBe("1 小时前");
    expect(relativeTime(NOW - 23 * HOUR, NOW)).toBe("23 小时前");
  });

  it("switches to days at exactly one day", () => {
    expect(relativeTime(NOW - DAY, NOW)).toBe("1 天前");
    expect(relativeTime(NOW - 5 * DAY, NOW)).toBe("5 天前");
  });

  it("floors rather than rounds", () => {
    // 119 秒是「1 分钟前」，不是「2 分钟前」。
    expect(relativeTime(NOW - 119_000, NOW)).toBe("1 分钟前");
  });
});

describe("relativeTime (en)", () => {
  it("renders English relative prose", () => {
    setActiveLocale("en");
    try {
      expect(relativeTime(NOW, NOW)).toBe("Just now");
      expect(relativeTime(NOW - 5 * MINUTE, NOW)).toBe("5 min ago");
      expect(relativeTime(NOW - 3 * HOUR, NOW)).toBe("3 hr ago");
      expect(relativeTime(NOW - 5 * DAY, NOW)).toBe("5 d ago");
      // 时钟漂移不显示负数。
      expect(relativeTime(NOW + DAY, NOW)).toBe("Just now");
    } finally {
      setActiveLocale("zh-CN");
    }
  });
});
