/**
 * 首次打开看板时的 3 步可视化引导弹窗（spec §3.3）。
 *
 * 为什么是「图解」而不是一段文字说明：新用户第一次看到看板只有四个空列，
 * 缺的是**心智模型**——为什么必须先和 AI 对齐 spec/plan 再入队、为什么每张卡
 * 在独立 worktree 里跑、为什么合入要排队。这些关系用文字讲要三屏，用一张双轨
 * 流程图一眼就懂，所以第 1 步的主视觉是内联 SVG。
 *
 * 本组件只负责「怎么讲清楚」和「怎么把安装动作交出去」；「什么时候弹」「往哪个
 * 会话发指令」都在宿主（`App`）里，因为那需要看板与会话的全局状态，组件拿不到
 * 也不该拿。`rpcCall` 从宿主注入而不是自己建连接，理由同 `SettingsSkillsTab`：
 * 测试与宿主共用同一形状的接缝。
 *
 * 主题：全部颜色走语义 token（`bg-panel` / `text-fg` / `border-line` 与
 * `--trace-*`），深色与浅色主题各自成立。图上刻意不用字面色阶——SVG 里的
 * 强调点一旦写死十六进制，浅色主题下就会和背景糊成一片。
 */

import { useEffect, useId, useRef, useState } from "react";

import {
  SUPERPOWERS_MANUAL_INSTALL_CMD,
  detectSuperpowersInstall,
  type SuperpowersStatus,
} from "../lib/kanbanGuide";
import { useI18n } from "../lib/i18n";
import { getColumnTitles } from "../lib/kanbanColumns";
import { listSkills, type SkillsRpc } from "../lib/skills";
import type { RpcCall } from "../lib/rpcCall";

export interface KanbanGuideModalProps {
  open: boolean;
  /** 看板所属项目根。缺省时由服务端回落宿主 workdir（与技能面板同口径）。 */
  project?: string | null;
  rpcCall: RpcCall;
  onClose: () => void;
  /**
   * 「一键安装 Superpowers」。宿主负责新建会话并发送安装指令——弹窗不自己发，
   * 因为发送要落到「当前会话」，那是宿主的单点真相。失败时抛错，弹窗内联展示。
   */
  onInstallSuperpowers: () => Promise<void>;
}

/** 「已复制」的停留时长。够看清，又不会一直挂着让人以为还能再点一次。 */
const COPIED_RESET_MS = 2000;

/** 检测结果的三种落点。`installed` 的判定在 `detectSuperpowersInstall` 里。 */
type Probe =
  | { kind: "checking" }
  | { kind: "ready"; status: SuperpowersStatus }
  | { kind: "error" };

export function KanbanGuideModal({
  open,
  project,
  rpcCall,
  onClose,
  onInstallSuperpowers,
}: KanbanGuideModalProps) {
  const { t } = useI18n();
  /** 步骤标题：tab、面板标题与 aria 属性都从它派生；随语言即时切换。 */
  const STEPS = [
    t("kanban.guide.step.concept"),
    t("kanban.guide.step.columns"),
    t("kanban.guide.step.setup"),
  ];
  const [step, setStep] = useState(0);
  const [probe, setProbe] = useState<Probe>({ kind: "checking" });
  const [installing, setInstalling] = useState(false);
  const [installError, setInstallError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const panelRef = useRef<HTMLDivElement | null>(null);
  // 每次打开弹窗递增世代：防止上次未收尾的异步安装/复制回调在重新打开后写回脏状态。
  const openGenRef = useRef(0);
  const idPrefix = useId();
  const titleId = `${idPrefix}-title`;
  const panelId = `${idPrefix}-panel`;

  // 每次打开都从第 1 步、无错误、未提交的干净状态开始：上次留下的「已复制」
  // 或安装失败原因，放在新一轮引导里只会误导人。
  useEffect(() => {
    openGenRef.current += 1;
    if (!open) return;
    if (copyTimerRef.current !== null) {
      clearTimeout(copyTimerRef.current);
      copyTimerRef.current = null;
    }
    setStep(0);
    setProbe({ kind: "checking" });
    setInstalling(false);
    setInstallError(null);
    setCopied(false);
    // 焦点移进弹窗：否则按一下 Tab 会落回背后的侧栏，键盘用户在弹窗里「走丢」。
    // 弹窗只由用户显式点击打开（添加看板 / 使用说明），所以不算抢输入框焦点。
    panelRef.current?.focus();
  }, [open]);

  useEffect(() => {
    if (!open) return;
    // `cancelled` 而不是比对 state：关闭后（或项目变了之后）迟到的应答必须整条
    // 丢弃，否则弹窗已被用户关掉，我们还在往一个不可见的组件里写检测结果。
    let cancelled = false;
    void (async () => {
      try {
        const list = await listSkills(rpcCall as SkillsRpc, project ?? undefined);
        if (!cancelled) setProbe({ kind: "ready", status: detectSuperpowersInstall(list) });
      } catch {
        // 检测失败不该挡住引导：用户仍然可以一键安装或手动装，所以只降级文案。
        if (!cancelled) setProbe({ kind: "error" });
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [open, project, rpcCall]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  useEffect(
    () => () => {
      if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current);
    },
    [],
  );

  const runInstall = async () => {
    if (installing) return;
    const gen = openGenRef.current;
    setInstallError(null);
    setInstalling(true);
    try {
      await onInstallSuperpowers();
      // 成功时宿主会关闭弹窗并记已读；这里不抢着 setState，避免与关闭竞态。
    } catch (e) {
      if (openGenRef.current !== gen) return;
      setInstallError(
        e instanceof Error && e.message !== "" ? e.message : t("kanban.guide.setup.installFailed"),
      );
    } finally {
      if (openGenRef.current === gen) setInstalling(false);
    }
  };

  const onCopy = async () => {
    const gen = openGenRef.current;
    try {
      const write = navigator.clipboard?.writeText;
      if (!write) return;
      await write.call(navigator.clipboard, SUPERPOWERS_MANUAL_INSTALL_CMD);
    } catch {
      // 没有剪贴板权限或 webview 的 `clipboard` getter 抛错时安静降级：
      // 命令仍可手动选中复制，且绝不误报「已复制」。
      return;
    }
    if (openGenRef.current !== gen) return;
    setCopied(true);
    if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current);
    copyTimerRef.current = setTimeout(() => {
      copyTimerRef.current = null;
      if (openGenRef.current === gen) setCopied(false);
    }, COPIED_RESET_MS);
  };

  if (!open) return null;

  const primaryButton =
    "shrink-0 rounded-md border border-line-strong bg-raised px-3 py-1.5 text-xs font-medium text-fg hover:bg-panel disabled:cursor-default disabled:opacity-60";
  const secondaryButton =
    "shrink-0 rounded-md px-3 py-1.5 text-xs text-fg-muted hover:bg-raised hover:text-fg";

  return (
    <div
      // 遮罩自己也是一层「可点区域」：只有点在遮罩本身（而不是卡片内部）时
      // 才关闭，否则卡片里任何一次点击都会冒泡上来把弹窗关掉。
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="flex max-h-[85vh] w-full max-w-[40rem] flex-col rounded-xl border border-line-strong bg-panel text-fg shadow-xl"
      >
        <header className="flex shrink-0 items-center justify-between border-b border-line px-4 py-3">
          <h2 id={titleId} className="text-sm font-semibold text-fg">
            {t("kanban.guide.title")}
          </h2>
          <button
            type="button"
            aria-label={t("common.close")}
            onClick={onClose}
            className="shrink-0 rounded px-2 py-0.5 text-base leading-none text-fg-muted hover:bg-raised hover:text-fg"
          >
            ×
          </button>
        </header>

        <div
          role="tablist"
          aria-label={t("kanban.guide.stepsAria")}
          className="flex shrink-0 gap-1 overflow-x-auto border-b border-line px-3 py-2"
        >
          {STEPS.map((label, index) => (
            <button
              key={label}
              type="button"
              role="tab"
              id={`${idPrefix}-tab-${index}`}
              aria-selected={step === index}
              aria-controls={panelId}
              onClick={() => setStep(index)}
              className={
                step === index
                  ? "flex shrink-0 items-center gap-1.5 rounded-md bg-raised px-2.5 py-1 text-xs font-medium text-fg"
                  : "flex shrink-0 items-center gap-1.5 rounded-md px-2.5 py-1 text-xs text-fg-muted hover:bg-raised hover:text-fg"
              }
            >
              {/* 圆点只是视觉序号：label 里已经有「1.」，不隐藏会被读屏念成「11.」。 */}
              <span
                aria-hidden="true"
                className={
                  step === index
                    ? "flex h-4 w-4 items-center justify-center rounded-full bg-trace-info/20 text-[10px] text-trace-info"
                    : "flex h-4 w-4 items-center justify-center rounded-full bg-raised text-[10px] text-fg-subtle"
                }
              >
                {index + 1}
              </span>
              <span>{`${index + 1}. ${label}`}</span>
            </button>
          ))}
        </div>

        <div
          ref={panelRef}
          tabIndex={-1}
          role="tabpanel"
          id={panelId}
          aria-labelledby={`${idPrefix}-tab-${step}`}
          className="min-h-0 flex-1 overflow-y-auto px-4 py-4 outline-none"
        >
          {step === 0 && <StepConcept />}
          {step === 1 && <StepColumns />}
          {step === 2 && (
            <StepSetup
              probe={probe}
              installing={installing}
              installError={installError}
              copied={copied}
              onInstall={runInstall}
              onCopy={onCopy}
            />
          )}
        </div>

        <footer className="flex shrink-0 items-center justify-between gap-2 border-t border-line px-4 py-2.5">
          <span className="text-xs tabular-nums text-fg-subtle">{t("kanban.guide.stepProgress", { current: step + 1, total: STEPS.length })}</span>
          <div className="flex items-center gap-1.5">
            {step > 0 && (
              <button type="button" onClick={() => setStep(step - 1)} className={secondaryButton}>
                {t("kanban.guide.previous")}
              </button>
            )}
            {step < STEPS.length - 1 ? (
              <button
                type="button"
                onClick={() => setStep(step + 1)}
                className={primaryButton}
              >
                {t("kanban.guide.next")}
              </button>
            ) : (
              <button type="button" onClick={onClose} className={primaryButton}>
                {t("kanban.guide.start")}
              </button>
            )}
          </div>
        </footer>
      </div>
    </div>
  );
}

/** 第 1 步：把「想清楚」和「写代码」拆开——双轨流程图 + 三条价值。 */
function StepConcept() {
  const { t } = useI18n();
  return (
    <div className="space-y-3">
      <div className="space-y-1">
        <p className="text-sm font-medium text-fg">{t("kanban.guide.concept.title")}</p>
        <p className="text-xs text-fg-muted">
          {t("kanban.guide.concept.body")}
        </p>
      </div>

      <DualTrackDiagram />

      <div className="grid grid-cols-3 gap-2">
        <ValueCard
          title={t("kanban.guide.value.noScreen.title")}
          body={t("kanban.guide.value.noScreen.body")}
        />
        <ValueCard
          title={t("kanban.guide.value.isolated.title")}
          body={t("kanban.guide.value.isolated.body")}
        />
        <ValueCard
          title={t("kanban.guide.value.serialMerge.title")}
          body={t("kanban.guide.value.serialMerge.body")}
        />
      </div>
    </div>
  );
}

function ValueCard({ title, body }: { title: string; body: string }) {
  return (
    <div className="rounded-lg border border-line bg-surface px-2.5 py-2">
      <p className="text-xs font-medium text-fg">{title}</p>
      <p className="mt-0.5 text-[11px] leading-relaxed text-fg-muted">{body}</p>
    </div>
  );
}

/**
 * 双轨流程图（spec §3.3.2）。
 *
 * 上轨是**前台对话**里发生的事，下轨是看板**后台**接管之后的事；中间那条虚线
 * 箭头就是交接点「说一句『加到看板』」。用 SVG 而不是 flex 盒子，是因为交接
 * 箭头必须跨两条轨，用 DOM 拼会变成一堆绝对定位。
 *
 * `viewBox` + `w-full` 让它随卡片宽度缩放；颜色全部来自 token，深色浅色都成立。
 */
function DualTrackDiagram() {
  const { t } = useI18n();
  const node = (x: number, y: number, w: number, primary: string, secondary?: string) => (
    <g key={`${x}-${y}-${primary}`}>
      <rect
        x={x}
        y={y}
        width={w}
        height={44}
        rx={7}
        fill="var(--surface)"
        stroke="var(--line)"
      />
      <text
        x={x + w / 2}
        y={y + (secondary === undefined ? 26 : 20)}
        textAnchor="middle"
        fontSize={10.5}
        fill="currentColor"
      >
        {primary}
      </text>
      {secondary !== undefined && (
        <text
          x={x + w / 2}
          y={y + 33}
          textAnchor="middle"
          fontSize={8.5}
          fill="var(--fg-subtle)"
        >
          {secondary}
        </text>
      )}
    </g>
  );

  const arrow = (x1: number, y1: number, x2: number, y2: number, key: string) => (
    <g key={key}>
      <line
        x1={x1}
        y1={y1}
        x2={x2}
        y2={y2}
        stroke="var(--line-strong)"
        strokeWidth={1}
      />
      <polygon
        points={`${x2},${y2} ${x2 - 5},${y2 - 3} ${x2 - 5},${y2 + 3}`}
        fill="var(--line-strong)"
      />
    </g>
  );

  return (
    <svg
      viewBox="0 0 600 186"
      role="img"
      aria-label={t("kanban.guide.diagram.aria")}
      className="w-full"
    >
      <text x={8} y={13} fontSize={10} fill="var(--trace-info)">
        {t("kanban.guide.diagram.topLabel")}
      </text>
      {node(8, 20, 140, t("kanban.guide.diagram.node.brainstorm"), "brainstorming")}
      {arrow(150, 42, 160, 42, "a1")}
      {node(162, 20, 140, t("kanban.guide.diagram.node.spec"), "spec")}
      {arrow(304, 42, 314, 42, "a2")}
      {node(316, 20, 140, t("kanban.guide.diagram.node.plan"), "plan")}
      {arrow(458, 42, 468, 42, "a3")}
      {node(470, 20, 122, t("kanban.guide.diagram.node.enqueue"))}

      <line
        x1={300}
        y1={70}
        x2={300}
        y2={104}
        stroke="var(--trace-warning)"
        strokeWidth={1.2}
        strokeDasharray="4 3"
      />
      <polygon points="300,108 295,100 305,100" fill="var(--trace-warning)" />
      <text x={308} y={92} fontSize={9.5} fill="var(--trace-warning)">
        {t("kanban.guide.diagram.handoff")}
      </text>

      <text x={8} y={122} fontSize={10} fill="var(--trace-success)">
        {t("kanban.guide.diagram.bottomLabel")}
      </text>
      {node(8, 129, 186, t("kanban.guide.diagram.node.worktree"))}
      {arrow(196, 151, 206, 151, "b1")}
      {node(208, 129, 186, t("kanban.guide.diagram.node.verify"))}
      {arrow(396, 151, 406, 151, "b2")}
      {node(408, 129, 184, t("kanban.guide.diagram.node.mergeQueue"), t("kanban.guide.diagram.node.mergeQueueHint"))}
    </svg>
  );
}

/** 一列的缩略示意：列名 + 若干「卡」+ 一句这列意味着什么。 */
function MiniColumn({
  title,
  hint,
  cards,
  accent,
  emphasized = false,
}: {
  title: string;
  hint: string;
  cards: { title: string; meta?: string }[];
  accent: string;
  emphasized?: boolean;
}) {
  return (
    <div
      className={
        emphasized
          ? "flex min-w-0 flex-1 flex-col gap-1 rounded-lg border border-trace-warning bg-surface px-2 py-2"
          : "flex min-w-0 flex-1 flex-col gap-1 rounded-lg border border-line bg-surface px-2 py-2"
      }
    >
      <div className="flex items-center gap-1.5">
        <span
          className="h-1.5 w-1.5 shrink-0 rounded-full"
          style={{ backgroundColor: accent }}
        />
        <span className="truncate text-[11px] font-medium text-fg">{title}</span>
      </div>
      <div className="space-y-1">
        {cards.map((card) => (
          <div key={card.title} className="rounded border border-line bg-panel px-1.5 py-1">
            <p className="text-[10.5px] leading-snug text-fg">{card.title}</p>
            {card.meta !== undefined && (
              <p className="truncate text-[9.5px] text-fg-subtle">{card.meta}</p>
            )}
          </div>
        ))}
      </div>
      <p className="text-[10px] leading-relaxed text-fg-muted">{hint}</p>
    </div>
  );
}

function LegendDot({ color, label }: { color: string; label: string }) {
  return (
    <span className="flex items-center gap-1 text-[10.5px] text-fg-muted">
      <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: color }} />
      {label}
    </span>
  );
}

/** 第 2 步：四列运转——每张卡在哪、什么时候需要你。 */
function StepColumns() {
  const { t } = useI18n();
  const columnTitles = getColumnTitles();
  return (
    <div className="space-y-3">
      <div className="space-y-1">
        <p className="text-sm font-medium text-fg">{t("kanban.guide.columns.title")}</p>
        <p className="text-xs text-fg-muted">
          {t("kanban.guide.columns.body")}
        </p>
      </div>

      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <LegendDot color="var(--trace-info)" label={t("kanban.guide.legend.ai")} />
        <LegendDot color="var(--trace-warning)" label={t("kanban.guide.legend.needsYou")} />
        <LegendDot color="var(--trace-success)" label={t("kanban.guide.legend.ended")} />
      </div>

      <div className="flex items-stretch gap-1">
        <MiniColumn
          title={columnTitles.queued}
          accent="var(--trace-info)"
          cards={[
            { title: t("kanban.guide.card.idea"), meta: "pre_queued" },
            { title: t("kanban.guide.card.ready"), meta: "queued" },
          ]}
          hint={t("kanban.guide.hint.queued")}
        />
        <span className="self-center text-xs text-fg-subtle">→</span>
        <MiniColumn
          title={columnTitles.doing}
          accent="var(--trace-info)"
          cards={[
            { title: t("kanban.guide.card.implementing") },
            { title: t("kanban.guide.card.mergingQueue") },
          ]}
          hint={t("kanban.guide.hint.doing")}
        />
        <span className="self-center text-xs text-fg-subtle">→</span>
        <MiniColumn
          title={columnTitles.needDecision}
          accent="var(--trace-warning)"
          emphasized
          cards={[
            { title: t("kanban.guide.card.pendingDecision") },
            { title: t("kanban.guide.card.doneMerge") },
          ]}
          hint={t("kanban.guide.hint.needDecision")}
        />
        <span className="self-center text-xs text-fg-subtle">→</span>
        <MiniColumn
          title={columnTitles.done}
          accent="var(--trace-success)"
          cards={[{ title: t("kanban.guide.card.mergedMain") }]}
          hint={t("kanban.guide.hint.done")}
        />
      </div>

      <p className="rounded-lg border border-line bg-surface px-2.5 py-2 text-[11px] text-fg-muted">
        {t("kanban.guide.caption.clickCard")}
      </p>
    </div>
  );
}

/** 检测卡片的状态点 + 结论，四种状态共用同一版式。 */
function ProbeBadge({ color, label }: { color: string; label: string }) {
  return (
    <span className="flex items-center gap-1.5 text-xs font-medium text-fg">
      <span className="h-2 w-2 rounded-full" style={{ backgroundColor: color }} />
      {label}
    </span>
  );
}

/** 第 3 步：Superpowers 检测与一键安装 + 手动命令 + 三步清单。 */
function StepSetup({
  probe,
  installing,
  installError,
  copied,
  onInstall,
  onCopy,
}: {
  probe: Probe;
  installing: boolean;
  installError: string | null;
  copied: boolean;
  onInstall: () => void;
  onCopy: () => void;
}) {
  const { t } = useI18n();
  const installLabel = installing
    ? t("kanban.guide.setup.installing")
    : t("kanban.guide.setup.install");
  const installButton = (
    <button
      type="button"
      disabled={installing}
      onClick={onInstall}
      className="shrink-0 rounded-md border border-line-strong bg-raised px-3 py-1.5 text-xs font-medium text-fg hover:bg-panel disabled:cursor-default disabled:opacity-60"
    >
      {installLabel}
    </button>
  );

  return (
    <div className="space-y-3">
      <div className="space-y-1">
        <p className="text-sm font-medium text-fg">{t("kanban.guide.setup.title")}</p>
        <p className="text-xs text-fg-muted">
          {t("kanban.guide.setup.body")}
        </p>
      </div>

      <div className="space-y-2 rounded-lg border border-line bg-surface px-3 py-2.5">
        {probe.kind === "checking" && (
          <p className="text-xs text-fg-muted">{t("kanban.guide.setup.checking")}</p>
        )}

        {probe.kind === "error" && (
          <>
            <p className="text-xs text-fg-muted">
              {t("kanban.guide.setup.detectError")}
            </p>
            <div className="flex items-center justify-between gap-2">{installButton}</div>
          </>
        )}

        {probe.kind === "ready" &&
          (probe.status.installed ? (
            <>
              <div className="flex items-center justify-between gap-2">
                <ProbeBadge color="var(--trace-success)" label={t("kanban.guide.setup.ready")} />
                <button
                  type="button"
                  disabled={installing}
                  onClick={onInstall}
                  className="shrink-0 rounded-md px-2.5 py-1 text-[11px] text-fg-muted hover:bg-raised hover:text-fg disabled:cursor-default disabled:opacity-60"
                >
                  {installing ? t("kanban.guide.setup.installing") : t("kanban.guide.setup.reinstall")}
                </button>
              </div>
              <div className="flex flex-wrap gap-1">
                {probe.status.matchedSkills.map((skill) => (
                  <span
                    key={skill}
                    className="rounded-full border border-line bg-panel px-2 py-0.5 text-[10.5px] text-fg-muted"
                  >
                    {skill}
                  </span>
                ))}
              </div>
            </>
          ) : (
            <>
              <ProbeBadge color="var(--trace-warning)" label={t("kanban.guide.setup.missing")} />
              <p className="text-[11px] leading-relaxed text-fg-muted">
                {t("kanban.guide.setup.missingBody")}
              </p>
              {probe.status.missingSkills.length > 0 && (
                <p className="text-[10.5px] text-fg-subtle">
                  {t("kanban.guide.setup.missingList", { skills: probe.status.missingSkills.join("、") })}
                </p>
              )}
              <div className="flex items-center justify-between gap-2">{installButton}</div>
            </>
          ))}

        {installError !== null && (
          <p
            role="alert"
            className="break-all rounded border border-trace-warning/60 bg-panel px-2 py-1.5 text-[11px] text-fg"
          >
            {installError}
          </p>
        )}
      </div>

      <details className="rounded-lg border border-line bg-surface px-3 py-2">
        <summary className="cursor-pointer select-none text-xs text-fg-muted hover:text-fg">
          {t("kanban.guide.setup.manual")}
        </summary>
        <pre className="mt-2 overflow-x-auto rounded bg-panel p-2 font-mono text-[10.5px] leading-relaxed text-fg-muted">
          {SUPERPOWERS_MANUAL_INSTALL_CMD}
        </pre>
        <div className="mt-1.5 flex items-center gap-2">
          <button
            type="button"
            onClick={onCopy}
            className="rounded border border-line px-2 py-0.5 text-[11px] text-fg hover:bg-raised"
          >
            {t("kanban.guide.setup.copyCommand")}
          </button>
          {copied && <span className="text-[11px] text-fg-subtle">{t("common.copied")}</span>}
        </div>
      </details>

      <div className="rounded-lg border border-line bg-surface px-3 py-2">
        <p className="text-xs font-medium text-fg">{t("kanban.guide.setup.quickstart")}</p>
        <ol className="mt-1 list-decimal space-y-1 pl-4 text-[11px] leading-relaxed text-fg-muted">
          <li>{t("kanban.guide.setup.step1")}</li>
          <li>
            {t("kanban.guide.setup.step2")}
          </li>
          <li>
            {t("kanban.guide.setup.step3")}
          </li>
        </ol>
      </div>
    </div>
  );
}
