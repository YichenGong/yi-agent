import type { IslandModel } from "./model";

/**
 * 两个模型是否逐字段相同。用于「变了才上报」的去抖。
 *
 * 只做三层浅比较（结构就三层，深比较没有必要）：长度 → 等审批每条
 * id/title/awaitingSince → running 每条 id/title → finished 每条
 * id/title/outcome/completedAt，外加 overflow。
 *
 * `a === null` 代表「还没上报过」，永远算不同，让第一次一定发出去。
 *
 * 比对是按下标逐位的，所以对数组顺序敏感。这里不排序、不当成集合比较，是
 * 因为唯一的生产者是 `buildIslandModel`，它对三个数组都做了确定性排序
 * （awaiting 按 awaitingSince 升序、running 按 threadId，finished 按
 * completedAt 倒序），同一状态永远产出同一顺序。如果换成无序来源，两条字段
 * 完全相同但顺序互换的条目会被判为「不同」，后果是多发一次上报，浮窗重渲染
 * 一帧 —— 只会多报、不会漏报，可以接受。
 */
export function islandModelsEqual(a: IslandModel | null, b: IslandModel): boolean {
  if (a === null) return false;
  if (a.finishedOverflow !== b.finishedOverflow) return false;
  if (a.awaiting.length !== b.awaiting.length) return false;
  if (a.running.length !== b.running.length) return false;
  if (a.finished.length !== b.finished.length) return false;

  for (let i = 0; i < a.awaiting.length; i += 1) {
    const x = a.awaiting[i];
    const y = b.awaiting[i];
    if (
      x.slot !== y.slot ||
      x.threadId !== y.threadId ||
      x.title !== y.title ||
      x.awaitingSince !== y.awaitingSince
    ) {
      return false;
    }
  }
  for (let i = 0; i < a.running.length; i += 1) {
    const x = a.running[i];
    const y = b.running[i];
    if (x.slot !== y.slot || x.threadId !== y.threadId || x.title !== y.title)
      return false;
  }
  for (let i = 0; i < a.finished.length; i += 1) {
    const x = a.finished[i];
    const y = b.finished[i];
    if (
      x.slot !== y.slot ||
      x.threadId !== y.threadId ||
      x.title !== y.title ||
      x.outcome !== y.outcome ||
      x.completedAt !== y.completedAt
    ) {
      return false;
    }
  }
  return true;
}
