import { IslandRow } from "./IslandRow";
import { relativeTime } from "../lib/island/time";
import type { IslandFinished, IslandOutcome } from "../lib/island/model";

/**
 * 完成列表的一行。纯展示：不知道「待关注」是怎么算出来的，只负责画与点击。
 *
 * 三种结果的图标必须不同：用户扫一眼就要知道哪条失败了，不能全靠读标题。
 */
const OUTCOME_ICON: Record<IslandOutcome, string> = {
  completed: "✓",
  failed: "✗",
  interrupted: "⊘",
};

const OUTCOME_COLOR: Record<IslandOutcome, string> = {
  completed: "text-fg-muted",
  // 不能用 `text-red-400`：它是固定色 #f87171，压在浅色主题的 --raised(#e4e6eb)
  // 上只有 2.2:1，看不清。`--trace-danger` 会随主题切换（深 #f87171 / 浅 #b91c1c），
  // 两套主题下都 >= 4.9:1。这是仓库里唯一跨主题的红。
  failed: "text-trace-danger",
  interrupted: "text-fg-subtle",
};

export function FinishedRow({
  item,
  now,
  onOpen,
}: {
  item: IslandFinished;
  now: number;
  onOpen: (threadId: string) => void;
}) {
  return (
    <IslandRow
      icon={OUTCOME_ICON[item.outcome]}
      iconClassName={OUTCOME_COLOR[item.outcome]}
      title={item.title}
      meta={relativeTime(item.completedAt, now)}
      // 相对时间每分钟变一次，进了可访问名会让读屏反复重播整表。
      // 与等审批的固定标签「待审批」刻意相反，见 `IslandRow` 的参数说明。
      ariaMetaHidden
      testId="island-finished-row"
      threadId={item.threadId}
      onOpen={onOpen}
    />
  );
}
