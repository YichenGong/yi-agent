/**
 * 把一次 `thread/readItems` 回包装进视图的**唯一**落地处。
 *
 * 原先 usage/totals/subagentTotals/turnTimings 的垫底与分页重建散在
 * `useThreadSelection`（静默补齐、桌面运行中快照、`readTailIntoView`）和
 * `App.tsx::onSlotAlive` 里抄了四份——抄两份注释和判据迟早会漂，而这里每一条
 * 都是踩过的坑（差量不该重建分页、总量只从服务端来、`hasOlder` 缺省要降级、
 * 缺键的 `turnTimings` 不能清空已有耗时）。
 *
 * 分两层导出：
 * - `adoptReadItems(store, id, v, mode, r)`：整包 + 分页 + 通知（既有调用方的
 *   签名与行为不变）；
 * - `adoptReadPayloadIntoView(view, r, opts)` 及细粒度 helper（items / 分页 /
 *   用量四件套 / 仅耗时）：给自带 `mutateThread` 边界或条目写法不同的调用点组合
 *   使用，不额外通知。
 */
import { derivePaginationFromRead, type ReadItemsResponse } from "./remoteHistory";
import {
  wireSubagentTotalsToTotals,
  wireTotalsToTotals,
  wireTurnTimingsToTurnTimings,
  wireUsageToUsage,
} from "./protocol";
import type { Session } from "./session";
import type { ThreadStore, ThreadView } from "./threadStore";

/**
 * 分页应用口径：
 * - `tail`：尾部窗口是权威边界，一律按回包重建；
 * - `after`：差量补齐正常命中时只回增量、分页不动；仅当服务端明确退化成尾部
 *   窗口（`hasOlder === true`）才重建；
 * - `none`：完全不动分页（桌面运行中快照、桌面端 `onSlotAlive`）。
 */
export type ReadPaginationMode = "tail" | "after" | "none";

/** `adoptReadPayloadIntoView` 的开关。 */
export interface AdoptReadViewOptions {
  pagination: ReadPaginationMode;
  /**
   * 是否应用持久化用量四件套（缺省 `true`）。
   * `readTailIntoView` 只补内容与耗时、不动用量，故显式传 `false`。
   */
  persistedUsage?: boolean;
}

/** 把回包的 `items` 落进会话（缺字段容错，与既有 `adoptReadItems` 同口径）。 */
export function adoptReadItemPayload(
  session: Session,
  r: ReadItemsResponse,
): void {
  session.upsertItems(Array.isArray(r.items) ? r.items : []);
}

/**
 * 只落每回合耗时。
 *
 * 老服务端与空会话整键省略（`null` / undefined），此时什么都不做：已有 live
 * 终态记录不能被空快照抹掉（见 `Session.adoptTurnTimings`）。
 */
export function adoptReadTurnTimings(
  session: Session,
  r: ReadItemsResponse,
): void {
  const timings = wireTurnTimingsToTurnTimings(r.turnTimings);
  if (timings !== null) session.adoptTurnTimings(timings);
}

/**
 * 只读路径的持久化用量四件套：usage / totals / subagentTotals / turnTimings。
 *
 * 这些路径不会收到 live 用量通知（不 resume）：不垫上服务端回传的上一轮/累计
 * 快照，`/usage` 就永远显示「没有用量」。`Session` 自己负责拒绝覆盖 live 值。
 */
export function adoptReadFields(session: Session, r: ReadItemsResponse): void {
  session.adoptPersistedUsage(wireUsageToUsage(r.usage));
  session.adoptPersistedTotals(wireTotalsToTotals(r.totals));
  session.adoptPersistedSubagentTotals(
    wireSubagentTotalsToTotals(r.subagentTotals),
  );
  adoptReadTurnTimings(session, r);
}

/**
 * 按口径重建视图分页。
 *
 * 游标必须在这批条目落进 `session` **之后**再算：服务端省略 `oldestItemId`
 * 时会回落到 `firstServerItemId()`，而这个回落值正是刚 upsert 进来的第一条
 * （先算就会拿到 null 或上一次的陈旧 id，让 `loadOlderItems` 再也发不出请求）。
 *
 * 返回是否真的写入了分页态。不额外通知：调用方自持 `store.mutateThread` 边界。
 */
export function adoptReadPagination(
  view: ThreadView,
  r: ReadItemsResponse,
  mode: ReadPaginationMode,
): boolean {
  if (mode === "none") return false;
  if (mode === "after" && r.hasOlder !== true) return false;
  const pg = derivePaginationFromRead(r, view.session.firstServerItemId());
  view.hasOlder = pg.hasOlder;
  view.oldestItemId = pg.oldestItemId;
  return true;
}

/**
 * 回包整包落进视图：items → 分页 → 用量四件套（与各调用点原有顺序一致）。
 *
 * 不额外通知：调用方自持 `store.mutateThread` 边界。
 */
export function adoptReadPayloadIntoView(
  view: ThreadView,
  r: ReadItemsResponse,
  opts: AdoptReadViewOptions,
): void {
  adoptReadItemPayload(view.session, r);
  adoptReadPagination(view, r, opts.pagination);
  if (opts.persistedUsage === false) {
    adoptReadTurnTimings(view.session, r);
  } else {
    adoptReadFields(view.session, r);
  }
}

/**
 * 整包落地 + 通知一次（既有调用方的统一入口）。
 *
 * `mode` 决定分页口径（见 `adoptReadPagination`）；即使分页不动也仍要通知一次：
 * 正文与用量已就地写进 `v`，否则首屏预取的内容画不出来。
 */
export function adoptReadItems(
  store: ThreadStore,
  id: string,
  v: ThreadView,
  mode: "tail" | "after",
  r: ReadItemsResponse,
): void {
  adoptReadItemPayload(v.session, r);
  adoptReadFields(v.session, r);
  // 在 `mutateThread` 之前算好分页：游标依赖刚被 upsert 的条目，通知前后
  // `session` 是同一个对象，结果与在回调里算一致。
  const pg = mode === "tail" || r.hasOlder === true
    ? derivePaginationFromRead(r, v.session.firstServerItemId())
    : null;
  store.mutateThread(id, (view) => {
    if (pg !== null) {
      view.hasOlder = pg.hasOlder;
      view.oldestItemId = pg.oldestItemId;
    }
  });
}
