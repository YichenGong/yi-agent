import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useI18n } from "../lib/i18n";
import { Checkbox } from "../ui/Checkbox";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { EnvironmentServer } from "../hooks/useRemoteEnvironments";
import type { RpcClient } from "../lib/rpc";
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
  remoteEnabled = false,
  remoteServers = [],
  initialTargetSlot = null,
  getClientForSlot,
  onConnectServer,
  onTargetChange,
}: {
  call: KanbanSettingsCall;
  isMobile?: boolean;
  /** 远端环境闸门：关闭时不渲染目标选择器。 */
  remoteEnabled?: boolean;
  /** 已配置的远程服务器；`remoteEnabled && remoteServers.length > 0` 才出选择器。 */
  remoteServers?: EnvironmentServer[];
  /** 打开时预选的目标槽位（`"local"` 或 server id）。 */
  initialTargetSlot?: Slot | null;
  /** 按槽位取已连接的客户端（未连接返回 null）。 */
  getClientForSlot?: (slot: Slot) => RpcClient | null;
  /** 目标未连接时的一键连接接缝：成功返回新客户端，失败返回 null。 */
  onConnectServer?: (slot: Slot) => Promise<RpcClient | null>;
  /** 用户切换目标时通知宿主，便于再次进入本页时保持选择。 */
  onTargetChange?: (slot: Slot) => void;
}) {
  /**
   * 目标选择器只在远端环境开着且确实有服务器时出现。否则维持旧行为：整页是
   * 本机设置，不渲染任何选择器控件。
   */
  const selectorActive = remoteEnabled && remoteServers.length > 0;
  const [targetSlot, setTargetSlot] = useState<Slot>(() =>
    selectorActive ? (initialTargetSlot ?? LOCAL_SLOT) : LOCAL_SLOT,
  );
  // 一站式连接返回的客户端：注册表可能尚未被宿主同步，直接持有返回值最稳。
  const [connectedClient, setConnectedClient] = useState<{
    slot: Slot;
    client: RpcClient;
  } | null>(null);
  const [connecting, setConnecting] = useState(false);
  const [connectError, setConnectError] = useState<string | null>(null);
  // 连接请求序号：切换目标/重开连接时递增，过期的连接回包一律丢弃。
  const connectSeqRef = useRef(0);
  // 目标世代号：切换目标时递增，在途的旧目标读取与写入回执一律丢弃。
  const targetSeqRef = useRef(0);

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

  // 宿主请求切换目标槽位（例如从远程工作区直接打开看板设置）。
  useEffect(() => {
    setTargetSlot(selectorActive ? (initialTargetSlot ?? LOCAL_SLOT) : LOCAL_SLOT);
  }, [initialTargetSlot, selectorActive]);

  // 服务器被删掉后选择器里不再有该目标：回落到本机，别停在虚空目标上。
  useEffect(() => {
    if (!selectorActive) return;
    if (targetSlot !== LOCAL_SLOT && !remoteServers.some((s) => s.id === targetSlot)) {
      setTargetSlot(LOCAL_SLOT);
      onTargetChange?.(LOCAL_SLOT);
    }
  }, [selectorActive, remoteServers, targetSlot, onTargetChange]);

  // 换目标时清掉编辑态与一次性连接态：草稿只能写回它打开时的那台机器。
  // 世代号在这里递增，使旧目标在途的读取 / 写入回执全部失效。
  useEffect(() => {
    targetSeqRef.current += 1;
    connectSeqRef.current += 1;
    defaultLatestRef.current += 1;
    autoMergeLatestRef.current += 1;
    setConnecting(false);
    setConnectError(null);
    setConnectedClient(null);
    setDefaultError(null);
    setAutoMergeError(null);
    setWindowsError(null);
    setWindowsToast(null);
    setRefreshError(null);
    setRefreshing(false);
    setDefaultSaving(false);
    defaultPendingRef.current = 0;
    setAutoMergeSaving(false);
    autoMergePendingRef.current = 0;
    setWindowsSaving(false);
    setLoading(true);
    setLoadFailed(false);
    setLoadError(null);
    lastRequestedDefaultRef.current = null;
  }, [targetSlot]);

  const selectedRemote =
    selectorActive && targetSlot !== LOCAL_SLOT
      ? (remoteServers.find((s) => s.id === targetSlot) ?? null)
      : null;
  const selectedRemoteInfo = selectedRemote
    ? {
        label: selectedRemote.label?.trim() || selectedRemote.host || selectedRemote.id,
        host: selectedRemote.host,
      }
    : null;

  const activeClient: RpcClient | null = !selectorActive
    ? null
    : targetSlot === LOCAL_SLOT
      ? (getClientForSlot?.(LOCAL_SLOT) ?? null)
      : ((connectedClient && connectedClient.slot === targetSlot ? connectedClient.client : null) ??
        getClientForSlot?.(targetSlot) ??
        null);

  /**
   * 当前目标实际使用的调用接缝：
   * - 选择器未激活：沿用宿主传入的 `call`（旧行为逐字不变）；
   * - 有已连接客户端：请求走那台机器的 client；
   * - 本机：回落到 `call`；
   * - 远端但未连接：`null`，表示不加载、只渲染未连接占位卡片。
   */
  const effectiveCall = useMemo<KanbanSettingsCall | null>(() => {
    if (!selectorActive) return call;
    if (activeClient) {
      return (method, params) => activeClient.request(method, params);
    }
    return targetSlot === LOCAL_SLOT ? call : null;
  }, [selectorActive, activeClient, targetSlot, call]);

  const changeTarget = (slot: Slot) => {
    setTargetSlot(slot);
    onTargetChange?.(slot);
  };

  const connectTarget = async () => {
    if (targetSlot === LOCAL_SLOT || !onConnectServer) return;
    const slot = targetSlot;
    const seq = ++connectSeqRef.current;
    setConnecting(true);
    setConnectError(null);
    try {
      const client = await onConnectServer(slot);
      if (connectSeqRef.current !== seq) return;
      if (client) {
        setConnectedClient({ slot, client });
      } else {
        setConnectError(tr("settings.kanban.remoteConnectFailed"));
      }
    } catch (error) {
      if (connectSeqRef.current !== seq) return;
      const message = (error as { message?: unknown } | null)?.message;
      setConnectError(
        typeof message === "string" && message.length > 0
          ? message
          : tr("settings.kanban.remoteConnectFailed"),
      );
    } finally {
      if (connectSeqRef.current === seq) setConnecting(false);
    }
  };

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
      const targetCall = effectiveCall;
      if (!targetCall) return;
      const targetSeq = targetSeqRef.current;
      setLoading(true);
      setLoadFailed(false);
      setLoadError(null);
      try {
        const settings = await readKanbanSettings(targetCall);
        if (targetSeq !== targetSeqRef.current) return;
        if (isCancelled?.()) return;
        applyFullSettings(settings);
      } catch (e) {
        if (targetSeq !== targetSeqRef.current) return;
        if (isCancelled?.()) return;
        // 读不到服务端设置时绝不能退化成可编辑的空表单：那会让一次保存把真实
        // 时段规则整片抹掉。改为阻断表单，只给重新读取。
        setLoadError(tr("settings.kanban.loadFailed", { message: errText(e) }));
        setLoadFailed(true);
      } finally {
        if (targetSeq === targetSeqRef.current && !isCancelled?.()) setLoading(false);
      }
    },
    // `tr` 在无 Provider 时每次渲染都是新函数，放进来会让加载 effect 自激循环。
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [applyFullSettings, effectiveCall],
  );

  useEffect(() => {
    if (!effectiveCall) return;
    let cancelled = false;
    void load(() => cancelled);
    return () => {
      cancelled = true;
    };
  }, [load, effectiveCall]);

  /** 刷新只更新负载数字；用户还没保存的编辑保持原样。 */
  const refresh = async () => {
    const targetCall = effectiveCall;
    if (!targetCall) return;
    const targetSeq = targetSeqRef.current;
    setRefreshing(true);
    setRefreshError(null);
    try {
      const settings = await readKanbanSettings(targetCall);
      if (!mountedRef.current || targetSeq !== targetSeqRef.current) return;
      setLive({
        effective_limit: settings.effective_limit,
        running_sessions: settings.running_sessions,
      });
    } catch (e) {
      if (!mountedRef.current || targetSeq !== targetSeqRef.current) return;
      setRefreshError(tr("settings.kanban.refreshFailed", { message: errText(e) }));
    } finally {
      if (mountedRef.current && targetSeq === targetSeqRef.current) setRefreshing(false);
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
    const targetCall = effectiveCall;
    if (!targetCall) return;
    const targetSeq = targetSeqRef.current;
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
        const settings = await writeKanbanSettingsPatch(targetCall, {
          default_max_tasks: parsed,
        });
        if (!mountedRef.current || targetSeq !== targetSeqRef.current) return;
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
        if (!mountedRef.current || targetSeq !== targetSeqRef.current) return;
        // 失败保留用户输入，并把去重标记复位，允许原值重试。
        if (lastRequestedDefaultRef.current === parsed) lastRequestedDefaultRef.current = null;
        if (ticket === defaultLatestRef.current) {
          setDefaultError(tr("settings.kanban.saveFailed", { message: errText(e) }));
        }
      } finally {
        if (targetSeq === targetSeqRef.current) {
          defaultPendingRef.current -= 1;
          if (mountedRef.current) setDefaultSaving(defaultPendingRef.current > 0);
        }
      }
    });
  };

  /** 自动合并：点击立即只提交 `{ auto_merge }`，失败回滚到服务端确认值。 */
  const toggleAutoMerge = (next: boolean) => {
    const targetCall = effectiveCall;
    if (!targetCall) return;
    const targetSeq = targetSeqRef.current;
    setAutoMerge(next);
    setAutoMergeError(null);
    autoMergePendingRef.current += 1;
    autoMergeLatestRef.current += 1;
    const ticket = autoMergeLatestRef.current;
    setAutoMergeSaving(true);
    void enqueueWrite(async () => {
      try {
        const settings = await writeKanbanSettingsPatch(targetCall, { auto_merge: next });
        if (!mountedRef.current || targetSeq !== targetSeqRef.current) return;
        savedAutoMergeRef.current = settings.auto_merge;
        if (ticket === autoMergeLatestRef.current) {
          setAutoMerge(settings.auto_merge);
          setAutoMergeError(null);
        }
        applyLive(settings);
      } catch (e) {
        if (!mountedRef.current || targetSeq !== targetSeqRef.current) return;
        // 只有最新一次点击的回滚与报错才会落屏，避免旧失败盖掉新状态。
        if (ticket === autoMergeLatestRef.current) {
          setAutoMerge(savedAutoMergeRef.current);
          setAutoMergeError(tr("settings.kanban.saveFailed", { message: errText(e) }));
        }
      } finally {
        if (targetSeq === targetSeqRef.current) {
          autoMergePendingRef.current -= 1;
          if (mountedRef.current) setAutoMergeSaving(autoMergePendingRef.current > 0);
        }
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
    const targetCall = effectiveCall;
    if (!targetCall) return;
    const targetSeq = targetSeqRef.current;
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
        const settings = await writeKanbanSettingsPatch(targetCall, { windows: payload });
        if (!mountedRef.current || targetSeq !== targetSeqRef.current) return;
        const next = toEditableWindows(settings.windows);
        setSavedWindows(next);
        setWindowsDraft(next);
        applyLive(settings);
        setWindowsToast(tr("settings.kanban.saved"));
      } catch (e) {
        if (!mountedRef.current || targetSeq !== targetSeqRef.current) return;
        // 失败时不动草稿：用户刚填的值必须留在屏幕上。
        setWindowsError(tr("settings.kanban.saveFailed", { message: errText(e) }));
      } finally {
        if (mountedRef.current && targetSeq === targetSeqRef.current) setWindowsSaving(false);
      }
    });
  };

  /** 远端目标的横幅只在真的连着、用着那台服务器的 client 时出现。 */
  const bannerTarget =
    selectorActive && activeClient !== null ? selectedRemoteInfo : null;

  const targetSelector = selectorActive ? (
    <div
      data-kanban-settings-target=""
      role="group"
      aria-label={tr("settings.kanban.target.label")}
      className="mb-4 flex flex-wrap gap-2"
    >
      <button
        type="button"
        aria-pressed={targetSlot === LOCAL_SLOT}
        onClick={() => changeTarget(LOCAL_SLOT)}
        className={`rounded-md border px-3 py-1.5 text-xs ${
          targetSlot === LOCAL_SLOT
            ? "border-line-strong text-fg"
            : "border-line text-fg-muted hover:text-fg"
        } ${touch}`}
      >
        {tr("settings.models.target.local")}
      </button>
      {remoteServers.map((server) => {
        const label = server.label?.trim() || server.host || server.id;
        return (
          <button
            key={server.id}
            type="button"
            aria-pressed={targetSlot === server.id}
            onClick={() => changeTarget(server.id)}
            className={`rounded-md border px-3 py-1.5 text-xs ${
              targetSlot === server.id
                ? "border-line-strong text-fg"
                : "border-line text-fg-muted hover:text-fg"
            } ${touch}`}
          >
            {label}
          </button>
        );
      })}
    </div>
  ) : null;

  const targetBanner =
    bannerTarget !== null ? (
      <div
        data-kanban-target-banner=""
        className="mb-4 rounded-lg border border-line-strong bg-raised px-3 py-2 text-xs text-fg-muted"
      >
        {tr("settings.kanban.targetBanner", {
          label: bannerTarget.label,
          host: bannerTarget.host,
        })}
      </div>
    ) : null;

  if (effectiveCall === null) {
    const label = selectedRemoteInfo?.label ?? targetSlot;
    const host = selectedRemoteInfo?.host ?? "";
    return (
      <section className="p-5">
        {targetSelector}
        <div
          data-kanban-remote-disconnected=""
          role="status"
          className="flex flex-col gap-3 rounded-md border border-line bg-raised/40 px-3.5 py-3 text-xs"
        >
          <p className="text-sm text-fg">
            {tr("settings.kanban.remoteDisconnected", { label, host })}
          </p>
          {connectError !== null && (
            <p role="alert" className="text-xs text-fg">
              {connectError}
            </p>
          )}
          <div>
            <button
              type="button"
              onClick={() => void connectTarget()}
              disabled={connecting || !onConnectServer}
              className={`rounded-md border border-line-strong px-3 py-1.5 text-xs text-fg-muted hover:text-fg disabled:opacity-50 ${touch}`}
            >
              {connecting
                ? tr("settings.kanban.remoteConnecting")
                : tr("settings.kanban.remoteConnectAction")}
            </button>
          </div>
        </div>
      </section>
    );
  }

  if (loading) {
    if (!selectorActive) {
      return (
        <section className="p-5 text-sm text-fg-muted">
          {tr("settings.kanban.loading")}
        </section>
      );
    }
    return (
      <section className="p-5">
        {targetSelector}
        {targetBanner}
        <p className="text-sm text-fg-muted">{tr("settings.kanban.loading")}</p>
      </section>
    );
  }

  if (loadFailed) {
    const failureCard = (
      <div className="rounded-md border border-line bg-panel p-4">
        <p role="alert" className="text-sm text-fg">
          {loadError ?? tr("settings.kanban.loadFailedFallback")}
        </p>
        <button
          type="button"
          onClick={() => void load()}
          className={`mt-3 rounded border border-line-strong px-4 py-1.5 text-sm text-fg ${touch}`}
        >
          {tr("settings.kanban.reload")}
        </button>
      </div>
    );
    if (!selectorActive) {
      return <section className="p-5">{failureCard}</section>;
    }
    return (
      <section className="p-5">
        {targetSelector}
        {targetBanner}
        {failureCard}
      </section>
    );
  }

  return (
    <section className="p-5">
      {targetSelector}
      {targetBanner}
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
        {refreshError && (
          <p role="alert" className="mt-3 text-xs text-fg">
            {refreshError}
          </p>
        )}
      </div>

      <h2 className="mt-8 text-sm font-medium text-fg">
        {tr("settings.kanban.default.title")}
      </h2>
      <div
        className="mt-3 rounded-md border border-line bg-panel p-4"
        aria-busy={defaultSaving}
      >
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
          className={`w-32 rounded border border-line bg-surface px-3 py-1.5 text-sm text-fg ${touch}`}
        />
        <p className="mt-3 text-xs text-fg-subtle">
          {tr("settings.kanban.default.hint")}
        </p>
        {defaultError && (
          <p role="alert" className="mt-3 text-xs text-fg">
            {defaultError}
          </p>
        )}
      </div>

      <h2 className="mt-8 text-sm font-medium text-fg">
        {tr("settings.kanban.autoMerge.title")}
      </h2>
      <div
        className="mt-3 rounded-md border border-line bg-panel p-4"
        aria-busy={autoMergeSaving}
      >
        <label className="flex cursor-pointer select-none items-center gap-2 text-sm text-fg">
          <Checkbox
            aria-label={tr("settings.kanban.autoMerge.label")}
            checked={autoMerge}
            touchTarget={isMobile}
            onChange={(next) => toggleAutoMerge(next)}
          />
          {tr("settings.kanban.autoMerge.label")}
        </label>
        <p className="mt-3 text-xs text-fg-subtle">
          {tr("settings.kanban.autoMerge.hint")}
        </p>
        {autoMergeError && (
          <p role="alert" className="mt-3 text-xs text-fg">
            {autoMergeError}
          </p>
        )}
      </div>

      <h2 className="mt-8 text-sm font-medium text-fg">
        {tr("settings.kanban.windows.title")}
      </h2>
      <p className="mt-2 text-xs text-fg-subtle">
        {tr("settings.kanban.windows.hint")}
      </p>

      <div className="mt-3 flex flex-col gap-3">
        {windowsDraft.map((window, index) => {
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
                    disabled={index === windowsDraft.length - 1}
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
          onClick={saveWindows}
          disabled={windowsSaving || !windowsDirty}
          className={`rounded bg-raised px-4 py-1.5 text-sm text-fg disabled:opacity-50 ${touch}`}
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
        <p role="alert" className="mt-3 text-xs text-fg">
          {windowsError}
        </p>
      )}
    </section>
  );
}
