/**
 * 会话页里的看板面板。
 *
 * 默认折叠：会话页的主体是对话，一块面板不该抢位置。折叠条上是计数，展开后
 * 是四列。
 *
 * 三种「没东西可看」都渲染 `null`：开关关着、看板不可用、还没读到第一份
 * 应答。会话页不该因为看板而变样——这是旧版 `SessionPluginView` 定下的规矩，
 * 也让「关掉开关」在视觉上完全等价于「没装过这个功能」。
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

export function KanbanPanel({
  enabled,
  call,
  onOpenThread,
}: {
  enabled: boolean;
  call: RpcCall;
  onOpenThread?: (threadId: string) => void;
}) {
  const { payload, expanded, toggle } = useKanbanBoard({ enabled, call });

  const cards = useMemo(
    () => (payload?.state === "ok" ? toCards(payload.board) : []),
    [payload],
  );
  const columns = useMemo(() => boardColumns(cards), [cards]);

  if (!enabled) return null;
  if (payload === null) return null;
  if (payload.state === "unavailable") return null;

  return (
    <div className="shrink-0 border-t border-line bg-panel">
      <button
        type="button"
        onClick={toggle}
        aria-expanded={expanded}
        /*
          显式无障碍名：侧栏项目下也有一个「看板」入口（打开该项目的整页看板），
          两处都只叫「看板」时读屏与测试都分不清目标是哪一个。这里点明是会话页
          里那块面板，并带上卡片数（原本只写在可见文本里）。
        */
        aria-label={`会话页看板面板${cards.length > 0 ? `，${cards.length} 张卡` : ""}`}
        className="flex w-full items-center justify-between px-4 py-1.5 text-xs text-fg-muted hover:bg-raised"
      >
        <span>看板{cards.length > 0 ? ` · ${cards.length} 张卡` : ""}</span>
        <span>{expanded ? "收起" : "展开"}</span>
      </button>
      {expanded && (
        <div className="grid max-h-64 grid-cols-4 gap-2 overflow-y-auto border-t border-line px-4 py-2">
          {COLUMN_ORDER.map((column) => (
            <div key={column} className="min-w-0">
              <div className="mb-1 text-xs font-medium text-fg-muted">
                {COLUMN_TITLES[column]}
                {columns[column].length > 0 ? ` (${columns[column].length})` : ""}
              </div>
              <ul className="space-y-1">
                {columns[column].map((card) => (
                  <li key={card.id}>
                    <button
                      type="button"
                      disabled={!card.threadId || !onOpenThread}
                      onClick={() => card.threadId && onOpenThread?.(card.threadId)}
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
  );
}
