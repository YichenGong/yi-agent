/**
 * Handshake-time sync verdicts: turning the server's `syncPlan` (plus the
 * listing's version fields as a fallback) into one action per thread.
 *
 * The whole point is that the client must not *guess* whether its cache is
 * still valid: the server knows which threads it deleted and whether the
 * client's anchor still exists in its log, and says so explicitly.
 */
import type { ThreadSummary } from "./protocol";

export type SyncAction = "full" | "none" | "drop";

/**
 * Parse `initialize`'s result into a per-thread verdict.
 *
 * Unknown `action` values are dropped rather than guessed at: an unrecognized
 * verdict must leave the thread on the conservative fallback path. The `epoch`
 * is a best-effort value (defaulting to 0 when absent) used only as a fallback
 * comparison when the plan does not cover a thread.
 */
export function parseSyncPlan(
  result: unknown,
): Map<string, { action: SyncAction; epoch: number }> {
  const out = new Map<string, { action: SyncAction; epoch: number }>();
  const raw = (result as { syncPlan?: unknown } | null | undefined)?.syncPlan;
  if (!Array.isArray(raw)) return out;
  for (const e of raw) {
    const threadId = (e as { threadId?: unknown })?.threadId;
    const action = (e as { action?: unknown })?.action;
    if (typeof threadId !== "string") continue;
    if (action !== "full" && action !== "none" && action !== "drop") continue;
    const epoch = (e as { epoch?: unknown })?.epoch;
    out.set(threadId, { action, epoch: typeof epoch === "number" ? epoch : 0 });
  }
  return out;
}

/**
 * Resolve the action for one thread.
 *
 * Precedence (spec §4.2): when the server's plan covers this thread, its
 * verdict is authoritative — the client cannot itself know whether the thread
 * still exists or whether its anchor is still in the server's log, and those
 * two facts are exactly what distinguish `full` from `none`. The local epoch
 * comparison is only the fallback for threads the plan does not cover, where
 * `thread/listAll`'s `content_epoch` is the server's version; an unknown
 * version on either side degrades to a conservative full resume (a missing
 * field is never read as "consistent" — spec §4.3).
 *
 * The client used to add one override: a *trimmed* cache entry was incomplete
 * even when the server (correctly) said `none`, so it was forced up to `full`.
 * That made every cold open of a long conversation replay the whole transcript
 * — the single biggest cost the mobile loading work set out to remove. Since
 * stage 2 the head gap is carried by pagination instead: a `none` verdict is
 * honoured, the cached tail renders immediately, and the missing head is pulled
 * on demand via `hasOlder` + `beforeItemId` (spec §3.2). The verdict is back to
 * meaning exactly one thing — whether the cached content belongs to the
 * server's current epoch.
 */
export function resolveSyncPlan(opts: {
  plan: Map<string, { action: SyncAction; epoch: number }>;
  summary?: ThreadSummary | null;
  /**
   * Structural slice of a cache entry: only the two fields this module reads.
   *
   * Narrow on purpose — the caller now keeps `ContentMetaItem` (the sync-index
   * projection) rather than the full `ContentEntry`, and naming the whole entry
   * type here would force that cache back to carrying transcript items.
   *
   * `trimmed` is **no longer consulted** by the verdict (see the note above the
   * function): it describes where the client's content came from, not whether it
   * is stale. It stays in the shape because callers pass `ContentMetaItem`
   * verbatim and the field is still meaningful to them.
   */
  cached?: { contentEpoch?: number | null; trimmed: boolean } | null;
}): SyncAction {
  // `epoch` 只在 plan 未覆盖该会话时用作兜底比较；plan 覆盖时一律以服务端
  // 裁决为准（服务端已经用 hint 里的 epoch 与真实日志算过）。
  const threadId = opts.summary?.thread_id;
  const fromPlan = threadId === undefined ? undefined : opts.plan.get(threadId);

  let verdict: SyncAction;
  if (fromPlan) {
    verdict = fromPlan.action;
  } else {
    const serverEpoch =
      typeof opts.summary?.content_epoch === "number" ? opts.summary.content_epoch : undefined;
    const cachedEpoch = opts.cached?.contentEpoch;
    verdict =
      serverEpoch === undefined || cachedEpoch == null
        ? "full" // 无从裁量 ⇒ 保守全量（缺字段绝不当作"一致"）
        : cachedEpoch === serverEpoch
          ? "none"
          : "full";
  }

  // 不再有「裁剪即全量」的客户端例外：`none` 只回答「缓存内容是否仍属于服务端的
  // 当前世代」，被裁掉的头部由 `hasOlder` + 向上翻页按需补齐（spec §3.2）。
  return verdict;
}
