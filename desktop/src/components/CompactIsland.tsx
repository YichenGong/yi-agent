import { useRef } from "react";
import {
  COMPACT_WING_WIDTH_PX,
  type CompactWingContent,
  type CompactWings,
  type WingTone,
} from "../lib/island/notch";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import { supportsWaapi } from "../lib/spinPhase";
import { useSpinPhase } from "../lib/useSpinPhase";

/**
 * 两翼文字/图标的强调色（spec §3.1）：主文字浅色、等审批琥珀、失败红、成功绿。
 * 直接用 `#rrggbb` 而不是主题 token：岛永远是纯黑底，这些颜色在任何
 * `data-theme` 下都必须一致。
 */
const TONE_CLASS: Record<WingTone, string> = {
  neutral: "text-[#f5f5f5]",
  warning: "text-[#fbbf24]",
  danger: "text-[#f87171]",
  success: "text-[#34d399]",
};

/** 一翼的内容槽位：旋转指示器 / 图标 + 标签，颜色由 `tone` 决定。 */
function WingSlot({ content, align }: { content: CompactWingContent; align: "left" | "right" }) {
  const spinnerRef = useRef<HTMLSpanElement>(null);
  const reduced = prefersReducedMotion();
  // 与 `RunningMarquee` 同一条驱动路径：WAAPI（相位锚定墙钟）为主，
  // 不支持时退回 `motion-safe:animate-spin`，减少动态效果时静止。
  useSpinPhase(spinnerRef, content.kind === "spinner" && !reduced);

  return (
    <span
      className={[
        "inline-flex items-center gap-1.5 text-xs font-medium leading-none whitespace-nowrap",
        align === "right" ? "justify-end" : "justify-start",
        TONE_CLASS[content.tone],
      ].join(" ")}
    >
      {content.kind === "spinner" && (
        <span
          ref={spinnerRef}
          aria-hidden="true"
          data-testid="island-compact-spinner"
          className={[
            "shrink-0 rounded-full border-2 border-white/25 border-t-white size-3",
            !reduced && !supportsWaapi() ? "motion-safe:animate-spin" : "",
          ]
            .filter(Boolean)
            .join(" ")}
        />
      )}
      {content.icon && <span aria-hidden="true">{content.icon}</span>}
      {content.label && <span>{content.label}</span>}
    </span>
  );
}

/**
 * 收起态（spec §3.2）：
 * - 有物理刘海：三段排布 `[左翼 84px] [刘海纯黑占位 notchWidth] [右翼 84px]`，
 *   物理摄像头正好落在中间那段，所以左右两翼对称且永远不压到摄像头；
 * - 无刘海：高度固定 32、主体宽 200，左右两翼 `justify-between` 分居两端。
 *
 * 整块是一个 `<button>`：收起态点击即展开（`onClick` 由父组件接管为
 * `onCompactClick`）。`aria-label` 用 `buildCompactWings` 给出的完整播报文案
 * （「2 个运行中」「1 个待审批」…），而不是把两翼零散文本交给读屏拼。
 */
export function CompactIsland({
  wings,
  notchSpacerWidth,
  height,
  onClick,
}: {
  wings: CompactWings;
  notchSpacerWidth: number;
  height: number;
  onClick?: () => void;
}) {
  const hasSpacer = notchSpacerWidth > 0;

  return (
    <button
      type="button"
      data-testid="island-compact"
      aria-label={wings.ariaLabel}
      onClick={onClick}
      style={{ height }}
      className="flex w-full items-center bg-black text-left focus:outline-none"
    >
      {hasSpacer ? (
        <>
          <span
            style={{ width: COMPACT_WING_WIDTH_PX }}
            className="flex shrink-0 items-center justify-center px-2"
          >
            <WingSlot content={wings.left} align="left" />
          </span>
          {/* 占位必须 aria-hidden：它是物理摄像头的空间，不是一个可读元素。 */}
          <span
            aria-hidden="true"
            data-testid="island-notch-spacer"
            style={{ width: notchSpacerWidth }}
            className="h-full shrink-0"
          />
          <span
            style={{ width: COMPACT_WING_WIDTH_PX }}
            className="flex shrink-0 items-center justify-center px-2"
          >
            <WingSlot content={wings.right} align="right" />
          </span>
        </>
      ) : (
        <span className="flex w-full items-center justify-between px-3.5">
          <WingSlot content={wings.left} align="left" />
          <WingSlot content={wings.right} align="right" />
        </span>
      )}
    </button>
  );
}
