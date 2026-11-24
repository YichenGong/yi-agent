import { useEffect, useState } from "react";
import { nextMarqueeIndex, safeMarqueeIndex } from "../lib/island/marquee";
import type { IslandRunning } from "../lib/island/model";

/** 轮播间隔。4 秒：够读完一条标题，又不至于慢到以为卡住。 */
const DEFAULT_INTERVAL_MS = 4000;

/**
 * 单行走马灯。自己管定时器与悬停暂停，不把这两件事交给父组件。
 *
 * 为什么不交给父组件：父组件是纯展示的，一旦它开始存「当前第几条」，每次模型
 * 更新都会重排它的依赖，轮播跟着跳。
 */
export function RunningMarquee({
  items,
  onOpen,
  intervalMs = DEFAULT_INTERVAL_MS,
}: {
  items: IslandRunning[];
  onOpen: (threadId: string) => void;
  intervalMs?: number;
}) {
  const [index, setIndex] = useState(0);
  const [paused, setPaused] = useState(false);

  // 列表长度变了就归零：否则点掉一条后旧索引可能指向不存在的项。
  useEffect(() => {
    setIndex(0);
  }, [items.length]);

  useEffect(() => {
    // 单条不轮播：定时器空转只会白费 CPU，且会让「悬停暂停」看起来没反应。
    if (paused || items.length <= 1) return;
    const timer = setInterval(() => {
      setIndex((current) => nextMarqueeIndex(current, items.length));
    }, intervalMs);
    return () => clearInterval(timer);
  }, [paused, items.length, intervalMs]);

  if (items.length === 0) return null;

  const shown = items[safeMarqueeIndex(index, items.length)];

  return (
    <button
      type="button"
      className="flex w-full items-center gap-2 rounded-full px-3 py-1 text-left text-xs text-fg hover:bg-raised"
      // 设计文档 §5：悬停暂停，否则想点时它正好换走。
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={() => setPaused(false)}
      onClick={() => onOpen(shown.threadId)}
      title={shown.title}
    >
      <span aria-hidden="true" className="shrink-0 text-fg-muted motion-safe:animate-pulse">
        ◐
      </span>
      <span className="shrink-0 text-fg-muted">{`${items.length} 个运行中 ·`}</span>
      <span className="min-w-0 flex-1 truncate">{shown.title}</span>
    </button>
  );
}
