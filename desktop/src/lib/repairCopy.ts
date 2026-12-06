/**
 * 凭据被服务端明确拒绝（直连 4401）时的文案；与「配对码无效」区分开。
 *
 * 单独成模块是因为它同时被 `App.tsx`（状态回调里落盘）与
 * `hooks/useNotificationRouter.ts`（`onStatus` 收到 4401 时落盘）使用。
 * 留在 `App.tsx` 里会让 hook 反向 import 组件，形成环。
 */
import { t } from "./i18n";

/**
 * 兼容导出：模块加载时的中文值。需要随语言切换的调用方请用
 * {@link repairRemovedText}。
 */
export const REPAIR_REMOVED_TEXT = t("common.repair.deviceRemoved");

/** 「本设备已被桌面移除」提示；每次调用按当前 locale 取。 */
export function repairRemovedText(): string {
  return t("common.repair.deviceRemoved");
}
