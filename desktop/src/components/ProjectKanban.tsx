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
 * 数据来源是宿主接口，且必须带 `project`：看板的状态目录、清单与查询 socket
 * 都在 `<项目>/.yi-agent/` 下，而桌面 sidecar 的 workdir 是用户主目录，不带
 * 项目就永远读不到。
 */

import { useMemo } from "react";

import { useKanbanBoard } from "../hooks/useKanbanBoard";
import {
  COLUMN_ORDER,
  COLUMN_TITLES,
  boardColumns,
  toCards,
} from "../lib/kanbanColumns";
import type { RpcCall } from "../lib/rpcCall";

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
  const { payload } = useKanbanBoard({ enabled: enabled && !paused, call, project });

  const cards = useMemo(
    () => (payload?.state === "ok" ? toCards(payload.board) : []),
    [payload],
  );
  const columns = useMemo(() => boardColumns(cards), [cards]);

  if (!enabled) return null;

  return (
    <section
      aria-label="项目看板"
      className="flex min-h-0 flex-1 flex-col overflow-hidden bg-surface"
    >
      <header className="flex shrink-0 items-baseline justify-between border-b border-line px-4 py-2">
        <h2 className="text-sm font-medium text-fg">看板</h2>
        <span className="text-xs text-fg-muted">{cards.length} 张卡</span>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto p-4">
        {paused ? (
          // 暂停优先于一切：开关关着时读到的必然是「连不上」，那条底层错误
          // 会掩盖真正的原因（开关关了），所以这里不读也不显示它。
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
        ) : payload.state === "unavailable" ? (
          <div className="max-w-prose space-y-1">
            <p className="text-sm text-fg">看板不可用</p>
            <p className="text-xs break-all text-fg-muted">{payload.detail}</p>
            <p className="text-xs text-fg-muted">
              看板进程由添加看板时写入的监督清单拉起；刚添加完时可能要等几秒。
            </p>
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
