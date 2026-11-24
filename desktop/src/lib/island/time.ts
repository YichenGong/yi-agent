/**
 * 「N 分钟前」。纯函数：`now` 由调用方传入，方便测试与避免组件里读时钟。
 *
 * 与 `lib/relativeTime.ts` 分开：那个服务侧栏（分钟/小时粒度更粗、文案不同），
 * 岛的文案要与「刚刚」这类短提示对齐，共用会逼着两边同时改。
 */
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

export function relativeTime(completedAt: number, now: number): string {
  const delta = now - completedAt;
  // 负差值 = 服务端时间戳比本机新（时钟漂移）。按「刚刚」处理，不显示负数。
  if (!Number.isFinite(delta) || delta < MINUTE) return "刚刚";
  if (delta < HOUR) return `${Math.floor(delta / MINUTE)} 分钟前`;
  if (delta < DAY) return `${Math.floor(delta / HOUR)} 小时前`;
  return `${Math.floor(delta / DAY)} 天前`;
}
