/**
 * 状态栏那行连接状态的中文说法。
 *
 * 状态位里放的是传输层原值（`connecting` / `exited` / `connected`）或 App 拼的
 * `error: <message>`；原样显示就是一句英文，手机端底栏尤其显眼。这里只做「给人
 * 看的那一面」：原文仍由 `title` 保留，排查时把鼠标放上去就能看到。
 *
 * 与 `connectionError.ts` 分开：那边是**一次失败**的文案（会进对话红条），这边是
 * **当前连接态**的标签（常驻底栏），两者的生命周期和位置都不同。
 */
import { t } from "./i18n";

/** 传输层已知状态的显示名。 */
/** 传输层已知状态的显示名；每次调用按当前 locale 取。 */
function labels(): Record<string, string> {
  return {
    connected: t("common.conn.connected"),
    connecting: t("common.conn.connecting"),
    exited: t("common.conn.exited"),
  };
}

/**
 * 握手失败的统一说法：具体原因太长太技术，且下一轮重试就会换掉。
 *
 * 兼容导出：模块加载时的值。组件请用 {@link connectionStatusLabel}，它随语言切换。
 */
export const CONNECTION_FAILED_LABEL = t("common.conn.failed");

/** 把状态位翻成给人看的一行；未知状态原样返回，免得吞掉新状态。 */
export function connectionStatusLabel(status: string): string {
  if (status.startsWith("error:")) return t("common.conn.failed");
  return labels()[status] ?? status;
}
