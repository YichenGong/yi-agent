/**
 * 把一段开发工作时间格式化成折叠区标题栏用的紧凑文案（spec §3.5.2）。
 *
 * 纯函数、无 DOM/React 依赖：调用方（`TurnProcessFold`）在渲染期直接调用，
 * 不需要额外状态。四档粒度：
 *
 * | 范围 | zh | en |
 * |---|---|---|
 * | `< 1s`（含负数/非有限输入） | `< 1 秒` | `< 1s` |
 * | `1s ~ 59s` | `12 秒` | `12s` |
 * | `1m ~ 59m` | `2 分 34 秒` / `2 分钟` | `2m 34s` / `2m` |
 * | `>= 1h` | `1 小时 12 分` / `1 小时` | `1h 12m` / `1h` |
 *
 * 边界一律向下取整（`Math.floor`），不用四舍五入：耗时标签是「已跑了多久」的
 * 读数，59.9 秒说成「1 分钟」会让用户对耗时产生跳跃感；而小时档直接丢掉秒数，
 * 是为了标题栏始终单行紧凑（spec 的示例「1 小时 12 分」即如此）。
 */

/**
 * 接受的显示语言：`"zh"` / `"en"`（spec 与调用方约定的二态），额外兼容 i18n
 * `Locale` 的 `"zh-CN"`——`TurnProcessFold` 直接从 `useI18n().locale` 取值即可，
 * 不必在调用点再剥离 `-CN` 后缀。`"zh"` 与 `"zh-CN"` 走同一中文分支。
 */
export type DurationLocale = "zh" | "zh-CN" | "en";

const SECOND_MS = 1_000;

function isZh(locale: DurationLocale): boolean {
  return locale !== "en";
}

/**
 * 负数、NaN、Infinity 等非正常输入一律钳制为 0（显示 `< 1s`）。
 *
 * 服务端已经用单调时钟保证不出现负耗时，这里再兜一层是为了让纯函数本身对任意
 * `number` 都有确定输出——否则客户端本地减法遇到时钟回拨会渲染出 `-3 秒`。
 */
function normalizeMs(ms: number): number {
  return Number.isFinite(ms) && ms > 0 ? ms : 0;
}

export function formatWorkDuration(ms: number, locale: DurationLocale): string {
  const safeMs = normalizeMs(ms);
  if (safeMs < SECOND_MS) {
    return isZh(locale) ? "< 1 秒" : "< 1s";
  }

  const totalSeconds = Math.floor(safeMs / SECOND_MS);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;

  if (isZh(locale)) {
    if (hours > 0) {
      return minutes > 0 ? `${hours} 小时 ${minutes} 分` : `${hours} 小时`;
    }
    if (minutes > 0) {
      return seconds > 0 ? `${minutes} 分 ${seconds} 秒` : `${minutes} 分钟`;
    }
    return `${seconds} 秒`;
  }

  if (hours > 0) {
    return minutes > 0 ? `${hours}h ${minutes}m` : `${hours}h`;
  }
  if (minutes > 0) {
    return seconds > 0 ? `${minutes}m ${seconds}s` : `${minutes}m`;
  }
  return `${seconds}s`;
}
