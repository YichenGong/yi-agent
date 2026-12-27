/**
 * 把一次尾部/差量读的结果装进视图的分页、用量与总量槽位（原 `App.tsx` 内联）。
 *
 * 两条路径共用它：握手的**首屏预取**（`applyPrefetchedTail`，`listAll` 还扣着
 * 时就要把内容画上去）与 `selectThread` 的冷开 `readonly_tail`。抄两份注释和
 * 判据迟早会漂，而这里每一条都是踩过的坑（差量不该重建分页、总量只从服务端
 * 来、`hasOlder` 缺省要降级）。
 *
 * 抽成模块级函数只为止行数：`store` 显式传入，其余全是参数。
 */
import { derivePaginationFromRead, type ReadItemsResponse } from "./remoteHistory";
import {
  wireSubagentTotalsToTotals,
  wireTotalsToTotals,
  wireTurnTimingsToTurnTimings,
  wireUsageToUsage,
} from "./protocol";
import type { ThreadStore, ThreadView } from "./threadStore";

export function adoptReadItems(
  store: ThreadStore,
  id: string,
  v: ThreadView,
  mode: "tail" | "after",
  r: ReadItemsResponse,
): void {
  v.session.upsertItems(Array.isArray(r.items) ? r.items : []);
  // 冷开不会有 live 用量通知（不 resume）：不垫上服务端回传的上一轮快照，
  // `/usage` 就永远显示「没有用量」。
  v.session.adoptPersistedUsage(wireUsageToUsage(r.usage));
  v.session.adoptPersistedTotals(wireTotalsToTotals(r.totals));
  // 只读路径不会有 live subagent 用量通知：用回包里的汇总垫底；
  // 已收到 live 值时 `Session` 会自行拒绝覆盖。
  v.session.adoptPersistedSubagentTotals(
    wireSubagentTotalsToTotals(r.subagentTotals),
  );
  // 每回合耗时：老服务端与空会话不带该键（`null`），什么都不做；带的话合入
  // 历史耗时，已有 live 终态记录不会被旧快照覆盖（见 `adoptTurnTimings`）。
  const turnTimings = wireTurnTimingsToTurnTimings(r.turnTimings);
  if (turnTimings !== null) v.session.adoptTurnTimings(turnTimings);
  if (mode === "after") {
    // 差量补齐命中时服务端只回增量，分页状态不动（与 `silentTopUp` 同口径）；
    // 只有它明确退化成了尾部窗口才重建。
    if (r.hasOlder === true) {
      const pg = derivePaginationFromRead(r, v.session.firstServerItemId());
      store.mutateThread(id, (view) => {
        view.hasOlder = pg.hasOlder;
        view.oldestItemId = pg.oldestItemId;
      });
    } else {
      // 正文与用量已就地写进 `v`，仍要通知一次：否则首屏预取的内容画不出来。
      store.mutateThread(id, () => {});
    }
    return;
  }
  const pg = derivePaginationFromRead(r, v.session.firstServerItemId());
  store.mutateThread(id, (view) => {
    view.hasOlder = pg.hasOlder;
    view.oldestItemId = pg.oldestItemId;
  });
}
