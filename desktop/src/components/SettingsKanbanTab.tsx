import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useI18n } from "../lib/i18n";
import { Checkbox } from "../ui/Checkbox";
import {
  WEEKDAYS,
  parseDays,
  readKanbanSettings,
  renderDays,
  validateDefaultMaxTasks,
  validateKanbanWindows,
  weekdayLabel,
  writeKanbanSettingsPatch,
  type KanbanConcurrencySettings,
  type KanbanConcurrencyWindow,
  type KanbanSettingsCall,
} from "../lib/kanbanSettings";
import {
  SETTINGS_BTN_DANGER,
  SETTINGS_BTN_PRIMARY,
  SETTINGS_BTN_SECONDARY,
  SETTINGS_INPUT_CLASS,
  SettingsBanner,
  SettingsPageContainer,
  SettingsSection,
} from "./settings/SettingsPrimitives";

/** 表单里一条时段的可编辑形态：数字与时间都以字符串保存，保留用户原始输入。 */
interface EditableWindow {
  days: string;
  start: string;
  end: string;
  all_day: boolean;
  max_tasks: string;
}

/** 后端算出的只读观测值，刷新只影响这一块，不动正在编辑的表单。 */
interface LiveLoad {
  effective_limit: number;
  running_sessions: number;
}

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

/** 把服务端时段收敛成可编辑形态。 */
function toEditableWindows(
  windows: readonly KanbanConcurrencyWindow[],
): EditableWindow[] {
  return windows.map((window) => ({
    days: window.days,
    start: window.start,
    end: window.end,
    all_day: window.all_day,
    max_tasks: String(window.max_tasks),
  }));
}

/** 把可编辑时段转成后端载荷。仅在窗口校验通过后调用。 */
function toWindowPayloads(windows: readonly EditableWindow[]): KanbanConcurrencyWindow[] {
  return windows.map((window) => ({
    days: window.days,
    start: window.start,
    end: window.end,
    all_day: window.all_day,
    max_tasks: toCount(window.max_tasks),
  }));
}

/**
 * 「看板」设置页：按服务机器本地时间给看板任务分配并发额度。
 *
 * 数据全部走宿主接缝（`kanban/settingsRead` / `kanban/settingsWrite`）。三个区块
 * 各自独立保存：自动合并点击即生效、默认并发数在失焦 / 回车时生效、时段规则
 * 仍由底部「保存」按钮显式提交。所有写入都过同一条 Promise 队列串行执行，避免
 * 快速连点让后发请求被先发请求的回执覆盖。
 */
export function SettingsKanbanTab({
  call,
  isMobile = false,
}: {
  call: KanbanSettingsCall;
  isMobile?: boolean;
}) {
  // 负载
  const [live, setLive] = useState<LiveLoad>({ effective_limit: 0, running_sessions: 0 });
  const [refreshing, setRefreshing] = useState(false);
  const [refreshError, setRefreshError] = useState<string | null>(null);

  // 默认并发数
  const [defaultMaxTasksDraft, setDefaultMaxTasksDraft] = useState("3");
  const [defaultError, setDefaultError] = useState<string | null>(null);
  const [defaultSaving, setDefaultSaving] = useState(false);

  // 自动合并
  const [autoMerge, setAutoMerge] = useState(false);
  const [autoMergeError, setAutoMergeError] = useState<string | null>(null);
  const [autoMergeSaving, setAutoMergeSaving] = useState(false);

  // 时段规则
  const [savedWindows, setSavedWindows] = useState<EditableWindow[]>([]);
  const [windowsDraft, setWindowsDraft] = useState<EditableWindow[]>([]);
  const [windowsSaving, setWindowsSaving] = useState(false);
  const [windowsError, setWindowsError] = useState<string | null>(null);
  const [windowsToast, setWindowsToast] = useState<string | null>(null);

  // 加载
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  // 译函数叫 `tr`：下面的时段循环里 `t` 已被局部变量占用。
  const { t: tr } = useI18n();

  const touch = isMobile ? "min-h-11" : "";

  const mountedRef = useRef(true);
  const writeQueueRef = useRef<Promise<void>>(Promise.resolve());
  const savedAutoMergeRef = useRef(false);
  const savedDefaultRef = useRef(3);
  const lastRequestedDefaultRef = useRef<number | null>(null);
  const defaultDraftRef = useRef("3");
  const autoMergePendingRef = useRef(0);
  const defaultPendingRef = useRef(0);
  const autoMergeLatestRef = useRef(0);
  const defaultLatestRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  /** 串行执行写入：单个任务失败只影响自己，不阻塞后续排队的写入。 */
  const enqueueWrite = useCallback((run: () => Promise<void>) => {
    const next = writeQueueRef.current.then(run, run).catch(() => {
      // 各任务的错误都在 run 内部就地落成区块错误，这里只兜底保证队尾不 reject。
    });
    writeQueueRef.current = next;
    return next;
  }, []);

  /** 初始加载与失败重试时用服务端整份设置播种三个区块。 */
  const applyFullSettings = useCallback((settings: KanbanConcurrencySettings) => {
    const editableWindows = toEditableWindows(settings.windows);
    setDefaultMaxTasksDraft(String(settings.default_max_tasks));
    defaultDraftRef.current = String(settings.default_max_tasks);
    savedDefaultRef.current = settings.default_max_tasks;
    lastRequestedDefaultRef.current = null;
    setDefaultError(null);
    // 让重新读取之前还在路上的写入回执失效，避免旧值盖回刚读到的服务端设置。
    defaultLatestRef.current += 1;
    setAutoMerge(settings.auto_merge);
    savedAutoMergeRef.current = settings.auto_merge;
    setAutoMergeError(null);
    autoMergeLatestRef.current += 1;
    setWindowsDraft(editableWindows);
    setSavedWindows(editableWindows);
    setWindowsError(null);
    setWindowsToast(null);
    setLive({
      effective_limit: settings.effective_limit,
      running_sessions: settings.running_sessions,
    });
  }, []);

  const load = useCallback(
    async (isCancelled?: () => boolean) => {
      setLoading(true);
      setLoadFailed(false);
      setLoadError(null);
      try {
        const settings = await readKanbanSettings(call);
        if (isCancelled?.()) return;
        applyFullSettings(settings);
      } catch (e) {
        if (isCancelled?.()) return;
        // 读不到服务端设置时绝不能退化成可编辑的空表单：那会让一次保存把真实
        // 时段规则整片抹掉。改为阻断表单，只给重新读取。
        setLoadError(tr("settings.kanban.loadFailed", { message: errText(e) }));
        setLoadFailed(true);
      } finally {
        if (!isCancelled?.()) setLoading(false);
      }
    },
    [applyFullSettings, call],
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
    setRefreshError(null);
    try {
      const settings = await readKanbanSettings(call);
      if (!mountedRef.current) return;
      setLive({
        effective_limit: settings.effective_limit,
        running_sessions: settings.running_sessions,
      });
    } catch (e) {
      if (!mountedRef.current) return;
      setRefreshError(tr("settings.kanban.refreshFailed", { message: errText(e) }));
    } finally {
      if (mountedRef.current) setRefreshing(false);
    }
  };

  const applyLive = (settings: KanbanConcurrencySettings) => {
    setLive({
      effective_limit: settings.effective_limit,
      running_sessions: settings.running_sessions,
    });
  };

  /** 默认并发数：失焦 / 回车时校验并只提交 `{ default_max_tasks }`。 */
  const commitDefaultMaxTasks = () => {
    const parsed = toCount(defaultMaxTasksDraft);
    const problem = validateDefaultMaxTasks(parsed);
    if (problem) {
      setDefaultError(problem);
      return;
    }
    // 与「最新意图值」比较，而不是服务端确认值：写入还在路上时用户改回旧值
    // 仍需排队补一次写，否则回执落地后服务端与输入框会悄悄分叉。
    const effectiveDefault = lastRequestedDefaultRef.current ?? savedDefaultRef.current;
    if (parsed === effectiveDefault) {
      setDefaultError(null);
      return;
    }
    lastRequestedDefaultRef.current = parsed;
    setDefaultError(null);
    defaultPendingRef.current += 1;
    defaultLatestRef.current += 1;
    const ticket = defaultLatestRef.current;
    setDefaultSaving(true);
    void enqueueWrite(async () => {
      try {
        const settings = await writeKanbanSettingsPatch(call, {
          default_max_tasks: parsed,
        });
        if (!mountedRef.current) return;
        savedDefaultRef.current = settings.default_max_tasks;
        if (lastRequestedDefaultRef.current === parsed) lastRequestedDefaultRef.current = null;
        if (ticket === defaultLatestRef.current) {
          // 写还在路上时用户可能已经改了输入框：只在框里仍是本次提交的
          // 那个值时，才用服务端回执回填，避免把正在输入的新值冲掉。
          if (toCount(defaultDraftRef.current) === parsed) {
            setDefaultMaxTasksDraft(String(settings.default_max_tasks));
            defaultDraftRef.current = String(settings.default_max_tasks);
          }
          setDefaultError(null);
        }
        applyLive(settings);
      } catch (e) {
        if (!mountedRef.current) return;
        // 失败保留用户输入，并把去重标记复位，允许原值重试。
        if (lastRequestedDefaultRef.current === parsed) lastRequestedDefaultRef.current = null;
        if (ticket === defaultLatestRef.current) {
          setDefaultError(tr("settings.kanban.saveFailed", { message: errText(e) }));
        }
      } finally {
        defaultPendingRef.current -= 1;
        if (mountedRef.current) setDefaultSaving(defaultPendingRef.current > 0);
      }
    });
  };

  /** 自动合并：点击立即只提交 `{ auto_merge }`，失败回滚到服务端确认值。 */
  const toggleAutoMerge = (next: boolean) => {
    setAutoMerge(next);
    setAutoMergeError(null);
    autoMergePendingRef.current += 1;
    autoMergeLatestRef.current += 1;
    const ticket = autoMergeLatestRef.current;
    setAutoMergeSaving(true);
    void enqueueWrite(async () => {
      try {
        const settings = await writeKanbanSettingsPatch(call, { auto_merge: next });
        if (!mountedRef.current) return;
        savedAutoMergeRef.current = settings.auto_merge;
        if (ticket === autoMergeLatestRef.current) {
          setAutoMerge(settings.auto_merge);
          setAutoMergeError(null);
        }
        applyLive(settings);
      } catch (e) {
        if (!mountedRef.current) return;
        // 只有最新一次点击的回滚与报错才会落屏，避免旧失败盖掉新状态。
        if (ticket === autoMergeLatestRef.current) {
          setAutoMerge(savedAutoMergeRef.current);
          setAutoMergeError(tr("settings.kanban.saveFailed", { message: errText(e) }));
        }
      } finally {
        autoMergePendingRef.current -= 1;
        if (mountedRef.current) setAutoMergeSaving(autoMergePendingRef.current > 0);
      }
    });
  };

  const windowsDirty = useMemo(
    () => JSON.stringify(windowsDraft) !== JSON.stringify(savedWindows),
    [windowsDraft, savedWindows],
  );

  const updateWindow = (index: number, patch: Partial<EditableWindow>) => {
    setWindowsDraft((prev) =>
      prev.map((window, i) => (i === index ? { ...window, ...patch } : window)),
    );
    setWindowsToast(null);
  };

  const toggleDay = (index: number, dayIndex: number) => {
    setWindowsDraft((prev) =>
      prev.map((window, i) => {
        if (i !== index) return window;
        const flags = parseDays(window.days);
        flags[dayIndex] = !flags[dayIndex];
        // 最后一个选中项不允许取消：空星期在服务端是非法状态。
        if (flags.every((day) => !day)) return window;
        return { ...window, days: renderDays(flags) };
      }),
    );
    setWindowsToast(null);
  };

  const moveWindow = (index: number, direction: -1 | 1) => {
    setWindowsDraft((prev) => {
      const target = index + direction;
      if (target < 0 || target >= prev.length) return prev;
      const windows = [...prev];
      const [moved] = windows.splice(index, 1);
      windows.splice(target, 0, moved);
      return windows;
    });
    setWindowsToast(null);
  };

  const removeWindow = (index: number) => {
    setWindowsDraft((prev) => prev.filter((_, i) => i !== index));
    setWindowsToast(null);
  };

  const addWindow = () => {
    setWindowsDraft((prev) => [...prev, { ...NEW_WINDOW }]);
    setWindowsToast(null);
  };

  const saveWindows = () => {
    const payload = toWindowPayloads(windowsDraft);
    const problem = validateKanbanWindows(payload);
    if (problem) {
      setWindowsToast(null);
      setWindowsError(problem);
      return;
    }

    setWindowsError(null);
    setWindowsToast(null);
    setWindowsSaving(true);
    void enqueueWrite(async () => {
      try {
        const settings = await writeKanbanSettingsPatch(call, { windows: payload });
        if (!mountedRef.current) return;
        const next = toEditableWindows(settings.windows);
        setSavedWindows(next);
        setWindowsDraft(next);
        applyLive(settings);
        setWindowsToast(tr("settings.kanban.saved"));
      } catch (e) {
        if (!mountedRef.current) return;
        // 失败时不动草稿：用户刚填的值必须留在屏幕上。
        setWindowsError(tr("settings.kanban.saveFailed", { message: errText(e) }));
      } finally {
        if (mountedRef.current) setWindowsSaving(false);
      }
    });
  };

  if (loading)
    return (
      <SettingsPageContainer dataPage="kanban">
        <p className="text-sm text-fg-muted">{tr("settings.kanban.loading")}</p>
      </SettingsPageContainer>
    );

  if (loadFailed) {
    return (
      <SettingsPageContainer dataPage="kanban">
        <SettingsSection
          title={tr("settings.kanban.live.title")}
          bodyClassName="space-y-3 px-4 py-3.5"
        >
          <SettingsBanner tone="danger" role="alert">
            {loadError ?? tr("settings.kanban.loadFailedFallback")}
          </SettingsBanner>
          <button
            type="button"
            onClick={() => void load()}
            className={`${SETTINGS_BTN_SECONDARY} ${touch}`}
          >
            {tr("settings.kanban.reload")}
          </button>
        </SettingsSection>
      </SettingsPageContainer>
    );
  }

  return (
    <SettingsPageContainer dataPage="kanban">
      <SettingsSection
        dataSection="kanban-live"
        title={tr("settings.kanban.live.title")}
        description={tr("settings.kanban.live.hint")}
        action={
          <button
            type="button"
            onClick={() => void refresh()}
            disabled={refreshing}
            className={`${SETTINGS_BTN_SECONDARY} ${touch}`}
          >
            {tr("settings.kanban.refresh")}
          </button>
        }
        bodyClassName="space-y-3 px-4 py-3.5"
      >
        {/* 两个 KPI 排成等宽双列：数字本身是这一页唯一要「一眼读出」的信息。 */}
        <div className="grid grid-cols-2 gap-3">
          <div className="rounded-lg border border-line bg-panel/60 px-3 py-2.5">
            <div className="text-xs text-fg-muted">
              {tr("settings.kanban.live.effective")}
            </div>
            <div
              className="mt-1 text-2xl font-medium tabular-nums text-fg"
              data-testid="kanban-effective-limit"
            >
              {live.effective_limit}
            </div>
          </div>
          <div className="rounded-lg border border-line bg-panel/60 px-3 py-2.5">
            <div className="text-xs text-fg-muted">
              {tr("settings.kanban.live.running")}
            </div>
            <div
              className="mt-1 text-2xl font-medium tabular-nums text-fg"
              data-testid="kanban-running-sessions"
            >
              {live.running_sessions}
            </div>
          </div>
        </div>
        {refreshError && (
          <SettingsBanner tone="danger" role="alert">
            {refreshError}
          </SettingsBanner>
        )}
      </SettingsSection>

      <SettingsSection
        dataSection="kanban-default"
        title={tr("settings.kanban.default.title")}
        description={tr("settings.kanban.default.hint")}
        ariaBusy={defaultSaving}
        bodyClassName="space-y-3 px-4 py-3.5"
      >
        <div className="w-32">
          <input
            type="number"
            aria-label={tr("settings.kanban.default.aria")}
            min={0}
            max={65535}
            step={1}
            value={defaultMaxTasksDraft}
            onChange={(e) => {
              setDefaultMaxTasksDraft(e.target.value);
              defaultDraftRef.current = e.target.value;
              setDefaultError(null);
            }}
            onBlur={() => commitDefaultMaxTasks()}
            onKeyDown={(e) => {
              if (e.key === "Enter") commitDefaultMaxTasks();
            }}
            className={`${SETTINGS_INPUT_CLASS} ${touch}`}
          />
        </div>
        {defaultError && (
          <SettingsBanner tone="danger" role="alert">
            {defaultError}
          </SettingsBanner>
        )}
      </SettingsSection>

      <SettingsSection
        dataSection="kanban-auto-merge"
        title={tr("settings.kanban.autoMerge.title")}
        description={tr("settings.kanban.autoMerge.hint")}
        ariaBusy={autoMergeSaving}
        bodyClassName="space-y-3 px-4 py-3.5"
      >
        <label className="flex w-fit cursor-pointer select-none items-center gap-2 text-sm text-fg">
          <Checkbox
            aria-label={tr("settings.kanban.autoMerge.label")}
            checked={autoMerge}
            touchTarget={isMobile}
            onChange={(next) => toggleAutoMerge(next)}
          />
          {tr("settings.kanban.autoMerge.label")}
        </label>
        {autoMergeError && (
          <SettingsBanner tone="danger" role="alert">
            {autoMergeError}
          </SettingsBanner>
        )}
      </SettingsSection>

      <SettingsSection
        dataSection="kanban-windows"
        title={tr("settings.kanban.windows.title")}
        description={tr("settings.kanban.windows.hint")}
        bodyClassName="divide-y divide-line"
      >
        {windowsDraft.map((window, index) => {
          const flags = parseDays(window.days);
          const n = index + 1;
          return (
            <div key={index} className="space-y-3 px-4 py-3.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="text-sm font-medium text-fg">
                  {tr("settings.kanban.window.title", { n })}
                </span>
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    aria-label={tr("settings.kanban.window.moveUp", { n })}
                    disabled={index === 0}
                    onClick={() => moveWindow(index, -1)}
                    className={`${SETTINGS_BTN_SECONDARY} disabled:opacity-40 ${touch}`}
                  >
                    {tr("settings.kanban.moveUp")}
                  </button>
                  <button
                    type="button"
                    aria-label={tr("settings.kanban.window.moveDown", { n })}
                    disabled={index === windowsDraft.length - 1}
                    onClick={() => moveWindow(index, 1)}
                    className={`${SETTINGS_BTN_SECONDARY} disabled:opacity-40 ${touch}`}
                  >
                    {tr("settings.kanban.moveDown")}
                  </button>
                  <button
                    type="button"
                    aria-label={tr("settings.kanban.window.remove", { n })}
                    onClick={() => removeWindow(index)}
                    className={`${SETTINGS_BTN_DANGER} ${touch}`}
                  >
                    {tr("common.delete")}
                  </button>
                </div>
              </div>

              <div className="flex flex-wrap gap-1">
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
                      className={`rounded-md border px-3 py-1 text-xs transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 ${
                        active
                          ? "border-line-strong bg-raised font-medium text-fg"
                          : "border-line text-fg-muted hover:bg-raised/50 hover:text-fg"
                      } disabled:opacity-50 ${touch}`}
                    >
                      {weekdayLabel(dayIndex)}
                    </button>
                  );
                })}
              </div>

              <div className="flex flex-wrap items-center gap-3">
                <label className="flex cursor-pointer select-none items-center gap-2 text-xs text-fg-muted">
                  <Checkbox
                    aria-label={tr("settings.kanban.window.allDayAria", { n })}
                    checked={window.all_day}
                    touchTarget={isMobile}
                    onChange={(next) => updateWindow(index, { all_day: next })}
                  />
                  {tr("settings.kanban.allDay")}
                </label>

                <div className="w-24">
                  <input
                    type="text"
                    inputMode="numeric"
                    aria-label={tr("settings.kanban.window.startAria", { n })}
                    placeholder="00:00"
                    value={window.start}
                    disabled={window.all_day}
                    onChange={(e) => updateWindow(index, { start: e.target.value })}
                    className={`${SETTINGS_INPUT_CLASS} ${touch}`}
                  />
                </div>
                <span className="text-xs text-fg-faint">
                  {tr("settings.kanban.timeRangeSeparator")}
                </span>
                <div className="w-24">
                  <input
                    type="text"
                    inputMode="numeric"
                    aria-label={tr("settings.kanban.window.endAria", { n })}
                    placeholder="24:00"
                    value={window.end}
                    disabled={window.all_day}
                    onChange={(e) => updateWindow(index, { end: e.target.value })}
                    className={`${SETTINGS_INPUT_CLASS} ${touch}`}
                  />
                </div>

                <label className="flex items-center gap-2 text-xs text-fg-muted">
                  {tr("settings.kanban.maxTasks")}
                  <span className="w-24">
                    <input
                      type="number"
                      aria-label={tr("settings.kanban.window.maxAria", { n })}
                      min={0}
                      max={65535}
                      step={1}
                      value={window.max_tasks}
                      onChange={(e) => updateWindow(index, { max_tasks: e.target.value })}
                      className={`${SETTINGS_INPUT_CLASS} ${touch}`}
                    />
                  </span>
                </label>
              </div>
            </div>
          );
        })}

        <div className="flex flex-wrap items-center gap-3 px-4 py-3.5">
          <button
            type="button"
            onClick={addWindow}
            className={`${SETTINGS_BTN_SECONDARY} ${touch}`}
          >
            {tr("settings.kanban.addWindow")}
          </button>
          <button
            type="button"
            onClick={saveWindows}
            disabled={windowsSaving || !windowsDirty}
            className={`${SETTINGS_BTN_PRIMARY} ${touch}`}
          >
            {windowsSaving ? tr("settings.kanban.saving") : tr("settings.kanban.save")}
          </button>
          {windowsToast && (
            <span role="status" className="text-xs text-fg-muted">
              {windowsToast}
            </span>
          )}
        </div>

        {windowsError && (
          <div className="px-4 py-3.5">
            <SettingsBanner tone="danger" role="alert">
              {windowsError}
            </SettingsBanner>
          </div>
        )}
      </SettingsSection>
    </SettingsPageContainer>
  );
}
