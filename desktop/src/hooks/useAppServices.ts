/**
 * `App.tsx` 里那组「宿主 RPC 接缝」的构造。
 *
 * 它们原本是 App 组件体里十来个形状相同的 `useCallback`：取当前活动 client、
 * 没有就 reject 一个 `ConnectionError`、否则转发 `request`。之所以必须**稳定
 * 身份**（空依赖），是因为每个都作为 `useEffect` 依赖传给某个设置面板——身份
 * 一换，面板就重跑读取、把用户没保存的编辑与展开状态冲掉。这条约束在 App 里
 * 只体现为一行 `[],`，搬到这里后可以写成一句注释讲清楚。
 *
 * 这里只放**只闭合 ref 的纯转发**。真正带副作用的接缝（`flagsCall` 要回灌
 * 开关值、`runtimeSettingsSubscribe` 要挂失效订阅）仍留在 `App.tsx`：它们读
 * App 的 state，塞进这里只会把依赖面搅乱。
 */
import { useCallback } from "react";

import { ConnectionError } from "../lib/connectionError";
import type { KanbanSettingsCall } from "../lib/kanbanSettings";
import type { RpcClient } from "../lib/rpc";
import type { RpcCall } from "../lib/rpcCall";
import type { Item } from "../lib/protocol";
import type { ThreadStore } from "../lib/threadStore";

/**
 * 构造一个「转发到当前活动 client」的稳定接缝。
 *
 * `params` 必填与可选两种形态都要支持：设置面板的读取调用几乎都带参，而
 * `flags/list` 这类可以不带。签名上保留 `unknown`（不是 `Record<string,
 * unknown>`），因为调用方传进来的就是各式各样的对象字面量。
 */
export function useRpcProxy(
  clientRef: { current: RpcClient | null },
): (method: string, params: unknown) => Promise<unknown> {
  return useCallback(
    (method: string, params: unknown): Promise<unknown> => {
      const c = clientRef.current;
      if (!c) {
        return Promise.reject(
          new ConnectionError("disconnected", "not connected"),
        );
      }
      return c.request(method, params);
    },
    [clientRef],
  );
}

export interface AppRpcSeams {
  hostCall: (method: string, params: unknown) => Promise<unknown>;
  modelCall: (method: string, params: unknown) => Promise<unknown>;
  skillsCall: (method: string, params: unknown) => Promise<unknown>;
  mcpCall: (method: string, params: unknown) => Promise<unknown>;
  websearchCall: (method: string, params: unknown) => Promise<unknown>;
  runtimeSettingsCall: (method: string, params: unknown) => Promise<unknown>;
  kanbanCall: RpcCall;
  kanbanSettingsCall: KanbanSettingsCall;
  imageCall: (method: string, params: unknown) => Promise<unknown>;
  remoteCall: (method: string, params: unknown) => Promise<unknown>;
  /** 取回被截断的 toolCall 全文并原地替换；见 `App.tsx` 的调用注释。 */
  loadFullToolItem: (itemId: string) => Promise<void>;
}

export interface AppRpcSeamsDeps {
  clientRef: { current: RpcClient | null };
  currentIdRef: { current: string | null };
  store: ThreadStore;
}

export function useAppRpcSeams(deps: AppRpcSeamsDeps): AppRpcSeams {
  const { clientRef, currentIdRef, store } = deps;

  // 十来个形状相同的转发，共用同一个工厂：它们过去是逐份手抄的，任何一处
  // 漏写 `[],` 都会让对应面板的读取 effect 反复重跑。
  const proxy = useRpcProxy(clientRef);
  // 看板两个接缝形状略不同：`kanbanCall` 是带名参数的 `RpcCall`（同一转发即可），
  // 设置页那个允许省略 `params`，故补一个 `?? {}`。两者都必须是**稳定**身份。
  const kanbanCall = proxy as RpcCall;
  const kanbanSettingsCall: KanbanSettingsCall = (method, params) =>
    proxy(method, params ?? {});

  /**
   * 取回一条被 `compactToolCalls` 截断的 toolCall 的**全文**。
   *
   * 手机端首屏只要摘要（大 `write` 的 50 KB 正文不该跟着首屏过一遍跨境中继），
   * 用户展开卡片时再按 id 补全文。这里用 `replaceItemInPlace` 原地替换该条目：
   * `truncated` 变假、卡片切回完整 `Input`/`Result`，同时**不倒退
   * `lastServerItemId`、不打断正在流式的推理块**。
   *
   * **依赖只闭合稳定的 ref 与 `store`**：`sess` 是每次渲染返回的新对象，放进
   * 依赖数组会让回调每次渲染都换身份，击穿 `ChatItem` 与 `HistoryWindow` 的
   * `memo`。
   */
  const loadFullToolItem = useCallback(
    async (itemId: string): Promise<void> => {
      const c = clientRef.current;
      const id = currentIdRef.current;
      if (!c || !id) {
        throw new ConnectionError("disconnected", "not connected");
      }
      const res = await c.request<{ item: Item }>("thread/readItem", {
        threadId: id,
        itemId,
      });
      // 会话已被删时丢弃；期间切到别的会话时仍允许把全文写回旧会话（切回来
      // 不必再拉一次），但只在仍是当前会话时触发重渲染。
      // `mutateSession` 只在真的替换成功（返回非 false）时通知订阅者；
      // 「切到别的会话」时仍写回旧会话，但只有当前会话的订阅者会被唤醒。
      store.mutateSession(id, (session) => {
        const replaced = session.replaceItemInPlace(res.item);
        return replaced && currentIdRef.current === id;
      });
    },
    [clientRef, currentIdRef, store],
  );

  return {
    hostCall: proxy,
    modelCall: proxy,
    skillsCall: proxy,
    mcpCall: proxy,
    websearchCall: proxy,
    runtimeSettingsCall: proxy,
    kanbanCall,
    kanbanSettingsCall,
    imageCall: proxy,
    remoteCall: proxy,
    loadFullToolItem,
  };
}
