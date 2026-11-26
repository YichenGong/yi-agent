/**
 * 读看板的一次刷新。
 *
 * 两条约束：
 *
 * 1. `enabled === false` 时**一格请求都不发**，也不建定时器。
 * 2. 读失败不改成一个错误态——`unavailable` 本来就是正常状态（进程没起来、
 *    清单还没部署），交给组件决定「不显示」。
 *
 * 看板是**用户点名打开**的一块常驻视图，所以启用后立即读一次、然后按
 * `intervalMs` 一直重读：不刷新的话，「打开看板」和「看一张快照」没区别。
 * 这里不再有折叠开关——会话页那条折叠栏已经删掉了。
 */

import { useEffect, useRef, useState } from "react";

import type { RpcCall } from "../lib/rpcCall";

export type KanbanBoardPayload =
  | { state: "unavailable"; detail: string }
  | { state: "ok"; board: unknown };

const DEFAULT_INTERVAL_MS = 5000;

export function useKanbanBoard({
  enabled,
  call,
  intervalMs = DEFAULT_INTERVAL_MS,
  project,
}: {
  enabled: boolean;
  call: RpcCall;
  intervalMs?: number;
  /**
   * 读哪个项目的看板。
   *
   * 看板是**项目级**的：卡片、supervisor 清单、查询 socket 全部在
   * `<项目>/.yi-agent/` 下。不传就等于「宿主自己的目录」——桌面 sidecar 跑在
   * 用户主目录，那里没有清单，于是永远 unavailable。项目级视图必须传。
   */
  project?: string | null;
}) {
  const [payload, setPayload] = useState<KanbanBoardPayload | null>(null);
  // `call` 的引用每次渲染都可能变；存进 ref，免得它成为 effect 依赖而反复重连。
  const callRef = useRef(call);
  callRef.current = call;

  useEffect(() => {
    if (!enabled) {
      // 关掉就清空：留着上一次的板会在下次打开时先闪一帧旧数据。
      setPayload(null);
      return;
    }
    let disposed = false;
    const read = async () => {
      try {
        const next = (await callRef.current(
          "kanban/board",
          project ? { project } : {},
        )) as KanbanBoardPayload;
        if (!disposed) setPayload(next);
      } catch {
        // 传输层错误也按「不可用」处理：对用户而言与看板没起来是一回事。
        if (!disposed) setPayload({ state: "unavailable", detail: "rpc failed" });
      }
    };
    void read();
    const timer = setInterval(() => void read(), intervalMs);
    return () => {
      disposed = true;
      clearInterval(timer);
    };
  }, [enabled, project, intervalMs]);

  return { payload };
}
