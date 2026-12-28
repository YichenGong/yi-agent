import { describe, expect, it } from "vitest";
import { relativeTime } from "./time";
import { setActiveLocale } from "../i18n";

const NOW = 1_700_000_000_000;
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/**
 * `age` = `now - completedAt`：正数是「多久以前」，负数是时钟漂移。
 * zh 与 en 的镜像断言放在同一行，只断言原文覆盖过的 locale，不凭空补文案。
 */
const GROUPS: Array<{
  label: string;
  items: Array<{ age: number; zh?: string; en?: string }>;
}> = [
  {
    label: "says 刚刚 / Just now under a minute and when the clock went backwards",
    items: [
      { age: 0, zh: "刚刚", en: "Just now" },
      { age: 59_000, zh: "刚刚" },
      // 服务端时间戳比本机时钟还新时不该显示「-2 分钟前」。
      { age: -5 * MINUTE, zh: "刚刚", en: "Just now" },
      { age: -DAY, en: "Just now" },
    ],
  },
  {
    label: "counts minutes, floors rather than rounds",
    items: [
      { age: MINUTE, zh: "1 分钟前" },
      { age: 59 * MINUTE, zh: "59 分钟前" },
      // 119 秒是「1 分钟前」，不是「2 分钟前」。
      { age: 119_000, zh: "1 分钟前" },
      { age: 5 * MINUTE, en: "5 min ago" },
    ],
  },
  {
    label: "switches to hours at exactly one hour",
    items: [
      { age: HOUR, zh: "1 小时前" },
      { age: 23 * HOUR, zh: "23 小时前" },
      { age: 3 * HOUR, en: "3 hr ago" },
    ],
  },
  {
    label: "switches to days at exactly one day",
    items: [
      { age: DAY, zh: "1 天前" },
      { age: 5 * DAY, zh: "5 天前" },
      { age: 5 * DAY, en: "5 d ago" },
    ],
  },
];

describe("relativeTime", () => {
  it("formats relative time in zh and en across bucket groups", () => {
    setActiveLocale("zh-CN");
    for (const { label, items } of GROUPS) {
      for (const { age, zh, en } of items) {
        if (zh !== undefined) expect(relativeTime(NOW - age, NOW), `${label}: zh ${age}`).toBe(zh);
        if (en !== undefined) {
          setActiveLocale("en");
          try {
            expect(relativeTime(NOW - age, NOW), `${label}: en ${age}`).toBe(en);
          } finally {
            setActiveLocale("zh-CN");
          }
        }
      }
    }
  });
});
