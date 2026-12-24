/**
 * 实时预览台（实验特性 `live_preview`）的展示层。
 *
 * 纯展示：所有状态都来自 `usePreviewState`，本组件只渲染、只回调。版式沿用
 * `InferencePanel` / `ProcessRail` 的窄侧栏约定——`text-xs`、`font-mono` 读数、
 * 语义色 token（`bg-panel` / `bg-raised` / `border-line` / `text-fg-*` /
 * `trace-*`），不出现任何硬编码色值，light / dark / auto 三种主题自动成立。
 *
 * 三段结构（spec §4.1）：
 * 1. 顶部服务控制栏：状态点、地址、探测下拉、刷新、视口预设、演示加宽、外部打开。
 * 2. 播控与阶段胶囊条（`steps.length > 0` 时才有）。
 * 3. 主预览画布：受控 `<iframe>` + `Hot Reload` 提示胶囊 / 空态。
 */
import { useEffect, useMemo, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useI18n, type MessageKey } from "../lib/i18n";
import { hasSeenLiveStageGuide, markLiveStageGuideSeen } from "../lib/liveStageGuide";
import { isRemoteClient, openExternalLink } from "../lib/platform";
import {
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

export function LivePreviewPanel({
  state,
  processes,
  onJumpToDiff,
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
      {/* ── 1. 顶部服务控制栏 ─────────────────────────────────────────── */}
      <div className="flex flex-col gap-1 border-b border-line px-2 py-1.5">
        <div className="flex items-center gap-1.5">
          <span
            data-testid="preview-status"
            data-status={status}
            aria-label={statusText}
            title={statusText}
            className={`inline-block size-1.5 shrink-0 rounded-full ${statusDot}`}
          />
          <span className="shrink-0 text-[10px] uppercase tracking-wide text-fg-subtle">
            {statusText}
          </span>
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
            className="min-w-0 flex-1 rounded border border-line bg-panel px-1.5 py-0.5 font-mono text-[11px] text-fg placeholder:text-fg-faint focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle"
          />
          <button
            type="button"
            data-testid="preview-refresh"
            aria-label={t("app.preview.refresh")}
            title={t("app.preview.refresh")}
            onClick={state.reload}
            className="shrink-0 rounded px-1 text-fg-subtle hover:text-fg-muted"
          >
            <span aria-hidden="true">⟳</span>
          </button>
          <button
            type="button"
            data-testid="preview-open-external"
            aria-label={t("app.preview.openExternal")}
            title={t("app.preview.openExternal")}
            disabled={liveUrl === null}
            onClick={openExternal}
            className="shrink-0 rounded px-1 text-fg-subtle hover:text-fg-muted disabled:opacity-40"
          >
            <span aria-hidden="true">↗</span>
          </button>
        </div>

        {state.url !== "" && !checked.ok && (
          <div data-testid="preview-url-error" className="text-[10px] text-trace-danger">
            {t("app.preview.urlInvalid")}
          </div>
        )}

        <div className="flex flex-wrap items-center gap-1">
          {state.detectedUrls.length > 0 && (
            <select
              data-testid="preview-detected-select"
              aria-label={t("app.preview.detectedLabel")}
              value={state.detectedUrls.some((d) => d.url === state.url) ? state.url : ""}
              onChange={(e) => {
                if (e.target.value !== "") state.setUrl(e.target.value);
              }}
              className="min-w-0 max-w-[55%] rounded border border-line bg-panel px-1 py-0.5 font-mono text-[10px] text-fg-muted"
            >
              <option value="">{t("app.preview.detectedLabel")}</option>
              {state.detectedUrls.map((d) => (
                <option key={d.url} value={d.url}>
                  {d.url} · {t("app.preview.detectedFrom", { name: d.processName })}
                </option>
              ))}
            </select>
          )}
          <div
            role="group"
            aria-label={t("app.preview.viewportAria")}
            className="flex items-center gap-0.5"
          >
            {VIEWPORT_IDS.map((id) => {
              const p = VIEWPORT_PRESETS.find((v) => v.id === id)!;
              return (
                <button
                  key={id}
                  type="button"
                  data-testid={`preview-viewport-${id}`}
                  aria-pressed={state.viewport === id}
                  onClick={() => state.setViewport(id)}
                  className={`rounded px-1 py-0.5 text-[10px] ${
                    state.viewport === id
                      ? "bg-panel text-fg"
                      : "text-fg-subtle hover:text-fg-muted"
                  }`}
                >
                  {t(p.labelKey as MessageKey)}
                </button>
              );
            })}
            {layout.scaled && (
              <span
                data-testid="preview-scale-badge"
                className="ml-0.5 rounded border border-line bg-panel px-1 py-0.5 font-mono text-[10px] tabular-nums text-fg-subtle"
              >
                {Math.round(layout.scale * 100)}%
              </span>
            )}
          </div>
          <div className="ml-auto flex items-center gap-1">
            <button
              type="button"
              data-testid="preview-auto-reload"
              aria-pressed={state.autoReload}
              title={t("app.preview.autoReloadTitle")}
              onClick={state.toggleAutoReload}
              className={`rounded px-2 py-0.5 text-[11px] transition-colors ${
                state.autoReload
                  ? "bg-raised text-fg"
                  : "text-fg-subtle hover:text-fg-muted"
              }`}
            >
              {t("app.preview.autoReload")}
            </button>
            <button
              type="button"
              data-testid="preview-demo-width"
              aria-pressed={state.demoWide}
              onClick={state.toggleDemoWide}
              className={`rounded px-2 py-0.5 text-[11px] transition-colors ${
                state.demoWide
                  ? "bg-raised text-fg"
                  : "text-fg-subtle hover:text-fg-muted"
              }`}
            >
              {t("app.preview.demoWidth")}
            </button>
            <button
              type="button"
              data-testid="preview-guide-toggle"
              aria-pressed={guideOpen}
              onClick={toggleGuide}
              className={`rounded px-2 py-0.5 text-[11px] transition-colors ${
                guideOpen
                  ? "bg-raised text-fg"
                  : "text-fg-subtle hover:text-fg-muted"
              }`}
            >
              {t("app.preview.guide.button")}
            </button>
          </div>
        </div>
      </div>

      {/* ── 2. 播控与阶段胶囊条 ───────────────────────────────────────── */}
      {state.steps.length > 0 && (
        <div className="flex flex-col gap-1 border-b border-line px-2 py-1.5">
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              data-testid="preview-play"
              aria-label={state.playing ? t("app.preview.pause") : t("app.preview.play")}
              aria-pressed={state.playing}
              onClick={state.playing ? state.pause : state.play}
              className="rounded border border-line bg-panel px-1.5 py-0.5 text-[10px] text-fg"
            >
              <span aria-hidden="true">{state.playing ? "⏸" : "▶"}</span>{" "}
              {state.playing ? t("app.preview.pause") : t("app.preview.play")}
            </button>
            <select
              data-testid="preview-speed"
              aria-label={t("app.preview.speedAria")}
              value={state.intervalMs}
              onChange={(e) =>
                state.setIntervalMs(Number(e.target.value) as PreviewIntervalMs)
              }
              className="rounded border border-line bg-panel px-1 py-0.5 text-[10px] text-fg-muted"
            >
              {SPEEDS.map((s) => (
                <option key={s.value} value={s.value}>
                  {t(s.labelKey)}
                </option>
              ))}
            </select>
            <span className="ml-auto font-mono text-[10px] tabular-nums text-fg-subtle">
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
                className="rounded bg-raised px-1.5 py-0.5 text-[10px] text-fg"
              >
                {t("app.preview.backToLive")}
              </button>
            )}
          </div>

          <input
            data-testid="preview-progress"
            type="range"
            aria-label={t("app.preview.progressAria")}
            min={firstStep}
            max={lastStep}
            step={1}
            value={currentStep ?? lastStep}
            onChange={(e) => void state.checkout(Number(e.target.value))}
            className="w-full accent-fg-subtle"
          />

          <div className="flex items-center gap-1 overflow-x-auto [scrollbar-width:none]">
            {state.steps.map((s) => {
              const selected = s.step === currentStep;
              const label =
                s.summary.trim() !== ""
                  ? t("app.preview.stepLabel", { step: s.step, summary: s.summary })
                  : t("app.preview.stepFallback", { step: s.step });
              return (
                <div
                  key={s.step}
                  className={`flex shrink-0 items-center rounded border ${
                    selected ? "border-line-strong bg-raised" : "border-line bg-panel"
                  } ${s.skipped ? "opacity-50" : ""}`}
                >
                  <button
                    type="button"
                    data-testid={`preview-capsule-${s.step}`}
                    aria-pressed={selected}
                    aria-label={label}
                    title={label}
                    onClick={() => void state.checkout(s.step)}
                    className="max-w-[9rem] truncate px-1.5 py-0.5 font-mono text-[10px] text-fg-muted hover:text-fg"
                  >
                    {s.step}. {s.summary.trim() !== "" ? s.summary : t("app.preview.stepFallback", { step: s.step })}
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
                    className="shrink-0 border-l border-line px-1 py-0.5 text-[10px] text-fg-subtle hover:text-fg"
                  >
                    <span aria-hidden="true">{s.skipped ? "○" : "✕"}</span>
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
                  className="max-w-[12rem] truncate rounded border border-line bg-panel px-1 py-0.5 font-mono text-[10px] text-fg-subtle hover:text-fg-muted"
                >
                  {file}
                </button>
              ))}
            </div>
          )}
        </div>
      )}

      {guideOpen && <LiveStageGuideCard onDismiss={dismissGuide} />}

      {/* ── 3. 主预览画布 ─────────────────────────────────────────────── */}
      <div
        ref={canvasRef}
        data-testid="preview-canvas"
        className="relative flex min-h-0 flex-1 flex-col overflow-auto bg-panel"
      >
        {liveUrl !== null ? (
          <div
            data-testid="preview-stage"
            className={
              layout.scaled
                ? "relative mx-auto shrink-0 overflow-hidden"
                : "relative mx-auto flex min-h-0 w-full flex-1 justify-center"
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
            {state.hotReloadToast !== null && (
              <div
                data-testid="preview-hot-reload"
                role="status"
                className="pointer-events-none absolute right-2 top-2 flex max-w-[80%] items-center gap-1 rounded-full border border-line bg-raised px-2 py-0.5 text-[10px] text-fg shadow-sm"
              >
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
            className="flex flex-1 flex-col items-start gap-2 px-3 py-3 text-fg-muted"
          >
            <div className="text-fg-subtle">
              {state.url === "" ? t("app.preview.noUrl") : t("app.preview.waiting")}
            </div>
            <div className="text-[10px] text-fg-faint">{t("app.preview.startHint")}</div>
            <div className="mt-1 w-full">
              <div className="mb-1 text-[10px] uppercase tracking-wide text-fg-faint">
                {t("app.preview.runningProcesses")}
              </div>
              {runningProcesses.length === 0 ? (
                <div className="text-[10px] text-fg-faint">
                  {t("app.preview.noProcesses")}
                </div>
              ) : (
                <ul className="flex flex-col gap-1">
                  {runningProcesses.map((p) => (
                    <li
                      key={p.process_id}
                      className="flex items-center gap-1.5 rounded border border-line bg-surface px-1.5 py-1"
                    >
                      <span className="truncate font-mono text-[10px] text-fg-muted">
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

        {state.error !== null && (
          <div className="border-t border-line px-2 py-1 text-[10px] text-trace-danger">
            {state.error}
          </div>
        )}
      </div>
    </div>
  );
}
