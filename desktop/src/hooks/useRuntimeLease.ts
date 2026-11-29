import type { AcquireView } from "../lib/runtimeLease";
import type { RuntimeStartupIssue } from "../lib/runtimeStartupIssue";

/**
 * The desktop's runtime is embedded: it lives in the same process as the agent,
 * so there is no guardian lease to acquire, release or poll. Every project that
 * can be opened has a runtime already in place before the first request, so
 * nothing has to be prepared before `thread/start` and nothing can be "not ready".
 *
 * This hook keeps the *shape* its callers already depend on -- preparation
 * feedback keyed by project -- as a permanent no-op, so the UI paths that consume
 * it (the startup notice, the create-conversation and cold-resume gates) need no
 * branching of their own. One consequence is explicit rather than hidden: the
 * startup notice stays mounted but renders nothing, because `issues` is always
 * empty (Phase 1 stages it for deletion, it is not forgotten). The Tauri commands
 * and their libs are still present for now; they are simply never invoked here.
 *
 * `prepareProject` resolves `null`, which those callers read as "there is
 * nothing to prepare, proceed". It never asks the shell anything.
 */
export interface LeaseDeps {
  /** The project of the open thread, or null. */
  activeProject: string | null;
  /** Every known thread's project and status. */
  threads: ReadonlyArray<{ cwd: string; status?: string }>;
  /** A value that changes whenever the wanted set may have changed. */
  revision: string;
}

export interface RuntimeLeaseFeedback {
  /**
   * Preparation problems, keyed by project path.
   *
   * Always empty: an embedded runtime is ready with the process, so there is no
   * preparation that can fail.
   */
  issues: ReadonlyMap<string, RuntimeStartupIssue>;
  /**
   * Inert: nothing is prepared, so nothing is retried.
   *
   * Kept as a callable no-op for its caller (the startup notice's retry, which
   * itself can never render in Phase 1). It sends no request and no turn.
   */
  retryProject(project: string): void;
  /**
   * Resolves `null` unconditionally -- "there is nothing to prepare, proceed".
   *
   * An embedded runtime is ready with the process, so no preparation can be
   * attempted and none can fail; callers treat `null` as permission to go
   * straight to `thread/start` or `thread/resume`.
   */
  prepareProject(project: string): Promise<AcquireView | null>;
}

/** Every `issues` answer is the same empty map; it is never mutated. */
const EMPTY_ISSUES: ReadonlyMap<string, RuntimeStartupIssue> = new Map();

/**
 * Shared so callers do not re-render on every selection change: nothing in the
 * answer depends on `deps`.
 */
const FEEDBACK: RuntimeLeaseFeedback = {
  issues: EMPTY_ISSUES,
  retryProject: (_project: string) => {},
  prepareProject: async (_project: string): Promise<AcquireView | null> => null,
};

/**
 * The embedded-runtime contract: no acquisition, no polling, no issues.
 *
 * `deps` is accepted (and deliberately ignored) so call sites keep passing the
 * open project and busy threads without a behavioural branch of their own.
 */
export function useRuntimeLease(_deps: LeaseDeps): RuntimeLeaseFeedback {
  return FEEDBACK;
}
