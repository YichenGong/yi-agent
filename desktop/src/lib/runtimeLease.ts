/**
 * Which project leases the desktop shell should hold, derived from what the user
 * is actually doing.
 *
 * The runtime treats a registration as "a frontend is using this project", so the
 * shell must not register whatever merely appears in the sidebar. A project the
 * user opened last week and never returned to must not keep a daemon alive
 * forever.
 *
 * The rule is therefore exactly two sources of demand:
 *
 * 1. the project of the **currently open** thread (the one the user is looking
 *    at),
 * 2. any project that has a thread **still working** (`running` or awaiting
 *    approval) — background work is a real reason to stay attached.
 *
 * Everything else is not demand, including "it is in the recent list". Demand
 * only ever *adds* a project: once a project's daemon is opened during a desktop
 * session it stays leased until the app exits (see [`leaseDecision`]).
 */

/** Thread states that mean the runtime is still doing work in that project. */
const BUSY: ReadonlySet<string> = new Set(["running", "awaiting_approval"]);

export interface LeaseInput {
  /** The project of the open thread, or null when nothing is open. */
  activeProject: string | null;
  /** Every known thread's project and status (status may be missing). */
  threads: ReadonlyArray<{ cwd: string; status?: string }>;
  /** Projects this run already holds a lease for. */
  owned: ReadonlyArray<string>;
}

/** The window's answer to "may I treat this project as leased". */
export interface AcquireView {
  scopeKey: string;
  attemptId: string;
  state: string;
  retry?: string;
  reason?: string | null;
  /**
   * Whether the shell holds a live lease, reported by the shell itself.
   *
   * Missing on older shells, where `managedReady` is the only observed held
   * state. Held is not ready: a compatible version mismatch may keep its lease
   * while blocked for business work, and that lease still has to be released
   * when the user leaves.
   */
  held?: boolean;
}

/**
 * Whether the shell holds a lease for the project.
 *
 * A lease is not a runtime: only [`isReadyLease`] permits work. The two are
 * separate because a blocked project can still hold a lease -- the switch flow
 * needs it -- and forgetting it on the way out leaks a registration the quit
 * barrier would otherwise release.
 */
export function isHeldLease(view: AcquireView): boolean {
  // Unknown on older shells: `managedReady` is the only state those could hold.
  return view.held === true || (view.held === undefined && view.state === "managedReady");
}

/**
 * Whether the runtime for this project may actually run work.
 *
 * This is the gate a session needs before it may delegate. `held` alone is not
 * enough: the runtime identity must match this build and its heartbeat must be
 * live, which is exactly what `managedReady` reports.
 */
export function isReadyLease(view: AcquireView): boolean {
  return view.state === "managedReady";
}

export interface LeaseDecision {
  acquire: string[];
  release: string[];
}

/**
 * Normalise a project path for comparison.
 *
 * Two spellings of one directory must compare equal or the shell would acquire
 * one and release the other every time the user switched tabs. Only the trailing
 * slash is removed: deeper canonicalisation (symlinks) is the Rust side's job and
 * must not be re-implemented here with different rules, or the two would disagree
 * about which directory a scope names.
 */
export function normalizeProject(path: string): string {
  const trimmed = path.replace(/\/+$/, "");
  return trimmed === "" ? "/" : trimmed;
}

/**
 * The projects that currently justify a lease, sorted.
 *
 * Exposed separately from [`leaseDecision`] because it doubles as the change
 * signature: the shell should only re-run the decision when this set changes, not
 * on every unrelated re-render or status blip.
 */
export function wantedProjects(input: {
  activeProject: string | null;
  threads: ReadonlyArray<{ cwd: string; status?: string }>;
}): string[] {
  const wanted = new Set<string>();
  if (input.activeProject) wanted.add(normalizeProject(input.activeProject));
  for (const thread of input.threads) {
    if (thread.status && BUSY.has(thread.status)) {
      wanted.add(normalizeProject(thread.cwd));
    }
  }
  return [...wanted].sort();
}

/**
 * What to acquire and release so the shell's leases match demand.
 *
 * Acquire only: every wanted project not yet owned. `release` is always empty
 * during a session -- an opened project's daemon stays resident until the desktop
 * app exits, when `runtime_lifecycle.rs::shutdown` releases every held lease in
 * parallel within its quit grace.
 *
 * This is deliberate, not an oversight. Thread status is a poor proxy for "this
 * project is still in use": `spawn_agent` is asynchronous, so a parent turn
 * returns to `idle` while its children keep running. Releasing on that drop took
 * the daemon's business-active count to zero, and the guardian then began an
 * irreversible drain -- up to 84 restarts a day, each one killing live workers.
 *
 * Keeping N projects open costs N resident daemons; that is the accepted
 * trade-off (see the design spec) for never killing work out from under a user.
 */
export function leaseDecision(input: LeaseInput): LeaseDecision {
  const wanted = new Set(wantedProjects(input));

  const owned = new Set(input.owned.map(normalizeProject));
  const acquire: string[] = [];
  for (const project of wanted) {
    if (!owned.has(project)) acquire.push(project);
  }
  // Deterministic order: the side effects run in this order, and a stable order
  // makes a log of the switches readable.
  acquire.sort();
  return { acquire, release: [] };
}
