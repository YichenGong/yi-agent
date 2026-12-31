import { useI18n } from "../lib/i18n";
import { SETTINGS_SELECT_CLASS } from "./settings/SettingsPrimitives";

/**
 * 设置页各 Tab 共用的「在配置哪个项目」选择器。
 *
 * 插件清单与 skill 的三层根都按项目解析（`<项目>/.yi-agent/...`），而桌面侧车
 * app-server 的 workdir 是用户 home，所以每个这类面板都必须让用户明确选项目，
 * 并把它随每次 RPC 传下去——少了这一步，看板跑着、设置页却是空的。
 *
 * `ariaLabel` 由调用方给：两个 Tab 的可访问名不同，测试也按各自的名字查询。
 */
export function SettingsProjectPicker({
  options,
  selected,
  onSelect,
  ariaLabel,
}: {
  /** 候选项目（绝对路径）。空表时不渲染——没有可选项时给个空下拉框只会误导。 */
  options: string[];
  selected: string;
  onSelect: (project: string) => void;
  ariaLabel: string;
}) {
  const { t } = useI18n();
  if (options.length === 0) return null;
  return (
    // 卡片与下方 `SettingsSection` 同构（同圆角/描边/半透明底座）：宿主页已经套了
    // `SettingsPageContainer`（p-6），原来那套「整幅页头」的 `border-b` 只剩一条
    // 悬在页面中间的横线，内边距也和下面的卡片对不齐。
    <label className="flex items-center gap-3 rounded-xl border border-line bg-surface/55 px-4 py-3 text-sm">
      <span className="shrink-0">{t("settings.projectPicker.label")}</span>
      {/* 共享 select token 自带 `w-full`，故宽度由这一层 `flex-1` 决定——
          不在 select 上再叠一个同属性的 `flex-1`。 */}
      <div className="min-w-0 flex-1">
        <select
          aria-label={ariaLabel}
          className={`${SETTINGS_SELECT_CLASS} font-mono`}
          value={selected}
          onChange={(e) => onSelect(e.target.value)}
        >
          {options.map((project) => (
            <option key={project} value={project}>
              {project}
            </option>
          ))}
        </select>
      </div>
    </label>
  );
}
