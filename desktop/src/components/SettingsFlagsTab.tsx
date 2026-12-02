import { useCallback, useEffect, useState } from "react";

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
      setLeadLimitError(`请输入 ${LEAD_LIMIT_MIN}–${LEAD_LIMIT_MAX} 之间的整数`);
      return;
    }
    setLeadLimitError(null);
    if (parsed === leadLimit) return;
    try {
      const result = await call("ui/settings/write", { lead_max_auto_exchanges: parsed });
      if ((result as { ok?: unknown } | null)?.ok !== true) {
        throw new Error("保存失败，请重试");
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
      <p role="alert" className="p-4 text-sm text-red-400">
        读取开关失败：{error}
      </p>
    );
  }
  if (!rows) {
    return <p className="p-4 text-sm text-fg-muted">读取中…</p>;
  }
  if (rows.length === 0) {
    return (
      <p className="p-4 text-sm text-fg-muted">
        还没有注册任何开关。功能做进来时，在 yi-agent-flags 的注册表里登记一项。
      </p>
    );
  }

  return (
    <div className="flex flex-col gap-2 p-4">
      <p className="text-xs text-fg-muted">
        这些是实验功能，只在这个开发版本里可开关；稳定版不存在此页面。
      </p>
      {rows.map((row) => (
        <div
          key={row.name}
          className="flex items-center justify-between gap-3 rounded border border-line p-3"
        >
          <div className="min-w-0">
            <div className="truncate text-sm text-fg">{row.name}</div>
            <div className="truncate text-xs text-fg-muted">{row.summary}</div>
            <div className="text-xs text-fg-subtle">{`来源 ${row.source} · 到期 ${row.expires_on}`}</div>
            {/*
              组长开关不是「立刻改掉所有已开会话的工具集」那种开关：工具集与系统
              提示词都在装配期定值。写清生效范围，否则用户拨完开关、看到当前会话
              没变，会以为开关没生效。
            */}
            {row.name === "lead_agent" && (
              <>
                <div data-lead-flag-hint="" className="mt-1 text-xs text-fg-subtle">
                  开启后新会话与列表刷新立即生效；已打开的会话切换一次即可刷新工具集。
                </div>
                <div className="mt-2">
                  <label
                    htmlFor="lead-max-auto-exchanges"
                    className="block text-xs text-fg-muted"
                  >
                    双向自动交互上限（次）
                  </label>
                  <input
                    id="lead-max-auto-exchanges"
                    type="number"
                    min={LEAD_LIMIT_MIN}
                    max={LEAD_LIMIT_MAX}
                    aria-label="双向自动交互上限"
                    value={leadLimitDraft}
                    onChange={(event) => setLeadLimitDraft(event.target.value)}
                    onBlur={() => void commitLeadLimit()}
                    onKeyDown={(event) => {
                      if (event.key === "Enter") void commitLeadLimit();
                    }}
                    className="mt-1 w-24 rounded border border-line bg-base px-2 py-1 text-sm text-fg"
                  />
                  <p className="mt-1 text-xs text-fg-subtle">
                    防止组长与普通会话连续自动对话失控；用户发消息后计数自动归零（
                    {LEAD_LIMIT_MIN}–{LEAD_LIMIT_MAX}，默认 {LEAD_LIMIT_DEFAULT}）。
                  </p>
                  {leadLimitError && (
                    <p role="alert" className="mt-1 text-xs text-red-400">
                      {leadLimitError}
                    </p>
                  )}
                </div>
              </>
            )}
          </div>
          <input
            type="checkbox"
            aria-label={`${row.name} 开关`}
            checked={row.enabled}
            onChange={(event) => void toggle(row, event.target.checked)}
          />
        </div>
      ))}
    </div>
  );
}
