/**
 * Client-side folding of the `agent/*` notifications into the subagent rail.
 *
 * Pure functions and a tiny mutable store, kept out of the component so the
 * folding rules are testable without a DOM: a rail that renders the wrong
 * shape is a rendering bug, but a rail that folds notifications wrongly is a
 * state bug, and the two deserve separate tests.
 */
import type { AgentChild, AgentChildUsage } from "./protocol";
import { t } from "./i18n";

/** The usage a row shows when the daemon sent none: zeroed, not absent. */
const ZERO_USAGE: AgentChildUsage = { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 };

/** A child as the rail shows it: identity, progress, usage, and whether it is done. */
export interface SubagentRow {
  taskId: string;
  objective: string | null;
  state: string;
  lastStep: string | null;
  /** True once the child's current execution state is terminal. */
  finished: boolean;
  /** The row's own parent, used to find a task's direct children for drilling. */
  parentTaskId: string | null;
  /** The child's cumulative usage, zeroed when the daemon did not report any. */
  usage: AgentChildUsage;
  /**
   * 该子任务的角色（`explore` / `plan` / `coding` / `review` / `chore`），`null` = 通用子任务。
   *
   * 与 `mode` 正交：角色只决定走哪个模型，不改变沙箱或工作树。老 daemon 不发该
   * 字段，`toRow` 把缺省折成 `null`，所以渲染层只需判断 `null`。
   */
  subagentRole: string | null;
  /**
   * worker 实际解析出的模型名（清单条目名），`null` = 还没有（尚未开始 / 老 daemon）。
   *
   * 是「实际生效」而不是「请求值」：四层回落（角色 → 子 agent → 全局默认 → 配置）
   * 之后命中的那一份，由 worker 启动时回填。
   */
  model: string | null;
}

/** The known role wire values and how they read. */
const ROLE_LABELS: ReadonlyMap<string, string> = new Map([
  ["explore", "Explore"],
  ["plan", "Plan"],
  ["coding", "Coding"],
  ["review", "Review"],
  ["chore", "Chore"],
]);

/**
 * 一个角色在界面上怎么读，`null` 表示不该显示角标。
 *
 * 已知角色走固定表；未知的非空值首字母大写后原样显示——未来宿主新增角色时
 * 界面上仍能看到点什么，而不是静默消失。空串与纯空白等同于「没有角色」。
 */
export function formatSubagentRoleLabel(role: string | null | undefined): string | null {
  const trimmed = role?.trim() ?? "";
  if (trimmed.length === 0) return null;
  // A `Map` keyed by the wire value: a plain-object lookup would resolve
  // inherited members ("constructor", "__proto__", …) and hand a function or an
  // object to React as a child, which either silently drops the badge or throws.
  // (`Object.hasOwn` would also do, but the project targets ES2020.)
  const known = ROLE_LABELS.get(trimmed);
  if (known !== undefined) return known;
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
}

/** 一个模型名在副行里怎么读，空白与缺省都为 `null`（不留悬空分隔符）。 */
export function formatSubagentModel(model: string | null | undefined): string | null {
  const trimmed = model?.trim() ?? "";
  return trimmed.length === 0 ? null : trimmed;
}

/**
 * The token figure the rail and the summary bar show.
 *
 * Input plus output only: that is the number the user asks for ("how much did
 * this cost me in fresh tokens"). Cache reads are cheap and would inflate it by
 * an order of magnitude, so the detail panel lists them separately.
 */
export function totalTokens(usage: AgentChildUsage): number {
  return usage.inputTokens + usage.outputTokens;
}

/**
 * A task id small enough to sit in a title or a meta line.
 *
 * Task ids are uuids the user cannot read; the first eight characters are
 * enough to tell two of them apart and are the same prefix the daemon logs.
 */
export function shortTaskId(taskId: string): string {
  return taskId.length <= 8 ? taskId : taskId.slice(0, 8);
}

/** How one execution state reads in the rail and the detail header. */
export interface StatePresentation {
  /** The Chinese label; the daemon's states are an internal vocabulary. */
  label: string;
  /** Which emphasis token the row uses. Never the only signal (label always shows). */
  tone: "neutral" | "success" | "warning" | "danger";
  /** True when this execution state is terminal (see `TERMINAL_STATES`). */
  finished: boolean;
  /** True when the task counts toward "进行中" in the rail header. */
  active: boolean;
}

/**
 * The one table both the rail and the detail read.
 *
 * It covers every state the core reports — the same vocabulary as the
 * supervisor's `task_state_label` — plus the two recovery spellings the store
 * writes straight into `state_json` (`recovery_gated`, `recovery_attested`),
 * which runtime hydration folds back into `RecoveryRequired`. So the desktop
 * cannot drift from the TUI: `queued` is live but not yet doing work, `paused`
 * is live-but-idle (it must not read as "working", nor be counted as in
 * progress), and every wait state is active because the task is still going to
 * progress on its own.
 *
 * Terminal here describes the current execution state only — it says nothing
 * about the container's lifetime, and whether a message can still be delivered
 * stays the server's call.
 */
function statePresentation(): Readonly<Record<string, StatePresentation>> {
  return {
    queued: { label: t("common.subagent.state.queued"), tone: "neutral", finished: false, active: true },
    running: { label: t("common.subagent.state.running"), tone: "warning", finished: false, active: true },
    waiting_for_resource: {
      label: t("common.subagent.state.waitingForResource"),
      tone: "warning",
      finished: false,
      active: true,
    },
    waiting_for_permission: {
      label: t("common.subagent.state.waitingForPermission"),
      tone: "warning",
      finished: false,
      active: true,
    },
    waiting_for_children: {
      label: t("common.subagent.state.waitingForChildren"),
      tone: "warning",
      finished: false,
      active: true,
    },
    paused: { label: t("common.subagent.state.paused"), tone: "neutral", finished: false, active: false },
    completed: { label: t("common.subagent.state.completed"), tone: "success", finished: true, active: false },
    completed_no_changes: {
      label: t("common.subagent.state.completedNoChanges"),
      tone: "success",
      finished: true,
      active: false,
    },
    blocked: { label: t("common.subagent.state.blocked"), tone: "danger", finished: true, active: false },
    stalled: { label: t("common.subagent.state.stalled"), tone: "danger", finished: true, active: false },
    timed_out: { label: t("common.subagent.state.timedOut"), tone: "danger", finished: true, active: false },
    budget_exhausted: {
      label: t("common.subagent.state.budgetExhausted"),
      tone: "danger",
      finished: true,
      active: false,
    },
    failed: { label: t("common.subagent.state.failed"), tone: "danger", finished: true, active: false },
    cancelled: { label: t("common.subagent.state.cancelled"), tone: "neutral", finished: true, active: false },
    recovery_required: {
      label: t("common.subagent.state.recoveryRequired"),
      tone: "danger",
      finished: true,
      active: false,
    },
    // `recovery_gated` and `recovery_attested` reach the desktop verbatim: the
    // watchdog writes both straight into `tasks.state_json`, which is the column
    // the child list reads. Runtime hydration folds all three into the one
    // `TaskState::RecoveryRequired`, and so does this table — they are the same
    // user-visible situation, and a parked task must not keep advertising a step.
    recovery_gated: {
      label: t("common.subagent.state.recoveryRequired"),
      tone: "danger",
      finished: true,
      active: false,
    },
    recovery_attested: {
      label: t("common.subagent.state.recoveryRequired"),
      tone: "danger",
      finished: true,
      active: false,
    },
  };
}

/** What an unrecognised state reads as: unknown, neither terminal nor active. */
function unknownPresentation(): StatePresentation {
  return {
    label: t("common.subagent.state.unknown"),
    tone: "neutral",
    finished: false,
    active: false,
  };
}

/**
 * How one state reads, looked up in the shared table.
 *
 * The lookup is an own-property check on purpose: a state named `constructor`
 * or `toString` must fall through to "unknown" rather than answer with a
 * prototype member. An unrecognised state keeps its raw value as the label so
 * a newer daemon is visible rather than silently indistinguishable.
 */
export function subagentState(state: string): StatePresentation {
  const table = statePresentation();
  return Object.prototype.hasOwnProperty.call(table, state)
    ? table[state]
    : { ...unknownPresentation(), label: state || t("common.subagent.state.unknown") };
}

/**
 * The states a task's current execution can end in.
 *
 * Derived from `STATE_PRESENTATION` so the terminal list and the labels cannot
 * disagree; adding a state to the table cannot leave the rail behind.
 */
export const TERMINAL_STATES: string[] = (() => {
  // 只建一次表：`finished` 与语言无关，但 `statePresentation()` 会为每个状态调
  // `t()`。逐项 `statePresentation()[state]` 会把整表重建 N+1 次（约 300 次无效
  // `t()` 调用，发生在每次 import 时）。
  const table = statePresentation();
  return Object.keys(table).filter((state) => table[state].finished);
})();

export function isFinished(state: string): boolean {
  return subagentState(state).finished;
}

/**
 * How many of these rows are still working.
 *
 * The rail that lists the rows and the status-bar entry that summarises them
 * are two views of one answer, so the predicate lives here and neither surface
 * re-derives it — a divergent branch (say, "the entry shows 0 while a side
 * conversation is on screen") is exactly the bug this prevents.
 */
export function activeSubagentCount(rows: SubagentRow[]): number {
  return rows.filter((row) => subagentState(row.state).active).length;
}

/**
 * Fold one child into a rail row.
 *
 * A finished child stays in the rail (the user may still want to read what it
 * did) but stops advertising a current step: showing "running tests" next to a
 * cancelled task reads as if it were still working.
 *
 * `objective` and `lastStep` are passed through as the server sent them,
 * including `null`, which means "the server has nothing to say" rather than
 * "empty". Inventing a title or a step would be a lie the rail cannot back up,
 * so the row renders the absence instead of filling it.
 */
export function toRow(child: AgentChild): SubagentRow {
  const finished = isFinished(child.state);
  return {
    taskId: child.taskId,
    objective: child.objective ?? null,
    state: child.state,
    lastStep: finished ? null : (child.lastStep ?? null),
    finished,
    parentTaskId: child.parentTaskId ?? null,
    // Copied rather than referenced: the notification object outlives the row,
    // and a later mutation of one must not silently rewrite a rendered row.
    usage: { ...ZERO_USAGE, ...(child.usage ?? {}) },
    // Absent on an old daemon: folded to `null` here so nothing downstream has
    // to distinguish `undefined` from "no role".
    subagentRole: child.subagentRole ?? null,
    model: child.model ?? null,
  };
}

/**
 * Apply a whole-list `agent/children/updated` payload.
 *
 * The server pushes the entire list rather than a delta, so this replaces
 * rather than merges: a client that merged could keep a child the server has
 * already dropped.
 */
export function applyChildrenUpdated(children: AgentChild[]): SubagentRow[] {
  return children.map(toRow);
}

/**
 * Which task a click on a rail card should open.
 *
 * A finished child is still worth opening — its trace is the record of what it
 * did — so every card opens its own task.
 */
export function openTarget(row: SubagentRow): string {
  return row.taskId;
}

/**
 * The rail's per-thread view of one conversation's children.
 *
 * Mutable and keyed by conversation, mirroring `ThreadStore`: notifications
 * arrive for background conversations too, and the rail must be current when
 * the user switches back. Each change bumps a version and notifies its
 * subscribers, so React can re-render through `useSyncExternalStore` (see
 * `hooks/useThreadStore.ts`) instead of an App-level forced re-render.
 */
export class SubagentRailStore {
  private byThread = new Map<string, SubagentRow[]>();

  /** Global monotonic version: the snapshot `useSyncExternalStore` polls. */
  private version = 0;
  /** Per-thread versions, maintained only for threads that have listeners. */
  private threadVersions = new Map<string, number>();
  private listeners = new Set<() => void>();
  private threadListeners = new Map<string, Set<() => void>>();

  /** Subscribe to changes of any conversation. Returns an unsubscribe function. */
  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** Subscribe to one conversation's rail. Returns an unsubscribe function. */
  subscribeThread(threadId: string, listener: () => void): () => void {
    let set = this.threadListeners.get(threadId);
    if (!set) {
      set = new Set();
      this.threadListeners.set(threadId, set);
    }
    set.add(listener);
    return () => {
      const cur = this.threadListeners.get(threadId);
      if (!cur) return;
      cur.delete(listener);
      if (cur.size === 0) this.threadListeners.delete(threadId);
    };
  }

  getVersion(): number {
    return this.version;
  }

  getThreadVersion(threadId: string): number {
    return this.threadVersions.get(threadId) ?? 0;
  }

  /** Bump the versions touched by one change and notify the subscribers. */
  private emit(threadId: string): void {
    this.version += 1;
    this.threadVersions.set(threadId, (this.threadVersions.get(threadId) ?? 0) + 1);
    const set = this.threadListeners.get(threadId);
    if (set) {
      for (const fn of [...set]) fn();
    }
    for (const fn of [...this.listeners]) fn();
  }

  /** Replace a conversation's list, as a whole-list push or a fresh read does. */
  set(threadId: string, children: AgentChild[]): void {
    this.byThread.set(threadId, applyChildrenUpdated(children));
    this.emit(threadId);
  }

  get(threadId: string): SubagentRow[] {
    return this.byThread.get(threadId) ?? [];
  }

  /** Fold one notification. Returns true when it changed the rail. */
  applyNotification(threadId: string, children: AgentChild[]): boolean {
    this.set(threadId, children);
    return true;
  }

  drop(threadId: string): void {
    // Only a real removal is a change: dropping an unknown thread would
    // otherwise wake every subscriber for nothing.
    if (!this.byThread.delete(threadId)) return;
    // Keep the version monotonic for a still-subscribed thread; otherwise drop
    // the counter so a removed conversation leaves no bookkeeping behind.
    if (!this.threadListeners.has(threadId)) this.threadVersions.delete(threadId);
    this.emit(threadId);
  }
}

/**
 * The direct children of one task, which are a detail's drill-down targets.
 *
 * The server hands the client one flat list per conversation; the tree is
 * recovered by parent, so drilling down walks that list rather than requesting
 * a new one per level.
 */
export function childrenOf<T extends { taskId: string; parentTaskId?: string | null }>(
  children: T[],
  taskId: string,
): T[] {
  return children.filter((child) => (child.parentTaskId ?? null) === taskId);
}

/**
 * The row that names this task as its child, if the conversation's list has it.
 *
 * Returning the row rather than its id keeps the "is this a different task"
 * question in one place: a self-parented malformed row would otherwise make the
 * header offer a link back to itself.
 */
export function parentOf<T extends { taskId: string; parentTaskId?: string | null }>(
  children: T[],
  taskId: string,
): T | null {
  const self = children.find((child) => child.taskId === taskId);
  const parentId = self?.parentTaskId ?? null;
  if (parentId === null || parentId === taskId) return null;
  return children.find((child) => child.taskId === parentId) ?? null;
}
