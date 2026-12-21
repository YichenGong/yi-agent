/**
 * 推理速度遥测面板（设置 → 特色功能偏好 `inference_telemetry_enabled`）。
 *
 * 纯展示组件：所有状态都来自 `InferenceTelemetryStore` 生成的
 * `ThreadTelemetrySnapshot`，本组件只负责渲染，不持有任何遥测状态，也不落盘。
 *
 * 版式与 `ProcessDetail` / `ThreadDetailPanel` 一致：窄侧栏、`text-xs`、
 * `font-mono` 读数、`bg-panel` / `text-fg-muted` 语义色 token。演示态只是放大
 * 同一套信息，不另起一套设计。
 */
import { useEffect, useId, useMemo, useRef, useState } from "react";
import hljs from "highlight.js/lib/core";
import typescript from "highlight.js/lib/languages/typescript";
import javascript from "highlight.js/lib/languages/javascript";
import rust from "highlight.js/lib/languages/rust";
import python from "highlight.js/lib/languages/python";
import json from "highlight.js/lib/languages/json";
import bash from "highlight.js/lib/languages/bash";
import "highlight.js/styles/github-dark.css";
import "../lib/highlight-light.css";
import { useI18n, type MessageKey } from "../lib/i18n";
import { useStickToBottom } from "../lib/useStickToBottom";
import type { ThreadTelemetrySnapshot, WaterfallChannel } from "../lib/inferenceTelemetry";
import { RollingNumber } from "./RollingNumber";

/** 日常波形高度（px）；演示态加高到 `DEMO_CHART_HEIGHT`。 */
const CHART_HEIGHT = 84;
const DEMO_CHART_HEIGHT = 120;
/** 波形默认画布宽度（ResizeObserver 尚未上报或 jsdom 环境时的回退值）与内边距。 */
const CHART_WIDTH = 240;
const CHART_PAD_TOP = 6;
const CHART_PAD_BOTTOM = 6;
/** 折线绘图区左右安全边距（略大于末点半径 2.5px，避免圆点贴边被裁切）。 */
const PLOT_PAD_X = 3;
/** 空采样时使用的退化刻度上限（保证 3 档刻度且不产生 NaN）。 */
const EMPTY_PEAK = 100;

/** 轻量语法高亮：只注册常用语言，仅对 decode 通道的代码行做按行高亮。 */
const HIGHLIGHT_LANGUAGES = [
  "typescript",
  "javascript",
  "rust",
  "python",
  "json",
  "bash",
];
hljs.registerLanguage("typescript", typescript);
hljs.registerLanguage("javascript", javascript);
hljs.registerLanguage("rust", rust);
hljs.registerLanguage("python", python);
hljs.registerLanguage("json", json);
hljs.registerLanguage("bash", bash);

/** 单行高亮结果缓存：按行文本记忆，容量有界（FIFO 淘汰），避免流式追加卡顿。 */
const HIGHLIGHT_CACHE_LIMIT = 500;
const highlightCache = new Map<string, string>();

function highlightDecodeLine(text: string): string {
  const cached = highlightCache.get(text);
  if (cached !== undefined) return cached;
  // hljs 输出会对 HTML 实体做转义，可直接作为 innerHTML 渲染。
  const { value } = hljs.highlightAuto(text, HIGHLIGHT_LANGUAGES);
  if (highlightCache.size >= HIGHLIGHT_CACHE_LIMIT) {
    const oldest = highlightCache.keys().next().value;
    if (oldest !== undefined) highlightCache.delete(oldest);
  }
  highlightCache.set(text, value);
  return value;
}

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
 * 的断言点（不必去数数字带里的字符）。千分位只影响视觉，这里保持无逗号原值。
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

/** Y 轴刻度标签：整数原样，带小数的保留一位。 */
function formatTick(value: number): string {
  if (!Number.isFinite(value)) return "0";
  return Number.isInteger(value) ? String(value) : value.toFixed(1);
}

/**
 * 速率读数：有值走 `RollingNumber`，无值走「待测」文案。
 *
 * `RollingNumber` 的契约是「先放大成整数，再用 `fractionDigits` 定位小数点」，
 * 所以 `5.3 tok/s` 必须传 `value={53} fractionDigits={1}`；直接传 `5` 会渲染成
 * `0.5`（`splitDigits` 对 `5` 只取一位整数）。数值 >= 1000 时视觉上插入千分位
 * 逗号（`groupThousands`），`aria-label` 仍保持无逗号原始数值。
 *
 * 速率为空时**不渲染 `--`**，也不渲染 `tok/s` 单位：一个「待测」比两根横线更
 * 像"还没量到"，也不会让读数行看起来像坏掉了。`aria-label` 与可见文案同源。
 */
function RateReadout({
  rate,
  usageKey,
  sizeClass,
  unitClass,
  colorClass,
  testId,
}: {
  rate: number | null;
  usageKey: string | null;
  sizeClass: string;
  unitClass: string;
  colorClass: string;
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
        <span className="font-sans text-xs text-fg-faint">{t("inference.measuring")}</span>
      </div>
    );
  }

  const fractionDigits = value < 10 ? 1 : 0;
  const scaled = Math.round(value * 10 ** fractionDigits);

  return (
    <div
      data-testid={testId}
      aria-label={`${formatRate(value)} ${t("inference.tokPerSec")}`}
      className={`flex items-baseline gap-1 font-mono font-semibold ${sizeClass} ${colorClass}`}
    >
      <RollingNumber
        value={scaled}
        usageKey={usageKey}
        fractionDigits={fractionDigits}
        groupThousands
      />
      <span className={`font-normal ${unitClass} text-fg-subtle`}>{t("inference.tokPerSec")}</span>
    </div>
  );
}

/**
 * 核心读数区下方的紧凑元信息行：TTFT、输出 tokens 与纯推理耗时三元组。
 *
 * 每项「淡色标签 + 加粗等宽数值」；无有效值时按项隐藏，三项全空时整行不渲染，
 * 绝不出现 `--` 占位。
 */
function MetaRow({ snapshot }: { snapshot: ThreadTelemetrySnapshot }) {
  const { t } = useI18n();

  const ttftMs = snapshot.lastTtftMs;
  const hasTtft = ttftMs != null && Number.isFinite(ttftMs);
  const hasTokens = snapshot.lastOutputTokens != null || snapshot.lastEstimated;
  const hasDuration = snapshot.decodeMs > 0;
  if (!hasTtft && !hasTokens && !hasDuration) return null;

  return (
    <div
      data-testid="inference-meta"
      className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 border-b border-line pb-2.5 text-[10px] text-fg-subtle"
    >
      {ttftMs != null && Number.isFinite(ttftMs) && (
        <span className="inline-flex items-baseline gap-1">
          <span>{t("inference.ttft")}</span>
          <span
            data-testid="inference-ttft"
            className="font-mono text-[11px] font-semibold text-fg-muted"
          >
            {formatMs(ttftMs)}
          </span>
        </span>
      )}
      {hasTokens && (
        <span className="inline-flex items-baseline gap-1">
          <span>{t("inference.outputTokens")}</span>
          {snapshot.lastOutputTokens != null && (
            <span
              data-testid="inference-output-tokens"
              className="font-mono text-[11px] font-semibold text-fg-muted"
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
          <span>{t("inference.pureInference")}</span>
          <span
            data-testid="inference-decode-ms"
            className="font-mono text-[11px] font-semibold text-fg-muted"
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
    { key: "prefill", ms: safe(prefillMs), bar: "bg-inference-prefill", label: "inference.prefill" },
    { key: "decode", ms: safe(decodeMs), bar: "bg-inference-accent", label: "inference.decode" },
    { key: "tool", ms: safe(toolMs), bar: "bg-inference-tool", label: "inference.tool" },
  ];

  const total = segments.reduce((sum, seg) => sum + seg.ms, 0);
  const hasTotal = total > 0;

  return (
    <div className="space-y-1.5">
      <div className="flex h-2 w-full gap-0.5 overflow-hidden rounded-full bg-raised">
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
      <div className="flex flex-wrap items-center justify-between gap-2 text-[10px] text-fg-subtle">
        {segments.map((seg) => (
          <span
            key={seg.key}
            className="inline-flex items-center gap-1"
            data-testid={`seg-${seg.key}`}
          >
            <span className={`inline-block size-1.5 rounded-full ${seg.bar}`} aria-hidden="true" />
            <span>{t(seg.label)}</span>
            <span className="font-mono text-fg-muted">{formatMsExact(seg.ms)}</span>
          </span>
        ))}
      </div>
    </div>
  );
}

type WaveGeometry = {
  ticks: number[];
  gridLines: Array<{ value: number; y: number }>;
  points: string;
  area: string;
  settled: Array<{ x: number; y: number }>;
  latest: { x: number; y: number } | null;
  plotLeft: number;
  plotRight: number;
};

/**
 * 计算波形几何：3 档 Y 轴刻度 + 网格线 + 折线/面积多边形 + 结算/末点圆点。
 *
 * 采样为空或全相同时走退化分支（`[0, peak/2, peak]`），所有坐标都经过 `safe`
 * 与分母保护，不会出现 `NaN`。
 */
function computeWave(
  samples: ThreadTelemetrySnapshot["samples"],
  width: number,
  height: number,
): WaveGeometry {
  const safeWidth = Number.isFinite(width) && width > 0 ? width : CHART_WIDTH;
  const plotLeft = PLOT_PAD_X;
  const plotRight = Math.max(plotLeft + 1, safeWidth - PLOT_PAD_X);
  const usableW = Math.max(1, plotRight - plotLeft);
  const usableH = Math.max(1, height - CHART_PAD_TOP - CHART_PAD_BOTTOM);
  const baseline = height - CHART_PAD_BOTTOM;
  const values = samples.map((s) => safe(s.tokPerSec));
  const n = values.length;
  const max = n > 0 ? Math.max(...values) : EMPTY_PEAK;
  const min = n > 0 ? Math.min(...values) : 0;
  const flat = n === 0 || max === min;
  // 平坦/空采样用退化峰值为刻度上限，避免全零样本产出三档重叠的 `0` 刻度。
  const flatPeak = max > 0 ? max : EMPTY_PEAK;

  // 3 档刻度 [low, mid, high]：空/平坦退化为 [0, peak/2, peak]。
  const tickLow = flat ? 0 : Math.floor(min);
  const tickMid = flat ? flatPeak / 2 : (tickLow + Math.ceil(max)) / 2;
  const tickHigh = flat ? flatPeak : Math.ceil(max);
  const ticks = [tickLow, tickMid, tickHigh];

  // Y 映射域：平坦/空采样留出顶部余量，避免折线贴在画布边缘被裁切。
  const domainLow = flat ? 0 : tickLow;
  const domainHigh = flat ? flatPeak * 1.25 : tickHigh;
  const span = domainHigh - domainLow > 0 ? domainHigh - domainLow : 1;
  const yAt = (value: number) =>
    CHART_PAD_TOP + usableH - ((safe(value) - domainLow) / span) * usableH;

  const gridLines = ticks.map((value) => ({ value, y: yAt(value) }));

  let coords: Array<{ x: number; y: number }> = [];
  if (n > 0) {
    const xAt = (i: number) =>
      n === 1 ? plotLeft + usableW / 2 : plotLeft + (i / (n - 1)) * usableW;
    coords = values.map((value, i) => ({ x: xAt(i), y: yAt(value) }));
  }

  if (coords.length === 0) {
    const points = `${plotLeft.toFixed(1)},${baseline.toFixed(1)} ${plotRight.toFixed(
      1,
    )},${baseline.toFixed(1)}`;
    return {
      ticks,
      gridLines,
      points,
      area: `${plotLeft.toFixed(1)},${baseline.toFixed(1)} ${plotRight.toFixed(
        1,
      )},${baseline.toFixed(1)} ${plotRight.toFixed(1)},${baseline.toFixed(
        1,
      )} ${plotLeft.toFixed(1)},${baseline.toFixed(1)}`,
      settled: [],
      latest: null,
      plotLeft,
      plotRight,
    };
  }

  const linePoints = coords.map((p) => `${p.x.toFixed(1)},${p.y.toFixed(1)}`);
  const areaPoints = [
    `${coords[0].x.toFixed(1)},${baseline.toFixed(1)}`,
    ...linePoints,
    `${coords[coords.length - 1].x.toFixed(1)},${baseline.toFixed(1)}`,
  ];
  const settled = samples
    .map((s, i) => ({ s, i }))
    .filter(({ s }) => s.settled)
    .map(({ i }) => coords[i]);
  const latest = coords[coords.length - 1];

  return {
    ticks,
    gridLines,
    points: linePoints.join(" "),
    area: areaPoints.join(" "),
    settled,
    latest,
    plotLeft,
    plotRight,
  };
}

/**
 * 吞吐波形：Y 轴 3 档刻度 + 水平网格线 + 面积渐变填充折线 + 结算/末点圆点。
 * 采样为空时退化为基线，不产生 `NaN` 坐标。
 */
function ThroughputWave({
  samples,
  height,
}: {
  samples: ThreadTelemetrySnapshot["samples"];
  height: number;
}) {
  const { t } = useI18n();
  const rawId = useId();
  const gradId = `inference-wave-grad-${rawId.replace(/[^a-zA-Z0-9_-]/g, "")}`;
  const plotHostRef = useRef<HTMLDivElement>(null);
  const [plotWidth, setPlotWidth] = useState(CHART_WIDTH);

  useEffect(() => {
    const el = plotHostRef.current;
    if (!el) return;

    const updateWidth = (raw: number) => {
      if (!Number.isFinite(raw) || raw <= 0) return;
      const next = Math.max(1, Math.round(raw));
      setPlotWidth((prev) => (prev === next ? prev : next));
    };

    updateWidth(el.getBoundingClientRect().width);

    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      const entry = entries[entries.length - 1];
      if (!entry) return;
      updateWidth(entry.contentRect.width);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const wave = useMemo(() => computeWave(samples, plotWidth, height), [samples, plotWidth, height]);

  return (
    <div className="flex items-stretch">
      <div
        className="relative w-8 shrink-0 select-none font-mono text-[9px] leading-none text-fg-faint"
        style={{ height }}
      >
        {wave.ticks.map((value, index) => {
          const y = Math.max(5, Math.min(height - 5, wave.gridLines[index].y));
          return (
            <span
              key={index}
              data-testid="inference-wave-tick"
              className="absolute right-1 -translate-y-1/2 tabular-nums"
              style={{ top: `${y}px` }}
            >
              {formatTick(value)}
            </span>
          );
        })}
      </div>
      <div ref={plotHostRef} className="min-w-0 flex-1">
        <svg
          data-testid="inference-wave"
          role="img"
          aria-label={t("inference.waveAria")}
          width={plotWidth}
          height={height}
          viewBox={`0 0 ${plotWidth} ${height}`}
          className="block w-full text-inference-accent"
        >
          <defs>
            <linearGradient id={gradId} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor="var(--inference-wave-top)" />
              <stop offset="100%" stopColor="var(--inference-wave-top)" stopOpacity={0} />
            </linearGradient>
          </defs>
          {wave.gridLines.map((line, index) => (
            <line
              key={index}
              x1={wave.plotLeft}
              x2={wave.plotRight}
              y1={line.y}
              y2={line.y}
              stroke="var(--line)"
              strokeWidth={1}
            />
          ))}
          <polygon data-testid="inference-wave-area" fill={`url(#${gradId})`} points={wave.area} />
          <polyline
            fill="none"
            stroke="currentColor"
            strokeWidth={1.5}
            strokeLinejoin="round"
            strokeLinecap="round"
            points={wave.points}
          />
          {wave.settled.map((dot, index) => (
            <circle
              key={index}
              cx={dot.x}
              cy={dot.y}
              r={2}
              className="fill-inference-accent"
            />
          ))}
          {wave.latest && (
            <circle
              cx={wave.latest.x}
              cy={wave.latest.y}
              r={2.5}
              className="fill-inference-accent"
            />
          )}
        </svg>
      </div>
    </div>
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
  active,
}: {
  waterfall: ThreadTelemetrySnapshot["waterfall"];
  /** 有阶段在进行中：显示 Live 指示灯并高亮最后一行。 */
  active: boolean;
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
    <div className="flex min-h-0 flex-1 flex-col gap-1.5">
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 text-[10px] uppercase tracking-wide text-fg-subtle">
          <svg
            aria-hidden="true"
            viewBox="0 0 16 16"
            className="size-3 shrink-0 fill-none stroke-current"
            strokeWidth={1.5}
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <path d="M6 3 2 8l4 5" />
            <path d="m10 3 4 5-4 5" />
            <path d="m9 2-2 12" />
          </svg>
          <span>{t("inference.waterfall")}</span>
        </div>
        {active && (
          <span
            data-testid="inference-live"
            className="inline-flex items-center gap-1 text-[10px] font-medium normal-case text-inference-accent"
          >
            <span
              aria-hidden="true"
              className="inline-block size-1.5 animate-pulse rounded-full bg-inference-accent"
            />
            {t("inference.live")}
          </span>
        )}
      </div>
      <div
        ref={ref}
        data-testid="inference-waterfall"
        className="min-h-0 flex-1 overflow-y-auto rounded-lg border border-line bg-panel/50 p-1.5 font-mono text-[11px] leading-5 text-fg-muted"
      >
        {waterfall.length === 0 ? (
          <div className="px-1 py-0.5 text-fg-faint">{t("inference.emptyHint")}</div>
        ) : (
          waterfall.map((line, index) => {
            const isActiveLine = active && index === waterfall.length - 1;
            return (
              <div
                key={line.id}
                data-channel={line.channel}
                data-active-line={isActiveLine ? "true" : undefined}
                className={`flex items-start gap-2 whitespace-pre-wrap break-all border-l-2 py-0.5 pl-1.5 ${
                  isActiveLine
                    ? "border-l-inference-accent bg-inference-active-row"
                    : CHANNEL_BORDER[line.channel]
                }`}
              >
                <span
                  data-testid="waterfall-lineno"
                  aria-hidden="true"
                  className="w-7 shrink-0 select-none text-right text-[10px] tabular-nums text-fg-faint"
                >
                  {index + 1}
                </span>
                {line.channel === "decode" ? (
                  <span
                    className="min-w-0 flex-1"
                    // hljs 已对输入做 HTML 实体转义，仅输出受控的 token span。
                    dangerouslySetInnerHTML={{ __html: highlightDecodeLine(line.text) }}
                  />
                ) : (
                  <span className="min-w-0 flex-1">{line.text}</span>
                )}
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}

/**
 * 核心读数区的一列：标签 + 速率。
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
  colorClass,
  cardClass,
}: {
  label: string;
  testId: string;
  rate: number | null;
  usageKey: string | null;
  sizeClass: string;
  unitClass: string;
  colorClass: string;
  cardClass: string;
}) {
  return (
    <div className={cardClass}>
      <div className="text-[11px] text-fg-subtle">{label}</div>
      <RateReadout
        testId={testId}
        rate={rate}
        usageKey={usageKey}
        sizeClass={sizeClass}
        unitClass={unitClass}
        colorClass={colorClass}
      />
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
  const activePhase = snapshot.phase !== "idle";

  return (
    <div
      data-testid="inference-panel"
      aria-label={t("inference.chartAria")}
      className="flex h-full min-h-0 flex-col gap-3 overflow-hidden p-3 text-xs text-fg-muted"
    >
      {/* 顶栏：模型名（有才显示）+ 演示开关。不渲染 BOX 徽章 / 主题切换。 */}
      <div className="flex items-center justify-between gap-2 border-b border-line pb-2">
        <div className="flex min-w-0 items-center gap-1.5">
          {snapshot.model != null && (
            <>
              <svg
                aria-hidden="true"
                viewBox="0 0 16 16"
                className="size-3.5 shrink-0 fill-none stroke-current text-fg-subtle"
                strokeWidth={1.5}
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <rect x="4.5" y="4.5" width="7" height="7" rx="1" />
                <path d="M6.5 4.5V2.5M9.5 4.5V2.5M6.5 13.5v-2M9.5 13.5v-2M4.5 6.5h-2M4.5 9.5h-2M13.5 6.5h-2M13.5 9.5h-2" />
              </svg>
              <span
                data-testid="inference-model"
                className="truncate text-xs font-semibold text-fg"
              >
                {snapshot.model}
              </span>
            </>
          )}
        </div>
        <button
          type="button"
          aria-pressed={demoMode}
          onClick={onToggleDemoMode}
          className="inline-flex shrink-0 items-center gap-1 rounded-md border border-line-strong px-2 py-0.5 text-[11px] text-fg-subtle hover:bg-raised/60 hover:text-fg focus:outline-none focus-visible:ring-1 focus-visible:ring-line-strong"
        >
          <svg
            aria-hidden="true"
            viewBox="0 0 16 16"
            className="size-3 shrink-0 fill-none stroke-current"
            strokeWidth={1.5}
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <rect x="2" y="3" width="12" height="8" rx="1" />
            <path d="M6 13.5h4M8 11v2.5" />
          </svg>
          {demoMode ? t("inference.exitDemoMode") : t("inference.demoMode")}
        </button>
      </div>

      {/* 核心读数区：Prefill 与 Decode 固定两列并列，两种模式同一版式。 */}
      {hasData ? (
        <div className="space-y-2">
          <div className={demoMode ? "grid grid-cols-2 gap-3" : "grid grid-cols-2 gap-2"}>
            <RateColumn
              label={t("inference.prefill")}
              testId="inference-prefill-tokps"
              rate={snapshot.prefillTokPerSec}
              usageKey={snapshot.model}
              sizeClass={demoMode ? "text-3xl" : "text-2xl"}
              unitClass="text-xs"
              colorClass="text-fg"
              cardClass={demoMode ? "min-w-0 rounded-md bg-raised/60 px-3 py-2" : "min-w-0"}
            />
            <RateColumn
              label={demoMode ? t("inference.peakTokPerSec") : t("inference.decode")}
              testId={demoMode ? "inference-peak" : "inference-tokps"}
              rate={decodeRate}
              usageKey={snapshot.model}
              sizeClass={demoMode ? "text-3xl" : "text-2xl"}
              unitClass="text-xs"
              colorClass="text-inference-accent"
              cardClass={
                demoMode
                  ? "min-w-0 rounded-md border-l border-line bg-raised/60 px-3 py-2"
                  : "min-w-0 border-l border-line pl-3"
              }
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
          <WaterfallStream waterfall={snapshot.waterfall} active={activePhase} />
        </>
      )}
    </div>
  );
}
