import { useCallback, useEffect, useState } from "react";
import { useI18n } from "../lib/i18n";
import { Checkbox } from "../ui/Checkbox";
import {
  SETTINGS_INPUT_CLASS,
  SettingsBanner,
  SettingsEmptyState,
  SettingsPageContainer,
  SettingsSection,
} from "./settings/SettingsPrimitives";

export type FlagRow = {
  name: string;
  summary: string;
  enabled: boolean;
  expires_on: string;
  source: string;
};

export type FlagsCall = (method: string, params?: unknown) => Promise<unknown>;

/** 熔断上限的取值范围与默认值，与宿主端校验口径一致。 */
const LEAD_LIMIT_MIN = 1;
const LEAD_LIMIT_MAX = 50;
const LEAD_LIMIT_DEFAULT = 6;

function isLeadLimit(value: unknown): value is number {
  return (
    typeof value === "number" &&
    Number.isInteger(value) &&
    value >= LEAD_LIMIT_MIN &&
    value <= LEAD_LIMIT_MAX
  );
}

/**
 * 「实验功能」Tab：只读注册表 + 逐项开关。
 *
 * 只在 dev 构建里出现（`SettingsDialog` 按 `build/info` 的 `build_kind` 决定是否
 * 渲染这一项）。值不一定来自文件——`source` 会说明它来自默认值、`flags.json`，
 * 还是 `YI_AGENT_FLAG_*` 环境变量；后者是排查「明明开了却没生效」的关键线索。
 */
export function SettingsFlagsTab({ call }: { call: FlagsCall }) {
  const { t } = useI18n();
  const [rows, setRows] = useState<FlagRow[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  // 组长双向自动交互上限。草稿用字符串单独保存，才能把 `1.5`/空串这类
  // 非法输入原样留在框里报错，而不是被 `Number()` 悄悄抹平。
  const [leadLimit, setLeadLimit] = useState(LEAD_LIMIT_DEFAULT);
  const [leadLimitDraft, setLeadLimitDraft] = useState(String(LEAD_LIMIT_DEFAULT));
  const [leadLimitError, setLeadLimitError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      // 两个 read 并行；设置读不到时退回默认值，不能把整个页面拖垮。
      const [flagsResult, settingsResult] = await Promise.all([
        call("flags/list"),
        call("ui/settings/read").catch(() => null),
      ]);
      const settings = settingsResult as { lead_max_auto_exchanges?: unknown } | null;
      const value = settings?.lead_max_auto_exchanges;
      const next = isLeadLimit(value) ? value : LEAD_LIMIT_DEFAULT;
      setRows((flagsResult as { flags: FlagRow[] }).flags);
      setLeadLimit(next);
      setLeadLimitDraft(String(next));
      setLeadLimitError(null);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [call]);

  useEffect(() => {
    void load();
  }, [load]);

  const toggle = async (row: FlagRow, enabled: boolean) => {
    try {
      await call("flags/set", { name: row.name, enabled });
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const commitLeadLimit = async () => {
    const raw = leadLimitDraft.trim();
    const parsed = Number(raw);
    if (raw === "" || !Number.isInteger(parsed) || parsed < LEAD_LIMIT_MIN || parsed > LEAD_LIMIT_MAX) {
      setLeadLimitError(
        t("settings.flags.leadLimitRange", { min: LEAD_LIMIT_MIN, max: LEAD_LIMIT_MAX }),
      );
      return;
    }
    setLeadLimitError(null);
    if (parsed === leadLimit) return;
    try {
      const result = await call("ui/settings/write", { lead_max_auto_exchanges: parsed });
      if ((result as { ok?: unknown } | null)?.ok !== true) {
        throw new Error(t("settings.flags.writeFailedRetry"));
      }
      setLeadLimit(parsed);
      setLeadLimitDraft(String(parsed));
    } catch (e) {
      // 保存失败：框里恢复成上一次成功的值，避免页面显示一个并未生效的数字。
      setLeadLimitDraft(String(leadLimit));
      setLeadLimitError(e instanceof Error ? e.message : String(e));
    }
  };

  if (error) {
    return (
      <SettingsPageContainer dataPage="flags">
        <SettingsBanner tone="danger" role="alert">
          {t("settings.flags.readFailed", { message: error })}
        </SettingsBanner>
      </SettingsPageContainer>
    );
  }
  if (!rows) {
    return (
      <SettingsPageContainer dataPage="flags">
        <p className="text-sm text-fg-muted">{t("settings.flags.loading")}</p>
      </SettingsPageContainer>
    );
  }
  if (rows.length === 0) {
    return (
      <SettingsPageContainer dataPage="flags">
        <SettingsEmptyState title={t("settings.flags.empty")} />
      </SettingsPageContainer>
    );
  }

  return (
    <SettingsPageContainer dataPage="flags">
      <SettingsSection
        title={t("settings.tabs.flags")}
        description={t("settings.flags.intro")}
        bodyClassName="divide-y divide-line"
      >
        {rows.map((row) => (
          <div
            key={row.name}
            className="flex items-start justify-between gap-4 px-4 py-3.5"
          >
            <div className="min-w-0">
              <div className="truncate text-sm font-medium text-fg">{row.name}</div>
              <div className="truncate text-xs text-fg-muted">{row.summary}</div>
              <div className="text-xs text-fg-subtle">
                {t("settings.flags.sourceExpiry", { source: row.source, expires: row.expires_on })}
              </div>
              {/*
                组长开关不是「立刻改掉所有已开会话的工具集」那种开关：工具集与系统
                提示词都在装配期定值。写清生效范围，否则用户拨完开关、看到当前会话
                没变，会以为开关没生效。
              */}
              {row.name === "lead_agent" && (
                <>
                  <div data-lead-flag-hint="" className="mt-1 text-xs text-fg-subtle">
                    {t("settings.flags.leadHint")}
                  </div>
                  <div className="mt-2">
                    <label
                      htmlFor="lead-max-auto-exchanges"
                      className="block text-xs text-fg-muted"
                    >
                      {t("settings.flags.leadLimitLabel")}
                    </label>
                    <div className="mt-1.5 w-24">
                      <input
                        id="lead-max-auto-exchanges"
                        type="number"
                        min={LEAD_LIMIT_MIN}
                        max={LEAD_LIMIT_MAX}
                        aria-label={t("settings.flags.leadLimitAria")}
                        value={leadLimitDraft}
                        onChange={(event) => setLeadLimitDraft(event.target.value)}
                        onBlur={() => void commitLeadLimit()}
                        onKeyDown={(event) => {
                          if (event.key === "Enter") void commitLeadLimit();
                        }}
                        className={SETTINGS_INPUT_CLASS}
                      />
                    </div>
                    <p className="mt-1.5 text-xs text-fg-subtle">
                      {t("settings.flags.leadLimitHelp", {
                        min: LEAD_LIMIT_MIN,
                        max: LEAD_LIMIT_MAX,
                        default: LEAD_LIMIT_DEFAULT,
                      })}
                    </p>
                    {leadLimitError && (
                      <SettingsBanner tone="danger" role="alert" className="mt-1.5">
                        {leadLimitError}
                      </SettingsBanner>
                    )}
                  </div>
                </>
              )}
              {/*
                持久模式开关本身只决定 `/persistent` 能不能用：真正的开启/关闭
                在对话输入框里按会话做，本页拨开关不会立刻改任何会话。不写清这层
                关系，用户会以为拨了就等于已经开了持久模式。
              */}
              {row.name === "persistent_mode" && (
                <div data-persistent-flag-hint="" className="mt-1 text-xs text-fg-subtle">
                  {t("settings.flags.persistentModeHint")}
                </div>
              )}
            </div>
            <label className="inline-flex shrink-0 cursor-pointer items-center">
              <Checkbox
                aria-label={t("settings.flags.switchAria", { name: row.name })}
                checked={row.enabled}
                onChange={(next) => void toggle(row, next)}
              />
            </label>
          </div>
        ))}
      </SettingsSection>
    </SettingsPageContainer>
  );
}
