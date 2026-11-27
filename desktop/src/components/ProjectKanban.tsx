/**
 * 项目级看板：挂在项目目录下方的一整块四列区域。
 *
 * 这是看板在桌面端**唯一**的呈现。曾经还有一条挂在会话页里的折叠栏
 * （`KanbanPanel`），已随「按项目显式添加」一起删掉：会话的主体是对话，
 * 一块面板不该抢位置，而用户要看板时是点名要看某个项目的板。
 *
 * 本组件是**项目级**视图，由用户主动打开（右键已添加的项目 →「打开看板」）。
 * 既然是用户点名要看的，空白就是信息缺失：不可用要说原因，空队列要说「暂无
 * 任务」，而不是留一片让人以为界面坏了的白。
 *
 * 但「不可用」有好几种，用户该做的事完全不同，所以文案按 `reason` 分流：
 * 冷启动是正常的等待，开关关了要去设置里打开，进程挂了才需要「立即重试」。
 * 把它们都写成「看板不可用」只会让用户以为坏了。原始底层错误（socket 路径、
 * 连接拒绝）收在可折叠的诊断里：排障时需要，平时不该占版面。
 *
 * 数据来源是宿主接口，且必须带 `project`：看板的状态目录、清单与查询 socket
 * 都在 `<项目>/.yi-agent/` 下，而桌面 sidecar 的 workdir 是用户主目录，不带
 * 项目就永远读不到。
 */

import { useMemo } from "react";

import {
  type KanbanBoardPayload,
  useKanbanBoard,
} from "../hooks/useKanbanBoard";
import {
  COLUMN_ORDER,
  COLUMN_TITLES,
  boardColumns,
  toCards,
} from "../lib/kanbanColumns";
import type { RpcCall } from "../lib/rpcCall";

/** 原始错误折叠在诊断里：平时不占版面，排障时一眼能看到。 */
function Diagnostics({ detail }: { detail: string }) {
  return (
    <details className="text-xs text-fg-muted">
      <summary className="cursor-pointer select-none">查看诊断信息</summary>
      <p className="mt-1 break-all">{detail}</p>
    </details>
  );
}

/** 保底态下的轻量提示：卡片还在，只是后台在忙。 */
const SYNC_NOTICE_TEXT = {
  starting: "看板服务启动中…",
  busy: "正在同步…",
} as const;

export function ProjectKanban({
  enabled,
  paused = false,
  project,
  call,
  onOpenThread,
}: {
  enabled: boolean;
  /**
   * 全局看板开关关着。
   *
   * 关着时监督器已把该项目的看板进程停掉，宿主的查询 socket 不会应答，
   * 照常读只会得到一条「不可用：连不上」的底层错误——那对用户毫无信息量。
   * 这里直接说清是开关导致的暂停，并告诉他打开开关就会恢复。
   */
  paused?: boolean;
  /** 哪个项目的看板（项目根绝对路径）。 */
  project: string;
  call: RpcCall;
  onOpenThread?: (threadId: string) => void;
}) {
  // 暂停时不轮询：进程已被停掉，每秒去问只会白刷连接失败。
  const { payload, displayBoard, syncNotice, retrying, retryNow } = useKanbanBoard(
    { enabled: enabled && !paused, call, project },
  );

  const cards = useMemo(() => toCards(displayBoard), [displayBoard]);
  const columns = useMemo(() => boardColumns(cards), [cards]);

  if (!enabled) return null;

  const unavailable: Extract<KanbanBoardPayload, { state: "unavailable" }> | null =
    payload?.state === "unavailable" ? payload : null;
  const reason = unavailable?.reason;

  return (
    <section
      aria-label="项目看板"
      className="flex min-h-0 flex-1 flex-col overflow-hidden bg-surface"
    >
      <header className="flex shrink-0 items-baseline justify-between border-b border-line px-4 py-2">
        <h2 className="text-sm font-medium text-fg">看板</h2>
        <span className="flex items-baseline gap-2 text-xs text-fg-muted">
          {/*
            保底态：卡片照常显示，后台状态只在旁边轻描一句。整页清空再重画
            那种闪屏，比多等一秒难看得多。
          */}
          {syncNotice !== null && (
            <span className="text-fg-muted">{SYNC_NOTICE_TEXT[syncNotice]}</span>
          )}
          <span>{cards.length} 张卡</span>
        </span>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto p-4">
        {paused || reason === "disabled" ? (
          // 暂停优先于一切：开关关着时读到的必然是「连不上」，那条底层错误
          // 会掩盖真正的原因（开关关了），所以这里只讲开关。
          <div className="max-w-prose space-y-1">
            <p className="text-sm text-fg">看板已暂停</p>
            <p className="text-xs text-fg-muted">
              全局开关已关闭，该项目的看板进程已被停掉。卡片数据仍然保留，
              在设置里重新打开开关即可恢复。
            </p>
          </div>
        ) : payload === null ? (
          // 还没读到第一份应答：说「正在读」，不要空白——用户刚点进来。
          <p className="text-xs text-fg-muted">正在读看板…</p>
        ) : displayBoard === null && reason === "starting" ? (
          // 冷启动是正常等待，不是故障：别用「不可用」吓人。
          <div className="max-w-prose space-y-1">
            <p className="text-sm text-fg">正在启动看板服务…</p>
            <p className="text-xs text-fg-muted">
              服务就绪后会自动刷新，通常只需几秒。
            </p>
          </div>
        ) : displayBoard === null && reason === "busy" ? (
          <div className="max-w-prose space-y-1">
            <p className="text-sm text-fg">看板响应较慢</p>
            <p className="text-xs text-fg-muted">
              服务正在处理任务，正在自动重试…
            </p>
          </div>
        ) : displayBoard === null && reason === "not_added" ? (
          <div className="max-w-prose space-y-1">
            <p className="text-sm text-fg">该项目尚未启用看板</p>
            <p className="text-xs text-fg-muted">
              在项目上右键选择「添加看板」即可开始。
            </p>
          </div>
        ) : displayBoard === null && payload.state === "unavailable" ? (
          // 真故障（或旧后端没有 reason）：给原因、给动作、给诊断。
          <div className="max-w-prose space-y-2">
            <div className="space-y-1">
              <p className="text-sm text-fg">看板暂时不可用</p>
              <p className="text-xs text-fg-muted">
                看板进程可能已经退出。可以立即重试，服务就绪后会自动刷新。
              </p>
            </div>
            <button
              type="button"
              onClick={retryNow}
              disabled={retrying}
              className="rounded border border-line px-2 py-1 text-xs text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
            >
              {retrying ? "重试中…" : "立即重试"}
            </button>
            <Diagnostics detail={payload.detail} />
          </div>
        ) : cards.length === 0 ? (
          <p className="text-xs text-fg-muted">暂无任务</p>
        ) : (
          <div className="grid grid-cols-4 gap-3">
            {COLUMN_ORDER.map((column) => (
              <div key={column} className="min-w-0">
                <div className="mb-2 text-xs font-medium text-fg-muted">
                  {COLUMN_TITLES[column]}
                  {columns[column].length > 0 ? ` (${columns[column].length})` : ""}
                </div>
                <ul className="space-y-1">
                  {columns[column].map((card) => (
                    <li key={card.id}>
                      <button
                        type="button"
                        disabled={!card.threadId || !onOpenThread}
                        onClick={() =>
                          card.threadId && onOpenThread?.(card.threadId)
                        }
                        className="w-full truncate rounded border border-line px-2 py-1 text-left text-xs hover:bg-raised disabled:cursor-default disabled:opacity-70"
                        title={card.title}
                      >
                        {card.title}
                        {card.stale ? " · 已失联" : ""}
                      </button>
                    </li>
                  ))}
                </ul>
              </div>
            ))}
          </div>
        )}
      </div>
    </section>
  );
}
