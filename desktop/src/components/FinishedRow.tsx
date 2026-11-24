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
  // 不能用 `text-red-400`：它是固定色 #f87171，压在浅色主题的 --raised(#e5e5e5)
  // 上只有 2.2:1，看不清。`--trace-danger` 会随主题切换（深 #f87171 / 浅 #b91c1c），
  // 两套主题下都 >= 5.1:1。这是仓库里唯一跨主题的红。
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
    <button
      type="button"
      data-testid="island-finished-row"
      // 岛是 alwaysOnTop 窗口里唯一可点的东西，整行都是热区，不做小图标点击。
      className="flex w-full items-center gap-2 rounded px-3 py-1 text-left text-xs text-fg hover:bg-raised"
      onClick={() => onOpen(item.threadId)}
      title={item.title}
    >
      <span aria-hidden="true" className={`shrink-0 ${OUTCOME_COLOR[item.outcome]}`}>
        {OUTCOME_ICON[item.outcome]}
      </span>
      {/* 长标题截断：岛宽固定，标题撑开会把时间挤没。 */}
      <span className="min-w-0 flex-1 truncate">{item.title}</span>
      {/* 时间每分钟变一次。放在播报区里会让读屏软件每分钟重播整个列表，
          所以对辅助技术隐藏——用户要的是「谁跑完了」，不是「几分钟前」。 */}
      <span className="shrink-0 text-fg-subtle" aria-hidden="true">
        {relativeTime(item.completedAt, now)}
      </span>
    </button>
  );
}
