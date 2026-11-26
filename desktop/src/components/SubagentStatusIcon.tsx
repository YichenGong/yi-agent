/**
 * 子 agent 的状态图标：树节点、Tab 栏、状态栏入口、详情头部、子任务条、时间线尾部
 * 共用同一份画法（spec §3.3）。
 *
 * 三条约束：
 * - **形状先说状态**。活跃是旋转圆环，成功是对勾，失败是叉号，暂停/取消/未知是
 *   中性标记。颜色只是第二层信号：色弱用户、以及「深色主题里 warning 与 danger
 *   都偏暖」的场景，都不该靠色相区分。
 * - **相位锚定墙钟**。旋转交给 `useSpinPhase`（与侧栏 `StatusBadge`、灵动岛同一
 *   驱动）：CSS 动画会在节点被移动时从头播放，列表刷新一次圆环就跳回 12 点。
 * - **永远 `aria-hidden`**。语义由相邻的中文标签或按钮的 `aria-label` 承载；
 *   同一个状态被读屏念两遍只会变噪音。
 */
import { useRef } from "react";
import { subagentState } from "../lib/subagents";
import { supportsWaapi } from "../lib/spinPhase";
import { useSpinPhase } from "../lib/useSpinPhase";

/** 像素尺寸：`sm` 用于列表行，`md` 用于详情头部这类主视觉位置。 */
const SIZE_PX: Record<"sm" | "md", number> = { sm: 12, md: 14 };

/**
 * 活跃态圆环的亮边颜色。
 *
 * `running` 用主前景色（最亮的环，对应「正在干活」），等待类用 warning（在等人），
 * `queued` 用 muted（还没轮到自己，不该抢眼）。四边都是 `line-strong`，只有顶边
 * 高亮——这样转起来看到的是一条亮边在跑，而不是整环闪。
 */
function ringAccent(state: string): string {
  if (state === "running") return "border-t-fg";
  if (state.startsWith("waiting_")) return "border-t-trace-warning";
  return "border-t-fg-muted";
}

export function SubagentStatusIcon({
  state,
  size = "sm",
}: {
  /** 内核的执行状态原文；未知值按中性处理，不猜。 */
  state: string;
  size?: "sm" | "md";
}) {
  const ringRef = useRef<HTMLSpanElement>(null);
  const presentation = subagentState(state);
  // 非活跃时 `useSpinPhase` 是空转（effect 里直接 return），但 hooks 必须无条件
  // 调用：状态在 running ↔ waiting 之间翻转时 `active` 恒为 true，动画实例不变。
  useSpinPhase(ringRef, presentation.active);

  const px = SIZE_PX[size];
  const common = {
    "aria-hidden": "true" as const,
    "data-subagent-status-icon": "",
    "data-state": state,
    className: "shrink-0",
  };

  if (presentation.active) {
    // jsdom 与极老的 webview 没有 WAAPI：退回 CSS 动画，只丢掉「防重排」这一层。
    const cssFallback = !supportsWaapi();
    return (
      <span
        {...common}
        ref={ringRef}
        data-variant="ring"
        className={[
          "shrink-0 rounded-full border-2 border-line-strong",
          ringAccent(state),
          px === SIZE_PX.md ? "size-3.5" : "size-3",
          cssFallback ? "motion-safe:animate-spin" : "",
        ]
          .filter(Boolean)
          .join(" ")}
      />
    );
  }

  if (presentation.tone === "success") {
    return (
      <svg
        {...common}
        data-variant="check"
        width={px}
        height={px}
        viewBox="0 0 12 12"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
        strokeLinejoin="round"
        className="shrink-0 text-trace-success"
      >
        <path d="M2.4 6.4 4.9 8.9 9.6 3.4" />
      </svg>
    );
  }

  if (presentation.tone === "danger") {
    return (
      <svg
        {...common}
        data-variant="cross"
        width={px}
        height={px}
        viewBox="0 0 12 12"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
        className="shrink-0 text-trace-danger"
      >
        <path d="M3.2 3.2 8.8 8.8M8.8 3.2 3.2 8.8" />
      </svg>
    );
  }

  // 暂停是「有两根竖线、随时能继续」，取消与未知是「这条线到此为止」。
  const paused = state === "paused";
  return (
    <svg
      {...common}
      data-variant={paused ? "pause" : "dash"}
      width={px}
      height={px}
      viewBox="0 0 12 12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      className="shrink-0 text-fg-faint"
    >
      {paused ? <path d="M4.4 3.2v5.6M7.6 3.2v5.6" /> : <path d="M3.2 6h5.6" />}
    </svg>
  );
}
