import { useI18n } from "../lib/i18n";
import { isWindows } from "../lib/platform";
import { Checkbox } from "../ui/Checkbox";
import {
  SettingsEmptyState,
  SettingsPageContainer,
  SettingsRow,
  SettingsSection,
} from "./settings/SettingsPrimitives";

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
      <SettingsPageContainer dataPage="features">
        <SettingsEmptyState title={t("settings.features.mobileEmpty")} />
      </SettingsPageContainer>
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
  // 宿主一个开关都没提供时不留一张空卡片。
  const anyVisible = showIsland || showInference || showLiveStage || showCesDemo;
  return (
    <SettingsPageContainer dataPage="features">
      {anyVisible && (
        <SettingsSection
          title={t("settings.tabs.features")}
          bodyClassName="divide-y divide-line"
        >
          {showIsland && (
            <SettingsRow
              dataSettingKey="features.dynamicIsland"
              label={t("settings.features.dynamicIsland")}
              htmlFor="feature-dynamic-island"
              description={t("settings.features.dynamicIslandHint")}
            >
              <Checkbox
                id="feature-dynamic-island"
                aria-label={t("settings.features.dynamicIslandToggle")}
                checked={dynamicIslandEnabled}
                onChange={onToggleDynamicIsland}
              />
            </SettingsRow>
          )}
          {showInference && (
            <SettingsRow
              dataSettingKey="features.inferenceTelemetry"
              label={t("settings.features.inferenceTelemetry")}
              htmlFor="feature-inference-telemetry"
              description={t("settings.features.inferenceTelemetryHint")}
            >
              <Checkbox
                id="feature-inference-telemetry"
                aria-label={t("settings.features.inferenceTelemetryToggle")}
                checked={inferenceTelemetryEnabled}
                onChange={onToggleInferenceTelemetry}
              />
            </SettingsRow>
          )}
          {showLiveStage && (
            <SettingsRow
              dataSettingKey="features.liveStage"
              label={t("settings.features.liveStage")}
              htmlFor="feature-live-stage"
              description={t("settings.features.liveStageHint")}
            >
              <Checkbox
                id="feature-live-stage"
                aria-label={t("settings.features.liveStageToggle")}
                checked={liveStageEnabled}
                onChange={onToggleLiveStage}
              />
            </SettingsRow>
          )}
          {showCesDemo && (
            <SettingsRow
              dataSettingKey="features.cesDemo"
              label={t("settings.features.cesDemo")}
              htmlFor="feature-ces-demo"
              description={t("settings.features.cesDemoHint")}
            >
              <Checkbox
                id="feature-ces-demo"
                aria-label={t("settings.features.cesDemoToggle")}
                checked={cesDemoEnabled}
                onChange={onToggleCesDemo}
              />
            </SettingsRow>
          )}
        </SettingsSection>
      )}
    </SettingsPageContainer>
  );
}
