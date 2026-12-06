import { t } from "./i18n";
import type { ThreadStatus } from "./protocol";

/**
 * 「此刻有几个会话真的在跑」——严格 `running`。
 *
 * `awaiting_approval` 不计:那种会话在**等人**,没在干活(与侧栏徽标的语义刻意不同,
 * 徽标对两者都显示)。`idle` 自然不计。
 *
 * 入参是侧栏徽标用的同一张表(`App.tsx:1888` 每轮渲染由 `ThreadStore` 重建),故不存在
 * 第二条数据路径、也不会与徽标漂移。
 */
export function countRunningSessions(statuses: ReadonlyMap<string, ThreadStatus>): number {
  let n = 0;
  for (const s of statuses.values()) if (s === "running") n += 1;
  return n;
}

/**
 * 指示器文案。与 `countRunningSessions` 同处一个模块:文案是这条语义的一部分,
 * 两者一起改才不容易失配。
 */
export function runningSessionsLabel(n: number): string {
  return t("common.misc.runningSessions", { count: n });
}

/**
 * 智能体文案。与 `runningSessionsLabel` 并列:一个数主会话,一个数含 subagent 的
 * 全局智能体总数,两处文案进而从中派生。
 */
export function runningAgentsLabel(n: number): string {
  return t("common.misc.runningAgents", { count: n });
}

/**
 * 侧栏底部运行中指示器要展示的文案列表:
 * - 两者都为 0 → `[]`(隐藏)
 * - 仅主会话 → `[N 个会话运行中]`(静止)
 * - 仅 subagent → `[K 个智能体运行中]`(静止)
 * - 两者皆有 → `[N 个会话运行中, (N + K) 个智能体运行中]`(3 秒走马灯)
 */
export function runningIndicatorItems(sessionCount: number, subagentCount: number): string[] {
  const sessions = Math.max(0, Math.floor(sessionCount));
  const subagents = Math.max(0, Math.floor(subagentCount));
  if (sessions === 0 && subagents === 0) return [];
  if (subagents === 0) return [runningSessionsLabel(sessions)];
  if (sessions === 0) return [runningAgentsLabel(subagents)];
  return [runningSessionsLabel(sessions), runningAgentsLabel(sessions + subagents)];
}

/**
 * `aria-label` 与 `title` 用的静态摘要:不随 3 秒走马灯切换,避免读屏反复播报。
 */
export function runningIndicatorSummary(sessionCount: number, subagentCount: number): string {
  const sessions = Math.max(0, Math.floor(sessionCount));
  const subagents = Math.max(0, Math.floor(subagentCount));
  if (sessions === 0 && subagents === 0) return "";
  if (subagents === 0) return runningSessionsLabel(sessions);
  if (sessions === 0) return runningAgentsLabel(subagents);
  return t("common.misc.runningSessionsAndAgents", {
    sessions: runningSessionsLabel(sessions),
    agents: runningAgentsLabel(sessions + subagents),
  });
}

