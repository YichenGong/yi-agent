import { IslandRow } from "./IslandRow";
import { useI18n } from "../lib/i18n";
import type { IslandAwaiting } from "../lib/island/model";

/**
 * 等审批行。图标与已完成同色（`text-fg-muted`），靠形状区分——不做颜色强调，
 * 否则就变成设计里被否掉的「琥珀色高亮」方案。
 *
 * 右侧固定「待审批」三个字，不显示等待时长：「等了 2 分钟」与「等了 2 小时」
 * 在视觉上一样，只会让人以为卡住了却没进展。
 */
export function AwaitingRow({
  item,
  onOpen,
}: {
  item: IslandAwaiting;
  onOpen: (threadId: string) => void;
}) {
  const { t } = useI18n();
  return (
    <IslandRow
      icon="⏸"
      iconClassName="text-fg-muted"
      title={item.title}
      meta={t("island.awaiting")}
      testId="island-confirm-row"
      threadId={item.threadId}
      onOpen={onOpen}
    />
  );
}
