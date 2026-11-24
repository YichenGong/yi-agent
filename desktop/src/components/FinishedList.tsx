import { FinishedRow } from "./FinishedRow";
import type { IslandFinished } from "../lib/island/model";

/**
 * 完成列表 + 「还有 N 个」。只排版，不判断要不要显示哪条。
 *
 * **播报区必须常驻**（这是本组件最容易被改坏的地方）：ARIA live region 只在
 * 「节点已经存在于 DOM、之后内容发生变化」时才会被播报。若在第一条完成项到来
 * 时才插入整个 region，那是一次「带内容的新节点插入」，NVDA / JAWS / VoiceOver
 * 普遍不播报 —— 正好废掉本功能存在的唯一理由。所以只要岛可见，region 就在，
 * 空的时候用 `sr-only` 占位（零高度、不可见，不会把胶囊撑大）。
 */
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
  // 空时既要有节点，又不能占位：`sr-only` 是绝对定位的视觉隐藏，不产生高度。
  const containerClass =
    items.length === 0 ? "sr-only" : "flex flex-col gap-0.5 py-1";

  return (
    // 播报区放在这里而不是根节点：只播报「哪些任务跑完了」。`role="status"`
    // 的隐含 `aria-atomic="true"` 在这个范围内是我们想要的语义——列表一变就
    // 完整读一遍，而不是只读差异。
    <div className={containerClass} role="status" aria-live="polite">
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
