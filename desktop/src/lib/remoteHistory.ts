/**
 * Parsing for the remote read-only history path (`thread/readItems`).
 *
 * The remote client cold-opens a conversation by reading only its tail
 * (`limit: DEFAULT_LIMITS.initialSize`) instead of resuming it — resuming builds
 * the whole runtime environment and replays the entire transcript over the
 * relay, which is exactly the cost stage 2 removes (spec §3.3).
 *
 * The page carries paging metadata so the client knows whether there is more
 * history above what it just got. That metadata is optional on the wire: a
 * stage-1 server ignores `limit`/`beforeItemId` and answers with the whole
 * transcript and no `hasOlder`. Deciding what to do with a missing vs. present
 * `hasOlder` is the only non-obvious part of the response, so it lives here
 * (with tests) instead of being re-derived inline in `App.tsx`.
 */
import type {
  Item,
  WireSubagentTotals,
  WireTotals,
  WireTurnTiming,
  WireUsage,
} from "./protocol";

/**
 * Mobile/remote client paging bounds.
 *
 * Kept separate from `DEFAULT_LIMITS` (60/100) which governs desktop's local
 * virtualized transcript window. Remote clients pull a small tail first so
 * opening a thread over the relay completes in milliseconds.
 */
export const REMOTE_HISTORY_LIMITS = {
  initialSize: 10,
  pageSize: 20,
} as const;

/** `thread/readItems` result, as far as the remote history path reads it. */
export interface ReadItemsResponse {
  items: Item[];
  usage?: WireUsage | null;
  totals?: WireTotals | null;
  /** Present from stage-2 servers: there is history older than this window. */
  hasOlder?: boolean;
  /** Id of the oldest item in this window; the `beforeItemId` cursor for paging. */
  oldestItemId?: string | null;
  /** Total items the server holds for this thread (diagnostics only). */
  totalCount?: number;
  /** The `beforeItemId` we sent no longer exists in the server's log. */
  anchorMissing?: boolean;
  /**
   * Best-effort subagent usage total for the conversation.
   *
   * Optional: a server that cannot reach the store daemon omits the key. The
   * client treats a missing value as "nothing to adopt" and keeps its own
   * state, which starts at zero.
   */
  subagentTotals?: WireSubagentTotals | null;
  /**
   * 已落盘的每回合耗时（`thread_turn_timings`）与进行中回合的 `started_at`。
   *
   * 可选：老服务端与空会话（没有 timing 记录）整键省略。客户端把缺失当作
   * 「没有可合入的历史」，保持自己从通知流攒下的 `Session.turnTimings`。
   * 条目为 snake_case 线形状（见 `WireTurnTiming`）。
   */
  turnTimings?: WireTurnTiming[] | null;
}

/**
 * Turn a `thread/readItems` response into the view's paging state.
 *
 * Three cases, in order:
 *
 * 1. **No `hasOlder` at all** — a stage-1 server that ignored our `limit`. It
 *    returned whatever it had; we cannot know whether that was everything, and
 *    guessing "more exists" would render a button that can never add anything
 *    (the server does not understand `beforeItemId`). Degrade to
 *    `{hasOlder: false, oldestItemId: null}`, which is exactly the stage-1
 *    behaviour and needs no further guard.
 * 2. **`hasOlder: true` but an empty window** — a server bug or a raced
 *    compaction. Keeping `hasOlder: true` would make the scroll handler fire the
 *    same request forever (empty answer, flag still set, trigger again). Disable
 *    paging instead: showing "no older messages" beats an infinite loop.
 * 3. **Otherwise** honour the server, using the item-window's first id when the
 *    server omitted `oldestItemId` (without a cursor paging can never be
 *    requested, so the flag would be useless).
 */
export function derivePaginationFromRead(
  res: ReadItemsResponse,
  fallbackOldestId: string | null,
): { hasOlder: boolean; oldestItemId: string | null } {
  if (typeof res.hasOlder !== "boolean") {
    return { hasOlder: false, oldestItemId: null };
  }
  if (res.hasOlder && (res.items?.length ?? 0) === 0) {
    return { hasOlder: false, oldestItemId: null };
  }
  return {
    hasOlder: res.hasOlder,
    oldestItemId: res.oldestItemId ?? fallbackOldestId,
  };
}
