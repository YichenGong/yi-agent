import { CompactIsland } from "./CompactIsland";
import { FinishedList } from "./FinishedList";
import { NotchEar } from "./NotchEars";
import { RunningMarquee } from "./RunningMarquee";
import { islandModelIsEmpty, type IslandModel } from "../lib/island/model";
import {
  DEFAULT_SCREEN_NOTCH,
  ISLAND_BODY_WIDTH_PX,
  ISLAND_EXPANDED_WIDTH_PX,
  buildCompactWings,
  computeCompactSize,
  computeExpandedHeaderHeight,
  type ScreenNotchInfo,
} from "../lib/island/notch";
import type { IslandPhase } from "../lib/island/stateMachine";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";

/** 展开过渡：轻微回弹，收起时用更快的标准缓动（spec §4.2）。 */
const EXPAND_EASING = "220ms cubic-bezier(0.22, 1, 0.36, 1)";
const COLLAPSE_EASING = "180ms cubic-bezier(0.4, 0, 0.2, 1)";

/**
 * 浮窗根组件。职责只有排版与形态：模型为空不渲染、收起态只露两翼、展开态
 * 向下铺开「待确认 + 运行中」。
 *
 * 两条不能弄坏的约束：
 * 1. **顶部平贴 `y = 0`**：不再有上圆角/顶边框，左右两端各挂一枚内凹耳角，
 *    让纯黑岛体像从屏幕顶边长出来（spec §3.1）。有刘海时展开态顶部还要留出
 *    `computeExpandedHeaderHeight(screen)` 的纯黑区，保证第一条任务永远落在
 *    物理摄像头下方，而不是被它糊住。
 * 2. **播报区常驻**：`FinishedList` 里的 `role="status"` 是唯一的 live region，
 *    收起态也必须挂载（视觉上用 `sr-only` 藏起来），否则「新任务等你确认」这类
 *    插入式变化读屏不会播报（见 `FinishedList` 顶部说明）。
 *
 * `now` 由入口传入而不是在这里读时钟：组件必须可测，读时钟会让断言随真实时间
 * 漂移。入口每秒推进一次 `now`，相对时间才会自己走。
 *
 * `phase` 默认 `"expanded"`：既有测试与浏览器 fixture 都按「展开内容」断言，
 * 默认值让它们不必关心状态机；`island.tsx` 负责真实驱动。
 */
export function DynamicIsland({
  model,
  now,
  onOpen,
  screen = DEFAULT_SCREEN_NOTCH,
  phase = "expanded",
  onMouseEnter,
  onMouseLeave,
  onCompactClick,
  onCollapseTransitionEnd,
}: {
  model: IslandModel;
  now: number;
  /**
   * 点开岛上的某一行。第二个参数是它所属的槽位（`local` 或服务器 id）：远端
   * 会话的 thread id 在本机不存在，跳转前必须先按槽位切过去。
   */
  onOpen: (threadId: string, slot: string) => void;
  screen?: ScreenNotchInfo;
  phase?: IslandPhase;
  onMouseEnter?: () => void;
  onMouseLeave?: () => void;
  onCompactClick?: () => void;
  onCollapseTransitionEnd?: () => void;
}) {
  // 完全隐藏：连根节点都不渲染（设计文档 §2）。
  if (islandModelIsEmpty(model)) return null;
  if (phase === "hidden") return null;

  // 收起态与「正在收回」共用紧凑排布：收回动画期间内容必须先变成紧凑形态，
  // 窗口才在动画结束后缩到紧凑尺寸（错峰，spec §4.2）。
  const collapsed = phase === "compact" || phase === "collapsing";
  const compact = computeCompactSize(screen);
  const wings = buildCompactWings(model);

  // 展开态宽度含两侧耳角；收起态宽度由刘海几何推出（无刘海 = 220）。
  const rootWidth = collapsed ? compact.totalWidth : ISLAND_EXPANDED_WIDTH_PX;
  const bodyWidth = collapsed ? compact.bodyWidth : ISLAND_BODY_WIDTH_PX;

  // `transition: width none` 不是合法 CSS，减少动态效果时整条关掉。
  // 宽度在根节点与岛体上都要过渡（两者一起从紧凑宽变到展开宽）；圆角只长在
  // 岛体上，所以圆角过渡挂在岛体，根节点只过渡宽度。
  const easing = collapsed ? COLLAPSE_EASING : EXPAND_EASING;
  const rootTransition = prefersReducedMotion() ? "none" : `width ${easing}`;
  const bodyTransition = prefersReducedMotion()
    ? "none"
    : `width ${easing}, border-radius ${easing}`;

  // 上半区是否有实际条目：只有 running 时 FinishedList 渲染为空节点，
  // 此时不应在 RunningMarquee 顶部画一条悬空的分割线。
  const hasUpperSection = model.awaiting.length > 0 || model.finished.length > 0;

  return (
    <div
      data-testid="island-root"
      // 耳角与岛体同一行、顶部对齐：耳角只有 10px 高，贴在顶边上。
      className="flex items-start justify-center"
      style={{ width: rootWidth, transition: rootTransition }}
      onMouseEnter={onMouseEnter}
      onMouseLeave={onMouseLeave}
      onTransitionEnd={(event) => {
        // 只有「正在收回」才把动画结束当成缩窗信号；展开/静止态的过渡结束
        // 不应该通知任何人（父组件据此决定是否缩原生窗口）。
        //
        // 必须确认事件发自根节点本身：`transitionend` 会**冒泡**，岛体的
        // width / border-radius 过渡结束同样会冒到这里来。不筛 `target` 的话，
        // 子元素先结束时就会提前缩窗，把还没跑完的根节点宽度动画裁掉。
        if (event.target !== event.currentTarget) return;
        if (phase === "collapsing") onCollapseTransitionEnd?.();
      }}
    >
      <NotchEar side="left" />

      {/*
        岛体：纯黑、顶部平直（无上圆角、无顶边框），底部大圆角。
        `border-x border-b` 只在展开态加，收起态是一块无边框的窄条。
        根节点刻意不挂 `role="status"`：它隐含 `aria-atomic="true"`，会把整个岛
        当成一个原子区域——走马灯每 4 秒转一次就让读屏重读全岛，正好把「任务在
        等你 / 跑完了」这条用户最需要的信息淹掉。播报区下沉到待确认列表。
      */}
      <div
        data-testid="island-body"
        style={{ width: bodyWidth, transition: bodyTransition }}
        className={[
          "min-w-0 flex-none overflow-hidden bg-black text-fg",
          collapsed ? "rounded-b-[14px]" : "rounded-b-[22px] border-x border-b border-white/10",
        ].join(" ")}
      >
        {/* 顶部安全区：有刘海时等于物理刘海高度，把第一条任务压到摄像头下方。 */}
        {!collapsed && (
          <div
            data-testid="island-notch-header"
            aria-hidden="true"
            style={{ height: computeExpandedHeaderHeight(screen) }}
          />
        )}

        {/*
          播报区**只渲染一次、永远挂载**：`role="status"` 这类 live region 只在
          「节点已存在、之后内容变化」时播报；如果在收起 ↔ 展开之间换位置重新
          挂载，节点身份就断了，动画期间到达的新条目会被静默吞掉。所以收起态
          用 `sr-only` 包住（绝对定位、零高、不进布局流），展开态原样铺开。

          顺序固定为「待确认在上、运行在下」（既有决策 #5，有测试钉着）。
          收起态时这一层是 `sr-only`，不占任何位置，所以两翼仍然贴在顶部。
        */}
        <div className={collapsed ? "sr-only" : undefined}>
          <FinishedList
            awaiting={model.awaiting}
            items={model.finished}
            overflow={model.finishedOverflow}
            now={now}
            onOpen={onOpen}
          />
        </div>

        {collapsed ? (
          // 两翼。`buildCompactWings` 在非空模型下不会返回 null，这里仍兜一层：
          // 宁可露出一条空黑条，也不要在渲染期抛异常把整个岛打没。
          wings ? (
            <CompactIsland
              wings={wings}
              notchSpacerWidth={compact.notchSpacerWidth}
              height={compact.height}
              onClick={onCompactClick}
            />
          ) : (
            <div style={{ height: compact.height }} aria-hidden="true" />
          )
        ) : (
          model.running.length > 0 && (
            <div className={hasUpperSection ? "border-t border-white/10" : undefined}>
              <RunningMarquee items={model.running} onOpen={onOpen} />
            </div>
          )
        )}
      </div>

      <NotchEar side="right" />
    </div>
  );
}
