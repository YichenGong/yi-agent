/**
 * 切到另一个环境（本机 ↔ 某台 SSH 服务器）的**唯一**入口。
 *
 * 为什么必须收口成一个函数：槽位是「这一屏所有内容属于哪台机器」这个前提，
 * 它牵动的不只是一个 ref——活动客户端、审批归属、记住的会话、
 * 侧栏列表、模型清单，任何一处漏改，用户就会在一台机器上看到另一台的会话。
 * 分散在几个点击处理里改，漏一处不会有编译错误，只会有「切过去看到别人的
 * 对话」。所以这里按依赖顺序一次做完。
 *
 * 幂等：target 已经是活动槽位时直接返回（点一下自己不该清正文、不该重拉）。
 *
 * 抽成 hook 只为止行数与职责：它是一段「按序执行的外部资源切换」，不持有
 * 渲染状态（所有记账都是 App 传入的 ref）。行为逐字搬移。
 */
import { useCallback, useRef } from "react";

import { formatError } from "../lib/errorMessage";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { ApprovalRequest as ApprovalRequest_ } from "../lib/protocol";
import type { RpcClient } from "../lib/rpc";
import type { ThreadStore } from "../lib/threadStore";
import type { useSessionState } from "./useSessionState";
import type { ClientRegistry } from "../lib/clientRegistry";
import type { TranscriptResidencyTracker } from "../lib/transcriptEviction";

export interface UseSlotSwitchingDeps {
  activeSlotRef: { current: Slot };
  setActiveSlot: (slot: Slot) => void;
  slotThreadMemory: { current: Map<Slot, string | null> };
  switchRunRef: { current: number };
  registryRef: { current: ClientRegistry<RpcClient> };
  connectSlotRef: { current: (slot: Slot) => RpcClient };
  handshakeRef: { current: (client: RpcClient) => Promise<void> };
  syncActiveClientRef: { current: () => void };
  sess: Pick<
    ReturnType<typeof useSessionState>,
    | "currentIdRef"
    | "setRunningSubagents"
    | "refreshWorkspaces"
    | "refreshThreads"
    | "setCurrentId"
  >;
  store: ThreadStore;
  residencyRef: { current: TranscriptResidencyTracker };
  evictedTranscripts: { current: Set<string> };
  pendingApprovalsRef: { current: Record<Slot, ApprovalRequest_[]> };
  setPendingApprovalsBySlot: (
    updater: (
      prev: Record<Slot, ApprovalRequest_[]>,
    ) => Record<Slot, ApprovalRequest_[]>,
  ) => void;
  setRemoteNeedsModels: (next: boolean) => void;
  setCurrentError: (message: string) => void;
  /** 切槽位时退出新建草稿态（可选，省略时等同无草稿）。 */
  onClearDraft?: () => void;
  /**
   * 切槽位前的会话收尾（可选）。在改写 `activeSlotRef` / 切换活动客户端**之前**
   * 调用，这样收尾里的 `side/close` 仍发给**旧槽位**的连接；并应递增 `navRev`
   * 让旧会话桶里的 `side_chat` 标签收敛（spec §4.2.4）。
   *
   * 与 `onClearDraft` 一样不进 `useCallback` 依赖：每次渲染镜像进 ref，由
   * `switchSlot` 读最新实现——调用方传内联箭头函数也不会让 `switchSlot` 抖动。
   */
  onLeaveSlot?: () => void;
}

export function useSlotSwitching({
  activeSlotRef,
  setActiveSlot,
  slotThreadMemory,
  switchRunRef,
  registryRef,
  connectSlotRef,
  handshakeRef,
  syncActiveClientRef,
  sess,
  store,
  residencyRef,
  evictedTranscripts,
  pendingApprovalsRef,
  setPendingApprovalsBySlot,
  setRemoteNeedsModels,
  setCurrentError,
  onClearDraft,
  onLeaveSlot,
}: UseSlotSwitchingDeps): (target: Slot) => Promise<void> {
  // 两个可选收尾回调不进 `useCallback` 依赖：每次渲染镜像进 ref，`switchSlot`
  // 读最新实现。这样调用方传内联箭头函数也不会让 `switchSlot` 身份抖动，且不会
  // 因闭包冻结而调用到旧的收尾逻辑（旧写法把 `onLeaveSlot` / `onClearDraft` 读在
  // `[sess, store]` 依赖的回调里，二者都不在依赖中）。
  const slotCallbacksRef = useRef({ onLeaveSlot, onClearDraft });
  slotCallbacksRef.current = { onLeaveSlot, onClearDraft };
  return useCallback(
    async (target: Slot): Promise<void> => {
      if (target === activeSlotRef.current) return;
      // 离开旧槽位：销毁旁问并发起导航清理。必须早于下面改写 `activeSlotRef` 与
      // `syncActiveClientRef`——旁问属于旧槽位，`side/close` 必须发给旧连接
      // （spec §4.2.4「切槽位」）。幂等：target 等于当前槽位时已早退。
      slotCallbacksRef.current.onLeaveSlot?.();
      slotCallbacksRef.current.onClearDraft?.();
      const previous = activeSlotRef.current;
      // 本次切换的序号。建连/握手都要 `await`（远端可能等安装），期间用户完全
      // 可能又切到第三个槽位。没有这个序号的话，先发起的那一次会在 await 之后
      // **照旧**执行第 3~7 步：`syncActiveClient` 读的是「现在的」ref，于是把
      // clientRef 指向新槽位的连接，却又去恢复旧目标槽位记住的会话——结果是
      // 拿 B 的连接去打开 A 的 thread id。这正是这个函数存在的意义（防止在
      // 一台机器上看到另一台机器的会话）要挡的事，所以每一步之后都要核对。
      const run = ++switchRunRef.current;

      // 1) 先记下旧槽位正看着哪条会话，再把 ref/state/注册表一起改成新槽位。
      //    顺序：先写 ref 再写 state——`state` 只是渲染影子，逻辑判据一律读 ref，
      //    这样即使中间有 await，后面的判定也已经看到新槽位。
      slotThreadMemory.current.set(previous, sess.currentIdRef.current);
      activeSlotRef.current = target;
      setActiveSlot(target);
      registryRef.current.setActive(target);
      // 运行中的 subagent 数属于旧环境：切走的瞬间归零，新环境的快照由
      // 第 3 步之后的 `refreshThreads()`（`thread/listAll`）带回来，避免在
      // 新槽位上先闪一眼旧环境的计数。
      sess.setRunningSubagents(0);

      // 2) 目标槽位还没有客户端就建一条并握手。远端要先让宿主把 ssh 通道拉起来
      //    （`remote_connect` 负责安装/上传/监管），否则建出来的 client 发什么
      //    都落空。连不上不该把用户卡在一条死连接上：错误进 banner，槽位切过去，
      //    连接由既有退避（握手失败路径）继续重试。
      if (registryRef.current.get(target) === undefined) {
        try {
          if (target !== LOCAL_SLOT) {
            const { invoke } = await import("@tauri-apps/api/core");
            await invoke("remote_connect", { serverId: target });
          }
          // 期间用户可能又切走了：那这次建连属于一个已经离开的槽位，仍要建
          // （它自己的连接），但**不能**让它把 clientRef 抢回去。
          const client = connectSlotRef.current(target);
          await handshakeRef.current(client);
        } catch (e) {
          setCurrentError(formatError(e));
        }
      }

      // 建连属于「用户点过的那一次」，即使他已经切走也照建（那是它自己的连接，
      // 下次切回来直接可用）；但**视图相关**的收尾动作只归最后一次切换。
      if (run !== switchRunRef.current) return;

      // 3) 活动客户端指向新槽位。必须在刷新列表**之前**：`refreshWorkspaces` /
      //    `refreshThreads` / `model/list` 都经 `rpc()` 读 `clientRef`。
      syncActiveClientRef.current();
      // 4) 正文 LRU 与回收标记有主：旧槽位的 id 在新槽位上是**另一条**会话
      //    （甚至不存在），留着旧槽位的顺序或标记只会错裁新槽位的正文或误降级读路径。
      residencyRef.current.clear();
      evictedTranscripts.current.clear();
      // 5) 恢复目标槽位记住的会话。目标槽位没有记忆就置空——绝不保留旧槽位那条
      //    会话：它的 id 在新机器上可能是**另一条**对话。
      const remembered = slotThreadMemory.current.get(target) ?? null;
      if (remembered !== null) {
        store.select(remembered);
        sess.setCurrentId(remembered);
      } else {
        // `ThreadStore` 没有「取消选中」的 API（`reset()` 会连内容一起清，太狠）。
        // 新建一条空会话视图再 `select` 它，等价于「当前无会话」：视图为空、没有
        // 任何 id 对应的真实 thread，界面走空态，也不会误把旧槽位的会话画出来。
        const emptyId = `::empty-slot::${target}`;
        store.select(emptyId);
        sess.setCurrentId(null);
      }
      // 6) 刷新目标槽位的三份列表：最近目录、会话列表、模型清单。都吞错——
      //    它们失败不该让切换本身失败（切换已经生效了）。
      await Promise.all([
        sess.refreshWorkspaces(),
        sess.refreshThreads(),
        (async () => {
          const c = registryRef.current.get(target);
          if (!c) return;
          try {
            const listed = await c.request<{ models?: unknown[] }>(
              "model/list",
              {},
            );
            // 空清单 = 那台机器还没配过模型：切过去后请一次引导（文案指向
            // 服务器，不复制本机密钥）。本机槽位不走这条分支。
            if (run !== switchRunRef.current) return;
            if (Array.isArray(listed?.models) && listed.models.length === 0) {
              setRemoteNeedsModels(true);
            } else {
              // 这台机器配好了模型：清掉上一次远端留下的「待引导」。不清的话，
              // 换到另一台已配好的服务器时会平白弹出一次向导。
              setRemoteNeedsModels(false);
            }
          } catch (e) {
            if (run !== switchRunRef.current) return;
            // `-32027 model_not_configured` 也是「没配」：同样请出引导。
            if (formatError(e).includes("-32027")) setRemoteNeedsModels(true);
            // 其余失败不影响切换；输入区的下拉会按空清单降级。
          }
        })(),
      ]);
      // 本机槽位没有「远端模型未配置」这回事：切回来时清掉，别让标记跨槽位残留。
      if (target === LOCAL_SLOT) setRemoteNeedsModels(false);

      // 7) 目标槽位若有后台审批，切过来后把队首弹出来。先移除再 `setApproval`：
      //    留在队列里会让切换器一直亮红点。从 live ref + 函数式 updater 取队首，
      //    避免 `await` 期间新入队的审批被旧闭包快照覆盖丢失。
      let popped: ApprovalRequest_ | null = null;
      const latestQueue = pendingApprovalsRef.current[target];
      if (latestQueue && latestQueue.length > 0) {
        popped = latestQueue[0];
        const poppedId = popped.id;
        setPendingApprovalsBySlot((prev) => {
          const cur = prev[target];
          if (!cur || cur.length === 0) return prev;
          const rest = cur.filter((item) => item.id !== poppedId);
          const next = { ...prev };
          if (rest.length > 0) next[target] = rest;
          else delete next[target];
          pendingApprovalsRef.current = next;
          return next;
        });
        store.setApproval(popped);
      }
    },
    [sess, store],
  );
}
