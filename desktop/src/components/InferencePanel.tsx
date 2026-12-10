/**
 * 推理速度遥测面板（实验特性）。
 *
 * 纯展示组件：所有状态都来自 `InferenceTelemetryStore` 生成的
 * `ThreadTelemetrySnapshot`，本组件只负责渲染，不持有任何遥测状态，也不落盘。
 *
 * 版式与 `ProcessDetail` / `ThreadDetailPanel` 一致：窄侧栏、`text-xs`、
 * `font-mono` 读数、`bg-panel` / `text-fg-muted` 语义色 token。演示态只是放大
 * 同一套信息，不另起一套设计。
 */
import { useEffect, useMemo, useRef } from "react";
import { useI18n, type MessageKey } from "../lib/i18n";
import { useStickToBottom } from "../lib/useStickToBottom";
import type { ThreadTelemetrySnapshot, WaterfallChannel } from "../lib/inferenceTelemetry";
import { RollingNumber } from "./RollingNumber";

/** 日常波形高度（px）；演示态加高到 `DEMO_CHART_HEIGHT`。 */
const CHART_HEIGHT = 64;
const DEMO_CHART_HEIGHT = 120;
/** 波形左右内边距，避免结算圆点被裁掉。 */
const CHART_PAD_X = 4;
const CHART_PAD_Y = 6;

/** 三通道的左边线语义色：解码=成功绿、思考=信息蓝、正文=前景灰。 */
const CHANNEL_BORDER: Record<WaterfallChannel, string> = {
  decode: "border-l-trace-success",
  reasoning: "border-l-trace-info",
  text: "border-l-line-strong",
};

/** 把数值归一化为一个有限的非负数，避免 NaN / Infinity / 负数进入 SVG 属性与宽度。 */
function safe(n: number): number {
  return Number.isFinite(n) ? Math.max(0, n) : 0;
}

/**
 * 供辅助技术读取的原始速率文本。
 *
 * `RollingNumber` 是纯视觉组件：它渲染 0-9 数字带并整体 `aria-hidden`，读屏器
 * 拿不到真实数值。给容器补一个 `aria-label`，既是无障碍修正，也给测试一个稳定
 * 的断言点（不必去数数字带里的字符）。
 */
function formatRate(value: number): string {
  return value < 10 ? value.toFixed(1) : String(Math.round(value));
}

function formatMs(ms: number): string {
  const v = safe(ms);
  if (v >= 10000) return `${Math.round(v / 1000)}s`;
  if (v >= 1000) return `${(v / 1000).toFixed(1)}s`;
  return `${Math.round(v)}ms`;
}

/** 三段占比的标签固定用毫秒，便于横向对比（不折算成秒）。 */
function formatMsExact(ms: number): string {
  return `${Math.round(safe(ms))}ms`;
}

/**
 * 速率读数：有值走 `RollingNumber`，无值走「待测」文案。
 *
 * `RollingNumber` 的契约是「先放大成整数，再用 `fractionDigits` 定位小数点」，
 * 所以 `5.3 tok/s` 必须传 `value={53} fractionDigits={1}`；直接传 `5` 会渲染成
 * `0.5`（`splitDigits` 对 `5` 只取一位整数）。
 *
 * 速率为空时**不渲染 `--`**，也不渲染 `tok/s` 单位：一个「待测」比两根横线更
 * 像"还没量到"，也不会让读数行看起来像坏掉了。`aria-label` 与可见文案同源。
 */
function RateReadout({
  rate,
  usageKey,
  sizeClass,
  unitClass,
  testId,
}: {
  rate: number | null;
  usageKey: string | null;
  sizeClass: string;
  unitClass: string;
  testId: string;
}) {
  const { t } = useI18n();
  // 速率不会是负数；万一出现，显示与 aria 必须同源，都按 0 处理。
  // 非有限值（NaN / Infinity）与 `null` 走同一条「待测」路径：否则 aria 说有值
  // 而 `RollingNumber` 会收到 `NaN`，两者自相矛盾。
  const value = rate == null || !Number.isFinite(rate) ? null : Math.max(0, rate);

  if (value == null) {
    return (
      <div
        data-testid={testId}
        aria-label={t("inference.measuring")}
        className={`flex items-baseline gap-1 font-mono ${sizeClass} text-fg`}
      >
        <span className="text-xs font-sans text-fg-faint">{t("inference.measuring")}</span>
      </div>
    );
  }

  const fractionDigits = value < 10 ? 1 : 0;
  const scaled = Math.round(value * 10 ** fractionDigits);

  return (
    <div
      data-testid={testId}
      aria-label={`${formatRate(value)} ${t("inference.tokPerSec")}`}
      className={`flex items-baseline gap-1 font-mono ${sizeClass} text-fg`}
    >
      <RollingNumber value={scaled} usageKey={usageKey} fractionDigits={fractionDigits} />
      <span className={`${unitClass} text-fg-subtle`}>{t("inference.tokPerSec")}</span>
    </div>
  );
}

/**
 * 核心读数区下方的紧凑元信息行：输出 tokens 与纯推理耗时。
 *
 * TTFT 已在 Prefill 列下方展示，这里不重复。`~est` 紧跟 token 数（它修饰的
 * 正是这个数），而不是挂在顶栏模型名旁边。
 *
 * 两项都没有值时整行不渲染：没有数字时留一串 `--` 只是噪声。同理，
 * 缺 token 数就不渲染 token 项、耗时为 0 就不渲染耗时项。
 */
function MetaRow({ snapshot }: { snapshot: ThreadTelemetrySnapshot }) {
  const { t } = useI18n();

  const hasTokens = snapshot.lastOutputTokens != null || snapshot.lastEstimated;
  const hasDuration = snapshot.decodeMs > 0;
  if (!hasTokens && !hasDuration) return null;

  return (
    <div
      data-testid="inference-meta"
      className="flex flex-wrap items-baseline gap-x-3 gap-y-0.5 text-[10px] text-fg-subtle"
    >
      {hasTokens && (
        <span className="inline-flex items-baseline gap-1">
          <span className="uppercase tracking-wide">{t("inference.outputTokens")}</span>
          {snapshot.lastOutputTokens != null && (
            <span
              data-testid="inference-output-tokens"
              className="font-mono text-[11px] text-fg-muted"
            >
              {String(snapshot.lastOutputTokens)}
            </span>
          )}
          {snapshot.lastEstimated && (
            <span
              data-testid="inference-estimated"
              title={t("inference.estimatedHint")}
              className="rounded bg-raised px-1 py-0.5 font-mono text-[10px] text-trace-warning"
            >
              {t("inference.estimated")}
            </span>
          )}
        </span>
      )}
      {hasDuration && (
        <span className="inline-flex items-baseline gap-1">
          <span className="uppercase tracking-wide">{t("inference.pureInference")}</span>
          <span
            data-testid="inference-decode-ms"
            className="font-mono text-[11px] text-fg-muted"
          >
            {formatMs(snapshot.decodeMs)}
          </span>
        </span>
      )}
    </div>
  );
}

/** 三色比例条。总时长为 0 时等分渲染（而不是产生 `NaN%` 宽度）。 */
function ProportionBar({
  prefillMs,
  decodeMs,
  toolMs,
}: {
  prefillMs: number;
  decodeMs: number;
  toolMs: number;
}) {
  const { t } = useI18n();
  const segments: Array<{
    key: "prefill" | "decode" | "tool";
    ms: number;
    bar: string;
    label: MessageKey;
  }> = [
    { key: "prefill", ms: safe(prefillMs), bar: "bg-trace-info", label: "inference.prefill" },
    { key: "decode", ms: safe(decodeMs), bar: "bg-trace-success", label: "inference.decode" },
    { key: "tool", ms: safe(toolMs), bar: "bg-trace-warning", label: "inference.tool" },
  ];

  const total = segments.reduce((sum, seg) => sum + seg.ms, 0);
  const hasTotal = total > 0;

  return (
    <div className="space-y-1">
      <div className="flex h-1.5 w-full overflow-hidden rounded-full bg-raised">
        {segments.map((seg) => {
          const width = hasTotal ? `${(seg.ms / total) * 100}%` : "33.333%";
          return (
            <div
              key={seg.key}
              className={`h-full ${seg.bar}`}
              style={{ width }}
              aria-hidden="true"
            />
          );
        })}
      </div>
      <div className="flex flex-wrap gap-x-3 gap-y-0.5 text-[10px] text-fg-subtle">
        {segments.map((seg) => (
          <span key={seg.key} className="inline-flex items-center gap-1" data-testid={`seg-${seg.key}`}>
            <span className={`inline-block size-1.5 rounded-full ${seg.bar}`} aria-hidden="true" />
            <span>{t(seg.label)}</span>
            <span className="font-mono text-fg-muted">{formatMsExact(seg.ms)}</span>
          </span>
        ))}
      </div>
    </div>
  );
}

/**
 * 吞吐波形：纯 `<svg>` 折线 + 结算圆点。纵向按本批采样的最大值归一化；
 * 采样为空时退化为一条基线，不产生 `NaN` 坐标。
 */
function ThroughputWave({
  samples,
  height,
}: {
  samples: ThreadTelemetrySnapshot["samples"];
  height: number;
}) {
  const width = 240;
  const { t } = useI18n();

  const { points, settled } = useMemo(() => {
    const n = samples.length;
    if (n === 0) {
      return { points: `${CHART_PAD_X},${height - CHART_PAD_Y} ${width - CHART_PAD_X},${height - CHART_PAD_Y}`, settled: [] as Array<{ x: number; y: number }> };
    }
    const peak = samples.reduce((max, s) => Math.max(max, safe(s.tokPerSec)), 0);
    const denom = peak > 0 ? peak : 1;
    const usableW = width - CHART_PAD_X * 2;
    const usableH = height - CHART_PAD_Y * 2;
    const xAt = (i: number) => (n === 1 ? CHART_PAD_X + usableW / 2 : CHART_PAD_X + (i / (n - 1)) * usableW);
    const yAt = (tokPerSec: number) => CHART_PAD_Y + usableH - (safe(tokPerSec) / denom) * usableH;

    const pts = samples.map((s, i) => `${xAt(i).toFixed(1)},${yAt(s.tokPerSec).toFixed(1)}`);
    const dots = samples
      .map((s, i) => ({ s, i }))
      .filter(({ s }) => s.settled)
      .map(({ s, i }) => ({ x: xAt(i), y: yAt(s.tokPerSec) }));
    return { points: pts.join(" "), settled: dots };
  }, [samples, height]);

  return (
    <svg
      data-testid="inference-wave"
      role="img"
      aria-label={t("inference.waveAria")}
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      className="w-full text-trace-success"
      preserveAspectRatio="none"
    >
      <polyline
        fill="none"
        stroke="currentColor"
        strokeWidth={1.5}
        strokeLinejoin="round"
        strokeLinecap="round"
        points={points}
        vectorEffect="non-scaling-stroke"
      />
      {settled.map((dot, index) => (
        <circle
          key={index}
          cx={dot.x}
          cy={dot.y}
          r={2}
          className="fill-trace-success"
        />
      ))}
    </svg>
  );
}

/**
 * 瀑布流容器。
 *
 * 必须单独成组件：滚动容器只在 `hasData` 为真时才渲染，而
 * `useStickToBottom` 在自己挂载时的 `useEffect(..., [])` 里绑定 `scroll` 监听与
 * `ResizeObserver`。若在 `InferencePanel` 顶层调用它，从空态切到有数据态时
 * 那次 effect 早已跑过且当时 `ref.current === null`，监听永远绑不上。
 */
function WaterfallStream({
  waterfall,
}: {
  waterfall: ThreadTelemetrySnapshot["waterfall"];
}) {
  const { t } = useI18n();
  const { ref, scrollToBottom, followIfAtBottom } = useStickToBottom();
  const didMountRef = useRef(false);
  const lastLine = waterfall.length > 0 ? waterfall[waterfall.length - 1] : null;
  const lastLineId = lastLine?.id ?? null;
  const lastLineLen = lastLine?.text.length ?? 0;

  // 默认贴底；流式新增行或同行追加折行时，仅在用户未向上浏览时继续贴底。
  useEffect(() => {
    if (!didMountRef.current) {
      didMountRef.current = true;
      scrollToBottom();
      return;
    }
    followIfAtBottom();
  }, [waterfall.length, lastLineId, lastLineLen, scrollToBottom, followIfAtBottom]);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-1">
      <div className="text-[10px] uppercase tracking-wide text-fg-subtle">
        {t("inference.waterfall")}
      </div>
      <div
        ref={ref}
        data-testid="inference-waterfall"
        className="min-h-0 flex-1 overflow-y-auto rounded-md bg-surface/70 p-1 font-mono text-[10px] leading-4 text-fg-muted"
      >
        {waterfall.length === 0 ? (
          <div className="px-1 py-0.5 text-fg-faint">{t("inference.emptyHint")}</div>
        ) : (
          waterfall.map((line) => (
            <div
              key={line.id}
              data-channel={line.channel}
              className={`whitespace-pre-wrap break-all border-l-2 py-0.5 pl-2 ${CHANNEL_BORDER[line.channel]}`}
            >
              {line.text}
            </div>
          ))
        )}
      </div>
    </div>
  );
}

/**
 * 核心读数区的一列：标题 + 速率 + 可选的 TTFT。
 *
 * Prefill 与 Decode 共用这一份版式，天然保证两列左右对齐、读数同一口径；
 * 演示态只是换字号与卡片的底色/内边距，不另起一套结构。
 */
function RateColumn({
  label,
  testId,
  rate,
  usageKey,
  sizeClass,
  unitClass,
  ttftMs,
  ttftClass,
  cardClass,
}: {
  label: string;
  testId: string;
  rate: number | null;
  usageKey: string | null;
  sizeClass: string;
  unitClass: string;
  ttftMs: number | null;
  ttftClass: string;
  cardClass: string;
}) {
  const { t } = useI18n();
  return (
    <div className={cardClass}>
      <div className="text-[10px] uppercase tracking-wide text-fg-subtle">{label}</div>
      <RateReadout
        testId={testId}
        rate={rate}
        usageKey={usageKey}
        sizeClass={sizeClass}
        unitClass={unitClass}
      />
      {/* TTFT 是 Prefill 阶段的副信息，挂在 Prefill 列下；没有值就整行不渲染。 */}
      {ttftMs != null && Number.isFinite(ttftMs) && (
        <div className="mt-0.5 flex items-baseline gap-1">
          <span className="text-[10px] uppercase tracking-wide text-fg-subtle">
            {t("inference.ttft")}
          </span>
          <span data-testid="inference-ttft" className={`font-mono text-fg-muted ${ttftClass}`}>
            {formatMs(ttftMs)}
          </span>
        </div>
      )}
    </div>
  );
}

export function InferencePanel({
  snapshot,
  demoMode,
  onToggleDemoMode,
}: {
  snapshot: ThreadTelemetrySnapshot;
  demoMode: boolean;
  onToggleDemoMode: () => void;
}) {
  const { t } = useI18n();

  // 「有没有东西可展示」按会话累计的读数判定：只要本会话测出过速率、有模型名、
  // 或已有波形/瀑布，就不再是空态。与具体回合无关——新回合等待期间仍显示上次读数。
  const hasData =
    snapshot.model != null ||
    snapshot.prefillTokPerSec != null ||
    snapshot.decodeTokPerSec != null ||
    snapshot.liveTokPerSec != null ||
    snapshot.turnAvgTokPerSec != null ||
    snapshot.waterfall.length > 0;

  // 右列：日常展示当前 Decode 速度；演示态展示峰值，尚未结算时退回当前速度。
  const decodeRate = demoMode
    ? (snapshot.peakTokPerSec ?? snapshot.decodeTokPerSec)
    : snapshot.decodeTokPerSec;

  const chartHeight = demoMode ? DEMO_CHART_HEIGHT : CHART_HEIGHT;

  return (
    <div
      data-testid="inference-panel"
      aria-label={t("inference.chartAria")}
      className="flex h-full min-h-0 flex-col gap-3 overflow-hidden p-3 text-xs text-fg-muted"
    >
      {/* 顶栏：模型名（有才显示）+ 演示开关。不再有来回跳的阶段徽章。 */}
      <div className="flex items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          {snapshot.model != null && (
            <span
              data-testid="inference-model"
              className="truncate font-mono text-[11px] text-fg-subtle"
            >
              {snapshot.model}
            </span>
          )}
        </div>
        <button
          type="button"
          aria-pressed={demoMode}
          onClick={onToggleDemoMode}
          className="shrink-0 rounded-md border border-line px-2 py-0.5 text-[10px] text-fg-subtle hover:border-line-strong hover:text-fg focus:outline-none focus-visible:ring-1 focus-visible:ring-line-strong"
        >
          {demoMode ? t("inference.exitDemoMode") : t("inference.demoMode")}
        </button>
      </div>

      {/* 核心读数区：Prefill 与 Decode 固定两列并列，两种模式同一版式。 */}
      {hasData ? (
        <div className="space-y-1">
          <div className={demoMode ? "grid grid-cols-2 gap-3" : "grid grid-cols-2 gap-2"}>
            <RateColumn
              label={t("inference.prefill")}
              testId="inference-prefill-tokps"
              rate={snapshot.prefillTokPerSec}
              usageKey={snapshot.model}
              sizeClass={demoMode ? "text-2xl" : "text-lg"}
              unitClass={demoMode ? "text-xs" : "text-[11px]"}
              ttftMs={snapshot.lastTtftMs}
              ttftClass={demoMode ? "text-sm" : "text-xs"}
              cardClass={demoMode ? "rounded-md bg-raised/60 px-3 py-2" : "min-w-0"}
            />
            <RateColumn
              label={demoMode ? t("inference.peakTokPerSec") : t("inference.decode")}
              testId={demoMode ? "inference-peak" : "inference-tokps"}
              rate={decodeRate}
              usageKey={snapshot.model}
              sizeClass={demoMode ? "text-2xl" : "text-lg"}
              unitClass={demoMode ? "text-xs" : "text-[11px]"}
              ttftMs={null}
              ttftClass=""
              cardClass={demoMode ? "rounded-md bg-raised/60 px-3 py-2" : "min-w-0"}
            />
          </div>
          <MetaRow snapshot={snapshot} />
        </div>
      ) : (
        <div className="flex flex-1 flex-col items-center justify-center gap-1 text-center">
          <div data-testid="inference-empty-hint" className="text-[11px] text-fg-faint">
            {t("inference.emptyHint")}
          </div>
        </div>
      )}

      {hasData && (
        <>
          {/* 波形 */}
          <div className="rounded-md bg-raised/40 p-1">
            <ThroughputWave samples={snapshot.samples} height={chartHeight} />
          </div>

          {/* 三段占比 */}
          <ProportionBar
            prefillMs={snapshot.prefillMs}
            decodeMs={snapshot.decodeMs}
            toolMs={snapshot.toolMs}
          />

          {/* 瀑布 */}
          <WaterfallStream waterfall={snapshot.waterfall} />
        </>
      )}
    </div>
  );
}
