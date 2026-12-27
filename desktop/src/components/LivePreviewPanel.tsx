/**
 * 实时预览台（实验特性 `live_preview`）的展示层。
 *
 * 纯展示：所有状态都来自 `usePreviewState`，本组件只渲染、只回调。版式沿用
 * `InferencePanel` / `ProcessRail` 的窄侧栏约定——`text-xs`、`font-mono` 读数、
 * 语义色 token（`bg-panel` / `bg-raised` / `border-line` / `text-fg-*` /
 * `trace-*` / `accent-*`），不出现任何硬编码色值，light / dark / auto 三种主题自动成立。
 *
 * 三段结构（spec §3.4）：
 * 1. 顶部服务与视口控制区：状态点、胶囊地址栏（内嵌探测下拉）、刷新 / 外部打开、
 *    圆角分段视口器、Auto reload 拨动开关、演示加宽与使用说明。
 * 2. 播控、定制时间轴与步骤胶囊区（`steps.length > 0` 时才有）。
 * 3. 圆角矩形可视画面：受控 `<iframe>` + 右上角展开按钮 + 左上角 `Hot Reload` 状态气泡 / 空态卡片。
 *
 * 图标全部是本地轻量内联 SVG（`currentColor`，无第三方图标库、无硬编码色值）。
 */
import { useEffect, useMemo, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useI18n, type MessageKey } from "../lib/i18n";
import { hasSeenLiveStageGuide, markLiveStageGuideSeen } from "../lib/liveStageGuide";
import { isRemoteClient, openExternalLink } from "../lib/platform";
import {
  activeSteps,
  buildIframeSrc,
  computeViewportLayout,
  validatePreviewUrl,
  VIEWPORT_PRESETS,
  type ViewportId,
} from "../lib/preview";
import type { ProcessInfo } from "../lib/protocol";
import type { PreviewIntervalMs, PreviewState } from "../hooks/usePreviewState";
import { LiveStageGuideCard } from "./LiveStageGuideCard";

export interface LivePreviewPanelProps {
  state: PreviewState;
  /** 本会话的后台进程：探测地址与空态列表都读它。 */
  processes: ProcessInfo[];
  /** 文件芯片跳转：切到右侧栏的「Git Diff」Tab。 */
  onJumpToDiff: () => void;
  /** 当前会话是否有正在运行的轮次；运行中后端拒绝倒带，面板据此禁用回放控件并提示原因。 */
  turnRunning?: boolean;
}

/** 仍在运行（或即将可用）的进程——空态只列这些，已退出的不占版面。 */
const ACTIVE_STATES = new Set(["starting", "running", "ready"]);

/** 三档回放间隔的展示顺序与 i18n 键。 */
const SPEEDS: Array<{ value: PreviewIntervalMs; labelKey: MessageKey }> = [
  { value: 2500, labelKey: "app.preview.speedSlow" },
  { value: 1500, labelKey: "app.preview.speedMedium" },
  { value: 800, labelKey: "app.preview.speedFast" },
];

const VIEWPORT_IDS: ViewportId[] = ["auto", "desktop", "tablet", "mobile"];

/* ── 轻量内联 SVG 图标（线性、`currentColor`，不引入任何图标库） ────────── */

interface IconProps {
  className?: string;
}

function RefreshIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M13.4 8a5.4 5.4 0 1 1-1.7-3.96" />
      <path d="M13.4 2.6V6H10" />
    </svg>
  );
}

function OpenExternalIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M6.5 3.5h-3v9h9v-3" />
      <path d="M9.5 3h3.5v3.5" />
      <path d="M12.6 3.4 7.6 8.4" />
    </svg>
  );
}

/** 自适应视口：四角取景框。 */
function AutoViewportIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M2.5 6V3.5a1 1 0 0 1 1-1H6" />
      <path d="M10 2.5h2.5a1 1 0 0 1 1 1V6" />
      <path d="M13.5 10v2.5a1 1 0 0 1-1 1H10" />
      <path d="M6 13.5H3.5a1 1 0 0 1-1-1V10" />
    </svg>
  );
}

function DesktopIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <rect x="2" y="3" width="12" height="8" rx="1.5" />
      <path d="M5.5 13h5" />
      <path d="M8 11v2" />
    </svg>
  );
}

function TabletIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <rect x="3.5" y="2" width="9" height="12" rx="1.5" />
      <path d="M7.2 11.8h1.6" />
    </svg>
  );
}

function MobileIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <rect x="4.5" y="2" width="7" height="12" rx="1.5" />
      <path d="M7.2 11.8h1.6" />
    </svg>
  );
}

/** 演示加宽：向外伸展的水平双箭头。 */
function ExpandWidthIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M2.5 8h11" />
      <path d="M5 5.5 2.5 8 5 10.5" />
      <path d="M11 5.5 13.5 8 11 10.5" />
    </svg>
  );
}

/** 还原加宽：向内收拢的水平双箭头。 */
function RestoreWidthIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M2.5 8h11" />
      <path d="M5 5.5 7.5 8 5 10.5" />
      <path d="M11 5.5 8.5 8 11 10.5" />
    </svg>
  );
}

function PlayIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M5.2 3.3 12.6 8l-7.4 4.7V3.3Z" />
    </svg>
  );
}

function PauseIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M6 3.5v9" />
      <path d="M10 3.5v9" />
    </svg>
  );
}

/** 问号图标：问号用路径而不是文本节点，避免污染按钮的可见文案。 */
function HelpIcon({ className = "size-3.5" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <circle cx="8" cy="8" r="5.8" />
      <path d="M6.2 6.2a1.9 1.9 0 1 1 2.6 1.78c-.5.2-.8.65-.8 1.2v.32" />
      <circle cx="8" cy="11.3" r="0.6" fill="currentColor" stroke="none" />
    </svg>
  );
}

function ChevronDownIcon({ className = "size-3" }: IconProps) {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="m4.5 6.5 3.5 3.5 3.5-3.5" />
    </svg>
  );
}

export function LivePreviewPanel({
  state,
  processes,
  onJumpToDiff,
  turnRunning = false,
}: LivePreviewPanelProps) {
  const { t } = useI18n();

  const [guideOpen, setGuideOpen] = useState<boolean>(() => !hasSeenLiveStageGuide());

  const dismissGuide = () => {
    markLiveStageGuideSeen();
    setGuideOpen(false);
  };

  const toggleGuide = () => {
    setGuideOpen((prev) => {
      if (prev) {
        markLiveStageGuideSeen();
        return false;
      }
      return true;
    });
  };

  const checked = validatePreviewUrl(state.url);
  const liveUrl = checked.ok ? checked.url : null;
  const preset = VIEWPORT_PRESETS.find((p) => p.id === state.viewport) ?? VIEWPORT_PRESETS[0];
  const status: "live" | "replay" | "disconnected" =
    liveUrl === null ? "disconnected" : state.checkoutStep !== null ? "replay" : "live";

  const canvasRef = useRef<HTMLDivElement | null>(null);
  const [canvasSize, setCanvasSize] = useState<{ width: number; height: number }>({
    width: 0,
    height: 0,
  });

  useEffect(() => {
    const el = canvasRef.current;
    if (!el) return;
    const update = (width: number, height: number) => {
      setCanvasSize((prev) =>
        prev.width === width && prev.height === height ? prev : { width, height },
      );
    };
    const rect = el.getBoundingClientRect();
    if (rect.width > 0 || rect.height > 0) {
      update(rect.width, rect.height);
    }
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      const entry = entries[0];
      if (!entry) return;
      update(entry.contentRect.width, entry.contentRect.height);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [liveUrl !== null]);

  const layout = computeViewportLayout(preset.width, canvasSize.width, canvasSize.height);

  // 进度条的端点与「当前步」都按**全部**步号算：跳过的步仍在时间轴上占据位置，
  // 只是不参与自动回放（那由 `nextPlayableStep` 负责）。
  const orderedSteps = useMemo(
    () => state.steps.slice().sort((a, b) => a.step - b.step),
    [state.steps],
  );
  const firstStep = orderedSteps.length > 0 ? orderedSteps[0].step : 0;
  const lastStep = orderedSteps.length > 0 ? orderedSteps[orderedSteps.length - 1].step : 0;
  const currentStep = state.checkoutStep ?? (lastStep || null);

  /** 定制时间轴：当前步在 [firstStep, lastStep] 上的百分比位置。 */
  const progressPct =
    lastStep > firstStep
      ? (((currentStep ?? lastStep) - firstStep) / (lastStep - firstStep)) * 100
      : 100;

  /** 单个步骤节点在时间轴上的百分比位置（与 `progressPct` 同源）。 */
  const stepPct = (stepNo: number) =>
    lastStep > firstStep ? ((stepNo - firstStep) / (lastStep - firstStep)) * 100 : 100;

  /** 全部步骤都被标记跳过时无法自动回放。 */
  const hasPlayableSteps = useMemo(() => activeSteps(state.steps).length > 0, [state.steps]);
  /** 任务运行中后端拒绝任何历史步号检出（避免与写入冲突），禁用倒带/进度条/自动回放。 */
  const rewindDisabled = turnRunning;
  const playDisabled = !state.playing && (turnRunning || !hasPlayableSteps);
  const replayHint = turnRunning
    ? t("app.preview.replayDisabledTurnRunning")
    : !hasPlayableSteps && state.steps.length > 0
      ? t("app.preview.replayDisabledAllSkipped")
      : null;

  /** 当前步骤（或 LIVE 的最新一步）改动的文件：点芯片跳 Git Diff。 */
  const currentFiles =
    currentStep === null
      ? []
      : (state.steps.find((s) => s.step === currentStep)?.files ?? []);

  const runningProcesses = processes.filter((p) => ACTIVE_STATES.has(p.status.state));

  const statusText =
    status === "live"
      ? t("app.preview.status.live")
      : status === "replay"
        ? t("app.preview.status.replay")
        : t("app.preview.status.disconnected");
  const statusDot =
    status === "live"
      ? "bg-trace-success"
      : status === "replay"
        ? "bg-trace-warning"
        : "bg-fg-faint";

  const openExternal = () => {
    if (liveUrl === null) return;
    void openExternalLink(liveUrl, {
      remote: isRemoteClient(),
      native: openUrl,
    }).catch(() => {});
  };

  return (
    <div
      data-testid="preview-panel"
      className="flex min-h-0 flex-1 flex-col text-xs text-fg"
    >
      {/* ── 1. 顶部服务与视口控制区 ───────────────────────────────────── */}
      <div className="flex flex-col gap-2.5 border-b border-line px-3.5 py-2.5">
        {/* 第 1 行：状态点 + 胶囊地址栏（内嵌探测下拉）+ 刷新 / 外部打开 */}
        <div className="flex items-center gap-2">
          <span
            data-testid="preview-status"
            data-status={status}
            aria-label={statusText}
            title={statusText}
            className={`inline-block size-2 shrink-0 rounded-full ${statusDot}`}
          />
          <span className="shrink-0 text-[12px] font-medium text-fg-muted">{statusText}</span>
          <div className="flex min-w-0 flex-1 items-center rounded-xl border border-line bg-surface px-2.5 py-1.5 focus-within:border-accent-border">
            <input
              data-testid="preview-url-input"
              aria-label={t("app.preview.urlAria")}
              aria-invalid={state.url !== "" && !checked.ok}
              placeholder={t("app.preview.urlPlaceholder")}
              value={state.url}
              onChange={(e) => state.setUrl(e.target.value)}
              spellCheck={false}
              autoCapitalize="off"
              autoCorrect="off"
              className="min-w-0 flex-1 border-0 bg-transparent p-0 font-mono text-[12px] text-fg placeholder:text-fg-faint focus-visible:outline-none"
            />
            {state.detectedUrls.length > 0 && (
              <span className="relative ml-1.5 flex shrink-0 items-center">
                <select
                  data-testid="preview-detected-select"
                  aria-label={t("app.preview.detectedLabel")}
                  value={state.detectedUrls.some((d) => d.url === state.url) ? state.url : ""}
                  onChange={(e) => {
                    if (e.target.value !== "") state.setUrl(e.target.value);
                  }}
                  className="max-w-[11rem] appearance-none rounded-lg border-0 bg-transparent py-0 pl-1 pr-4 font-mono text-[11px] text-fg-muted focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle"
                >
                  <option value="">{t("app.preview.detectedLabel")}</option>
                  {state.detectedUrls.map((d) => (
                    <option key={d.url} value={d.url}>
                      {d.url} · {t("app.preview.detectedFrom", { name: d.processName })}
                    </option>
                  ))}
                </select>
                <ChevronDownIcon className="pointer-events-none absolute right-1 size-3 text-fg-subtle" />
              </span>
            )}
          </div>
          <button
            type="button"
            data-testid="preview-refresh"
            aria-label={t("app.preview.refresh")}
            title={t("app.preview.refresh")}
            onClick={state.reload}
            className="shrink-0 rounded-lg p-1.5 text-fg-muted transition-colors hover:bg-raised hover:text-fg"
          >
            <RefreshIcon className="size-4" />
          </button>
          <button
            type="button"
            data-testid="preview-open-external"
            aria-label={t("app.preview.openExternal")}
            title={t("app.preview.openExternal")}
            disabled={liveUrl === null}
            onClick={openExternal}
            className="shrink-0 rounded-lg p-1.5 text-fg-muted transition-colors hover:bg-raised hover:text-fg disabled:opacity-40"
          >
            <OpenExternalIcon className="size-4" />
          </button>
        </div>

        {state.url !== "" && !checked.ok && (
          <div data-testid="preview-url-error" className="text-[11px] text-trace-danger">
            {t("app.preview.urlInvalid")}
          </div>
        )}

        {/* 第 2 行：圆角分段视口器 + 缩放徽标 + Auto reload 拨动开关 + Demo width + 使用说明 */}
        <div className="flex flex-wrap items-center gap-1.5">
          <div
            role="group"
            aria-label={t("app.preview.viewportAria")}
            className="flex items-center gap-0.5 rounded-xl border border-line/70 bg-panel/90 p-0.5"
          >
            {VIEWPORT_IDS.map((id) => {
              const p = VIEWPORT_PRESETS.find((v) => v.id === id)!;
              const label = t(p.labelKey as MessageKey);
              const selected = state.viewport === id;
              return (
                <button
                  key={id}
                  type="button"
                  data-testid={`preview-viewport-${id}`}
                  aria-pressed={selected}
                  aria-label={label}
                  title={label}
                  onClick={() => state.setViewport(id)}
                  className={`inline-flex items-center gap-1 rounded-lg transition-colors ${
                    id === "auto" ? "px-2 py-1 text-[11px]" : "p-1"
                  } ${
                    selected
                      ? "bg-accent-tint font-medium text-accent-fg"
                      : "text-fg-subtle hover:text-fg-muted"
                  }`}
                >
                  {id === "auto" ? (
                    <>
                      <AutoViewportIcon className="size-3.5" />
                      <span>{label}</span>
                    </>
                  ) : id === "desktop" ? (
                    <DesktopIcon className="size-3.5" />
                  ) : id === "tablet" ? (
                    <TabletIcon className="size-3.5" />
                  ) : (
                    <MobileIcon className="size-3.5" />
                  )}
                </button>
              );
            })}
          </div>
          {layout.scaled && (
            <span
              data-testid="preview-scale-badge"
              className="rounded-md border border-line bg-surface px-1.5 py-0.5 font-mono text-[10px] tabular-nums text-fg-subtle"
            >
              {Math.round(layout.scale * 100)}%
            </span>
          )}
          <div className="ml-auto flex items-center gap-1.5">
            <button
              type="button"
              role="switch"
              data-testid="preview-auto-reload"
              aria-checked={state.autoReload}
              aria-pressed={state.autoReload}
              title={t("app.preview.autoReloadTitle")}
              onClick={state.toggleAutoReload}
              className="inline-flex items-center gap-1.5 rounded-lg px-0.5 py-0.5"
            >
              <span className="text-[11px] text-fg-muted">{t("app.preview.autoReload")}</span>
              <span
                aria-hidden="true"
                className={`relative inline-flex h-[18px] w-[30px] shrink-0 items-center rounded-full transition-colors ${
                  state.autoReload ? "bg-accent-track" : "bg-line-strong"
                }`}
              >
                <span
                  className={`absolute left-0.5 size-3.5 rounded-full bg-white shadow-xs transition-transform ${
                    state.autoReload ? "translate-x-3" : "translate-x-0"
                  }`}
                />
              </span>
            </button>
            <button
              type="button"
              data-testid="preview-demo-width"
              aria-pressed={state.demoWide}
              onClick={state.toggleDemoWide}
              className={`inline-flex items-center gap-1 rounded-xl border px-2.5 py-1 text-[11px] transition-colors ${
                state.demoWide
                  ? "border-accent-border bg-accent-tint text-accent-fg"
                  : "border-line bg-surface text-fg-muted hover:bg-panel"
              }`}
            >
              {state.demoWide ? (
                <RestoreWidthIcon className="size-3.5" />
              ) : (
                <ExpandWidthIcon className="size-3.5" />
              )}
              <span>{t("app.preview.demoWidth")}</span>
            </button>
            <button
              type="button"
              data-testid="preview-guide-toggle"
              aria-label={t("app.preview.guide.button")}
              title={t("app.preview.guide.button")}
              aria-pressed={guideOpen}
              onClick={toggleGuide}
              className={`inline-flex size-6 items-center justify-center rounded-lg transition-colors ${
                guideOpen
                  ? "bg-accent-tint text-accent-fg"
                  : "text-fg-muted hover:bg-raised hover:text-fg"
              }`}
            >
              <HelpIcon className="size-3.5" />
              <span className="sr-only">{t("app.preview.guide.button")}</span>
            </button>
          </div>
        </div>
      </div>

      {/* ── 2. 播控、定制时间轴与步骤胶囊区 ───────────────────────────── */}
      {state.steps.length > 0 && (
        <div className="flex flex-col gap-2.5 border-b border-line px-3.5 pb-2 pt-2.5">
          {/* 第 1 行：播放/暂停 + 速度 + 步数读数 + 回到 LIVE */}
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              data-testid="preview-play"
              aria-label={state.playing ? t("app.preview.pause") : t("app.preview.play")}
              aria-pressed={state.playing}
              disabled={playDisabled}
              title={
                playDisabled && replayHint !== null
                  ? replayHint
                  : state.playing
                    ? t("app.preview.pause")
                    : t("app.preview.play")
              }
              onClick={state.playing ? state.pause : state.play}
              className="inline-flex items-center gap-1.5 rounded-xl border border-accent-border/50 bg-accent-tint px-3 py-1 text-[12px] font-medium text-accent-fg transition-opacity disabled:cursor-not-allowed disabled:opacity-45"
            >
              {state.playing ? (
                <PauseIcon className="size-3.5" />
              ) : (
                <PlayIcon className="size-3.5" />
              )}
              <span>{state.playing ? t("app.preview.pause") : t("app.preview.play")}</span>
            </button>
            <select
              data-testid="preview-speed"
              aria-label={t("app.preview.speedAria")}
              value={state.intervalMs}
              onChange={(e) =>
                state.setIntervalMs(Number(e.target.value) as PreviewIntervalMs)
              }
              className="rounded-xl border border-line bg-surface px-2.5 py-1 text-[11px] text-fg-muted"
            >
              {SPEEDS.map((s) => (
                <option key={s.value} value={s.value}>
                  {t(s.labelKey)}
                </option>
              ))}
            </select>
            <span className="ml-auto font-mono text-[11px] tabular-nums text-fg-subtle">
              {state.checkoutStep === null
                ? "LIVE"
                : t("app.preview.stepCount", {
                    current: currentStep ?? 0,
                    total: state.steps.length,
                  })}
            </span>
            {state.checkoutStep !== null && (
              <button
                type="button"
                data-testid="preview-back-to-live"
                onClick={() => void state.checkout(null)}
                className="inline-flex items-center gap-1.5 rounded-xl border border-line bg-surface px-2.5 py-1 text-[11px] font-medium text-fg shadow-2xs hover:bg-panel"
              >
                <span
                  aria-hidden="true"
                  className="size-1.5 shrink-0 rounded-full bg-trace-success"
                />
                {t("app.preview.backToLive")}
              </button>
            )}
          </div>

          {/* 第 2 行：定制时间轴（底层灰线 + 青蓝进度段 + 节点圆点 + 圆角方形滑块 + 透明原生 range） */}
          <div className="relative flex h-5 items-center rounded-lg focus-within:outline-2 focus-within:outline-offset-4 focus-within:outline-fg-subtle">
            <div className="absolute inset-x-0 top-1/2 h-0.5 -translate-y-1/2 rounded-full bg-line" />
            <div
              className="absolute left-0 top-1/2 h-0.5 -translate-y-1/2 rounded-full bg-accent-solid"
              style={{ width: `${progressPct}%` }}
            />
            {orderedSteps.map((s) => {
              const reached = currentStep !== null && s.step <= currentStep;
              return (
                <span
                  key={s.step}
                  aria-hidden="true"
                  className={`absolute top-1/2 size-2 -translate-x-1/2 -translate-y-1/2 rounded-full ${
                    reached
                      ? "bg-accent-solid"
                      : "border border-line-strong bg-surface"
                  }`}
                  style={{ left: `${stepPct(s.step)}%` }}
                />
              );
            })}
            <span
              aria-hidden="true"
              className="pointer-events-none absolute top-1/2 size-3.5 -translate-x-1/2 -translate-y-1/2 rounded-[4px] border-2 border-accent-solid bg-surface shadow-xs"
              style={{ left: `${progressPct}%` }}
            />
            <input
              data-testid="preview-progress"
              type="range"
              aria-label={t("app.preview.progressAria")}
              disabled={rewindDisabled}
              title={rewindDisabled && replayHint !== null ? replayHint : undefined}
              min={firstStep}
              max={lastStep}
              step={1}
              value={currentStep ?? lastStep}
              onChange={(e) => void state.checkout(Number(e.target.value))}
              className="relative z-10 h-5 w-full cursor-pointer appearance-none bg-transparent opacity-0 disabled:cursor-not-allowed"
            />
          </div>

          {replayHint !== null && (
            <div
              data-testid="preview-replay-hint"
              className="text-[11px] text-fg-subtle"
            >
              {replayHint}
            </div>
          )}

          {/* 第 3 行：横向可滚动步骤胶囊 */}
          <div className="flex items-center gap-1.5 overflow-x-auto [scrollbar-width:none]">
            {state.steps.map((s) => {
              const selected = s.step === currentStep;
              const hasSummary = s.summary.trim() !== "";
              const summary = hasSummary
                ? s.summary
                : t("app.preview.stepFallback", { step: s.step });
              const label = hasSummary
                ? t("app.preview.stepLabel", { step: s.step, summary: s.summary })
                : t("app.preview.stepFallback", { step: s.step });
              return (
                <div
                  key={s.step}
                  className={`flex shrink-0 items-center rounded-xl border px-2 py-1 ${
                    selected
                      ? "border-accent-border bg-accent-tint text-accent-fg"
                      : "border-line bg-panel/60 text-fg-muted hover:bg-panel"
                  } ${s.skipped ? "opacity-45" : ""}`}
                >
                  <button
                    type="button"
                    data-testid={`preview-capsule-${s.step}`}
                    aria-pressed={selected}
                    aria-label={label}
                    disabled={rewindDisabled}
                    title={rewindDisabled && replayHint !== null ? replayHint : label}
                    onClick={() => void state.checkout(s.step)}
                    className="flex min-w-0 max-w-[9rem] items-center text-[11px] disabled:cursor-not-allowed disabled:opacity-50"
                  >
                    <span className="mr-1 shrink-0 font-mono text-[10px] opacity-60">
                      {String(s.step).padStart(2, "0")}
                    </span>
                    <span className="truncate">{summary}</span>
                  </button>
                  <button
                    type="button"
                    data-testid={`preview-skip-${s.step}`}
                    aria-label={
                      s.skipped ? t("app.preview.unskipStep") : t("app.preview.skipStep")
                    }
                    title={
                      s.skipped ? t("app.preview.unskipStep") : t("app.preview.skipStep")
                    }
                    aria-pressed={s.skipped}
                    onClick={() => void state.toggleSkipped(s.step)}
                    className="ml-1 shrink-0 rounded-md px-1 text-[10px] text-fg-subtle hover:bg-raised hover:text-fg"
                  >
                    <span aria-hidden="true">{s.skipped ? "○" : "×"}</span>
                  </button>
                </div>
              );
            })}
          </div>

          {currentFiles.length > 0 && (
            <div className="flex flex-wrap items-center gap-1">
              {currentFiles.map((file) => (
                <button
                  key={file}
                  type="button"
                  data-testid={`preview-file-${file}`}
                  aria-label={t("app.preview.jumpToDiff", { file })}
                  title={t("app.preview.jumpToDiff", { file })}
                  onClick={onJumpToDiff}
                  className="max-w-[12rem] truncate rounded-lg border border-line bg-surface px-2 py-0.5 font-mono text-[10px] text-fg-subtle hover:border-accent-border hover:text-accent-fg"
                >
                  {file}
                </button>
              ))}
            </div>
          )}
        </div>
      )}

      {state.error !== null && (
        <div
          data-testid="preview-error"
          role="alert"
          className="border-b border-line bg-panel/60 px-3.5 py-2 text-[11px] text-trace-danger"
        >
          {state.error}
        </div>
      )}

      {guideOpen && <LiveStageGuideCard onDismiss={dismissGuide} />}

      {/* ── 3. 圆角矩形可视画面 & 状态变化气泡 ───────────────────────── */}
      <div
        ref={canvasRef}
        data-testid="preview-canvas"
        className="relative flex min-h-0 flex-1 flex-col overflow-auto bg-surface p-3.5"
      >
        {liveUrl !== null ? (
          <div
            data-testid="preview-stage"
            className={
              layout.scaled
                ? "relative mx-auto shrink-0 overflow-hidden rounded-2xl border border-line bg-surface shadow-sm"
                : "relative mx-auto flex min-h-0 w-full flex-1 justify-center overflow-hidden rounded-2xl border border-line bg-surface shadow-sm"
            }
            style={
              layout.scaled
                ? {
                    width: `${layout.stageWidth}px`,
                    height:
                      layout.stageHeight !== null ? `${layout.stageHeight}px` : "100%",
                  }
                : preset.width !== null
                  ? { maxWidth: `${preset.width}px` }
                  : undefined
            }
          >
            {/* 刷新只改 `src`，绝不换 `key`：换 `key` 会让 React 销毁并
                重建整个 `<iframe>`，画面白屏后从零加载，滚动位置与页面里的
                登录态全丢。`buildIframeSrc` 只是给地址加一个 cache-buster。 */}
            <iframe
              data-testid="preview-frame"
              title={t("app.preview.frameTitle")}
              src={buildIframeSrc(liveUrl, state.reloadNonce)}
              className={
                layout.scaled
                  ? "block border-0 bg-surface"
                  : "h-full w-full border-0 bg-surface"
              }
              style={
                layout.scaled
                  ? {
                      width: `${layout.frameWidth}px`,
                      height:
                        layout.frameHeight !== null ? `${layout.frameHeight}px` : "100%",
                      transform: `scale(${layout.scale})`,
                      transformOrigin: "top left",
                    }
                  : undefined
              }
            />
            {/* 视框右上角：展开 / 还原演示加宽。 */}
            <button
              type="button"
              data-testid="preview-canvas-expand"
              aria-label={t("app.preview.demoWidth")}
              title={t("app.preview.demoWidth")}
              aria-pressed={state.demoWide}
              onClick={state.toggleDemoWide}
              className="absolute right-2.5 top-2.5 z-10 flex size-8 items-center justify-center rounded-xl border border-line bg-surface/90 text-fg-muted shadow-sm backdrop-blur-sm transition-colors hover:bg-surface hover:text-fg"
            >
              {state.demoWide ? (
                <RestoreWidthIcon className="size-4" />
              ) : (
                <ExpandWidthIcon className="size-4" />
              )}
            </button>
            {/* 视框左上角：状态变化气泡（避开右上角展开按钮）。 */}
            {state.hotReloadToast !== null && (
              <div
                data-testid="preview-hot-reload"
                role="status"
                className="pointer-events-none absolute left-2.5 top-2.5 z-10 flex max-w-[75%] items-center gap-1.5 rounded-full border border-line bg-surface/95 px-2.5 py-1 text-[11px] text-fg shadow-sm backdrop-blur-sm"
              >
                <span
                  aria-hidden="true"
                  className="size-1.5 shrink-0 rounded-full bg-trace-success"
                />
                <span className="shrink-0 font-medium">{t("app.preview.hotReload")}</span>
                {state.hotReloadToast.files.length > 0 && (
                  <span className="truncate font-mono text-fg-subtle">
                    {state.hotReloadToast.files.join(", ")}
                  </span>
                )}
              </div>
            )}
          </div>
        ) : (
          <div
            data-testid="preview-empty"
            className="flex flex-1 flex-col items-start gap-2 rounded-2xl border border-dashed border-line bg-panel/40 p-5 text-fg-muted"
          >
            <div className="text-fg-subtle">
              {state.url === "" ? t("app.preview.noUrl") : t("app.preview.waiting")}
            </div>
            <div className="text-[11px] text-fg-faint">{t("app.preview.startHint")}</div>
            <div className="mt-1 w-full">
              <div className="mb-1.5 text-[10px] uppercase tracking-wide text-fg-faint">
                {t("app.preview.runningProcesses")}
              </div>
              {runningProcesses.length === 0 ? (
                <div className="text-[11px] text-fg-faint">
                  {t("app.preview.noProcesses")}
                </div>
              ) : (
                <ul className="flex flex-col gap-1.5">
                  {runningProcesses.map((p) => (
                    <li
                      key={p.process_id}
                      className="flex items-center gap-1.5 rounded-xl border border-line bg-surface px-3 py-2"
                    >
                      <span className="truncate font-mono text-[11px] text-fg-muted">
                        {p.name ?? p.command}
                      </span>
                      {(p.detected_urls ?? []).length > 0 && (
                        <span className="ml-auto shrink-0 font-mono text-[10px] text-fg-faint">
                          {p.detected_urls![0]}
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
