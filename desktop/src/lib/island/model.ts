/**
 * 浮窗要显示的模型：只用「已经算好的字符串」，不暴露 ThreadView。
 *
 * 为什么不传原始视图（设计文档 §7.2）：浮窗一旦能读到 `status`/水位，它就会
 * 慢慢长出业务判断，最终与主窗口两份逻辑打架。这里只给它「要显示什么」。
 */

export type IslandOutcome = "completed" | "failed" | "interrupted";

export interface IslandFinished {
  threadId: string;
  title: string;
  outcome: IslandOutcome;
  /** epoch 毫秒，用于排序与「N 分钟前」。 */
  completedAt: number;
}

export interface IslandRunning {
  threadId: string;
  title: string;
}

export interface IslandModel {
  running: IslandRunning[];
  finished: IslandFinished[];
  /** 超过 {@link ISLAND_MAX_FINISHED} 的条数，渲染成「还有 N 个」。 */
  finishedOverflow: number;
}

/** 主窗口交给本模块的扁平输入，由 App 从 ThreadStore 拼出。 */
export interface IslandInput {
  threadId: string;
  title: string;
  status: "idle" | "running" | "awaiting_approval";
  unread: boolean;
  /** `null` = 服务端没给状态，按 completed 显示（不谎报失败）。 */
  outcome: IslandOutcome | null;
  completedAt: number;
}

/** 完成列表最多显示几条。设计文档 §4.3。 */
export const ISLAND_MAX_FINISHED = 3;

/**
 * 岛的固定宽度（CSS px）。
 *
 * 为什么固定：宽度跟着内容走时，走马灯每 4 秒换一条标题就会真的 resize 一次
 * 窗口（ResizeObserver → island_resize → set_size），观感是「闪」。
 *
 * 取值 472 = 实测「完成 + 运行中并存、含 319px 长标题」的最大宽度，因此不缩窄
 * 任何现有布局。必须与两处保持一致：`island.html` 的 `#root` 宽度、
 * `desktop/src-tauri/src/island.rs` 的 `INITIAL_WIDTH`。
 */
export const ISLAND_WIDTH_PX = 472;

/**
 * 从扁平输入推导显示模型。
 *
 * 两条判据与侧栏徽标逐字一致（`App.tsx:3113`）：两处语义必须相同，否则用户会
 * 看到「侧栏有蓝点但岛上没有」。
 */
export function buildIslandModel(
  inputs: readonly IslandInput[],
  currentId: string | null,
): IslandModel {
  const running: IslandRunning[] = [];
  const finished: IslandFinished[] = [];

  for (const input of inputs) {
    // 严格 running：awaiting_approval 在等人，没在干活（`lib/runningSessions.ts:12`）。
    if (input.status === "running") {
      running.push({ threadId: input.threadId, title: input.title });
    }
    // 当前会话跑完不算「待关注」：用户正看着。
    if (input.unread && input.threadId !== currentId) {
      finished.push({
        threadId: input.threadId,
        title: input.title,
        outcome: input.outcome ?? "completed",
        completedAt: input.completedAt,
      });
    }
  }

  // 稳定排序：运行中按 id。不能按状态变化重排，否则轮播顺序会跳（§4.3）。
  running.sort((a, b) => (a.threadId < b.threadId ? -1 : a.threadId > b.threadId ? 1 : 0));
  // 完成按时间倒序：最近的在最上面。
  finished.sort((a, b) => b.completedAt - a.completedAt);

  const overflow = Math.max(0, finished.length - ISLAND_MAX_FINISHED);

  return {
    running,
    finished: finished.slice(0, ISLAND_MAX_FINISHED),
    finishedOverflow: overflow,
  };
}

/** 空模型 = 浮窗该完全隐藏（设计文档 §2「空闲完全隐藏」）。 */
export function islandModelIsEmpty(model: IslandModel): boolean {
  return model.running.length === 0 && model.finished.length === 0;
}
