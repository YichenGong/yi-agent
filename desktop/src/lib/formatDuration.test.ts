import { describe, expect, it } from "vitest";
import { formatWorkDuration } from "./formatDuration";

describe("formatWorkDuration", () => {
  describe("zh", () => {
    it("renders sub-second durations as '< 1 秒'", () => {
      expect(formatWorkDuration(0, "zh")).toBe("< 1 秒");
      expect(formatWorkDuration(500, "zh")).toBe("< 1 秒");
      expect(formatWorkDuration(999, "zh")).toBe("< 1 秒");
    });

    it("renders seconds", () => {
      expect(formatWorkDuration(1_000, "zh")).toBe("1 秒");
      expect(formatWorkDuration(45_000, "zh")).toBe("45 秒");
      expect(formatWorkDuration(59_999, "zh")).toBe("59 秒");
    });

    it("renders whole minutes without a seconds part", () => {
      expect(formatWorkDuration(60_000, "zh")).toBe("1 分钟");
      expect(formatWorkDuration(120_000, "zh")).toBe("2 分钟");
    });

    it("renders minutes and seconds", () => {
      expect(formatWorkDuration(61_000, "zh")).toBe("1 分 1 秒");
      expect(formatWorkDuration(154_000, "zh")).toBe("2 分 34 秒");
    });

    it("renders hours with minutes and drops seconds", () => {
      expect(formatWorkDuration(3_600_000, "zh")).toBe("1 小时");
      expect(formatWorkDuration(4_320_000, "zh")).toBe("1 小时 12 分");
      expect(formatWorkDuration(3_660_000, "zh")).toBe("1 小时 1 分");
    });

    it("clamps negative and non-finite input to zero", () => {
      expect(formatWorkDuration(-1, "zh")).toBe("< 1 秒");
      expect(formatWorkDuration(-45_000, "zh")).toBe("< 1 秒");
      expect(formatWorkDuration(Number.NaN, "zh")).toBe("< 1 秒");
      expect(formatWorkDuration(Number.POSITIVE_INFINITY, "zh")).toBe("< 1 秒");
    });

    it("accepts the i18n ('zh-CN') locale spelling as Chinese", () => {
      expect(formatWorkDuration(0, "zh-CN")).toBe("< 1 秒");
      expect(formatWorkDuration(154_000, "zh-CN")).toBe("2 分 34 秒");
      expect(formatWorkDuration(4_320_000, "zh-CN")).toBe("1 小时 12 分");
    });
  });

  describe("en", () => {
    it("renders sub-second durations as '< 1s'", () => {
      expect(formatWorkDuration(0, "en")).toBe("< 1s");
      expect(formatWorkDuration(500, "en")).toBe("< 1s");
      expect(formatWorkDuration(999, "en")).toBe("< 1s");
    });

    it("renders seconds", () => {
      expect(formatWorkDuration(1_000, "en")).toBe("1s");
      expect(formatWorkDuration(45_000, "en")).toBe("45s");
      expect(formatWorkDuration(59_999, "en")).toBe("59s");
    });

    it("renders whole minutes without a seconds part", () => {
      expect(formatWorkDuration(60_000, "en")).toBe("1m");
      expect(formatWorkDuration(120_000, "en")).toBe("2m");
    });

    it("renders minutes and seconds", () => {
      expect(formatWorkDuration(61_000, "en")).toBe("1m 1s");
      expect(formatWorkDuration(154_000, "en")).toBe("2m 34s");
    });

    it("renders hours with minutes and drops seconds", () => {
      expect(formatWorkDuration(3_600_000, "en")).toBe("1h");
      expect(formatWorkDuration(4_320_000, "en")).toBe("1h 12m");
      expect(formatWorkDuration(3_660_000, "en")).toBe("1h 1m");
    });

    it("clamps negative and non-finite input to zero", () => {
      expect(formatWorkDuration(-1, "en")).toBe("< 1s");
      expect(formatWorkDuration(-45_000, "en")).toBe("< 1s");
      expect(formatWorkDuration(Number.NaN, "en")).toBe("< 1s");
      expect(formatWorkDuration(Number.POSITIVE_INFINITY, "en")).toBe("< 1s");
    });
  });
});
