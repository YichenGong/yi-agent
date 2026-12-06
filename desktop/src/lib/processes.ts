/**
 * 受管后台进程的展示层折叠。
 *
 * 纯函数 + 常量,与组件分开:分组的对错是状态 bug,渲染的对错是显示 bug,
 * 两者该分开测(与 `subagents.ts` 的理由相同)。
 *
 * 状态一律经 `status.state` 读取——线协议是 `{"state":"running"}`,不是裸字符串
 * (见 `protocol.ts` 的 `ProcessStatus`)。
 *
 * **单一事实来源是 `processPresentation()`。** 文案、是否活跃、语义语气、颜色类
 * 都在一处决定,`isActive` / `statusLabel` / `statusColor` 只是它的投影——加一个
 * 状态时不需要在四个 switch 里各改一遍,也就不会出现「图标说失败、文字说已退出」
 * 这种自相矛盾的界面。
 */
import type { ProcessInfo, ProcessReadResult, ProcessStatus } from "./protocol";
import { t } from "./i18n";

/**
 * 语义语气。组件用它选图标形状,`colorClass` 是它对应的文本色类。
 *
 * 用语义 token(`text-trace-*` / `text-fg-*`)而不是字面色阶(`text-red-400`):
 * 后者在浅色主题下对比度不足,且不随主题切换(见 `index.css` 的 `--trace-*`)。
 */
export type ProcessTone = "neutral" | "info" | "success" | "warning" | "danger";

/** 一个状态在界面上应有的全部信息。 */
export interface ProcessPresentation {
  label: string;
  active: boolean;
  tone: ProcessTone;
  colorClass: string;
}

const TONE_COLOR: Record<ProcessTone, string> = {
  neutral: "text-fg-subtle",
  info: "text-trace-info",
  success: "text-trace-success",
  warning: "text-trace-warning",
  danger: "text-trace-danger",
};

/**
 * 与退出码无关的那部分展示信息。
 *
 * `exited` 只给出基线(正常退出),真正的语气由退出码在
 * `processPresentation()` 里决定。
 */
function basePresentations(): Record<string, { label: string; active: boolean; tone: ProcessTone }> {
  return {
    starting: { label: t("common.process.starting"), active: true, tone: "warning" },
    running: { label: t("common.process.running"), active: true, tone: "info" },
    ready: { label: t("common.process.ready"), active: true, tone: "success" },
    exited: { label: t("common.process.exited"), active: false, tone: "neutral" },
    // 用户自己点的终止,不是故障:不该染红。
    killed: { label: t("common.process.killed"), active: false, tone: "neutral" },
    failed_to_start: { label: t("common.process.failedToStart"), active: false, tone: "danger" },
  };
}

/**
 * 一个状态的完整展示信息。
 *
 * `exitCode` 显式传入时优先于线协议里的 `status.code`(调用方拿的是
 * `ProcessInfo.exit_code`,与 `status.code` 同源,传哪个都对)。`null` / 缺值只
 * 意味着「没有退出码」,**不**代表失败:正常关闭时不能染红,所以只有非 0 才算
 * 异常退出。
 */
export function processPresentation(
  status: ProcessStatus,
  exitCode?: number | null,
): ProcessPresentation {
  const base = basePresentations()[status.state];
  if (base === undefined) {
    // 未知状态原样回显:后端将来加状态时不至于显示成空白,也不抛错。
    return {
      label: status.state,
      active: false,
      tone: "neutral",
      colorClass: TONE_COLOR.neutral,
    };
  }

  if (status.state !== "exited") {
    return { ...base, colorClass: TONE_COLOR[base.tone] };
  }

  const code = exitCode ?? status.code ?? null;
  const abnormal = code !== null && code !== 0;
  const tone: ProcessTone = abnormal ? "danger" : "neutral";
  return {
    label: abnormal ? t("common.process.abnormalExit") : t("common.process.exited"),
    active: false,
    tone,
    colorClass: TONE_COLOR[tone],
  };
}

/** 仍在推进、值得默认显示的三个状态。 */
export function isActive(status: ProcessStatus): boolean {
  return processPresentation(status).active;
}

export function statusLabel(status: ProcessStatus, exitCode?: number | null): string {
  return processPresentation(status, exitCode).label;
}

export function statusColor(status: ProcessStatus, exitCode?: number | null): string {
  return processPresentation(status, exitCode).colorClass;
}

/** 活跃进程条数,给 Tab 徽标与状态栏入口用。 */
export function activeProcessCount(processes: readonly ProcessInfo[]): number {
  let count = 0;
  for (const p of processes) {
    if (isActive(p.status)) count += 1;
  }
  return count;
}

/**
 * 一批进程合成的**一个**状态,只用于选图标形状(Tab 栏与状态栏入口)。
 *
 * 规则见 spec §4.1:只要有一个进程在 `starting` / `running`,那枚图标就该转起来,
 * 因为「有东西在推进」比「有的已经就绪」更值得第一眼看到;全部只到 `ready` 时
 * 才退成绿点。谁先谁后不该改变答案,所以这里只看有没有、不看顺序。
 *
 * 汇总只做这一层:计数仍走 `activeProcessCount`,调用方两处都读到同一个判据。
 */
export function aggregateProcessStatus(
  processes: readonly ProcessInfo[],
): { state: "running" | "ready" } {
  for (const p of processes) {
    const state = p.status.state;
    if (state === "starting" || state === "running") return { state: "running" };
  }
  return { state: "ready" };
}

/**
 * 把完整列表拆成「活跃」与「已结束」两组,各自保持后端给的顺序。
 *
 * 后端 `ProcessManager::list()` 返回全部条目(只在启动失败或关闭时移除),
 * 长对话里终态会持续累积;分组放在展示层,后端不加 retention 语义。
 */
export function partitionProcesses(processes: ProcessInfo[]): {
  active: ProcessInfo[];
  finished: ProcessInfo[];
} {
  const active: ProcessInfo[] = [];
  const finished: ProcessInfo[] = [];
  for (const p of processes) {
    // 非活跃即终态:exited / killed / failed_to_start 由 else 分支覆盖,
    // 无需再列一遍,少一处会漂移的枚举。
    (isActive(p.status) ? active : finished).push(p);
  }
  return { active, finished };
}

/**
 * 后台进程是否显式请求了防休眠。
 *
 * 单一入口的理由：旧 sidecar 不返回该字段，`undefined` 在 JS 里是假值，但直接把
 * `p.prevent_idle_sleep` 塞进条件会让「缺值」和「显式 false」在类型上无法区分；
 * 这里把 `?? false` 固化成一个可测的函数，将来消费方不必各自记住这条规则。
 */
export function requestsIdleSleepPrevention(
  info: ProcessInfo | ProcessReadResult,
): boolean {
  return info.prevent_idle_sleep ?? false;
}

export function processDisplayName(p: ProcessInfo): string {
  return p.name && p.name.length > 0 ? p.name : p.process_id;
}

/**
 * 运行时长的人类可读形式。
 *
 * 三档:一分钟内保留一位小数(看启动快慢),一小时内 `Xm YYs`,再往上 `Xh YYm`。
 * 负数一律归零:后端计时与前端时钟有偏差时可能给出微小负值,不该显示成 `-0.3s`。
 *
 * 秒数**截断**到十分位而不是四舍五入:`59.95` 四舍五入会变成 `"60.0s"`,与
 * 「一分钟内只显示秒」的分档自相矛盾。
 */
export function formatElapsed(sec: number): string {
  const s = Number.isFinite(sec) && sec > 0 ? sec : 0;
  if (s < 60) return `${(Math.floor(s * 10) / 10).toFixed(1)}s`;
  if (s < 3600) {
    const m = Math.floor(s / 60);
    const rest = Math.floor(s - m * 60);
    return `${m}m ${String(rest).padStart(2, "0")}s`;
  }
  const h = Math.floor(s / 3600);
  const m = Math.floor((s - h * 3600) / 60);
  return `${h}h ${String(m).padStart(2, "0")}m`;
}

/**
 * 文本行数,给日志分段 Tab 的行数标签用。
 *
 * 尾随换行不算一行:日志末尾几乎总是 `\n`,`"a\nb\n"` 是 2 行不是 3 行,
 * 否则每个日志的行数都会多报一行。空串是 0 行(不是 1 行)。
 */
export function countLines(text: string): number {
  if (text.length === 0) return 0;
  const lines = text.split("\n").length;
  return text.endsWith("\n") ? lines - 1 : lines;
}
