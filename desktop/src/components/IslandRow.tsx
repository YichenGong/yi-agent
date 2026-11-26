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
  testId,
  threadId,
  onOpen,
}: {
  icon: string;
  iconClassName: string;
  title: string;
  /** 右侧辅助信息。对读屏隐藏：它每分钟会变一次，会让整表被反复重播。 */
  meta: string;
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
      {/* 右侧信息每分钟可能变一次。放进播报区会让读屏软件每分钟重播整个列表，
          所以对辅助技术隐藏。 */}
      <span className="shrink-0 text-fg-subtle" aria-hidden="true">
        {meta}
      </span>
    </button>
  );
}
