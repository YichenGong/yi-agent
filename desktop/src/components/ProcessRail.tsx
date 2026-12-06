/**
 * 主对话旁的受管后台进程列表。
 *
 * 与「子 agent」并列成 tab、可折叠，不是弹窗：用户要能在读主对话的同时瞥见后台
 * 服务是否还活着。点一行回调 `onOpen(processId)` 进入详情。
 *
 * 三种克制（与 `SubagentRail` 同一套理由）：
 * - **状态只从 `processPresentation()` 读**，这里不再写一份 switch：本地分支一旦
 *   落后，列表就会给 `failed_to_start` 配灰色、给 `killed` 配红色，和详情页对不上；
 * - **无边框线性行**取代圆角卡片与 `[状态]` 方括号。侧栏最窄 260px，卡片边框 +
 *   方括号 + pid 会把一行挤成三行；线性行用左侧 2px 语义边线表达选中，让命令有地
 *   方呼吸；
 * - **颜色不是唯一信号**。图标说形状、副行说文字，色弱用户与「深色主题里 warning
 *   和 danger 都偏暖」都不至于失读。
 */
import { useState } from "react";
import type { ProcessInfo } from "../lib/protocol";
import {
  formatElapsed,
  partitionProcesses,
  processDisplayName,
  processPresentation,
  requestsIdleSleepPrevention,
} from "../lib/processes";
import { ProcessStatusIcon } from "./ProcessStatusIcon";
import { useI18n } from "../lib/i18n";

/**
 * 这一行的副行该说什么（spec §5.2）。
 *
 * 活跃态说「在跑什么」（命令），终态说「为什么结束」（退出码 / 失败原因）。终态
 * 再复述命令没有信息量：用户要判断的是「它成功了吗」，不是「它原本跑什么」。
 */
function Subline({ info }: { info: ProcessInfo }) {
  const { t } = useI18n();
  const state = info.status.state;

  if (state === "starting") {
    // 命令拉起之前，光给命令看不出它在等什么；「启动中」是这一行唯一的新信息。
    return (
      <>
        <span className="text-fg-subtle">{t("process.rail.startingPrefix")}</span>
        <span className="font-mono text-fg-subtle">{info.command}</span>
      </>
    );
  }

  if (state === "running" || state === "ready") {
    return <span className="font-mono text-fg-subtle">{info.command}</span>;
  }

  if (state === "exited") {
    // 退出码解析与 `processPresentation()` 同源：`exit_code` 优先，回落 `status.code`。
    // 只读 `exit_code` 会让「旧 sidecar 只回 status.code」的行丢掉退出码。
    const code = info.exit_code ?? info.status.code ?? null;
    const abnormal = code !== null && code !== 0;
    const suffix = code !== null ? t("process.exitCodeSuffix", { code }) : "";
    return (
      <span className={abnormal ? "text-trace-danger" : "text-fg-subtle"}>
        {`${processPresentation(info.status, info.exit_code).label}${suffix}`}
      </span>
    );
  }

  if (state === "failed_to_start") {
    const reason = info.status.reason;
    const suffix = reason !== undefined && reason.length > 0 ? t("process.reasonSuffix", { reason }) : "";
    return (
      <span className="text-trace-danger">
        {t("common.process.failedToStart")}
        {suffix}
      </span>
    );
  }

  if (state === "killed") {
    return <span className="text-fg-subtle">{t("common.process.killed")}</span>;
  }

  // 后端将来加状态时不至于显示空白：原样回显，不猜语义。
  return <span className="text-fg-subtle">{processPresentation(info.status).label}</span>;
}

/** 一行：状态图标 + 名称 + 耗时 + 悬停箭头，副行说命令或退出原因。 */
function ProcessRow({
  info,
  selected,
  onOpen,
}: {
  info: ProcessInfo;
  selected: boolean;
  onOpen: (processId: string) => void;
}) {
  const { t } = useI18n();
  const presentation = processPresentation(info.status, info.exit_code);
  const name = processDisplayName(info);
  // 正常收尾（含用户主动终止）弱化标题色：它们不再是需要盯着的活物。
  const quiet = presentation.tone === "neutral";
  // 防休眠只在活跃态有意义：进程已经结束，角标只是噪音。
  const showSleepGuard = presentation.active && requestsIdleSleepPrevention(info);
  const pidPart = info.pid !== null ? t("process.pidSuffix", { pid: info.pid }) : "";

  return (
    <li className="min-w-0">
      <button
        type="button"
        onClick={() => onOpen(info.process_id)}
        aria-current={selected ? "true" : undefined}
        // 名称、状态词与 pid 恒在无障碍名里：屏幕外也要能分辨「哪一个、什么状态」。
        aria-label={t("process.rail.rowAria", {
          name,
          state: presentation.label,
          pid: pidPart,
        })}
        className={`group flex w-full min-w-0 items-start gap-2 border-l-2 py-1.5 pl-3 pr-2 text-left transition-colors hover:bg-panel focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle ${
          selected ? "border-fg bg-raised" : "border-transparent"
        }`}
      >
        <span className="mt-0.5 flex shrink-0">
          <ProcessStatusIcon status={info.status} exitCode={info.exit_code} size="sm" />
        </span>
        <span className="min-w-0 flex-1">
          <span className={`block truncate text-sm ${quiet ? "text-fg-muted" : "text-fg"}`}>
            {name}
          </span>
          <span className="mt-0.5 block truncate text-xs">
            <Subline info={info} />
          </span>
        </span>
        <span className="flex shrink-0 items-center gap-1.5 self-start pt-0.5">
          {showSleepGuard && (
            // 蓝本是一条注释而不是权重大于标题的标签：它说明「这台机器暂时不会睡」，
            // 而不是让用户立刻处理的事。
            <span className="rounded bg-raised px-1 text-[10px] text-fg-subtle">
              {t("process.sleepGuard")}
            </span>
          )}
          <span className="font-mono text-[11px] tabular-nums text-fg-subtle">
            {formatElapsed(info.elapsed_sec)}
          </span>
          {/* 悬停显现；键盘聚焦时也要显现，否则 Tab 过来只有一行没反馈的标题。 */}
          <span
            aria-hidden="true"
            className="text-xs text-fg-faint opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100"
          >
            ›
          </span>
        </span>
      </button>
    </li>
  );
}

/** 空态：一条进程都没有时，说明这里会长出什么。 */
function EmptyState() {
  const { t } = useI18n();
  return (
    <div className="flex flex-col items-center justify-center gap-1.5 px-6 py-10 text-center">
      <svg
        aria-hidden="true"
        width="18"
        height="18"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        strokeLinejoin="round"
        className="text-fg-faint"
      >
        <rect x="1.6" y="2.6" width="12.8" height="10.8" rx="1.6" />
        <path d="M4.2 6.4 6 8.2 4.2 10" />
        <path d="M7.8 10.2h3.2" />
      </svg>
      <p className="text-sm text-fg-subtle">{t("process.rail.empty")}</p>
      <p className="text-xs text-fg-faint">{t("process.rail.emptyHint")}</p>
    </div>
  );
}

/**
 * 后台进程列表。
 *
 * `embedded` 时不自带外框（与 `SubagentRail` 同一约定）：嵌入右栏 Tab 时，
 * 外框与页眉（tab 条）由容器 `ThreadDetailPanel` 提供。
 */
export function ProcessRail({
  processes,
  selectedProcessId,
  onOpen,
  embedded = false,
}: {
  processes: ProcessInfo[];
  onOpen: (processId: string) => void;
  /** 用户已打开的进程，高亮让列表显示选择。 */
  selectedProcessId?: string | null;
  /** 嵌入右栏时不再自带外框（容器已提供）。 */
  embedded?: boolean;
}) {
  const { t } = useI18n();
  const [filter, setFilter] = useState<"all" | "active">("all");

  const { active, finished } = partitionProcesses(processes);

  // 筛选只对「还在跑」有意义：活跃数归零时自动退回全部，用户不会对着一个永远
  // 空着的列表——派生而不是 effect 同步，就不会有「先渲染空列表再回退」的一帧。
  const effectiveFilter = active.length > 0 ? filter : "all";
  const visible = effectiveFilter === "active" ? active : [...active, ...finished];

  /** 筛选按钮的样式：选中抬到 `bg-raised`，未选中靠 hover 提亮。 */
  const filterClass = (value: "all" | "active") =>
    `rounded px-1.5 py-0.5 tabular-nums focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle ${
      effectiveFilter === value ? "bg-raised text-fg" : "text-fg-muted hover:text-fg"
    }`;

  const list = (
    <div
      className="flex min-h-0 flex-1 flex-col"
      {...(embedded ? { "data-embedded": "" } : {})}
    >
      {processes.length > 0 ? (
        <div className="flex items-center justify-between gap-2 px-3 py-1.5 text-xs">
          <div className="flex items-center gap-1">
            <button
              type="button"
              aria-pressed={effectiveFilter === "all"}
              onClick={() => setFilter("all")}
              className={filterClass("all")}
            >
              {t("process.rail.filterAll", { count: processes.length })}
            </button>
            {active.length > 0 && (
              <button
                type="button"
                aria-pressed={effectiveFilter === "active"}
                onClick={() => setFilter("active")}
                className={filterClass("active")}
              >
                {t("process.rail.filterActive", { count: active.length })}
              </button>
            )}
          </div>
        </div>
      ) : null}

      <div className="min-h-0 flex-1 overflow-y-auto pb-3">
        {processes.length === 0 ? (
          <EmptyState />
        ) : (
          <ul className="min-w-0">
            {visible.map((info) => (
              <ProcessRow
                key={info.process_id}
                info={info}
                selected={selectedProcessId === info.process_id}
                onOpen={onOpen}
              />
            ))}
          </ul>
        )}
      </div>
    </div>
  );

  if (embedded) return list;

  return (
    <aside
      aria-label={t("process.rail.asideAria")}
      className="flex w-72 min-w-0 shrink-0 flex-col border-l border-line bg-raised"
    >
      <div className="flex items-center justify-between gap-2 px-3 py-2">
        <h2 className="truncate text-xs font-medium tracking-wide text-fg-muted">
          {t("process.rail.heading")}
        </h2>
      </div>
      {list}
    </aside>
  );
}
