import { AwaitingRow } from "./AwaitingRow";
import { FinishedRow } from "./FinishedRow";
import { useI18n } from "../lib/i18n";
import type { IslandAwaiting, IslandFinished } from "../lib/island/model";

/**
 * 「待确认」列表：等审批在上、已完成在下，共用一份 3 条配额（配额在
 * `buildIslandModel` 里算好，这里只排版）。不判断要不要显示哪条。
 *
 * **播报区必须常驻**（这是本组件最容易被改坏的地方）：ARIA live region 只在
 * 「节点已经存在于 DOM、之后内容发生变化」时才会被播报。若在第一条条目到来
 * 时才插入整个 region，那是一次「带内容的新节点插入」，NVDA / JAWS / VoiceOver
 * 普遍不播报 —— 正好废掉本功能存在的唯一理由。所以只要岛可见，region 就在，
 * 空的时候用 `sr-only` 占位（零高度、不可见，不会把胶囊撑大）。
 *
 * 两类条目共用一个 region 是刻意的：等审批与已完成属于同一语义（「有事等你
 * 确认」），分两个 region 会让读屏在两处之间来回播报。
 */
export function FinishedList({
  awaiting,
  items,
  overflow,
  now,
  onOpen,
}: {
  awaiting: IslandAwaiting[];
  items: IslandFinished[];
  overflow: number;
  now: number;
  onOpen: (threadId: string, slot: string) => void;
}) {
  // 空时既要有节点，又不能占位：`sr-only` 是绝对定位的视觉隐藏，不产生高度。
  const { t } = useI18n();
  const isEmpty = awaiting.length === 0 && items.length === 0;
  const containerClass = isEmpty ? "sr-only" : "flex flex-col gap-0.5 py-1";

  return (
    // 播报区放在这里而不是根节点：只播报「哪些任务在等你 / 跑完了」。
    // `role="status"` 的隐含 `aria-atomic="true"` 在这个范围内是我们想要的
    // 语义——列表一变就完整读一遍，而不是只读差异。
    <div className={containerClass} role="status" aria-live="polite">
      {/* 等审批先渲染：同一列表里，谁在阻塞用户谁就在最上面（spec §4.3）。 */}
      {awaiting.map((item) => (
        <AwaitingRow
          key={`${item.slot}:${item.threadId}`}
          item={item}
          onOpen={(threadId) => onOpen(threadId, item.slot)}
        />
      ))}
      {items.map((item) => (
        <FinishedRow
          key={`${item.slot}:${item.threadId}`}
          item={item}
          now={now}
          onOpen={(threadId) => onOpen(threadId, item.slot)}
        />
      ))}
      {overflow > 0 && (
        // 纯文本，不可点：展开更多不在本期范围（设计文档 §12）。
        // 计的是两类合计的超出数（等审批优先占位）。
        <div className="px-3 py-0.5 text-xs text-fg-subtle">{t("island.overflow", { count: overflow })}</div>
      )}
    </div>
  );
}
