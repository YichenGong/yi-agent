/**
 * 后台进程的状态图标：进程列表行、详情头部、状态栏计数、工具结果摘要共用同一份
 * 画法（spec §4.3）。
 *
 * 三条约束与 `SubagentStatusIcon` 一致：
 * - **形状先说状态**。推进中是旋转圆环，就绪是实心圆点，正常退出是对勾，异常退出
 *   与启动失败是叉号，被终止与未知是中性横杠。颜色只是第二层信号：色弱用户、以及
 *   「深色主题里 warning 与 danger 都偏暖」的场景，都不该靠色相区分。
 * - **相位锚定墙钟**。旋转交给 `useSpinPhase`（与侧栏 `StatusBadge`、灵动岛同一
 *   驱动）：CSS 动画会在节点被移动时从头播放，列表刷新一次圆环就跳回 12 点。
 * - **永远 `aria-hidden`**。语义由相邻的中文标签（`processPresentation().label`）
 *   承载；同一个状态被读屏念两遍只会变噪音。
 *
 * **形状与语气都取自 `processPresentation()`，不在这里重新判定。** 退出码算不算
 * 异常、`killed` 该不该染红，都已经在那一处决定；图标若自己再判一遍，就会出现
 * 「图标画叉、文字写已退出」的自相矛盾。
 */
import { useRef } from "react";
import { processPresentation } from "../lib/processes";
import type { ProcessStatus } from "../lib/protocol";
import { supportsWaapi } from "../lib/spinPhase";
import { useSpinPhase } from "../lib/useSpinPhase";

/** 像素尺寸：`sm` 用于列表行，`md` 用于详情头部这类主视觉位置。 */
const SIZE_PX: Record<"sm" | "md", number> = { sm: 12, md: 14 };

/**
 * 旋转圆环的亮边颜色。
 *
 * `running` 用主前景色（最亮的环，正在干活），`starting` 用 warning（在等进程拉起）。
 * 四边都是 `line-strong`，只有顶边高亮——转起来看到的是一条亮边在跑，而不是整环闪。
 */
function ringAccent(state: string): string {
  return state === "running" ? "border-t-fg" : "border-t-trace-warning";
}

export function ProcessStatusIcon({
  status,
  exitCode,
  size = "sm",
}: {
  /** 内核的进程状态；未知状态按中性处理，不猜。 */
  status: ProcessStatus;
  /** 退出码。显式传入时优先于 `status.code`；缺值不代表失败。 */
  exitCode?: number | null;
  size?: "sm" | "md";
}) {
  const ringRef = useRef<HTMLSpanElement>(null);
  const presentation = processPresentation(status, exitCode);
  // `starting` 与 `running` 都该转：前者在等进程拉起，后者在跑。两者互相翻转时
  // `spinning` 恒为 true，动画实例不变；只有进入终态才停下来。
  const spinning = status.state === "starting" || status.state === "running";
  // hooks 必须无条件调用（规则要求），非旋转态由 `useSpinPhase` 内部空转。
  useSpinPhase(ringRef, spinning);

  const px = SIZE_PX[size];
  const common = {
    "aria-hidden": "true" as const,
    "data-process-status-icon": "",
    "data-state": status.state,
    className: "shrink-0",
  };

  if (spinning) {
    // jsdom 与极老的 webview 没有 WAAPI：退回 CSS 动画，只丢掉「防重排」这一层。
    const cssFallback = !supportsWaapi();
    return (
      <span
        {...common}
        ref={ringRef}
        data-variant="ring"
        className={[
          "shrink-0 rounded-full border-2 border-line-strong",
          ringAccent(status.state),
          px === SIZE_PX.md ? "size-3.5" : "size-3",
          cssFallback ? "motion-safe:animate-spin" : "",
        ]
          .filter(Boolean)
          .join(" ")}
      />
    );
  }

  if (status.state === "ready") {
    // 就绪是「已经在那儿了」，与「还在转」在形状上就该一眼分开：实心点 + 柔和外环，
    // 外环比点心浅得多，远看仍是一个点，近看才有光晕。
    return (
      <span
        {...common}
        data-variant="ready"
        className="inline-flex shrink-0 items-center justify-center"
        style={{ width: px, height: px }}
      >
        <span
          className="block rounded-full bg-trace-success ring-2 ring-trace-success/25"
          style={{ width: px - 4, height: px - 4 }}
        />
      </span>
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

  // `exited` 且语气中性 = 正常退出：对勾。`killed` 与未知状态走下面的横杠——
  // 它们不是「完成了」，只是「这条进程到此为止」。
  const clean = status.state === "exited";
  return (
    <svg
      {...common}
      data-variant={clean ? "check" : "dash"}
      width={px}
      height={px}
      viewBox="0 0 12 12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      className={`shrink-0 ${clean ? "text-fg-subtle" : "text-fg-faint"}`}
    >
      {clean ? <path d="M2.4 6.4 4.9 8.9 9.6 3.4" /> : <path d="M3.2 6h5.6" />}
    </svg>
  );
}
