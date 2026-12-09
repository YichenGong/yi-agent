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
import type {
  InferencePhase,
  ThreadTelemetrySnapshot,
  WaterfallChannel,
} from "../lib/inferenceTelemetry";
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

const PHASE_KEY: Record<InferencePhase, MessageKey> = {
  idle: "inference.phase.idle",
  prefill: "inference.phase.prefill",
  decode: "inference.phase.decode",
  tool: "inference.phase.tool",
};

/** 把数值归一化为一个有限的非负整数，避免 NaN / Infinity 进入 SVG 属性。 */
function safe(n: number): number {
  return Number.isFinite(n) ? n : 0;
}

/**
 * 供辅助技术读取的原始速率文本。
 *
 * `RollingNumber` 是纯视觉组件：它渲染 0-9 数字带并整体 `aria-hidden`，读屏器
 * 拿不到真实数值。给容器补一个 `aria-label`，既是无障碍修正，也给测试一个稳定
 * 的断言点（不必去数数字带里的字符）。
 */
function formatRate(value: number | null): string {
  if (value == null || !Number.isFinite(value)) return "--";
  return value < 10 ? value.toFixed(1) : String(Math.round(value));
}

function formatMs(ms: number): string {
  const v = safe(ms);
  if (v >= 10000) return `${Math.round(v / 1000)}s`;
  if (v >= 1000) return `${(v / 1000).toFixed(1)}s`;
  return `${Math.round(v)}ms`;
}

/**
 * 三色比例条。总时长为 0 时等分渲染（而不是产生 `NaN%` 宽度）。
 */
/** 三段占比的标签固定用毫秒，便于横向对比（不折算成秒）。 */
function formatMsExact(ms: number): string {
  return `${Math.round(safe(ms))}ms`;
}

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
      aria-label="inference.waveAria"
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
  const waterfallRef = useRef<HTMLDivElement>(null);

  // 自动贴底：新行到达后滚到最底，跟着最新的 token 走。
  useEffect(() => {
    const el = waterfallRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [snapshot.waterfall.length]);

  const hasData =
    snapshot.model != null ||
    snapshot.liveTokPerSec != null ||
    snapshot.turnAvgTokPerSec != null ||
    snapshot.waterfall.length > 0;

  // 主读数：演示态优先峰值，日常优先实时速率，最后才是本回合均值。
  const primaryRate = demoMode
    ? (snapshot.peakTokPerSec ?? snapshot.liveTokPerSec ?? snapshot.turnAvgTokPerSec)
    : (snapshot.liveTokPerSec ?? snapshot.turnAvgTokPerSec ?? snapshot.peakTokPerSec);

  const chartHeight = demoMode ? DEMO_CHART_HEIGHT : CHART_HEIGHT;
  const rateText = primaryRate != null ? Math.round(primaryRate) : 0;

  return (
    <div
      data-testid="inference-panel"
      aria-label={t("inference.chartAria")}
      className="flex h-full min-h-0 flex-col gap-3 overflow-hidden p-3 text-xs text-fg-muted"
    >
      {/* 顶栏：模型名 + 阶段徽章 + 演示开关 */}
      <div className="flex items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          <span
            data-testid="inference-phase"
            className="shrink-0 rounded-full bg-raised px-2 py-0.5 text-[10px] font-medium uppercase tracking-wide text-fg-subtle"
          >
            {t(PHASE_KEY[snapshot.phase])}
          </span>
          <span className="truncate font-mono text-[11px] text-fg-subtle">
            {snapshot.model ?? "--"}
          </span>
          {snapshot.lastEstimated && (
            <span
              data-testid="inference-estimated"
              title={t("inference.estimatedHint")}
              className="shrink-0 rounded bg-raised px-1.5 py-0.5 font-mono text-[10px] text-trace-warning"
            >
              {t("inference.estimated")}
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

      {/* 核心读数区 */}
      {hasData ? (
        demoMode ? (
          <div className="grid grid-cols-2 gap-3">
            <div className="rounded-md bg-raised/60 px-3 py-2">
              <div className="text-[10px] uppercase tracking-wide text-fg-subtle">
                {t("inference.peakTokPerSec")}
              </div>
              <div
                data-testid="inference-peak"
                aria-label={`${formatRate(snapshot.peakTokPerSec)} ${t("inference.tokPerSec")}`}
                className="flex items-baseline gap-1 font-mono text-2xl text-fg"
              >
                <RollingNumber value={safe(snapshot.peakTokPerSec ?? 0)} usageKey={snapshot.model} />
                <span className="text-xs text-fg-subtle">{t("inference.tokPerSec")}</span>
              </div>
            </div>
            <div className="rounded-md bg-raised/60 px-3 py-2">
              <div className="text-[10px] uppercase tracking-wide text-fg-subtle">
                {t("inference.ttft")}
              </div>
              <div className="font-mono text-2xl text-fg">
                {snapshot.lastTtftMs != null ? formatMs(snapshot.lastTtftMs) : "--"}
              </div>
            </div>
          </div>
        ) : (
          <div className="flex items-end justify-between gap-2">
            <div>
              <div className="text-[10px] uppercase tracking-wide text-fg-subtle">
                {t("inference.liveTokPerSec")}
              </div>
              <div
                data-testid="inference-tokps"
                aria-label={`${formatRate(primaryRate)} ${t("inference.tokPerSec")}`}
                className="flex items-baseline gap-1 font-mono text-lg text-fg"
              >
                <RollingNumber
                  value={rateText}
                  usageKey={snapshot.model}
                  fractionDigits={primaryRate != null && primaryRate < 10 ? 1 : 0}
                />
                <span className="text-[11px] text-fg-subtle">{t("inference.tokPerSec")}</span>
              </div>
            </div>
            <div className="text-right">
              <div className="text-[10px] uppercase tracking-wide text-fg-subtle">
                {t("inference.ttft")}
              </div>
              <div className="font-mono text-sm text-fg-muted">
                {snapshot.lastTtftMs != null ? formatMs(snapshot.lastTtftMs) : "--"}
              </div>
            </div>
          </div>
        )
      ) : (
        <div className="flex flex-1 flex-col items-center justify-center gap-1 text-center">
          <div className="font-mono text-2xl text-fg-subtle">{t("inference.empty")}</div>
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
          <div className="flex min-h-0 flex-1 flex-col gap-1">
            <div className="text-[10px] uppercase tracking-wide text-fg-subtle">
              {t("inference.waterfall")}
            </div>
            <div
              ref={waterfallRef}
              data-testid="inference-waterfall"
              className="min-h-0 flex-1 overflow-y-auto rounded-md bg-surface/70 p-1 font-mono text-[10px] leading-4 text-fg-muted"
            >
              {snapshot.waterfall.length === 0 ? (
                <div className="px-1 py-0.5 text-fg-faint">{t("inference.emptyHint")}</div>
              ) : (
                snapshot.waterfall.map((line) => (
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
        </>
      )}
    </div>
  );
}
