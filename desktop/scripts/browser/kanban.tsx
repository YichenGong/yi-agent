/**
 * Browser-only fixture for the project-level kanban board.
 *
 * Renders the **real** `ProjectKanban` with a stubbed RPC `call`, so the
 * screenshot proves the shipped board styling rather than a lookalike. Nothing
 * here reproduces markup: the header, system banners, four column shells, cards
 * and the detail drawer all come from `src/components/`.
 *
 * `ProjectKanban` takes its transport as a prop (`call`), so a resolver that
 * returns a canned payload is enough — no sidecar, no `useKanbanBoard` mocking.
 *
 * States, switchable through `window.kanbanProbe.set({ scenario })`:
 *
 * 1. `board`   — a full board: every column populated, one failing card (`失败`),
 *                one `awaiting_merge` (合并 action), one `merging` (合并中),
 *                two `merge_queued` (#1 / #2, 置顶 only on #2), one `needs_you`
 *                (需要处理) and a done card. This is the state that shows status
 *                tones, quick actions, merge-queue ordering and the done collapse.
 * 2. `empty`   — a ready but empty board: four column frames, each 暂无任务.
 * 3. `merge`   — an `uncertain` merge attempt, which must render the system
 *                banner with the two-choice safety gate.
 * 4. `signals` — `launch_blocked` + `drain` + a skill conflict, i.e. the rest of
 *                the system banner area.
 *
 * `window.kanbanProbe.set({ theme, mobile, scenario })` drives the palette (via
 * the same `applyTheme` the app uses) and the narrow layout. `state()` reports
 * what is showing; `resolvedTheme()` reports the palette really on `<html>`.
 */
import { useState } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";

import { ProjectKanban } from "../../src/components/ProjectKanban";
import { applyTheme, type Theme } from "../../src/lib/theme";
import "../../src/index.css";

type Scenario = "board" | "empty" | "merge" | "signals";

/** Minutes ago as an ISO string, so the relative timestamps read naturally. */
const ago = (minutes: number): string =>
  new Date(Date.now() - minutes * 60_000).toISOString();

/**
 * Card payloads exactly as the daemon reports them (`snake_case`), so the real
 * `toCards` / `cardStatusMeta` path is what the screenshot exercises.
 */
const CARD = {
  queuedOne: {
    id: "kanban-uiux",
    title: "看板 UI/UX 重设计：统一顶栏、系统提示与详情抽屉",
    state: "queued",
    spec_path: "docs/superpowers/specs/2026-12-04-kanban-uiux-redesign-design.md",
    enqueued_at: ago(42),
  },
  queuedTwo: {
    id: "mobile-prewarm",
    title: "手机端预热与延迟提示",
    state: "pre_queued",
    enqueued_at: ago(8),
  },
  running: {
    id: "lead-orchestration",
    title: "组长编排与头像",
    state: "running",
    thread_id: "thread-lead",
    enqueued_at: ago(31),
  },
  merging: {
    id: "subagent-roles",
    title: "按角色分配 Subagent 模型",
    state: "running",
    thread_id: "thread-roles",
    merging: true,
    enqueued_at: ago(26),
  },
  mergeQueuedFirst: {
    id: "token-budget",
    title: "会话 token 预算提示",
    state: "merge_queued",
    thread_id: "thread-budget",
    merge_queue_position: 1,
    merge_queued_at: ago(7),
    enqueued_at: ago(23),
  },
  mergeQueued: {
    id: "desktop-memory",
    title: "桌面内存优化",
    state: "merge_queued",
    thread_id: "thread-memory",
    merge_queue_position: 2,
    merge_queued_at: ago(4),
    enqueued_at: ago(19),
  },
  needsYou: {
    id: "side-flag",
    title: "旁问开关能力位同步",
    state: "needs_you",
    thread_id: "thread-side",
    enqueued_at: ago(12),
  },
  awaitingMerge: {
    id: "lan-direct",
    title: "局域网直连加速：跳过中继直连手机",
    state: "awaiting_merge",
    thread_id: "thread-lan",
    enqueued_at: ago(16),
  },
  failed: {
    id: "scroll-jitter",
    title: "流式长会话触控板滑动抖动",
    state: "failed",
    detail: "cargo test exited 101: 3 assertions failed in transcriptScroll",
    thread_id: "thread-scroll",
    enqueued_at: ago(53),
    terminal_at: ago(21),
  },
  doneOne: {
    id: "done-collapse",
    title: "看板「已完成」列按最新完成在前排序",
    state: "done",
    thread_id: "thread-col",
    enqueued_at: ago(220),
    terminal_at: ago(64),
  },
  doneTwo: {
    id: "onboarding",
    title: "看板首次引导（三步说明 + 一键安装）",
    state: "done",
    enqueued_at: ago(300),
    terminal_at: ago(150),
  },
} as const;

/** A ready board: every column populated, all the interesting card states. */
const BOARD = {
  cards: [
    CARD.queuedOne,
    CARD.queuedTwo,
    // `doing` 卡故意乱序给出：稳定排序必须把它排成 普通执行中 → 合并中 →
    // 合并队列 #1 → #2，截图同时证明排序与「置顶」只出现在 #2 上。
    CARD.mergeQueued,
    CARD.running,
    CARD.merging,
    CARD.mergeQueuedFirst,
    CARD.needsYou,
    CARD.awaitingMerge,
    CARD.failed,
    CARD.doneOne,
    CARD.doneTwo,
  ],
};

/** Ready, but no cards at all: four frames, four 暂无任务. */
const EMPTY = { cards: [] };

/** A merge attempt stuck at `uncertain`: the two-choice safety gate. */
const MERGE = {
  cards: [CARD.merging, CARD.awaitingMerge, CARD.doneOne],
  merge_attempt: {
    phase: "uncertain",
    card_id: CARD.merging.id,
    action_id: "act-7f3c1a",
    thread_id: CARD.merging.thread_id,
    reason: "合并进程在写入 MERGE_HEAD 后重启，无法确定是否已完成",
  },
};

/** The remaining banner-producing board-level signals. */
const SIGNALS = {
  cards: [CARD.running, CARD.needsYou, CARD.doneOne],
  launch_blocked: "上一个会话仍在占用工作区锁，等待它收尾后再派活。",
  drain: { state: "draining", phase: "等待会话结束" },
  conflicts: [
    {
      name: "superpowers-kanban",
      paths: [
        "/projects/yi-agent/.yi-agent/skills/superpowers-kanban/SKILL.md",
        "/Users/me/.yi-agent/skills/superpowers-kanban/SKILL.md",
      ],
    },
  ],
};

const BOARDS: Record<Scenario, unknown> = {
  board: BOARD,
  empty: EMPTY,
  merge: MERGE,
  signals: SIGNALS,
};

interface ProbeState {
  scenario: Scenario;
  mobile: boolean;
  theme: Theme;
}

const afterFrame = (): Promise<void> =>
  new Promise((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  });

function Fixture() {
  const [state, setState] = useState<ProbeState>({
    scenario: "board",
    mobile: false,
    theme: "dark",
  });

  Object.assign(window, {
    kanbanProbe: {
      async set(opts: {
        theme?: Theme;
        mobile?: boolean;
        scenario?: Scenario;
      }): Promise<void> {
        if (opts.theme !== undefined) flushSync(() => applyTheme(opts.theme));
        const patch: Partial<ProbeState> = {};
        if (opts.theme !== undefined) patch.theme = opts.theme;
        if (opts.mobile !== undefined) patch.mobile = opts.mobile;
        if (opts.scenario !== undefined) patch.scenario = opts.scenario;
        if (Object.keys(patch).length > 0) {
          flushSync(() => setState((old) => ({ ...old, ...patch })));
        }
        await afterFrame();
      },
      state(): ProbeState {
        return { ...state };
      },
      resolvedTheme(): string {
        return document.documentElement.dataset.theme ?? "";
      },
    },
  });

  /**
   * A stub transport: the board read always answers, every mutation is a no-op
   * `ok`. No sidecar, no polling surprises — `ProjectKanban` only needs *some*
   * resolver to reach its ready state.
   */
  const call = (method: string): Promise<unknown> => {
    if (method === "kanban/board") {
      return Promise.resolve({ state: "ok", board: BOARDS[state.scenario] });
    }
    if (method === "kanban/mergePrioritize") {
      return Promise.resolve({ status: "prioritized", position: 0 });
    }
    return Promise.resolve({ status: "ok" });
  };

  return (
    <div className="flex h-screen min-h-0 flex-col bg-surface">
      {/*
        `key` 让切换 scenario 时整块重挂：`ProjectKanban` 的读取周期挂在它的
        effect 上，仅改 `call` 的闭包不会触发重读，探针看起来就「没生效」。
      */}
      <ProjectKanban
        key={state.scenario}
        enabled
        project="/projects/yi-agent"
        call={call}
        isMobile={state.mobile}
        onOpenThread={() => {}}
        onOpenGuide={() => {}}
        onClose={() => {}}
      />
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
