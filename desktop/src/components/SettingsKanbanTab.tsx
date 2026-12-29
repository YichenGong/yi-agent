import { useCallback, useEffect, useMemo, useState } from "react";
import { useI18n } from "../lib/i18n";
import { Checkbox } from "../ui/Checkbox";
import {
  WEEKDAYS,
  parseDays,
  readKanbanSettings,
  renderDays,
  validateKanbanSettings,
  weekdayLabel,
  writeKanbanSettings,
  type KanbanConcurrencySettings,
  type KanbanSettingsCall,
  type KanbanSettingsDraft,
} from "../lib/kanbanSettings";

/** 表单里一条时段的可编辑形态：数字与时间都以字符串保存，保留用户原始输入。 */
interface EditableWindow {
  days: string;
  start: string;
  end: string;
  all_day: boolean;
  max_tasks: string;
}

/** 整个表单的可编辑形态。 */
interface EditableSettings {
  default_max_tasks: string;
  windows: EditableWindow[];
  auto_merge: boolean;
}

/** 后端算出的只读观测值，刷新只影响这一块，不动正在编辑的表单。 */
interface LiveLoad {
  effective_limit: number;
  running_sessions: number;
}

const EMPTY_DRAFT: EditableSettings = {
  default_max_tasks: "3",
  windows: [],
  auto_merge: false,
};

/** 新增时段的默认值，与短任务说明保持一致。 */
const NEW_WINDOW: EditableWindow = {
  days: "Mon-Fri",
  start: "00:00",
  end: "09:00",
  all_day: false,
  max_tasks: "5",
};

/** 空串按非法处理，避免 `Number("") === 0` 把「没填」悄悄存成「暂停」。 */
function toCount(value: string): number {
  const trimmed = value.trim();
  return trimmed === "" ? Number.NaN : Number(trimmed);
}

/** 取异常里的可读文案，避免把 `Error: ` 前缀混进中文提示。 */
function errText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** 把服务端设置收敛成可编辑表单。 */
function toDraft(settings: KanbanConcurrencySettings): EditableSettings {
  return {
    default_max_tasks: String(settings.default_max_tasks),
    auto_merge: settings.auto_merge,
    windows: settings.windows.map((window) => ({
      days: window.days,
      start: window.start,
      end: window.end,
      all_day: window.all_day,
      max_tasks: String(window.max_tasks),
    })),
  };
}

/** 把可编辑表单转成后端载荷。仅在校验通过后调用。 */
function toPayload(draft: EditableSettings): KanbanSettingsDraft {
  return {
    default_max_tasks: toCount(draft.default_max_tasks),
    auto_merge: draft.auto_merge,
    windows: draft.windows.map((window) => ({
      days: window.days,
      start: window.start,
      end: window.end,
      all_day: window.all_day,
      max_tasks: toCount(window.max_tasks),
    })),
  };
}

/** 判断表单是否偏离了上次读/存时的快照。 */
function isDirty(draft: EditableSettings, saved: EditableSettings): boolean {
  return JSON.stringify(draft) !== JSON.stringify(saved);
}

/**
 * 「看板」设置页：按服务机器本地时间给看板任务分配并发额度。
 *
 * 数据全部走宿主接缝（`kanban/settingsRead` / `kanban/settingsWrite`）。校验在
 * 客户端先跑一遍（见 `lib/kanbanSettings`），失败时保留用户输入并把原因就地
 * 展示，绝不清空表单——这些人正在调的是会影响真实任务的参数。
 */
export function SettingsKanbanTab({
  call,
  isMobile = false,
}: {
  call: KanbanSettingsCall;
  isMobile?: boolean;
}) {
  const [draft, setDraft] = useState<EditableSettings>(EMPTY_DRAFT);
  const [saved, setSaved] = useState<EditableSettings>(EMPTY_DRAFT);
  const [live, setLive] = useState<LiveLoad>({ effective_limit: 0, running_sessions: 0 });
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);

  // 译函数叫 `tr`：下面的时段循环里 `t` 已被局部变量占用。
  const { t: tr } = useI18n();

  const touch = isMobile ? "min-h-11" : "";

  const applySettings = useCallback((settings: KanbanConcurrencySettings) => {
    const next = toDraft(settings);
    setDraft(next);
    setSaved(next);
    setLive({
      effective_limit: settings.effective_limit,
      running_sessions: settings.running_sessions,
    });
  }, []);

  const load = useCallback(
    async (isCancelled?: () => boolean) => {
      setLoading(true);
      setLoadFailed(false);
      setError(null);
      try {
        const settings = await readKanbanSettings(call);
        if (isCancelled?.()) return;
        applySettings(settings);
      } catch (e) {
        if (isCancelled?.()) return;
        // 读不到服务端设置时绝不能退化成可编辑的空表单：那会让一次保存把真实
        // 时段规则整片抹掉。改为阻断表单，只给重新读取。
        setError(tr("settings.kanban.loadFailed", { message: errText(e) }));
        setLoadFailed(true);
      } finally {
        if (!isCancelled?.()) setLoading(false);
      }
    },
    [applySettings, call],
  );

  useEffect(() => {
    let cancelled = false;
    void load(() => cancelled);
    return () => {
      cancelled = true;
    };
  }, [load]);

  /** 刷新只更新负载数字；用户还没保存的编辑保持原样。 */
  const refresh = async () => {
    setRefreshing(true);
    setError(null);
    try {
      const settings = await readKanbanSettings(call);
      setLive({
        effective_limit: settings.effective_limit,
        running_sessions: settings.running_sessions,
      });
    } catch (e) {
      setError(tr("settings.kanban.refreshFailed", { message: errText(e) }));
    } finally {
      setRefreshing(false);
    }
  };

  const dirty = useMemo(() => isDirty(draft, saved), [draft, saved]);

  const updateWindow = (index: number, patch: Partial<EditableWindow>) => {
    setDraft((prev) => ({
      ...prev,
      windows: prev.windows.map((window, i) => (i === index ? { ...window, ...patch } : window)),
    }));
    setToast(null);
  };

  const toggleDay = (index: number, dayIndex: number) => {
    setDraft((prev) => ({
      ...prev,
      windows: prev.windows.map((window, i) => {
        if (i !== index) return window;
        const flags = parseDays(window.days);
        flags[dayIndex] = !flags[dayIndex];
        // 最后一个选中项不允许取消：空星期在服务端是非法状态。
        if (flags.every((day) => !day)) return window;
        return { ...window, days: renderDays(flags) };
      }),
    }));
    setToast(null);
  };

  const moveWindow = (index: number, direction: -1 | 1) => {
    setDraft((prev) => {
      const target = index + direction;
      if (target < 0 || target >= prev.windows.length) return prev;
      const windows = [...prev.windows];
      const [moved] = windows.splice(index, 1);
      windows.splice(target, 0, moved);
      return { ...prev, windows };
    });
    setToast(null);
  };

  const removeWindow = (index: number) => {
    setDraft((prev) => ({
      ...prev,
      windows: prev.windows.filter((_, i) => i !== index),
    }));
    setToast(null);
  };

  const addWindow = () => {
    setDraft((prev) => ({ ...prev, windows: [...prev.windows, { ...NEW_WINDOW }] }));
    setToast(null);
  };

  const save = async () => {
    const payload = toPayload(draft);
    const problem = validateKanbanSettings(payload);
    if (problem) {
      setToast(null);
      setError(problem);
      return;
    }

    setSaving(true);
    setError(null);
    setToast(null);
    try {
      const settings = await writeKanbanSettings(call, payload);
      applySettings(settings);
      setToast(tr("settings.kanban.saved"));
    } catch (e) {
      // 失败时不动 draft：用户刚填的值必须留在屏幕上。
      setError(tr("settings.kanban.saveFailed", { message: errText(e) }));
    } finally {
      setSaving(false);
    }
  };

  if (loading)
    return (
      <section className="p-5 text-sm text-fg-muted">
        {tr("settings.kanban.loading")}
      </section>
    );

  if (loadFailed) {
    return (
      <section className="p-5">
        <div className="rounded-md border border-line bg-panel p-4">
          <p role="alert" className="text-sm text-fg">
            {error ?? tr("settings.kanban.loadFailedFallback")}
          </p>
          <button
            type="button"
            onClick={() => void load()}
            className={`mt-3 rounded border border-line-strong px-4 py-1.5 text-sm text-fg ${touch}`}
          >
            {tr("settings.kanban.reload")}
          </button>
        </div>
      </section>
    );
  }

  return (
    <section className="p-5">
      <h2 className="text-sm font-medium text-fg">{tr("settings.kanban.live.title")}</h2>
      <div className="mt-3 rounded-md border border-line bg-panel p-4">
        <div className="flex flex-wrap gap-x-8 gap-y-3">
          <div>
            <div className="text-xs text-fg-muted">{tr("settings.kanban.live.effective")}</div>
            <div className="mt-1 text-2xl font-medium text-fg" data-testid="kanban-effective-limit">
              {live.effective_limit}
            </div>
          </div>
          <div>
            <div className="text-xs text-fg-muted">{tr("settings.kanban.live.running")}</div>
            <div className="mt-1 text-2xl font-medium text-fg" data-testid="kanban-running-sessions">
              {live.running_sessions}
            </div>
          </div>
        </div>
        <p className="mt-3 text-xs text-fg-subtle">
          {tr("settings.kanban.live.hint")}
        </p>
        <button
          type="button"
          onClick={() => void refresh()}
          disabled={refreshing}
          className={`mt-3 rounded border border-line-strong px-4 py-1.5 text-sm text-fg disabled:opacity-50 ${touch}`}
        >
          {tr("settings.kanban.refresh")}
        </button>
      </div>

      <h2 className="mt-8 text-sm font-medium text-fg">
        {tr("settings.kanban.default.title")}
      </h2>
      <div className="mt-3 rounded-md border border-line bg-panel p-4">
        <input
          type="number"
          aria-label={tr("settings.kanban.default.aria")}
          min={0}
          max={65535}
          step={1}
          value={draft.default_max_tasks}
          onChange={(e) => {
            setDraft((prev) => ({ ...prev, default_max_tasks: e.target.value }));
            setToast(null);
          }}
          className={`w-32 rounded border border-line bg-surface px-3 py-1.5 text-sm text-fg ${touch}`}
        />
        <p className="mt-3 text-xs text-fg-subtle">
          {tr("settings.kanban.default.hint")}
        </p>
      </div>

      <h2 className="mt-8 text-sm font-medium text-fg">
        {tr("settings.kanban.autoMerge.title")}
      </h2>
      <div className="mt-3 rounded-md border border-line bg-panel p-4">
        <label className="flex cursor-pointer select-none items-center gap-2 text-sm text-fg">
          <Checkbox
            aria-label={tr("settings.kanban.autoMerge.label")}
            checked={draft.auto_merge}
            touchTarget={isMobile}
            onChange={(next) => {
              setDraft((prev) => ({ ...prev, auto_merge: next }));
              setToast(null);
            }}
          />
          {tr("settings.kanban.autoMerge.label")}
        </label>
        <p className="mt-3 text-xs text-fg-subtle">
          {tr("settings.kanban.autoMerge.hint")}
        </p>
      </div>

      <h2 className="mt-8 text-sm font-medium text-fg">
        {tr("settings.kanban.windows.title")}
      </h2>
      <p className="mt-2 text-xs text-fg-subtle">
        {tr("settings.kanban.windows.hint")}
      </p>

      <div className="mt-3 flex flex-col gap-3">
        {draft.windows.map((window, index) => {
          const flags = parseDays(window.days);
          const n = index + 1;
          return (
            <div key={index} className="rounded-md border border-line bg-panel p-4">
              <div className="flex items-center justify-between">
                <span className="text-sm font-medium text-fg">
                  {tr("settings.kanban.window.title", { n })}
                </span>
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    aria-label={tr("settings.kanban.window.moveUp", { n })}
                    disabled={index === 0}
                    onClick={() => moveWindow(index, -1)}
                    className={`rounded border border-line-strong px-3 py-1 text-xs text-fg disabled:opacity-40 ${touch}`}
                  >
                    {tr("settings.kanban.moveUp")}
                  </button>
                  <button
                    type="button"
                    aria-label={tr("settings.kanban.window.moveDown", { n })}
                    disabled={index === draft.windows.length - 1}
                    onClick={() => moveWindow(index, 1)}
                    className={`rounded border border-line-strong px-3 py-1 text-xs text-fg disabled:opacity-40 ${touch}`}
                  >
                    {tr("settings.kanban.moveDown")}
                  </button>
                  <button
                    type="button"
                    aria-label={tr("settings.kanban.window.remove", { n })}
                    onClick={() => removeWindow(index)}
                    className={`rounded border border-line-strong px-3 py-1 text-xs text-fg ${touch}`}
                  >
                    {tr("common.delete")}
                  </button>
                </div>
              </div>

              <div className="mt-3 flex flex-wrap gap-1">
                {WEEKDAYS.map((day, dayIndex) => {
                  const active = flags[dayIndex];
                  const lastSelected = active && flags.filter(Boolean).length === 1;
                  return (
                    <button
                      key={day}
                      type="button"
                      aria-label={tr("settings.kanban.weekday.Aria", {
                        n,
                        day: weekdayLabel(dayIndex),
                      })}
                      aria-pressed={active}
                      disabled={lastSelected}
                      onClick={() => toggleDay(index, dayIndex)}
                      className={`rounded px-3 py-1 text-xs ${
                        active
                          ? "bg-raised text-fg"
                          : "border border-line text-fg-muted hover:bg-raised/50"
                      } disabled:opacity-50 ${touch}`}
                    >
                      {weekdayLabel(dayIndex)}
                    </button>
                  );
                })}
              </div>

              <div className="mt-3 flex flex-wrap items-center gap-3">
                <label className="flex cursor-pointer select-none items-center gap-2 text-xs text-fg-muted">
                  <Checkbox
                    aria-label={tr("settings.kanban.window.allDayAria", { n })}
                    checked={window.all_day}
                    touchTarget={isMobile}
                    onChange={(next) => updateWindow(index, { all_day: next })}
                  />
                  {tr("settings.kanban.allDay")}
                </label>

                <input
                  type="text"
                  inputMode="numeric"
                  aria-label={tr("settings.kanban.window.startAria", { n })}
                  placeholder="00:00"
                  value={window.start}
                  disabled={window.all_day}
                  onChange={(e) => updateWindow(index, { start: e.target.value })}
                  className={`w-24 rounded border border-line bg-surface px-3 py-1.5 text-sm text-fg disabled:opacity-40 ${touch}`}
                />
                <span className="text-xs text-fg-faint">
                  {tr("settings.kanban.timeRangeSeparator")}
                </span>
                <input
                  type="text"
                  inputMode="numeric"
                  aria-label={tr("settings.kanban.window.endAria", { n })}
                  placeholder="24:00"
                  value={window.end}
                  disabled={window.all_day}
                  onChange={(e) => updateWindow(index, { end: e.target.value })}
                  className={`w-24 rounded border border-line bg-surface px-3 py-1.5 text-sm text-fg disabled:opacity-40 ${touch}`}
                />

                <label className="flex items-center gap-2 text-xs text-fg-muted">
                  {tr("settings.kanban.maxTasks")}
                  <input
                    type="number"
                    aria-label={tr("settings.kanban.window.maxAria", { n })}
                    min={0}
                    max={65535}
                    step={1}
                    value={window.max_tasks}
                    onChange={(e) => updateWindow(index, { max_tasks: e.target.value })}
                    className={`w-24 rounded border border-line bg-surface px-3 py-1.5 text-sm text-fg ${touch}`}
                  />
                </label>
              </div>
            </div>
          );
        })}
      </div>

      <button
        type="button"
        onClick={addWindow}
        className={`mt-3 rounded border border-line-strong px-4 py-1.5 text-sm text-fg ${touch}`}
      >
        {tr("settings.kanban.addWindow")}
      </button>

      <div className="mt-8 flex flex-wrap items-center gap-3 border-t border-line pt-4">
        <button
          type="button"
          onClick={() => void save()}
          disabled={saving || !dirty}
          className={`rounded bg-raised px-4 py-1.5 text-sm text-fg disabled:opacity-50 ${touch}`}
        >
          {saving ? tr("settings.kanban.saving") : tr("settings.kanban.save")}
        </button>
        {toast && (
          <span role="status" className="text-xs text-fg-muted">
            {toast}
          </span>
        )}
      </div>

      {error && (
        <p role="alert" className="mt-3 text-xs text-fg">
          {error}
        </p>
      )}
    </section>
  );
}
