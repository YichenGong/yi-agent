import { useI18n } from "../lib/i18n";
import { isWindows } from "../lib/platform";

/**
 * 「特色功能」页：内建在正式版里的可选功能，目前有灵动岛与推理速度可视化两项。
 *
 * 与「实验功能」不是一回事：那边是 dev-only 的开关注册表（stable 上方法都不存在），
 * 这边是跟主题、字号一样的宿主偏好，持久化在 `preferences.json`，release 版同样
 * 可见、可用。
 */
export function SettingsFeaturesTab({
  isMobile = false,
  dynamicIslandEnabled,
  onToggleDynamicIsland,
  inferenceTelemetryEnabled,
  onToggleInferenceTelemetry,
  liveStageEnabled,
  onToggleLiveStage,
  cesDemoEnabled,
  onToggleCesDemo,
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
  /**
   * 推理速度可视化开关的当前值。缺省 `undefined` 表示宿主没提供该能力：此时
   * 不渲染这一项，与灵动岛同一口径。
   */
  inferenceTelemetryEnabled?: boolean;
  onToggleInferenceTelemetry?: (next: boolean) => void;
  /**
   * 实时演播台开关的当前值。缺省 `undefined` 表示宿主没提供该能力：此时
   * 不渲染这一项，与灵动岛、推理速度可视化同一口径。
   */
  liveStageEnabled?: boolean;
  onToggleLiveStage?: (next: boolean) => void;
  /**
   * CES Demo 模式开关的当前值。缺省 `undefined` 表示宿主没提供该能力：此时
   * 不渲染这一项，与灵动岛、推理速度可视化、实时演播台同一口径。
   */
  cesDemoEnabled?: boolean;
  onToggleCesDemo?: (next: boolean) => void;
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
  const showInference =
    inferenceTelemetryEnabled !== undefined &&
    onToggleInferenceTelemetry !== undefined;
  const showLiveStage =
    liveStageEnabled !== undefined && onToggleLiveStage !== undefined;
  const showCesDemo =
    cesDemoEnabled !== undefined && onToggleCesDemo !== undefined;
  return (
    <section className="flex flex-col gap-5 p-5">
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
      {showInference && (
        <div>
          <label className="flex items-center gap-3 text-sm">
            <input
              type="checkbox"
              aria-label={t("settings.features.inferenceTelemetryToggle")}
              checked={inferenceTelemetryEnabled}
              onChange={(event) => onToggleInferenceTelemetry(event.target.checked)}
            />
            <span>{t("settings.features.inferenceTelemetry")}</span>
          </label>
          <p className="mt-1 text-xs text-fg-subtle">
            {t("settings.features.inferenceTelemetryHint")}
          </p>
        </div>
      )}
      {showLiveStage && (
        <div>
          <label className="flex items-center gap-3 text-sm">
            <input
              type="checkbox"
              aria-label={t("settings.features.liveStageToggle")}
              checked={liveStageEnabled}
              onChange={(event) => onToggleLiveStage(event.target.checked)}
            />
            <span>{t("settings.features.liveStage")}</span>
          </label>
          <p className="mt-1 text-xs text-fg-subtle">
            {t("settings.features.liveStageHint")}
          </p>
        </div>
      )}
      {showCesDemo && (
        <div>
          <label className="flex items-center gap-3 text-sm">
            <input
              type="checkbox"
              aria-label={t("settings.features.cesDemoToggle")}
              checked={cesDemoEnabled}
              onChange={(event) => onToggleCesDemo(event.target.checked)}
            />
            <span>{t("settings.features.cesDemo")}</span>
          </label>
          <p className="mt-1 text-xs text-fg-subtle">
            {t("settings.features.cesDemoHint")}
          </p>
        </div>
      )}
    </section>
  );
}
