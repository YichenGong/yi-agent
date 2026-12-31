import { useEffect, useRef, useState, type ReactNode } from "react";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { compact } from "../lib/compactNumber";
import { connectionStatusLabel } from "../lib/connectionStatus";
import { isTauriRuntime } from "../lib/platform";
import { shortenPath } from "../lib/shortenPath";
import { useI18n } from "../lib/i18n";
import type { SubagentTotals, Usage, UsageTotals } from "../lib/protocol";
import { RollingNumber } from "./RollingNumber";
import { UsagePanel } from "./UsagePanel";

/** 千分位。读屏句子用精确数字，不用紧凑写法。 */
function thousands(n: number): string {
  return n.toLocaleString("en-US");
}

/** 一组「数字 + 标签」的折叠态显示。 */
function RollingToken({
  value,
  label,
  usageKey,
}: {
  value: number;
  label: string;
  usageKey?: string | null;
}) {
  const { digits, fractionDigits, unit } = compact(value);
  return (
    <>
      <RollingNumber
        value={Number(digits)}
        usageKey={usageKey}
        fractionDigits={fractionDigits}
        unit={unit}
      />
      <span>{label}</span>
    </>
  );
}

/** 徽章里的速率文本：与 `InferencePanel` 的 `formatRate` 同一口径。 */
function formatRate(value: number): string {
  return value < 10 ? value.toFixed(1) : String(Math.round(value));
}

/** 复制成功确认的停留时长（毫秒）。 */
const COPIED_FEEDBACK_MS = 1500;

/**
 * 状态栏 cwd 的「复制路径 / 在文件管理器中显示」动作。
 *
 * 路径显示的是缩写后的紧凑形式（`~/Documents/…/scratch-proj`），想拿到完整
 * 路径去做别的事只能靠复制；桌面壳里再给一个在资源管理器 / Finder 中定位的
 * 入口。`revealItemInDir` 只在本地 Tauri 桌面壳可用：浏览器 / iOS 不渲染；SSH
 * 会话的 `cwd` 是**远端机器**的路径，本机资源管理器无从打开，同样不渲染。
 */
function CwdActions({ cwd, canReveal }: { cwd: string; canReveal: boolean }) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);
  const resetTimer = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (resetTimer.current !== null) window.clearTimeout(resetTimer.current);
    };
  }, []);

  const copy = () => {
    try {
      void navigator.clipboard?.writeText(cwd).then(
        () => {
          setCopied(true);
          if (resetTimer.current !== null) window.clearTimeout(resetTimer.current);
          resetTimer.current = window.setTimeout(() => setCopied(false), COPIED_FEEDBACK_MS);
        },
        () => {},
      );
    } catch {
      /* 无剪贴板权限/接口：静默放弃，不打断状态栏 */
    }
  };

  const reveal = () => {
    void revealItemInDir(cwd).catch(() => {});
  };

  return (
    <>
      <button
        type="button"
        aria-label={t("status.cwdCopy")}
        title={copied ? t("status.cwdCopied") : t("status.cwdCopy")}
        onClick={copy}
        className="inline-flex shrink-0 cursor-pointer items-center rounded p-0.5 text-fg-subtle opacity-0 transition-opacity group-hover:opacity-100 hover:text-fg focus-visible:opacity-100"
      >
        <svg
          aria-hidden="true"
          viewBox="0 0 16 16"
          width="12"
          height="12"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.3"
        >
          <rect x="5.5" y="5.5" width="8" height="8" rx="1.2" />
          <path d="M10.5 5.5V3.7A1.2 1.2 0 0 0 9.3 2.5H3.7A1.2 1.2 0 0 0 2.5 3.7v5.6a1.2 1.2 0 0 0 1.2 1.2h1.8" />
        </svg>
      </button>
      {canReveal && (
        <button
          type="button"
          aria-label={t("status.cwdReveal")}
          title={t("status.cwdReveal")}
          onClick={reveal}
          className="inline-flex shrink-0 cursor-pointer items-center rounded p-0.5 text-fg-subtle opacity-0 transition-opacity group-hover:opacity-100 hover:text-fg focus-visible:opacity-100"
        >
          <svg
            aria-hidden="true"
            viewBox="0 0 16 16"
            width="12"
            height="12"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.3"
          >
            <path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.6l1.3 1.5h5.1A1.5 1.5 0 0 1 14 6v6a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1z" />
          </svg>
        </button>
      )}
    </>
  );
}

/**
 * 状态栏的极简推理速率徽章（特色功能偏好 `inference_telemetry_enabled`）。
 *
 * `RollingNumber` 的契约是「先放大成整数，再用 `fractionDigits` 定位小数点」，
 * 所以 `5.3 tok/s` 必须传 `value={53} fractionDigits={1}`；直接传 `5` 会渲染成
 * `0.5`。这里复制 `InferencePanel` 的 `RateReadout` 缩放逻辑，两处读数因此始终
 * 是同一个数（同一份快照、同一套换算）。
 *
 * 速率为 `null` / 非有限数时**整个徽章不渲染**：状态栏里一个 `-- tok/s` 既没有
 * 信息量又占位置，还会让人以为读数坏掉了。同会话测出过的速度会由 store 跨回合
 * 保留，所以徽章只在「本会话从未测出有效速率」时缺席。数字带整体 `aria-hidden`，
 * 读数只经 `aria-label` 到达读屏器。
 */
function InferenceBadge({
  tokPerSec,
  active,
  onClick,
}: {
  tokPerSec: number | null;
  active: boolean;
  onClick: () => void;
}) {
  const { t } = useI18n();
  if (tokPerSec == null || !Number.isFinite(tokPerSec)) return null;

  // 速率不会是负数；万一出现，显示与 aria 必须同源，都按 0 处理。
  const value = Math.max(0, tokPerSec);
  const fractionDigits = value < 10 ? 1 : 0;
  const scaled = Math.round(value * 10 ** fractionDigits);

  return (
    <button
      type="button"
      data-testid="inference-badge"
      aria-label={`${formatRate(value)} ${t("inference.tokPerSec")}`}
      onClick={onClick}
      className="inline-flex cursor-pointer items-center gap-1 rounded px-1 font-mono hover:text-fg"
    >
      {/* 活跃脉冲点：一眼区分「正在解码」与「空闲时的结算均速」。 */}
      {active && (
        <span
          data-inference-pulse=""
          aria-hidden="true"
          className="inline-block size-1.5 animate-pulse rounded-full bg-emerald-500"
        />
      )}
      <span aria-hidden="true" className="inline-flex items-baseline gap-0.5">
        <RollingNumber value={scaled} fractionDigits={fractionDigits} />
        <span className="text-fg-subtle">{t("inference.tokPerSec")}</span>
      </span>
    </button>
  );
}

/**
 * 长跑持久模式徽章：`∞ Persistent` / `∞ Sleeping`。
 *
 * 与 `InferenceBadge` 同一「无值即隐藏」约定：调用点传 `null` 时整块不渲染。
 * 休眠态把目标时长与（可选的）原因放进 `title`：徽章本身只有 4 个字符，解释性
 * 信息只能在悬停时出现，但**不能**省——`∞ Sleeping` 不说睡多久，用户没法判断
 * 它是卡住了还是在按计划等。
 */
function PersistentBadge({
  mode,
  seconds,
  reason,
}: {
  mode: "persistent" | "sleeping";
  seconds?: number;
  reason?: string;
}) {
  const { t } = useI18n();
  if (mode === "sleeping") {
    const title =
      reason !== undefined && seconds !== undefined
        ? t("status.sleepingWithReason", { seconds, reason })
        : seconds !== undefined
          ? t("status.sleepingFor", { seconds })
          : reason !== undefined
            ? `${t("status.sleeping")} — ${reason}`
            : t("status.sleeping");
    return (
      <span
        data-testid="persistent-badge"
        data-persistent-mode="sleeping"
        title={title}
        className="inline-flex shrink-0 items-center whitespace-nowrap rounded border border-line-strong bg-raised px-1.5 py-0.5 font-mono text-fg"
      >
        {t("status.sleeping")}
      </span>
    );
  }
  return (
    <span
      data-testid="persistent-badge"
      data-persistent-mode="persistent"
      title={t("status.persistent")}
      className="inline-flex shrink-0 items-center whitespace-nowrap rounded border border-line-strong bg-raised px-1.5 py-0.5 font-mono text-fg"
    >
      {t("status.persistent")}
    </span>
  );
}

export function StatusBar({
  cwd,
  status,
  totals,
  subagentTotals,
  subagentCount,
  fallbackUsage,
  usageId,
  conversationLabel,
  actions,
  onRepair,
  remoteEnvironment = null,
  inferenceBadge = null,
  persistentBadge = null,
}: {
  cwd: string | null;
  status: string;
  /**
   * 会话累计用量（本会话所有 provider 调用之和）。这是折叠态与面板的主体。
   */
  totals: UsageTotals | null;
  /**
   * 本会话所有 subagent 的累计用量。折叠态把它**加进**主会话数字里显示合计，
   * 展开面板则分开显示两组。
   */
  subagentTotals: SubagentTotals;
  /**
   * 本会话的子任务数量，只用于读屏句子（"including subagents, N subagents"）。
   */
  subagentCount: number;
  /**
   * 最后一次调用的快照。仅在 `totals === null`（老服务端）时用来兜底显示，
   * 它代表的是「一轮」而非整个会话，不能冒充累计值。
   */
  fallbackUsage: Usage | null;
  /**
   * 当前会话标识。变化时用量数字直接跳到终值——那是换成另一份数据，
   * 不该从上一个会话的数字滚动过来。
   */
  usageId?: string | null;
  /**
   * 当前会话的标识（`/side · 只读 · /back 返回`），**替换**连接状态的文本位。
   *
   * 旁支没有自己的标题栏（spec §4.1），所以「你现在在哪条会话里」只能借这里
   * 表达：输入框的 placeholder 会被用户正在写的字遮住，状态栏不会被遮。
   * 圆点的颜色仍来自 `status`——它是连接状态，与会话身份是两件事。
   *
   * 断线时**不**替换：此刻「连接中断」比「你在旁支」更重要，且旁支的 `/back`
   * 提示不能顶掉唯一的故障说明。
   */
  conversationLabel?: string | null;
  /**
   * 追加在右端的控件（用量之后）。给「重新打开某个可收起面板」这类常驻入口用：
   * 入口若跟着面板一起收起，就再也没有东西能把它打开。
   */
  actions?: ReactNode;
  /**
   * 手机端「重新配对」入口；**只在传入时渲染**。
   *
   * 由宿主按连接状态决定是否传入（远程客户端且未连接）。做成状态栏自己的语义
   * 而不是塞进通用的 `actions`：它的可见性由连接状态决定，与状态栏的职责同源
   * ——状态显示在哪，从该状态脱困的入口就在哪。
   */
  onRepair?: () => void;
  /**
   * 当前正在一台 SSH 服务器上工作时的环境徽章（`{ label, host }`）。
   *
   * 远端会话与本机会话长得一模一样，状态栏是唯一常驻的连接位置：不在这里
   * 标一句「SSH: 构建机 (dev@box)」，用户会把一条在本机跑的命令当成在远端跑，
   * 或反过来。缺省 `null` 即不渲染——本地会话的渲染逐像素不变。
   */
  remoteEnvironment?: { label: string; host: string } | null;
  /**
   * 实时推理速率徽章（特色功能偏好 `inference_telemetry_enabled`）。
   *
   * 只有宿主在偏好打开且拿到快照时才传入；缺省 / `null` 一律不渲染，开关关闭时
   * 状态栏因此逐像素不变。点击等于「打开详情栏并落到推理 Tab」。
   */
  inferenceBadge?: { tokPerSec: number | null; active: boolean; onClick: () => void } | null;
  /**
   * 长跑持久模式徽章（特色功能 `persistent_mode` + 会话级 `/persistent`）。
   *
   * 与 `InferenceBadge` 同一约定：缺省 / `null` 一律不渲染，未开持久模式的会话
   * 状态栏因此逐像素不变。宿主只在「当前是活动根会话、且它开着持久模式或正在
   * 休眠」时传入：旁支没有自己的持久模式，拿父会话的徽章会指认错对象。
   *
   * - `mode: "sleeping"`：休眠中，显示 `∞ Sleeping`，tooltip 带目标时长与原因。
   * - `mode: "persistent"`：已开启且未休眠，显示 `∞ Persistent`。
   */
  persistentBadge?:
    | { mode: "persistent" | "sleeping"; seconds?: number; reason?: string }
    | null;
}) {
  const { t } = useI18n();
  const connected = status === "connected";
  const [showUsage, setShowUsage] = useState(false);
  // 有累计值就只显示累计值；没有才退回快照（老服务端）。
  const shown: UsageTotals | null =
    totals ??
    (fallbackUsage
      ? {
          input: fallbackUsage.input,
          output: fallbackUsage.output,
          cacheRead: fallbackUsage.cacheRead,
          cacheWrite: fallbackUsage.cacheWrite,
        }
      : null);
  const model = fallbackUsage?.model ?? null;
  // 「有没有 subagent」看用量而不是看数量：一个跑完但没烧 token 的子任务不该让
  // 折叠态改口径。数量只影响读屏句子里那句 "N subagents"。
  const hasSubagents =
    subagentTotals.input + subagentTotals.output + subagentTotals.cacheRead > 0;
  // 折叠态展示的是合计：主会话 + 本会话所有 subagent。cacheWrite 不参与——
  // subagent 的 cache write 不在用户口径内，主会话的自己那份保持原值。
  const combined: UsageTotals | null = shown
    ? {
        input: shown.input + subagentTotals.input,
        output: shown.output + subagentTotals.output,
        cacheRead: shown.cacheRead + subagentTotals.cacheRead,
        cacheWrite: shown.cacheWrite,
      }
    : null;
  return (
    <div className="app-statusbar relative flex h-[var(--app-footer-height)] min-w-0 shrink-0 items-center border-t border-line bg-panel px-2.5 text-xs text-fg-muted @[520px]/main:px-4">
      {/* 裁切只落在这一行：根要留 `relative` 给向上展开的 `<UsagePanel>` 当定位包含块。 */}
      <div className="flex min-w-0 flex-1 items-center gap-2 overflow-hidden @[520px]/main:gap-3">
        <span
          className={`inline-block h-2 w-2 shrink-0 rounded-full ${connected ? "bg-emerald-500" : "bg-red-500"}`}
          title={status}
        />
        {/*
          `title` 留着原始状态：底栏用的是中文说法（`connecting` / `exited` /
          `error: …` 对用户没有意义），排查连接问题时把鼠标放上去仍能看到传输层
          原值，两边各取所需。
        */}
        <span className="shrink-0 whitespace-nowrap text-fg-muted" title={status}>
          {conversationLabel !== undefined && conversationLabel !== null && connected
            ? conversationLabel
            : connectionStatusLabel(status)}
        </span>
        {persistentBadge !== null && <PersistentBadge {...persistentBadge} />}
        {remoteEnvironment !== null && (
          // 醒目但不用告警色：这不是故障，只是「你现在在另一台机器上」。
          // 用强调边框 + 等宽宿主名，扫一眼就能与本地路径区分。
          <span
            className="inline-flex min-w-0 shrink items-center gap-1 whitespace-nowrap rounded border border-line-strong bg-raised px-1.5 py-0.5 font-mono text-fg"
            title={`SSH: ${remoteEnvironment.host}`}
            data-remote-badge={remoteEnvironment.label}
          >
            <span aria-hidden="true">SSH:</span>
            <span className="max-w-40 truncate">{remoteEnvironment.label}</span>
            <span className="hidden max-w-56 truncate text-fg-muted @[560px]/main:inline">
              ({remoteEnvironment.host})
            </span>
          </span>
        )}
        {cwd && (
          <span className="group inline-flex min-w-0 items-center gap-0.5">
            <span className="min-w-0 truncate font-mono" title={cwd}>
              {shortenPath(cwd)}
            </span>
            <CwdActions cwd={cwd} canReveal={isTauriRuntime() && remoteEnvironment === null} />
          </span>
        )}
        <div className="ml-auto flex min-w-0 shrink items-center gap-2 overflow-hidden whitespace-nowrap @[520px]/main:gap-3">
          {inferenceBadge && <InferenceBadge {...inferenceBadge} />}
          {shown && (
            <button
              type="button"
              className="inline-flex cursor-pointer items-center gap-1 font-mono hover:text-fg"
              aria-expanded={showUsage}
              aria-controls="usage-panel"
              aria-label={t("status.usageAria")}
              onClick={() => setShowUsage((v) => !v)}
            >
              {/*
               * 机械数字对读屏没有意义（每一位都是整条 0-9），故整块 `aria-hidden`
               * 并另给一句完整文本：读屏拿到的仍是精确数字。
               */}
              <span className="sr-only">
                {/*
                 * 读屏句子必须与可见数字表达**同一件事**（都是合计），否则读屏用户
                 * 与视觉用户看到的是两个数。没有 subagent 时逐字保持原句。
                 */}
                {combined === null
                  ? ""
                  : !totals
                    ? t("status.sr.fallback", {
                        input: thousands(combined.input),
                        output: thousands(combined.output),
                      })
                    : hasSubagents
                      ? t("status.sr.withSubagents", {
                          input: thousands(combined.input),
                          cacheRead: thousands(combined.cacheRead),
                          output: thousands(combined.output),
                          count: subagentCount,
                        })
                      : t("status.sr.plain", {
                          input: thousands(combined.input),
                          cacheRead: thousands(combined.cacheRead),
                          output: thousands(combined.output),
                        })}
              </span>
              <span aria-hidden="true" className="inline-flex items-center gap-1">
                <RollingToken
                  value={combined!.input}
                  label={t("status.usageIn")}
                  usageKey={usageId}
                />
                <span className="text-fg-muted/60">/</span>
                <RollingToken
                  value={combined!.cacheRead}
                  label={t("status.usageCache")}
                  usageKey={usageId}
                />
                <span className="text-fg-muted/60">/</span>
                <RollingToken
                  value={combined!.output}
                  label={t("status.usageOut")}
                  usageKey={usageId}
                />

              </span>
            </button>
          )}
          {onRepair && (
            <button
              type="button"
              onClick={onRepair}
              className="rounded border border-line-strong px-2 py-0.5 text-fg-muted hover:text-fg"
            >
              {t("status.repair")}
            </button>
          )}
          {actions}
        </div>
      </div>
      {shown && combined && showUsage && (
        <UsagePanel
          totals={shown}
          subagentTotals={subagentTotals}
          hasSubagents={hasSubagents}
          isFallback={totals === null}
          model={model}
        />
      )}
    </div>
  );
}
