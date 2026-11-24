import { FinishedList } from "./FinishedList";
import { RunningMarquee } from "./RunningMarquee";
import { islandModelIsEmpty, type IslandModel } from "../lib/island/model";

/**
 * 浮窗根组件。唯一职责：空模型不渲染，非空时按「完成在上、运行在下」排版。
 *
 * `now` 由入口传入而不是在这里读时钟：组件必须可测，读时钟会让断言随真实时间
 * 漂移。入口每秒推进一次 `now`，相对时间才会自己走。
 */
export function DynamicIsland({
  model,
  now,
  onOpen,
}: {
  model: IslandModel;
  now: number;
  onOpen: (threadId: string) => void;
}) {
  // 完全隐藏：连根节点都不渲染（设计文档 §2）。
  if (islandModelIsEmpty(model)) return null;

  const hasFinished = model.finished.length > 0;
  // 只有一行时用胶囊形状；多行用圆角矩形。形状要随内容变，否则单行时
  // 大圆角会把文字挤得很难看。
  const singleRow = !hasFinished;

  return (
    <div
      role="status"
      aria-live="polite"
      className={[
        "w-full overflow-hidden border border-line-strong bg-panel text-fg shadow-lg",
        singleRow ? "rounded-full" : "rounded-2xl",
        // 高度过渡而不是瞬间跳：岛从一行变多行时不能「啪」地弹一下。
        "motion-safe:transition-[height] motion-safe:duration-200",
      ].join(" ")}
    >
      <FinishedList
        items={model.finished}
        overflow={model.finishedOverflow}
        now={now}
        onOpen={onOpen}
      />
      {model.running.length > 0 && (
        <div className={hasFinished ? "border-t border-line" : undefined}>
          <RunningMarquee items={model.running} onOpen={onOpen} />
        </div>
      )}
    </div>
  );
}
