import type { Theme } from "../lib/theme";
import { FONT_SCALES, type FontScale } from "../lib/fontScale";
import type { Language } from "../lib/language";
import { useI18n, type MessageKey } from "../lib/i18n";
import { formatAppVersion } from "../lib/appVersion";

// 顺序即优先级：默认档排最前，用户第一眼看到的就是自己现在的状态。
const THEME_CHOICES: Array<{ value: Theme; key: MessageKey }> = [
  { value: "auto", key: "settings.general.theme.auto" },
  { value: "dark", key: "settings.general.theme.dark" },
  { value: "light", key: "settings.general.theme.light" },
];

// 字号文案与 `FONT_SCALES` 的 value/顺序一一对应；`FONT_SCALES` 的 `label` 是
// 中文兜底串，界面文案统一走字典，所以这里只借它的顺序与取值。
const FONT_SIZE_KEYS: Record<FontScale, MessageKey> = {
  small: "settings.general.fontSize.small",
  standard: "settings.general.fontSize.standard",
  large: "settings.general.fontSize.large",
};

// 语言：`简体中文` / `English` 是**母语自称**（endonym），两种界面语言下都保持
// 原样——用户找自己的语言时看的就是这串字，翻译成 "Chinese"/"Simplified Chinese"
// 反而先迷路一次。只有 `auto` 需要翻译。
// 判别联合而非两个可选字段：渲染时无需非空断言，`key`/`label` 谁在哪条上一目了然。
type LanguageChoice =
  | { value: Language; key: MessageKey }
  | { value: Language; label: string };

const LANGUAGE_CHOICES: readonly LanguageChoice[] = [
  { value: "auto", key: "settings.general.language.auto" },
  { value: "zh-CN", label: "简体中文" },
  { value: "en", label: "English" },
];

/**
 * 「通用」页：主题、字体大小与界面语言。
 *
 * 字号与语言都是**可选能力**：宿主没装（例如老壳）时对应小节整段不渲染，
 * 而不是渲染一组点了没反应的按钮。既有只传主题的调用方因此不受影响。
 * 版本号同理：宿主没给（或给了空白）时「关于」小节整段不渲染。
 */
export function SettingsGeneralTab({
  theme,
  onThemeChange,
  fontScale,
  onFontScaleChange,
  language,
  onLanguageChange,
  appVersion,
  buildKind,
}: {
  theme: Theme;
  onThemeChange: (theme: Theme) => void;
  /**
   * 当前字号档位。缺省 `undefined` 表示宿主没提供该能力——此时不渲染这一节。
   */
  fontScale?: FontScale;
  onFontScaleChange?: (scale: FontScale) => void;
  /** 当前界面语言偏好（三态）。缺省同样表示不提供该能力。 */
  language?: Language;
  onLanguageChange?: (language: Language) => void;
  /** 应用壳版本原始串；空白或缺省时不渲染「关于」小节。 */
  appVersion?: string;
  /** 构建类型：仅 `dev` 在版本号旁显示 `dev` 角标。 */
  buildKind?: "dev" | "release" | "nogit";
}) {
  const { t } = useI18n();
  const showFontScale =
    fontScale !== undefined && onFontScaleChange !== undefined;
  const showLanguage = language !== undefined && onLanguageChange !== undefined;
  const formattedVersion = formatAppVersion(appVersion);
  return (
    <section className="p-5">
      {/* `data-settings-section` 是给测试定位用的锚点：页面上有多处同名按钮
          （主题与语言都叫「跟随系统」），按文字查会撞车。外层 section 不带它——
          带了就会把后面几节的按钮也圈进来。 */}
      <div data-settings-section="theme">
        <h2 className="text-sm font-medium text-fg">
          {t("settings.general.theme")}
        </h2>
        <div className="mt-3 inline-flex rounded-md border border-line overflow-hidden">
          {THEME_CHOICES.map((c) => {
            const active = c.value === theme;
            return (
              <button
                key={c.value}
                type="button"
                aria-pressed={active}
                onClick={() => onThemeChange(c.value)}
                className={`px-4 py-1.5 text-sm ${
                  active
                    ? "bg-raised text-fg"
                    : "text-fg-muted hover:bg-raised/50"
                }`}
              >
                {t(c.key)}
              </button>
            );
          })}
        </div>
        <p className="mt-4 text-xs text-fg-subtle">
          {t("settings.general.theme.hint")}
        </p>
      </div>
      {showFontScale && (
        <div
          data-settings-section="font-size"
          className="mt-8 border-t border-line pt-6"
        >
          <h2 className="text-sm font-medium text-fg">
            {t("settings.general.fontSize")}
          </h2>
          <div className="mt-3 inline-flex rounded-md border border-line overflow-hidden">
            {FONT_SCALES.map((c) => {
              const active = c.value === fontScale;
              return (
                <button
                  key={c.value}
                  type="button"
                  aria-pressed={active}
                  onClick={() => onFontScaleChange(c.value)}
                  className={`px-4 py-1.5 text-sm ${
                    active
                      ? "bg-raised text-fg"
                      : "text-fg-muted hover:bg-raised/50"
                  }`}
                >
                  {t(FONT_SIZE_KEYS[c.value])}
                </button>
              );
            })}
          </div>
          <p className="mt-4 text-xs text-fg-subtle">
            {t("settings.general.fontSize.hint")}
          </p>
        </div>
      )}
      {showLanguage && (
        <div
          data-settings-section="language"
          className="mt-8 border-t border-line pt-6"
        >
          <h2 className="text-sm font-medium text-fg">
            {t("settings.general.language")}
          </h2>
          <div className="mt-3 inline-flex rounded-md border border-line overflow-hidden">
            {LANGUAGE_CHOICES.map((c) => {
              const active = c.value === language;
              return (
                <button
                  key={c.value}
                  type="button"
                  aria-pressed={active}
                  onClick={() => onLanguageChange(c.value)}
                  className={`px-4 py-1.5 text-sm ${
                    active
                      ? "bg-raised text-fg"
                      : "text-fg-muted hover:bg-raised/50"
                  }`}
                >
                  {"key" in c ? t(c.key) : c.label}
                </button>
              );
            })}
          </div>
          <p className="mt-4 text-xs text-fg-subtle">
            {t("settings.general.language.hint")}
          </p>
        </div>
      )}
      {formattedVersion !== null && (
        <div
          data-settings-section="about"
          className="mt-8 border-t border-line pt-6"
        >
          <h2 className="text-sm font-medium text-fg">
            {t("settings.general.about")}
          </h2>
          <div className="mt-3 flex items-center justify-between gap-4">
            <span className="text-sm text-fg-muted">
              {t("settings.general.version")}
            </span>
            <div className="flex items-center gap-2">
              <span className="font-mono text-sm tabular-nums text-fg select-text">
                {formattedVersion}
              </span>
              {buildKind === "dev" && (
                <span className="rounded border border-line bg-raised px-1.5 py-0.5 font-mono text-[11px] leading-none text-fg-muted">
                  dev
                </span>
              )}
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
