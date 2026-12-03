/**
 * 浮窗要显示的模型：只用「已经算好的字符串」，不暴露 ThreadView。
 *
 * 为什么不传原始视图（设计文档 §7.2）：浮窗一旦能读到 `status`/水位，它就会
 * 慢慢长出业务判断，最终与主窗口两份逻辑打架。这里只给它「要显示什么」。
 */

export type IslandOutcome = "completed" | "failed" | "interrupted";

/**
 * 每条岛上条目都带 `slot`：远端槽位的会话也可以出现在岛上，而 thread id 在
 * 各 app-server 之间没有全局唯一性（两台机器都有 `t-1` 完全可能）。浮窗跳转
 * 时要先切到该槽位，所以来源必须随条目一起上报——与 Rust 侧
 * `IslandAwaiting/Running/Finished` 的 `slot`（serde default "local"）对齐。
 */
export interface IslandFinished {
  slot: string;
  threadId: string;
  title: string;
  outcome: IslandOutcome;
  /** epoch 毫秒，用于排序与「N 分钟前」。 */
  completedAt: number;
}

export interface IslandRunning {
  slot: string;
  threadId: string;
  title: string;
}

export interface IslandAwaiting {
  slot: string;
  threadId: string;
  title: string;
  /** 开始等的时刻（epoch 毫秒），排序用：卡得最久的在最上面。 */
  awaitingSince: number;
}

export interface IslandModel {
  awaiting: IslandAwaiting[];
  running: IslandRunning[];
  finished: IslandFinished[];
  /** 超过 {@link ISLAND_MAX_FINISHED} 的条数，渲染成「还有 N 个」。 */
  finishedOverflow: number;
}

/** 主窗口交给本模块的扁平输入，由 App 从 ThreadStore 拼出。 */
export interface IslandInput {
  /** 这条会话属于哪个槽位（`local` 或服务器 id）。 */
  slot: string;
  threadId: string;
  title: string;
  status: "idle" | "running" | "awaiting_approval";
  unread: boolean;
  /** `null` = 服务端没给状态，按 completed 显示（不谎报失败）。 */
  outcome: IslandOutcome | null;
  completedAt: number;
  /**
   * 有审批请求在等用户决定时，记「何时开始等」的本地毫秒时间；否则 `null`。
   *
   * 判据用它而不是 `status === "awaiting_approval"`：状态帧与审批请求是两个
   * 来源，状态可能先到（那一刻点进去还没有审批框）。以请求为准才能保证
   * 「岛上说有事、点进去就真有事」。
   */
  awaitingSince: number | null;
}

/**
 * 待确认条目（等审批 + 已完成）合计最多显示几条。设计文档 §4.3。
 *
 * 名字里的 `FINISHED` 是历史遗留：本次改动把配额改成两类共用，等审批**先占位**、
 * 剩余才给已完成（见 `buildIslandModel` 末尾）。`finished` 因此永远不超过这个数，
 * 但 `awaiting` 用的也是它。
 */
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
 * 三条判据互斥，且**与侧栏徽标刻意不同**（`desktop/src/lib/runningSessions.ts`
 * 的 `countRunningSessions` 只数严格 `running`）：
 *
 * - 侧栏徽标对 `running` 与 `awaiting_approval` 都显示（两种都「有事」）；岛上
 *   把等审批单列一类，所以它在这一点上与徽标一致（都不漏）。
 * - 但 `running` 段严格按 `status === "running"`：等审批已在上一步 `continue`
 *   被吸收，不会再落进来。这正是两者的差异——徽标看不到「哪一类」，岛要分开。
 *
 * 等审批优先吸收一条会话——它同一时刻只有一个真实状态。
 */
export function buildIslandModel(
  inputs: readonly IslandInput[],
  currentId: string | null,
  currentSlot: string = "local",
): IslandModel {
  const awaiting: IslandAwaiting[] = [];
  const running: IslandRunning[] = [];
  const finished: IslandFinished[] = [];

  for (const input of inputs) {
    // 等审批优先吸收这条会话：一条会话同一时刻只有一个真实状态，
    // 三处都显示会让人以为是三个任务（spec §4.2）。
    if (input.awaitingSince !== null) {
      awaiting.push({
        slot: input.slot,
        threadId: input.threadId,
        title: input.title,
        awaitingSince: input.awaitingSince,
      });
      continue;
    }
    if (input.status === "running") {
      running.push({ slot: input.slot, threadId: input.threadId, title: input.title });
    }
    // 当前会话跑完不算「待关注」：用户正看着。必须同时匹配槽位与会话 id，
    // 否则打开 local:t1 会误把另一台机器上的 t1 从已完成列表里滤掉。
    // 等审批不受这条约束（决策 7）。
    const isCurrent =
      currentId !== null &&
      input.threadId === currentId &&
      input.slot === currentSlot;
    if (input.unread && !isCurrent) {
      finished.push({
        slot: input.slot,
        threadId: input.threadId,
        title: input.title,
        outcome: input.outcome ?? "completed",
        completedAt: input.completedAt,
      });
    }
  }

  // 卡得最久的在最上面；同值按 id，保证同一状态永远产出同一顺序。
  awaiting.sort((a, b) =>
    a.awaitingSince !== b.awaitingSince
      ? a.awaitingSince - b.awaitingSince
      : a.threadId < b.threadId
        ? -1
        : a.threadId > b.threadId
          ? 1
          : 0,
  );
  // 稳定排序：运行中按 id。不能按状态变化重排，否则轮播顺序会跳（§4.3）。
  running.sort((a, b) => (a.threadId < b.threadId ? -1 : a.threadId > b.threadId ? 1 : 0));
  // 完成按时间倒序：最近的在最上面。
  finished.sort((a, b) => b.completedAt - a.completedAt);

  // 共用配额，等审批先占位：审批永远不被挤掉，只可能挤掉已完成。
  const awaitingShown = awaiting.slice(0, ISLAND_MAX_FINISHED);
  const remaining = Math.max(0, ISLAND_MAX_FINISHED - awaitingShown.length);
  const overflow =
    awaiting.length - awaitingShown.length + Math.max(0, finished.length - remaining);

  return {
    awaiting: awaitingShown,
    running,
    finished: finished.slice(0, remaining),
    finishedOverflow: overflow,
  };
}

/** 空模型 = 浮窗该完全隐藏（设计文档 §2「空闲完全隐藏」）。 */
export function islandModelIsEmpty(model: IslandModel): boolean {
  return (
    model.awaiting.length === 0 &&
    model.running.length === 0 &&
    model.finished.length === 0
  );
}
