/**
 * 灵动岛（桌面浮窗）的三段桥接：切换开关、模型上报、跳转订阅。
 *
 * 原在 `App.tsx` 里是四段独立代码（`onToggleDynamicIsland` + 两个 effect +
 * 一个 ref），彼此只通过 `islandEnabled` 与 `selectThread` 关联，与主流程没有
 * 其它交集。整簇搬出后 `App` 只保留一次调用。
 *
 * 三段都刻意保留原有写法，尤其第二段的**无依赖数组**——那不是漏写，理由见
 * 该处注释，改成带依赖会让「任务完成」事件永远不进 effect。
 */
import { useEffect, useRef } from "react";

import { formatError } from "../lib/errorMessage";
import { collectIslandInputs } from "../lib/islandBridge";
import { buildIslandModel, type IslandModel } from "../lib/island/model";
import { islandModelsEqual } from "../lib/island/report";
import { writeDynamicIsland } from "../lib/dynamicIsland";
import { isTauriRuntime, isWindows } from "../lib/platform";
import type { RpcCall } from "../lib/rpcCall";
import type { RpcClient } from "../lib/rpc";
import type { Slot } from "../lib/slots";
import type { ThreadStore } from "../lib/threadStore";

export interface UseDynamicIslandDeps {
  /** 开关当前值（`null` = 还没读到）。 */
  islandEnabled: boolean | null;
  setIslandEnabled: (next: boolean) => void;
  /** 用户是否亲手拨过开关：拨过之后，在途的 `ui/settings/read` 必须让位。 */
  islandTouchedRef: { current: boolean };
  /** 转发到当前活动 client 的 RPC 接缝（`ui/settings/write` 落盘开关）。 */
  rpcCall: RpcCall;
  setCurrentError: (message: string) => void;
  isMobile: boolean;
  store: ThreadStore;
  groups: Parameters<typeof collectIslandInputs>[0];
  pinned: Parameters<typeof collectIslandInputs>[1];
  currentId: string | null;
  /**
   * 摘要频道版本号（`useThreadStoreSummaryVersion`）：`ThreadStore` 上的可变
   * 元状态（status / unread / lastCompletedAt / awaitingSince）不是 React state，
   * React 看不见它们的写入。它在这里充当这些字段的**失效信号**——`item/delta`
   * 与草稿写入绝不递增它，所以流式 delta 与击键不会触发下面 O(N) 的模型计算；
   * 任务跑完 / 状态翻转会递增它，从而让「任务完成」事件进入 effect。
   */
  summaryVersion: number;
  activeSlotRef: { current: Slot };
  /**
   * 跨槽位跳转：先确保目标槽位有一条已握手的连接。
   *
   * 传**ref** 而不是函数：监听器只注册一次，若每次渲染都传入新的闭包，
   * 这个 effect 的依赖会每帧变化、监听器被反复重装。
   */
  ensureSlotConnectedRef: {
    current: (slot: Slot) => Promise<RpcClient | null>;
  };
  /**
   * 建连成功后静默对齐活动槽位（不清侧栏列表 / 草稿 / 选中项）。同样是 ref
   * 转发，理由同 {@link ensureSlotConnectedRef}。
   */
  focusSlotRef: { current: (slot: Slot) => void };
  selectThread: (id: string, opts?: { reveal?: boolean }) => Promise<unknown>;
}

export interface DynamicIslandApi {
  onToggleDynamicIsland: (next: boolean) => Promise<void>;
}

export function useDynamicIsland({
  islandEnabled,
  setIslandEnabled,
  islandTouchedRef,
  rpcCall,
  setCurrentError,
  isMobile,
  store,
  groups,
  pinned,
  currentId,
  summaryVersion,
  activeSlotRef,
  ensureSlotConnectedRef,
  focusSlotRef,
  selectThread,
}: UseDynamicIslandDeps): DynamicIslandApi {
  /**
   * 切换灵动岛。不做乐观更新：写盘成功才改本地状态并让壳建/销毁浮窗，
   * 失败时开关保持原状并把原因摆到主界面——静默会让人以为已经生效。
   *
   * 顺序不能反：先标记已触碰，再发写入。此刻若还有一趟 `ui/settings/read`
   * 在途（重启重放的握手），它回来时必须让位给用户这次选择。
   */
  const onToggleDynamicIsland = async (next: boolean) => {
    islandTouchedRef.current = true;
    try {
      await writeDynamicIsland(rpcCall, next);
    } catch (e) {
      // `setCurrentError` 经 `store.setSessionError` 写入并广播，红条会自己出现。
      setCurrentError(formatError(e));
      return;
    }
    setIslandEnabled(next);
    // 立即建/销毁浮窗（设计文档「改完立即生效」）。只改 state 的话用户拨完
    // 界面毫无变化——窗口不会自己出现，关掉后旧窗口也不会自己消失。
    // `ensure_window` / `destroy_window` 都是幂等的；浏览器与手机端没有这条
    // 命令，静默跳过。
    void (async () => {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        await invoke("island_set_enabled", { enabled: next });
      } catch {
        // 浏览器环境（vitest / 纯 web）没有这条命令，静默跳过。
      }
    })();
  };

  // 浮窗的跳转监听只注册一次，但 selectThread 每轮重绘都是新函数。
  // 用 ref 转发，避免监听器捕获第一帧的旧实现。
  const selectThreadRef = useRef(selectThread);
  useEffect(() => {
    selectThreadRef.current = selectThread;
  }, [selectThread]);
  /**
   * 浮窗上报：模型变了才发。
   *
   * 显式依赖 `[islandEnabled, groups, pinned, currentId, summaryVersion]`：
   * `status` / `unread` / `lastCompletedAt` 全挂在 `ThreadStore` 这个可变对象上，
   * React 看不见它们的写入（store 的订阅是通过 `useThreadStoreVersion` 订阅
   * **版本号**，不是这些字段的引用），`turn/completed` 只改 store 并通知订阅者，
   * 而 `groups` / `pinned` 两个数组的引用**不会变**。`summaryVersion`（Task 1
   * 的摘要频道）在 seed/select/status/unread/审批/回合起止等元状态变化时递增，
   * 而 `item/delta`、`thread/reasoningDelta`、草稿写入绝不递增它，所以它正是
   * 这些可变字段的失效信号：流式 delta 与击键不再每帧重算 O(N) 的
   * `collectIslandInputs` + `buildIslandModel`，同时「任务跑完」仍会进 effect。
   *
   * 真正贵的是 IPC，由下面的 `islandModelsEqual` 挡掉（设计文档 §7.3）。
   */
  const islandModelRef = useRef<IslandModel | null>(null);
  useEffect(() => {
    // 开关没开就不上报：甚至不该让 Rust 侧多做一次比较。
    // 手机端同样不上报：它可能连着已开灵动岛的桌面主机（那里 read 回来 `true`），
    // 但浮窗在主机上，手机没有任何 IPC 可发——每帧白试一次 `island_report`。
    // 纯浏览器宿主同理：本地侧车可能报 `dynamic_island_enabled=true`，但页面
    // 没有 Tauri IPC，每帧重试只会白烧。
    // Windows 同属「没有浮窗」：灵动岛是 macOS 专属浮窗（系统刘海），Windows
    // 上前端即便读到偏好为 true 也不该发上报，否则每帧白烧 IPC 且日志刷错。
    if (!isTauriRuntime() || isMobile || isWindows() || islandEnabled !== true) {
      islandModelRef.current = null;
      return;
    }
    const next = buildIslandModel(
      // 侧栏列表描述的是**当前活动槽位**的会话（非活动槽位的帧不写视图，见
      // `ownsThreadView`），故每一条都带当前槽位。浮窗跳转据此先切回来。
      collectIslandInputs(groups, pinned, store, activeSlotRef.current),
      currentId,
      activeSlotRef.current,
    );
    if (islandModelsEqual(islandModelRef.current, next)) return;
    // 先认下这一版再发：发不出去时下一帧会重算同一个模型，若这里不回退就会
    // 判定「没变」而永不重试。所以 catch 里把它清空（等价于「没发成功」）。
    islandModelRef.current = next;
    void (async () => {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        await invoke("island_report", { model: next });
      } catch {
        // 上报失败不该影响对话：浮窗是附属视图，下次模型变化会再试。
        if (islandModelRef.current === next) islandModelRef.current = null;
      }
    })();
    // `summaryVersion` 是 store 可变元状态的失效信号（见上方注释）；其余是
    // 真正进入 `buildIslandModel` 的渲染输入。任何一条不变就不该重算。
    // eslint-disable-next-line react-hooks/exhaustive-deps -- summaryVersion 是 store 可变字段的失效信号
  }, [islandEnabled, groups, pinned, currentId, summaryVersion]);

  /**
   * 浮窗要求打开某条会话。
   *
   * 复用 `selectThread` 而不是自己拼：它负责 markRead、按 running/warm/cold
   * 选 readItems 或 resume、清旁支视图。漏任何一步都会让用户看到旧内容
   * （设计文档 §5）。
   */
  useEffect(() => {
    // 灵动岛是 macOS 专属浮窗：Windows 上连监听都不注册（否则 `island://open-thread`
    // 永远不会有事件，白挂一个回调）。
    if (isWindows()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        // payload 有两种形状：新的 `{ slot, threadId }`（远端行必须带槽位，
        // 否则在那台机器上找不到这条会话），以及旧的裸字符串（兼容已发布的
        // 浮窗）。字符串一律按「当前槽位」处理——旧浮窗只会报本机会话。
        const stop = await listen<unknown>("island://open-thread", (event) => {
          const raw = event.payload;
          let slot: string | null = null;
          let threadId: string | null = null;
          if (typeof raw === "string") {
            threadId = raw;
          } else if (raw !== null && typeof raw === "object") {
            const p = raw as { slot?: unknown; threadId?: unknown };
            if (typeof p.slot === "string" && p.slot.length > 0) slot = p.slot;
            if (typeof p.threadId === "string" && p.threadId.length > 0)
              threadId = p.threadId;
          }
          if (threadId === null) return;
          const id = threadId;
          void (async () => {
            // 跨槽位：先确保目标槽位已建连，再静默对齐槽位，最后选会话。
            // 顺序反了 `selectThread` 会用当前槽位的客户端去读一个属于另一台
            // 机器的 thread id。建连失败（返回 null）时不 focus、不 select：
            // 留在当前槽位并保留 banner 错误，绝不把用户切到一条死连接上。
            if (slot !== null && slot !== activeSlotRef.current) {
              const originSlot = activeSlotRef.current;
              const originThread = store.currentId;
              const client = await ensureSlotConnectedRef.current(slot);
              if (client === null) return;
              // 建连可能等安装上传很久；期间用户若已切到别处/选了别的会话，
              // 这次迟到的跳转不得把他拽回旧目标槽位。
              if (
                activeSlotRef.current !== originSlot ||
                store.currentId !== originThread
              ) {
                return;
              }
              focusSlotRef.current(slot);
            }
            await selectThreadRef.current(id, { reveal: true });
          })();
        });
        if (disposed) stop();
        else unlisten = stop;
      } catch {
        // 浏览器环境（vitest / 纯 web）没有 Tauri 事件，静默跳过。
      }
    })();
    return () => {
      disposed = true;
      unlisten?.();
    };
    // selectThread 每轮重建，但监听只注册一次：用 ref 读最新实现，
    // 否则每次通知都会重装监听器。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return { onToggleDynamicIsland };
}
