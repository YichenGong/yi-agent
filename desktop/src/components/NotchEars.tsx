import { ISLAND_EAR_WIDTH_PX } from "../lib/island/notch";

/**
 * 顶部左右外侧内凹圆弧耳角：让纯黑岛体像物理刘海一样自然挂在屏幕顶边。
 *
 * 几何（以 10px 见方为单位，CSS y 轴向下）：
 * - 左耳：`M 0 0 L s 0 L s s A s s 0 0 0 0 0 Z` —— 上半条边与右边是直的（纯黑），
 *   圆角落在**右下**（圆心 `(0, s)`，半径 s），于是左上角被圆弧削掉，形成
 *   「右上黑、左下透明」的内凹弧。贴紧岛体的是右边（与岛体无缝），朝屏幕
 *   外侧的是那条内凹弧。
 * - 右耳：`M 0 0 L s 0 A s s 0 0 0 0 s Z` —— 圆心 `(s, s)`，圆角落在**左下**，
 *   即左耳的精确水平镜像（已用采样点逐像素比对确认：内部区域零差异）。
 *
 * 两枚耳角高度都是 s，配合外层 `self-start` 贴在岛体顶部；岛体下方大于 s 的
 * 部分没有耳角，所以展开成多行时耳角只出现在最顶部，视觉上仍像「从屏幕顶边
 * 长出来」。
 *
 * `aria-hidden`：纯装饰，不进可访问树。
 */
export function NotchEar({ side }: { side: "left" | "right" }) {
  const s = ISLAND_EAR_WIDTH_PX;
  const d =
    side === "left"
      ? `M 0 0 L ${s} 0 L ${s} ${s} A ${s} ${s} 0 0 0 0 0 Z`
      : `M 0 0 L ${s} 0 A ${s} ${s} 0 0 0 0 ${s} Z`;

  return (
    <svg
      aria-hidden="true"
      focusable="false"
      data-testid={`island-ear-${side}`}
      width={s}
      height={s}
      viewBox={`0 0 ${s} ${s}`}
      className="block shrink-0 self-start"
    >
      <path d={d} fill="#000000" />
    </svg>
  );
}
