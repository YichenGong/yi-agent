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
      // 根节点刻意不挂 `role="status"`：它隐含 `aria-atomic="true"`，会把整个岛
      // 当成一个原子区域——走马灯每 4 秒转一次就让读屏软件重读全岛，正好把
      // 「任务跑完了」这条用户最需要的信息淹掉。播报区下沉到完成列表。
      className={[
        "w-full overflow-hidden border border-line-strong bg-panel text-fg shadow-lg",
        singleRow ? "rounded-full" : "rounded-2xl",
      ].join(" ")}
    >
      {/* 无条件渲染：播报区要先于「第一条完成项」存在，否则读屏不会播报。 */}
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
