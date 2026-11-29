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
 * branching of their own and no dead panels. The Tauri commands and their libs
 * are still present for now; they are simply never invoked from here.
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
   * Asks the shell to prepare `project` again.
   *
   * Kept as a no-op for its callers (the startup notice's retry). Nothing is
   * retried because nothing was attempted, and it never sends a turn.
   */
  retryProject(project: string): void;
  /**
   * Prepares one project and answers what the shell said.
   *
   * Always resolves `null`: for an embedded runtime there is nothing to prepare,
   * and callers treat `null` as "proceed straight to `thread/start`".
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
