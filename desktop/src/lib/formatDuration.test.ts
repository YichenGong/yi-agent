import { describe, expect, it } from "vitest";
import { formatWorkDuration } from "./formatDuration";

/**
 * zh / en 逐条镜像：同一批时长在两种 locale 下的渲染结果写在同一行，
 * 避免两段完全对称的用例各自漂移。
 */
const CASES: Array<{
  label: string;
  items: Array<{ ms: number; zh: string; en: string }>;
}> = [
  {
    label: "renders sub-second durations as '< 1 秒' / '< 1s'",
    items: [
      { ms: 0, zh: "< 1 秒", en: "< 1s" },
      { ms: 500, zh: "< 1 秒", en: "< 1s" },
      { ms: 999, zh: "< 1 秒", en: "< 1s" },
    ],
  },
  {
    label: "renders seconds",
    items: [
      { ms: 1_000, zh: "1 秒", en: "1s" },
      { ms: 45_000, zh: "45 秒", en: "45s" },
      { ms: 59_999, zh: "59 秒", en: "59s" },
    ],
  },
  {
    label: "renders whole minutes without a seconds part",
    items: [
      { ms: 60_000, zh: "1 分钟", en: "1m" },
      { ms: 120_000, zh: "2 分钟", en: "2m" },
    ],
  },
  {
    label: "renders minutes and seconds",
    items: [
      { ms: 61_000, zh: "1 分 1 秒", en: "1m 1s" },
      { ms: 154_000, zh: "2 分 34 秒", en: "2m 34s" },
    ],
  },
  {
    label: "renders hours with minutes and drops seconds",
    items: [
      { ms: 3_600_000, zh: "1 小时", en: "1h" },
      { ms: 4_320_000, zh: "1 小时 12 分", en: "1h 12m" },
      { ms: 3_660_000, zh: "1 小时 1 分", en: "1h 1m" },
    ],
  },
  {
    label: "clamps negative and non-finite input to zero",
    items: [
      { ms: -1, zh: "< 1 秒", en: "< 1s" },
      { ms: -45_000, zh: "< 1 秒", en: "< 1s" },
      { ms: Number.NaN, zh: "< 1 秒", en: "< 1s" },
      { ms: Number.POSITIVE_INFINITY, zh: "< 1 秒", en: "< 1s" },
    ],
  },
];

describe("formatWorkDuration", () => {
  it("renders durations across every locale and bucket", () => {
    for (const { label, items } of CASES) {
      for (const { ms, zh, en } of items) {
        expect(formatWorkDuration(ms, "zh"), `${label}: zh ${ms}`).toBe(zh);
        expect(formatWorkDuration(ms, "en"), `${label}: en ${ms}`).toBe(en);
      }
    }
  });

  it("accepts the i18n ('zh-CN') locale spelling as Chinese", () => {
    expect(formatWorkDuration(0, "zh-CN")).toBe("< 1 秒");
    expect(formatWorkDuration(154_000, "zh-CN")).toBe("2 分 34 秒");
    expect(formatWorkDuration(4_320_000, "zh-CN")).toBe("1 小时 12 分");
  });
});
