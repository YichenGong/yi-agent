/**
 * 右侧的会话详情栏：`[子 agent | Git Diff]` 两个 Tab，整列高。
 *
 * 它与**左侧会话侧栏同级**（都是主体行的独立列），而不是聊天区下方的一块内容——
 * Git Diff 是会话级的视图，本就不该跟"聊天流"挤在同一列里。子 agent 的列表与
 * 它的轨迹详情也收在「子 agent」这个 Tab 内，故轨迹不再单独占一处。
 *
 * 宽度可拖拽调整，持久化在 `lib/panelWidth.ts`（与左侧栏同一套约定）。
 * 左缘的拖拽手柄只在桌面端出现：手机端它是抽屉，宽度由媒体查询定。
 *
 * 可见性由 `App` 的 `panelOpen` 管（入口在状态栏那颗图标）。
 */
import { useEffect, useRef, useState } from "react";
import { SubagentTrace } from "./SubagentTrace";
import { GitDiffView } from "./GitDiffView";
import { SubagentRail } from "./SubagentRail";
import { ProcessRail } from "./ProcessRail";
import { ProcessDetail } from "./ProcessDetail";
import { SubagentStatusIcon } from "./SubagentStatusIcon";
import { ProcessStatusIcon } from "./ProcessStatusIcon";
import type { SubagentRow } from "../lib/subagents";
import { activeProcessCount, aggregateProcessStatus } from "../lib/processes";
import type { ProcessInfo } from "../lib/protocol";
import {
  clampPanelWidth,
  loadPanelWidth,
  savePanelWidth,
} from "../lib/panelWidth";
import type { ComponentProps } from "react";
import { useI18n } from "../lib/i18n";
import { InferencePanel } from "./InferencePanel";
import type { ThreadTelemetrySnapshot } from "../lib/inferenceTelemetry";
import { LivePreviewPanel, type LivePreviewPanelProps } from "./LivePreviewPanel";

export type Tab = "subagents" | "diff" | "processes" | "inference" | "preview";

/**
 * 演示态的临时栏宽（px）。
 *
 * 只放大**展示宽度**：它绝不写进 `savePanelWidth`，退出演示模式或切走 Tab 时
 * 精确还原用户的日常宽度（spec §5.2 / §6）。
 */
const DEMO_PANEL_WIDTH = 520;

/**
 * 实时预览台的演示加宽（px）。
 *
 * 预览画面需要比 360px 的日常栏宽更大的画布才看得出布局；与推理演示同一机制：
 * 只放大**展示宽度**，绝不写进 `savePanelWidth`，切走预览 Tab 或退出演示即还原。
 */
const DEMO_PREVIEW_WIDTH = 640;

/** 视口安全上限：临时扩宽也不许把聊天区挤到不可用。 */
const VIEWPORT_SAFETY_RATIO = 0.6;
const VIEWPORT_SAFETY_MIN = 320;

/**
 * 演示宽度再受视口约束：最多占视口宽度的 `VIEWPORT_SAFETY_RATIO`，且下限为
 * `VIEWPORT_SAFETY_MIN`（否则极窄窗口下栏会缩到不可读）。视口宽度不可知
 * （SSR / 测试未定义）时原样返回，让桌面默认宽度生效。
 */
function viewportSafeWidth(desired: number, viewportWidth: number): number {
  if (!Number.isFinite(viewportWidth) || viewportWidth <= 0) return desired;
  const cap = Math.max(
    VIEWPORT_SAFETY_MIN,
    Math.floor(viewportWidth * VIEWPORT_SAFETY_RATIO),
  );
  // 下限 320 是为了可读，但窗口本身窄于 320 时它会把栏顶出视口；此时以视口
  // 为硬上限，宁可挤也不溢出。
  return Math.min(desired, cap, viewportWidth);
}

export function ThreadDetailPanel({
  tab,
  onTabChange,
  onClose,
  railRows,
  activeCount,
  selectedTaskId,
  onOpenTask,
  traceProps,
  diffProps,
  processProps,
  isMobile,
  inferenceTelemetryEnabled = false,
  inferenceProps,
  livePreviewEnabled = false,
  previewProps,
}: {
  tab: Tab;
  onTabChange: (t: Tab) => void;
  onClose: () => void;
  /** 本会话的子 agent 卡片列表。 */
  railRows: SubagentRow[];
  /**
   * 这批行里还在跑的数量，由 `App` 算好传进来。
   *
   * **不要**在这里重新过滤：状态栏入口显示的是同一个数，两处各自算一遍就必然
   * 有机会分叉（入口曾在旁支视图里硬置 0，于是同一批子 agent 在入口写「N」、
   * 在 Tab 栏写「active/N」）。计数只有一个来源，判据在 `activeSubagentCount`。
   */
  activeCount: number;
  /** 正在下钻的任务；为 null 时「子 agent」Tab 显示卡片列表。 */
  selectedTaskId: string | null;
  onOpenTask: (taskId: string) => void;
  /** 选中任务时的轨迹详情 props；`selectedTaskId` 为 null 时该位为 null。 */
  traceProps: ComponentProps<typeof SubagentTrace> | null;
  diffProps: ComponentProps<typeof GitDiffView>;
  /** 「后台进程」Tab 的全部 props；列表/详情二选一由 `selectedProcessId` 决定。 */
  processProps: {
    processes: ProcessInfo[];
    selectedProcessId: string | null;
    onOpenProcess: (processId: string) => void;
    onCloseProcess: () => void;
    output: { stdout: string; stderr: string; truncated: boolean } | null;
    onKill: () => Promise<void>;
  };
  /** 手机端不渲染拖拽手柄（那里宽度由媒体查询定）。 */
  isMobile: boolean;
  /**
   * 推理遥测偏好 `inference_telemetry_enabled`（设置 → 特色功能）。为假时不渲染「推理速度」Tab，
   * 侧栏与改动前逐像素一致。
   */
  inferenceTelemetryEnabled?: boolean;
  /** 「推理速度」Tab 的面板 props；缺省时该 Tab 渲染空态而不是崩掉。 */
  inferenceProps?: {
    snapshot: ThreadTelemetrySnapshot;
    demoMode: boolean;
    onToggleDemoMode: () => void;
  };
  /**
   * 实时预览实验开关（`live_preview`）。为假时不渲染「实时预览」Tab，
   * 侧栏与改动前逐像素一致。
   */
  livePreviewEnabled?: boolean;
  /**
   * 「实时预览」Tab 的面板 props。
   *
   * `threadId` 只用作 key：换会话时必须**卸载** iframe（否则旧会话的画面会连着
   * 旧 dev server 继续活着），而同会话内切 Tab 只隐藏、不卸载（保活）。
   */
  previewProps?: LivePreviewPanelProps & { threadId: string };
}) {
  const { t } = useI18n();
  const [width, setWidth] = useState(loadPanelWidth);
  const [dragging, setDragging] = useState(false);
  const [viewportWidth, setViewportWidth] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth : 0,
  );
  const widthRef = useRef(width);
  const cleanupDrag = useRef<(() => void) | null>(null);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const onResize = () => setViewportWidth(window.innerWidth);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  const previewDemoActive =
    !isMobile && tab === "preview" && previewProps?.state.demoWide === true;
  const inferenceDemoActive =
    !isMobile && tab === "inference" && inferenceProps?.demoMode === true;

  const demoWidth = inferenceDemoActive
    ? viewportSafeWidth(Math.max(width, DEMO_PANEL_WIDTH), viewportWidth)
    : previewDemoActive
      ? viewportSafeWidth(Math.max(width, DEMO_PREVIEW_WIDTH), viewportWidth)
      : null;
  const effectiveWidth = demoWidth ?? width;

  // 手柄在左缘，往左拖是变宽：故位移取反。其余（清理、body 样式、blur 兜底）
  // 与 `ThreadSidebar` 的右缘手柄逐条对齐，避免两处行为漂移。
  const onHandleDown = (e: React.MouseEvent) => {
    e.preventDefault();
    cleanupDrag.current?.();
    const startX = e.clientX;
    const startWidth = effectiveWidth;
    let exitedDemo = false;
    const prevCursor = document.body.style.cursor;
    const prevUserSelect = document.body.style.userSelect;

    const onMove = (ev: MouseEvent) => {
      const delta = ev.clientX - startX;
      if (delta === 0) return;
      if (!exitedDemo) {
        if (previewDemoActive) {
          exitedDemo = true;
          previewProps?.state.toggleDemoWide();
        } else if (inferenceDemoActive) {
          exitedDemo = true;
          inferenceProps?.onToggleDemoMode();
        }
      }
      const next = clampPanelWidth(startWidth - delta);
      widthRef.current = next;
      setWidth(next);
    };

    const cleanup = () => {
      document.removeEventListener("mousemove", onMove);
      document.removeEventListener("mouseup", onUp);
      window.removeEventListener("blur", onBlur);
      document.body.style.cursor = prevCursor;
      document.body.style.userSelect = prevUserSelect;
      setDragging(false);
      cleanupDrag.current = null;
    };

    const onUp = () => {
      cleanup();
      savePanelWidth(widthRef.current);
    };

    const onBlur = () => {
      cleanup();
      savePanelWidth(widthRef.current);
    };

    setDragging(true);
    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";
    document.addEventListener("mousemove", onMove);
    document.addEventListener("mouseup", onUp);
    window.addEventListener("blur", onBlur);
    cleanupDrag.current = cleanup;
  };

  useEffect(() => () => cleanupDrag.current?.(), []);

  // 标签一律不换行。260px 最窄宽 + 大字号下「子 agent」会被折成「子 / agent」，
  // 每个标签都变两行，行高从 20px 撑到 36px：折行必须禁掉。间距收到 `px-1` 后
  // 三个标签在最窄最挤的格子里正好放得下；`overflow-x-auto` 只是兜底（更长的
  // 计数出现时宁可横滑，也不让标题被切掉一半）。
  //
  // 焦点环必须自带 `outline-offset-[-2px]`：`overflow-x-auto` 让标签条成了滚动
  // 容器，而滚动容器会裁掉画在 border box 之外的东西——浏览器默认焦点环正是向外
  // 画的，于是上下两条边被裁掉。负偏移等于环宽（2px）时整圈都落在 border box
  // 之内，裁不到。这与 `SubagentRail` 的行、筛选按钮是同一套约定。
  const tabClass = (t: Tab) =>
    `shrink-0 whitespace-nowrap border-b-2 px-1.5 py-2 text-xs transition-colors focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle ${
      tab === t
        ? "border-accent-solid font-medium text-accent-fg"
        : "border-transparent text-fg-muted hover:text-fg"
    }`;

  // 有活跃子 agent 时 Tab 栏也要能看出来：栏收起时那是状态栏入口的事，
  // 栏展开时用户眼睛在 Tab 栏上（spec §4.1）。数与入口共用 `activeCount` 属性。
  //
  // 后台进程同理：计数与汇总状态都在这里从同一份列表推出，与状态栏入口同一套
  // 判据（`activeProcessCount` / `aggregateProcessStatus`），免得两处各说一套。
  //
  // 演示态的临时宽度：见上方 `previewDemoActive` / `inferenceDemoActive`。它从不
  // 写回 `savePanelWidth`——那是用户的日常宽度，退出演示模式/切走 Tab 必须精确
  // 还原，并受视口安全上限约束，避免窄窗口下把聊天区挤没。

  const activeProcesses = activeProcessCount(processProps.processes);
  const processStatus = aggregateProcessStatus(processProps.processes);

  return (
    <aside
      aria-label={t("app.aria.detailPanel")}
      className="relative flex min-h-0 shrink-0 flex-col border-l border-line bg-surface"
      style={isMobile ? undefined : { width: effectiveWidth }}
    >
      {/* 拖拽手柄：贴左缘，只在桌面端出现（与左侧栏右缘手柄同一形态）。 */}
      {!isMobile && (
        <div
          role="separator"
          aria-label={t("app.detail.resizeAria")}
          aria-orientation="vertical"
          onMouseDown={onHandleDown}
          className="absolute inset-y-0 left-0 z-30 w-1.5 cursor-col-resize hover:bg-raised/50"
        />
      )}
      <div className="flex items-center justify-between gap-1 border-b border-line px-2.5">
        {/*
          标签条自己横向滚动：这是兜底，不是主路径。260px + 大字号下三个标签
          刚好放得进一行，而标签一旦长过可用宽度（计数变多、文案变长），横滑至少
          还能让每个标签完整可见——折成两行则会把行高翻倍、把标题切一半。
          滚动容器需要 `min-w-0`，否则 flex 子项的最小内容宽度会阻止它收缩。
        */}
        <div
          role="tablist"
          className="flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto [scrollbar-width:none]"
        >
          <button
            type="button"
            role="tab"
            aria-selected={tab === "subagents"}
            className={`flex items-center gap-[3px] ${tabClass("subagents")}`}
            onClick={() => onTabChange("subagents")}
          >
            <span>{t("app.detail.tab.subagents")}</span>
            {activeCount > 0 ? (
              <>
                <SubagentStatusIcon state="running" size="sm" />
                <span className="tabular-nums">
                  {activeCount}/{railRows.length}
                </span>
              </>
            ) : railRows.length > 0 ? (
              <span className="tabular-nums"> {railRows.length}</span>
            ) : null}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "processes"}
            className={`flex items-center gap-[3px] ${tabClass("processes")}`}
            onClick={() => onTabChange("processes")}
          >
            <span>{t("app.detail.tab.processes")}</span>
            {activeProcesses > 0 ? (
              <>
                <ProcessStatusIcon status={processStatus} size="sm" />
                <span className="tabular-nums">
                  {activeProcesses}/{processProps.processes.length}
                </span>
              </>
            ) : processProps.processes.length > 0 ? (
              <span className="tabular-nums"> {processProps.processes.length}</span>
            ) : null}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "diff"}
            className={tabClass("diff")}
            onClick={() => onTabChange("diff")}
          >
            {t("app.detail.tab.diff")}
          </button>
          {/*
            实时预览 Tab 沿用实验开关（`live_preview`）：实验开关关着时连按钮都不渲染。
          */}
          {livePreviewEnabled && (
            <button
              type="button"
              role="tab"
              aria-selected={tab === "preview"}
              className={tabClass("preview")}
              onClick={() => onTabChange("preview")}
            >
              {t("app.detail.tab.preview")}
            </button>
          )}
          {/*
            推理速度 Tab 只在偏好 `inference_telemetry_enabled` 打开时出现（经
            `ui/settings/read` 采纳，不依赖 `flags/list`）；关着时这里连按钮都不渲染。
          */}
          {inferenceTelemetryEnabled && (
            <button
              type="button"
              role="tab"
              aria-selected={tab === "inference"}
              className={tabClass("inference")}
              onClick={() => onTabChange("inference")}
            >
              {t("app.detail.tab.inference")}
            </button>
          )}
        </div>
        <button
          type="button"
          aria-label={t("app.detail.close")}
          className="shrink-0 rounded px-1 text-xs text-fg-subtle hover:text-fg-muted"
          onClick={onClose}
        >
          <span aria-hidden="true">✕</span>
        </button>
      </div>

      <div className="relative flex min-h-0 flex-1 flex-col">
        {dragging && (
          <div
            data-testid="detail-panel-drag-shield"
            aria-hidden="true"
            className="absolute inset-0 z-20 cursor-col-resize"
          />
        )}
        {/*
          实时预览的**保活宿主**：只要开关开着、预览 props 在，iframe 就始终挂载，
          切到别的 Tab 时只加 `hidden`（display:none），切回来画面与游戏进度原封
          不动（spec §4.3「切 Tab 保活策略」）。

          卸载只发生在三种情况：
          - `livePreviewEnabled` 变假（App 同时会把 Tab 切走）；
          - `previewProps` 消失；
          - 换会话 —— `key={threadId}` 让整棵子树重建，旧会话的 iframe 与 dev
            server 连接随之销毁（这是刻意的：不同会话连着不同的本地服务）。
        */}
        {livePreviewEnabled && previewProps ? (
          <div
            key={previewProps.threadId}
            className={tab === "preview" ? "flex min-h-0 flex-1 flex-col" : "hidden"}
          >
            <LivePreviewPanel {...previewProps} />
          </div>
        ) : null}
        {tab === "subagents" ? (
          selectedTaskId && traceProps ? (
            /*
              退回列表的路只有 `SubagentTrace` 的面包屑（`‹ 全部` → `onBack`，在
              `App` 里本就绑到 `leaveSubagentTask`）。这里再画一个「← 返回子 agent
              列表」就是同一个动作的第二个入口，只会让人犹豫点哪个。
            */
            <SubagentTrace {...traceProps} />
          ) : (
            <SubagentRail
              rows={railRows}
              onOpen={onOpenTask}
              selectedTaskId={selectedTaskId}
              embedded
            />
          )
        ) : tab === "inference" ? (
          // `inferenceProps` 缺省只可能出现在「开关开着但宿主还没组好快照」的
          // 一瞬：渲染空态比让面板去读一个伪造的快照更诚实。
          inferenceProps ? (
            <InferencePanel {...inferenceProps} />
          ) : null
        ) : tab === "diff" ? (
          <GitDiffView {...diffProps} />
        ) : processProps.selectedProcessId &&
          processProps.processes.some((p) => p.process_id === processProps.selectedProcessId) ? (
          <ProcessDetail
            info={
              processProps.processes.find(
                (p) => p.process_id === processProps.selectedProcessId,
              )!
            }
            output={processProps.output}
            onClose={processProps.onCloseProcess}
            onKill={processProps.onKill}
          />
        ) : tab === "preview" ? null : (
          <ProcessRail
            processes={processProps.processes}
            selectedProcessId={processProps.selectedProcessId}
            onOpen={processProps.onOpenProcess}
            embedded
          />
        )}
      </div>
    </aside>
  );
}
