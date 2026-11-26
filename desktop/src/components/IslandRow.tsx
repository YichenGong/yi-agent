/**
 * 「待你确认」类条目共用的行外壳：等审批与已完成的行，热区、截断、无障碍
 * 属性完全一致，只有图标与右侧信息不同。
 *
 * 抽出来而不是让 FinishedRow 兼容两种条目：FinishedRow 按 `IslandOutcome`
 * 查图标表，把「等审批」硬塞进那个联合类型会让「三种结束状态」这个语义变脏。
 */
export function IslandRow({
  icon,
  iconClassName,
  title,
  meta,
  ariaMetaHidden = false,
  testId,
  threadId,
  onOpen,
}: {
  icon: string;
  iconClassName: string;
  title: string;
  /** 右侧辅助信息。 */
  meta: string;
  /**
   * 是否把右侧信息对辅助技术隐藏。默认 `false`（朗读）。
   *
   * 已完成行的相对时间必须传 `true`：它每分钟变一次，进了可访问名会让读屏
   * 反复重播整张表。等审批行的「待审批」是固定标签，应当朗读——否则读屏
   * 用户只听到标题，分不出「卡着等你」还是「已完成」。
   */
  ariaMetaHidden?: boolean;
  testId: string;
  threadId: string;
  onOpen: (threadId: string) => void;
}) {
  return (
    <button
      type="button"
      data-testid={testId}
      // 岛是 alwaysOnTop 窗口里唯一可点的东西，整行都是热区，不做小图标点击。
      className="flex w-full items-center gap-2 rounded px-3 py-1 text-left text-xs text-fg hover:bg-raised"
      onClick={() => onOpen(threadId)}
      title={title}
    >
      <span aria-hidden="true" className={`shrink-0 ${iconClassName}`}>
        {icon}
      </span>
      {/* 长标题截断：岛宽固定，标题撑开会把右侧信息挤没。 */}
      <span className="min-w-0 flex-1 truncate">{title}</span>
      {/* 是否隐藏由 `ariaMetaHidden` 决定：相对时间会变所以要隐藏，固定标签
          应当朗读（spec §6.3）。 */}
      <span className="shrink-0 text-fg-subtle" aria-hidden={ariaMetaHidden ? "true" : undefined}>
        {meta}
      </span>
    </button>
  );
}
