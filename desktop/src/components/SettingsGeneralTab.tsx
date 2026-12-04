import type { Theme } from "../lib/theme";
import { FONT_SCALES, type FontScale } from "../lib/fontScale";

// 顺序即优先级：默认档排最前，用户第一眼看到的就是自己现在的状态。
const CHOICES: Array<{ value: Theme; label: string }> = [
  { value: "auto", label: "跟随系统" },
  { value: "dark", label: "深色" },
  { value: "light", label: "浅色" },
];

/**
 * 「通用」页：主题与字体大小。
 */
export function SettingsGeneralTab({
  theme,
  onThemeChange,
  fontScale,
  onFontScaleChange,
}: {
  theme: Theme;
  onThemeChange: (theme: Theme) => void;
  /**
   * 当前字号档位。缺省 `undefined` 表示宿主没提供该能力——此时不渲染这一节。
   */
  fontScale?: FontScale;
  onFontScaleChange?: (scale: FontScale) => void;
}) {
  const showFontScale = fontScale !== undefined && onFontScaleChange !== undefined;
  return (
    <section className="p-5">
      <h2 className="text-sm font-medium text-fg">主题</h2>
      <div className="mt-3 inline-flex rounded-md border border-line overflow-hidden">
        {CHOICES.map((c) => {
          const active = c.value === theme;
          return (
            <button
              key={c.value}
              type="button"
              aria-pressed={active}
              onClick={() => onThemeChange(c.value)}
              className={`px-4 py-1.5 text-sm ${
                active ? "bg-raised text-fg" : "text-fg-muted hover:bg-raised/50"
              }`}
            >
              {c.label}
            </button>
          );
        })}
      </div>
      <p className="mt-4 text-xs text-fg-subtle">
        也可以直接对话让 Yi-Agent 切换主题，例如「帮我切成浅色」或「主题跟随系统」。
      </p>
      {showFontScale && (
        <div className="mt-8 border-t border-line pt-6">
          <h2 className="text-sm font-medium text-fg">字体大小</h2>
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
                    active ? "bg-raised text-fg" : "text-fg-muted hover:bg-raised/50"
                  }`}
                >
                  {c.label}
                </button>
              );
            })}
          </div>
          <p className="mt-4 text-xs text-fg-subtle">
            只影响这台设备的显示；桌面端与手机端各记各的档位。
          </p>
        </div>
      )}
    </section>
  );
}
