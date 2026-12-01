import type { ThreadStore } from "./threadStore";
import type { ThreadSummary, WorkspaceGroup } from "./protocol";
import type { IslandInput, IslandOutcome } from "./island/model";

/**
 * 把「会话列表 + ThreadStore」折成浮窗要的扁平输入。
 *
 * 两份标题都查：`groups` 与 `pinned` 都持有同一批 ThreadSummary 的副本，
 * `thread/titleChanged` 会同时改（`lib/threadListUpdate.ts:14-40`），但手工
 * 改名走的是全量刷新，中间可能短暂不一致。置顶副本更新得更早，所以优先它。
 *
 * 跳过 store 里没有的会话：那种会话还没收到过任何通知，`status` 无从谈起，
 * 报一个猜测的 `idle` 只会让岛闪一下又消失。
 */
export function collectIslandInputs(
  groups: readonly WorkspaceGroup[],
  pinned: readonly ThreadSummary[],
  store: ThreadStore,
  /**
   * 这些会话属于哪个槽位。
   *
   * 侧栏的 `groups`/`pinned` 描述的是**当前活动槽位**的列表（非活动槽位的帧
   * 不写视图，见 `ownsThreadView`），所以这里的每一条都属于活动槽位。浮窗
   * 跳转要带着它回来：`island://open-thread` 的 payload 是 `{slot, threadId}`，
   * 主窗口据此先切槽位再选会话。
   */
  slot: string = "local",
): IslandInput[] {
  const titles = new Map<string, string>();
  // 先写分组里的，再用置顶覆盖：置顶是更权威的那份。
  // `Map` 同时负责去重：置顶会话在 `groups` 里也有一份（服务端为向后兼容
  // 两处都留），朴素 concat 会让它渲染两遍并触发 React 重复 key 警告。
  for (const group of groups) {
    for (const thread of group.threads) {
      titles.set(thread.thread_id, thread.title ?? "(untitled)");
    }
  }
  for (const thread of pinned) {
    titles.set(thread.thread_id, thread.title ?? "(untitled)");
  }

  const inputs: IslandInput[] = [];
  for (const [threadId, title] of titles) {
    const view = store.peek(threadId);
    if (!view) continue;
    // `TurnStatus` 的取值与 `IslandOutcome` 一一对应（completed/interrupted/
    // failed），故这是一次同集合收窄，不是掩盖类型不匹配。
    const outcome = (view.session.lastStatus ?? null) as IslandOutcome | null;
    inputs.push({
      slot,
      threadId,
      title,
      status: view.status,
      unread: view.unread,
      outcome,
      completedAt: view.lastCompletedAt,
      // 审批到达时刻：`null` = 没有审批在等。岛用它判断「是否等审批」以及
      // 排序（卡得最久的在上），而不是看 `status === "awaiting_approval"`——
      // 状态帧可能先到，那一刻点进去还没有审批框。
      awaitingSince: view.awaitingSince,
    });
  }
  return inputs;
}
