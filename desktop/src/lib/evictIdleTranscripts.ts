/**
 * 把超出预算的空闲会话正文从内存里脱水（原 `App.tsx` 内联的一段）。
 *
 * 只清正文与分页锚点，`ThreadView` 的元数据（草稿、未读、权限模式、用量、
 * 状态……）与 `Session` 的会话级字段全部保留；下次切回按冷开路径从缓存预填、
 * 再由 resume/readItems 补齐，与冷启动打开该会话完全一致。
 *
 * 抽成纯函数只为止行数：它不持有状态、也不订阅任何东西，全部输入都从参数来，
 * 行为逐字搬移。
 */
import { isRemoteClient } from "../lib/platform";
import type { SubscriptionWindow } from "../lib/subscriptionWindow";
import type { TranscriptResidencyTracker } from "../lib/transcriptEviction";
import type { Session } from "../lib/session";
import type { ThreadStore } from "../lib/threadStore";
import { MAX_RESIDENT_TRANSCRIPTS } from "../lib/transcriptEviction";

export interface EvictIdleTranscriptsDeps {
  store: ThreadStore;
  residency: TranscriptResidencyTracker;
  inFlightResume: { current: Set<string> };
  subWindow: { current: SubscriptionWindow };
  confirmedHistory: { current: WeakSet<Session> };
  evictedTranscripts: { current: Set<string> };
  warm: { current: Set<string> };
  toppedUp: { current: Set<string> };
}

/**
 * `keepIds` 是显式豁免：当前会话与**刚切走的**会话。后者必须豁免——它可能还有
 * 在途的 `flushContent` 未落盘，早一步清掉会让下次切回少一份瞬显快照。
 */
export function evictIdleTranscripts(
  deps: EvictIdleTranscriptsDeps,
  keepIds: readonly string[],
): void {
  const {
    store,
    residency,
    inFlightResume,
    subWindow,
    confirmedHistory,
    evictedTranscripts,
    warm,
    toppedUp,
  } = deps;

  // 快速门槛：正文驻留数未超过预算时，`residency.selectEvictions` 必然返回空
  // （`excess <= 0`）。先在 O(1) 计数（仍要遍历视图，但跳过 protected 集合、订阅
  // 窗口与 LRU 选择三遍扫描）——热路径每次切会话都能省掉后三段。
  if (store.hydratedCount() <= MAX_RESIDENT_TRANSCRIPTS) return;

  const residentIds: string[] = [];
  const protectedIds = new Set<string>(keepIds);
  if (store.currentId !== null) protectedIds.add(store.currentId);
  for (const id of store.ids()) {
    const v = store.peek(id);
    if (!v) continue;
    if (v.session.items.length > 0) residentIds.push(id);
    // 运行中 / 待审批 / 回合未收尾 / 正在压缩：正文此刻仍在被写入或读取。
    if (
      v.status === "running" ||
      v.status === "awaiting_approval" ||
      v.session.turnActive ||
      v.compacting
    ) {
      protectedIds.add(id);
    }
  }
  // 全量回放进行中的会话：清掉正文会让随后到达的回放帧拼出半截对话。
  for (const id of inFlightResume.current) protectedIds.add(id);
  // 远端：订阅窗口内的会话仍在接收内容帧，淘汰了会留下半截消息流。
  if (isRemoteClient()) {
    for (const id of subWindow.current.current()) protectedIds.add(id);
  }

  for (const victimId of residency.selectEvictions({ residentIds, protectedIds })) {
    const v = store.peek(victimId);
    if (!v) {
      residency.forget(victimId);
      continue;
    }
    // 返回 false 说明正文本来就是空的（只剩游标/回放位），没有「被清空」可言：
    // 此时记标记会让它谎称有内容被回收，且只能靠后续一次读来消退。
    if (!v.session.evictTranscript()) continue;
    // `confirmedHistory` 的语义是「权威已对过账，迟到的磁盘读不该再注入」。
    // 正文被清空后这个结论不再成立：内存里什么都没有，而盘上还有一份完整快照。
    // 不摘掉它，`prefillFromCache` 会在下面的冷开判据处直接早退，「瞬显快照」
    // 就永远回不来——用户切回被回收的会话会先白屏等一次完整回放。
    confirmedHistory.current.delete(v.session);
    // 远端 plan 判 `none` 时会把缓存游标当续读起点发差量读。锚点之前的历史已经
    // 不在内存里了，这一条差量补不上缺口；记下「刚被回收」，让下次选择退化成
    // 完整尾部读。
    evictedTranscripts.current.add(victimId);
    // 内存里已经没有消息，旧游标指向一段不再存在的历史。
    store.resetPagination(victimId);
    // 移出 warm：下次切回必须走冷开，重新预填 + 对账。
    warm.current.delete(victimId);
    toppedUp.current.delete(victimId);
    residency.forget(victimId);
  }
}
