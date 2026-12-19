import { useI18n } from "../lib/i18n";
import { isWindows } from "../lib/platform";

/**
 * 「特色功能」页：内建在正式版里的可选功能，目前只有灵动岛一项。
 *
 * 与「实验功能」不是一回事：那边是 dev-only 的开关注册表（stable 上方法都不存在），
 * 这边是跟主题、字号一样的宿主偏好，持久化在 `preferences.json`，release 版同样
 * 可见、可用。
 */
export function SettingsFeaturesTab({
  isMobile = false,
  dynamicIslandEnabled,
  onToggleDynamicIsland,
}: {
  /**
   * 手机端：灵动岛是 macOS 桌面上的常驻浮窗，手机端既看不到也拨不动，故整项
   * 不渲染，只留一句空状态。
   */
  isMobile?: boolean;
  /**
   * 灵动岛开关的当前值。缺省 `undefined` 表示宿主没提供该能力（或手机端由宿主
   * 显式不传），此时不渲染这一项——拨不动的控件比不显示更糟。
   */
  dynamicIslandEnabled?: boolean;
  onToggleDynamicIsland?: (next: boolean) => void;
}) {
  const { t } = useI18n();
  // 手机端没有可用的特色功能；即使宿主误传了开关状态也不渲染。
  if (isMobile) {
    return (
      <section className="p-5">
        <p className="text-sm text-fg-muted">{t("settings.features.mobileEmpty")}</p>
      </section>
    );
  }
  const showIsland =
    !isWindows() &&
    dynamicIslandEnabled !== undefined &&
    onToggleDynamicIsland !== undefined;
  return (
    <section className="p-5">
      {showIsland && (
        <div>
          <label className="flex items-center gap-3 text-sm">
            <input
              type="checkbox"
              aria-label={t("settings.features.dynamicIslandToggle")}
              checked={dynamicIslandEnabled}
              onChange={(event) => onToggleDynamicIsland(event.target.checked)}
            />
            <span>{t("settings.features.dynamicIsland")}</span>
          </label>
          <p className="mt-1 text-xs text-fg-subtle">
            {t("settings.features.dynamicIslandHint")}
          </p>
        </div>
      )}
    </section>
  );
}
