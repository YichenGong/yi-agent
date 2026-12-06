import { useEffect, useRef, useState } from "react";
import { useI18n } from "../lib/i18n";
import { marqueeRows, nextMarqueeIndex, safeMarqueeIndex, type MarqueePhase } from "../lib/island/marquee";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import { supportsWaapi } from "../lib/spinPhase";
import { useSpinPhase } from "../lib/useSpinPhase";
import type { IslandRunning } from "../lib/island/model";

/** 轮播间隔。4 秒：够读完一条标题，又不至于慢到以为卡住。 */
const DEFAULT_INTERVAL_MS = 4000;

/** 翻页时长。260ms 是「看得清方向、又不拖沓」的折中；间隔 4 秒，占比不到 7%。 */
const PAGE_DURATION_MS = 260;

/**
 * 单行走马灯，切换方式是**向上翻页**。
 *
 * 为什么不再直接换文本：文本原地替换观感是「闪」。翻页给出方向感，且与固定
 * 宽度配合后，切换时窗口尺寸纹丝不动（spec §1、§4）。
 *
 * 定时器与过渡都自己管，不交给父组件：父组件是纯展示的，一旦它开始存「当前
 * 第几条」，每次模型更新都会重排它的依赖，轮播跟着跳。
 */
export function RunningMarquee({
  items,
  onOpen,
  intervalMs = DEFAULT_INTERVAL_MS,
}: {
  items: IslandRunning[];
  onOpen: (threadId: string, slot: string) => void;
  intervalMs?: number;
}) {
  const [index, setIndex] = useState(0);
  const [phase, setPhase] = useState<MarqueePhase>("idle");
  const [paused, setPaused] = useState(false);
  const { t } = useI18n();

  // 旋转指示器（spec §4）。用 WAAPI 有两个理由，都不是「CSS 在这里会重置」：
  // 一是与侧栏 StatusBadge 的驱动机制一致（一致不只是长得像）；二是防御——
  // 纯重渲染不会重启 CSS 动画，但只要圆环节点将来被移动或换位置，CSS 就会
  // 从头重放，WAAPI 不会。今天唯一的重置路径是 running → 0 → 非 0（整块
  // 卸载再挂载），那是预期且无害的。
  const spinnerRef = useRef<HTMLSpanElement>(null);
  const reduced = prefersReducedMotion();
  useSpinPhase(spinnerRef, !reduced);

  // 用 threadId 序列做「列表是否换了」的判据，而不只是长度：三条换成另外三条
  // 时长度不变，但索引含义已完全不同。
  const rowsKey = items.map((item) => item.threadId).join("\u0000");

  // 列表换了就回到 idle 并归零：否则动画会滑到一个错位的目标（spec §4.2）。
  useEffect(() => {
    setIndex(0);
    setPhase("idle");
  }, [rowsKey]);

  // 兜底：transitionend 可能因元素被隐藏 / 过渡被跳过而不触发。
  useEffect(() => {
    if (phase !== "moving") return;
    const timer = setTimeout(() => {
      setIndex((current) => nextMarqueeIndex(current, items.length));
      setPhase("idle");
    }, PAGE_DURATION_MS + 100);
    return () => clearTimeout(timer);
  }, [phase, items.length]);

  useEffect(() => {
    // 单条不轮播：定时器空转只会白费 CPU，且会让「悬停暂停」看起来没反应。
    if (paused || phase === "moving" || items.length <= 1) return;
    const timer = setInterval(() => {
      if (prefersReducedMotion()) {
        // 减少动态效果：不进入 moving，直接换到下一行。
        setIndex((current) => nextMarqueeIndex(current, items.length));
        return;
      }
      setPhase("moving");
    }, intervalMs);
    return () => clearInterval(timer);
  }, [paused, phase, items.length, intervalMs]);

  const advance = () => {
    setIndex((current) => nextMarqueeIndex(current, items.length));
    setPhase("idle");
  };

  if (items.length === 0) return null;

  const shownIndex = safeMarqueeIndex(index, items.length);
  const shown = items[shownIndex];
  const rows = marqueeRows(items, shownIndex, phase === "moving");

  return (
    <button
      type="button"
      className="flex w-full items-center gap-2 rounded-full px-3 py-1 text-left text-xs text-fg hover:bg-raised"
      // 走马灯整体不进播报区：标题每 4 秒变一次，让它参与播报会把完成提示淹掉。
      // 给它一个静态 aria-label，辅助技术仍能知道「有几个在跑」，但不会被打断。
      aria-label={t("island.runningCount", { count: items.length })}
      // 设计文档 §5：悬停暂停，否则想点时它正好换走。
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={() => setPaused(false)}
      onClick={() => onOpen(shown.threadId, shown.slot)}
      title={shown.title}
    >
      <span
        ref={spinnerRef}
        aria-hidden="true"
        data-island-spinner=""
        // 与 ThreadSidebar 的 StatusBadge 同一形态：四边 line-strong、顶边高亮
        // （border-t-fg，亮边朝上 / 12 点方向），转起来就是「亮边在跑」。
        // 兜底只给 CSS 类名、且必须带 motion-safe:（既有测试禁止裸 animate-*）。
        className={[
          "shrink-0 rounded-full border-2 border-line-strong border-t-fg size-3",
          !reduced && !supportsWaapi() ? "motion-safe:animate-spin" : "",
        ]
          .filter(Boolean)
          .join(" ")}
      />
      <span aria-hidden="true" className="shrink-0 text-fg-muted">{t("island.runningLabel", { count: items.length })}</span>
      {/* 裁切窗口：高度 1lh，内部的轨道上移一行时不会露出旁边的行。
          高度用 1lh 而非固定 px —— 字号随 data-font-scale 缩放（spec §4.2）。 */}
      <span
        aria-hidden="true"
        className="relative min-w-0 flex-1 overflow-hidden"
        style={{ height: "1lh" }}
      >
        <span
          data-marquee-track=""
          className="block"
          style={{
            transform: phase === "moving" ? "translateY(-1lh)" : "translateY(0px)",
            // 只在 moving 阶段开过渡。若 idle 也带过渡，落地时「两行变一行 + 偏移
            // 从 -1lh 归零」会被浏览器当成一次新的过渡：先只剩一行且仍偏 -1lh
            // （整行在裁切窗外，实测有整帧全空白），再从上方滑回来。视觉上是
            // 「上滑 → 空白 → 下滑」，正是要避免的。归零必须瞬时完成，而 moving
            // 起始那次偏移变化仍会被 after-change style 里的过渡接管，动画正常。
            transition: reduced || phase !== "moving" ? "none" : `transform ${PAGE_DURATION_MS}ms ease`,
          }}
          onTransitionEnd={phase === "moving" ? advance : undefined}
        >
          {rows.map((row, i) => (
            <span
              key={`${row.threadId}-${i}`}
              className="block truncate"
              style={{ height: "1lh" }}
            >
              {row.title}
            </span>
          ))}
        </span>
      </span>
    </button>
  );
}
