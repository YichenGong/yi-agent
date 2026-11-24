import { FinishedRow } from "./FinishedRow";
import type { IslandFinished } from "../lib/island/model";

/** 完成列表 + 「还有 N 个」。只排版，不判断要不要显示哪条。 */
export function FinishedList({
  items,
  overflow,
  now,
  onOpen,
}: {
  items: IslandFinished[];
  overflow: number;
  now: number;
  onOpen: (threadId: string) => void;
}) {
  if (items.length === 0) return null;
  return (
    <div className="flex flex-col gap-0.5 py-1">
      {items.map((item) => (
        <FinishedRow key={item.threadId} item={item} now={now} onOpen={onOpen} />
      ))}
      {overflow > 0 && (
        // 纯文本，不可点：展开更多不在本期范围（设计文档 §12）。
        <div className="px-3 py-0.5 text-xs text-fg-subtle">{`还有 ${overflow} 个`}</div>
      )}
    </div>
  );
}
