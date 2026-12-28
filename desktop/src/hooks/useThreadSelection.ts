/**
 * `App.tsx` 的「会话选择 / 历史分页 / 运行环境激活」编排。
 *
 * 从 `App` 原样搬出：`selectThread`（切会话的全部收尾）、`loadOlderItems`（向上
 * 分页）、`readTailIntoView`（尾部只读补齐）、`ensureRuntimeActive`（远端冷会话
 * 的轻量激活）。搬迁是**逐字**的——这些函数连着遥测、看门狗、订阅窗口与缓存
 * 世代，任何"顺手整理"都容易踩到不变量，故函数体一个字符不改。
 *
 * 依赖经 `deps` 整体注入而不是从模块导入：它们全是 `App` 的闭包（refs、store、
 * sess/proc/trace 句柄、若干辅助函数）。整体注入还有个副作用是**漏接会被 tsc
 * 直接报出来**（解构到不存在的字段），比逐个参数漏掉后静默读错变量安全。
 *
 * `warm` / `inFlightResume` / `pendingResumes` / `selectionRevision` /
 * `syncWatchdogs` 仍归调用方所有：它们同时被连接生命周期、看门狗与重连重置
 * 路径读写，由 `App` 创建后传进来，这里只负责读写同一份引用。
 */
import { useCallback } from "react";
import type { AsyncContentStore } from "../lib/contentStore";
import type { ContentMetaItem } from "../lib/contentMetaIndex";
import type { SelectPath } from "../lib/handshakePerf";
import type { TranslateFn } from "../lib/i18n";
import { isRemoteClient } from "../lib/platform";
import {
  wireSubagentTotalsToTotals,
  wireTotalsToTotals,
  wireTurnTimingsToTurnTimings,
  wireUsageToUsage,
  type Item,
  type ProcessInfo,
  type ThreadResumeResult,
  type ThreadSummary,
  type WireSubagentTotals,
  type WireTotals,
  type WireTurnTiming,
  type WireUsage,
  type WorkspaceGroup,
} from "../lib/protocol";
import { ConnectionError } from "../lib/connectionError";
import { permissionModeFromResponse, type ThreadMode } from "../lib/threadPermissionMode";
import { usesLocalPaths } from "../lib/threadStart";
import { resolveSyncPlan } from "../lib/syncPlan";
import { formatActivationError, formatError, isThreadBusyError, type ActivationErrorKind } from "../lib/errorMessage";
import {
  derivePaginationFromRead,
  REMOTE_HISTORY_LIMITS,
  type ReadItemsResponse,
} from "../lib/remoteHistory";
import type { RpcClient } from "../lib/rpc";
import { writeSelectedThread } from "../lib/selectedThread";
import type { Session } from "../lib/session";
import type { Slot } from "../lib/slots";
import { SubscriptionWindow } from "../lib/subscriptionWindow";
import type { SyncAction } from "../lib/syncPlan";
import { createWatchdog, SYNC_IDLE_TIMEOUT_MS, type Watchdog } from "../lib/syncWatchdog";
import type { ThreadStore, ThreadView as ThreadView_ } from "../lib/threadStore";
import type { TranscriptResidencyTracker } from "../lib/transcriptEviction";
import type { PersistOptions, PersistOutcome } from "../lib/contentStore";
import { DEFAULT_LIMITS } from "../lib/transcriptWindow";
import type { PrefetchedTail } from "./useHandshakeRecovery";

/** 进程详情的当前快照（`useProcessState` 内部 state 的同形状）。 */
export interface ThreadSelectionProcessOutput {
  stdout: string;
  stderr: string;
  truncated: boolean;
}

/** `useProcessState` 的返回值（只取本 hook 真用到的那几个成员）。 */
export interface ThreadSelectionProcessState {
  refreshProcesses: (id: string) => Promise<ProcessInfo[] | void>;
  setOpenProcessId: (id: string | null) => void;
  setProcessOutput: (
    value:
      | ThreadSelectionProcessOutput
      | null
      | ((prev: ThreadSelectionProcessOutput | null) => ThreadSelectionProcessOutput | null),
  ) => void;
}

export interface ThreadSelectionDeps {
  activeSlotRef: { current: Slot };
  adoptReadItems: (
    id: string,
    view: ThreadView_,
    mode: "tail" | "after",
    response: ReadItemsResponse,
  ) => void;
  bumpNavRev: () => void;
  cacheMetaRef: { current: Map<string, ContentMetaItem> };
  cachedAt: { current: Map<string, number> };
  captureTranscriptRef: { current: (() => void) | null };
  clientRef: { current: RpcClient | null };
  confirmedHistory: { current: WeakSet<Session> };
  evictIdleTranscripts: (keepIds: readonly string[]) => void;
  evictedTranscripts: { current: Set<string> };
  failSync: (id: string, error: string) => void;
  flushContent: (
    id: string,
    options?: PersistOptions,
  ) => Promise<PersistOutcome | null>;
  getContentStore: () => AsyncContentStore;
  inFlightResume: { current: Set<string> };
  isEvictedAndEmpty: (id: string) => boolean;
  isMobile: boolean;
  kanbanProject: string | null;
  markThreadRead: (id: string) => void;
  pendingResumes: { current: Map<string, {
    token: string;
    client: RpcClient;
    historyReady: () => void;
    activation: Promise<boolean>;
  }> };
  persistedFp: { current: Map<string, string> };
  prefillFromCache: (id: string) => void;
  proc: ThreadSelectionProcessState;
  residencyRef: { current: TranscriptResidencyTracker };
  revealNonce: { current: number };
  selectionRevision: { current: number };
  sess: {
      currentId: string | null;
    currentIdRef: { current: string | null };
    pinned: ThreadSummary[];
    groups: WorkspaceGroup[];
    setCurrentId: (id: string) => void;
    setSidebarOpen: (open: boolean) => void;
    setPanelOpen: (open: boolean) => void;
    refreshSubagents: (threadId: string) => Promise<unknown>;
    refreshThreads: () => Promise<WorkspaceGroup[] | null>;
  };
  setKanbanProject: (threadId: string | null) => void;
  setRevealRequest: (request: { threadId: string; nonce: number } | null) => void;
  sideSessionRef: { current: { closeSide: (reason: string) => void } };
  store: ThreadStore;
  subWindow: { current: SubscriptionWindow };
  syncMetaIndex: () => void;
  syncPlanRef: { current: Map<string, { action: SyncAction; epoch: number }> };
  syncWatchdogs: { current: Map<string, Watchdog> };
  toppedUp: { current: Set<string> };
  tr: TranslateFn;
  /** 从 `thread/listAll` 的列表里读回某会话的权限模式（`App.tsx` 的同名模块函数）。 */
  modeForThread: (
    groups: WorkspaceGroup[],
    pinned: ThreadSummary[],
    id: string,
  ) => ThreadMode | null;
  trace: { controller: { close: () => void } };
  warm: { current: Set<string> };
  /** 选中已有会话时退出新建草稿态（可选，省略时等同无草稿）。 */
  onClearDraft?: () => void;
}

export interface ThreadSelection {
  selectThread: (
    id: string,
    opts?: {
      forceResume?: boolean;
      reveal?: boolean;
      prefetched?: PrefetchedTail;
    },
  ) => Promise<SelectPath>;
  loadOlderItems: (id: string) => Promise<void>;
  readTailIntoView: (id: string, target: Session, limit: number) => Promise<void>;
  ensureRuntimeActive: (id: string) => Promise<boolean>;
  /** `App` 的连接生命周期与重连重置共用这些引用，原样透出即可。 */
  warmRef: { current: Set<string> };
  inFlightResumeRef: { current: Set<string> };
  pendingResumesRef: { current: Map<string, {
    token: string;
    client: RpcClient;
    historyReady: () => void;
    activation: Promise<boolean>;
  }> };
  selectionRevisionRef: { current: number };
  syncWatchdogsRef: { current: Map<string, Watchdog> };
  /**
   * 重连换槽时清空内存态（配对成功路径）。
   *
   * 只清「本 hook 拥有的在途跟踪」：正文缓存、指纹与 plan 的清理归调用方
   * （它们各有自己的 reset 语义）。看门狗必须 stop 再清，否则 15s 后它们会
   * 对着一个已经重置的 store 报失败（设计 §6 不变量 5）。
   */
  resetSelectionState: () => void;
}

export function useThreadSelection(deps: ThreadSelectionDeps): ThreadSelection {
  const {
    activeSlotRef, adoptReadItems, bumpNavRev, cacheMetaRef, cachedAt,
    captureTranscriptRef, clientRef, confirmedHistory,
    evictIdleTranscripts, evictedTranscripts, failSync,
    flushContent, getContentStore, inFlightResume, isEvictedAndEmpty, isMobile,
    kanbanProject, markThreadRead, pendingResumes, persistedFp, prefillFromCache,
    proc, residencyRef, revealNonce, selectionRevision, sess, setKanbanProject,
    setRevealRequest, sideSessionRef, store, subWindow, syncMetaIndex,
    modeForThread, syncPlanRef, syncWatchdogs, toppedUp, tr, trace, warm,
    onClearDraft,
  } = deps;

  const selectThread = async (
    id: string,
    opts?: {
      forceResume?: boolean;
      reveal?: boolean;
      /**
       * 握手阶段提前发出的那次 `thread/readItems`（spec §3.1 阶段 3）。
       *
       * 只在这一条会话上生效：`threadId` 不符时一律忽略，按常规路径重读，免得
       * 等一条不相干的读、把本该显示的会话拖成空白。
       */
      prefetched?: PrefetchedTail;
    },
  ): Promise<SelectPath> => {
    // 切会话 = 离开看板。看板是项目级视图、不持有任何会话状态，关掉它不丢数据；
    // 而"点了会话却停在看板上"会让用户以为点击没生效。
    // 放在这个唯一入口而不是侧栏每个点击处：旁支切换、搜索跳转、看板卡片跳转
    // 都复用 `selectThread`，不会漏掉某条路径。
    if (kanbanProject !== null) setKanbanProject(null);
    // 草稿态没有真实当前会话（`prevId === null`）：选中已有会话必须显式退出草稿，
    // 否则草稿会盖在刚选中的会话上。
    onClearDraft?.();
    const prevId = store.currentId;
    if (prevId !== id) {
      selectionRevision.current += 1;
    }
    if (prevId !== id) captureTranscriptRef.current?.();
    // 只有**换了会话**才清附属视图：清空是为了「别把 A 的数据画在 B 上」，
    // 会话没变时（重连重放、点已选中的那一行）不存在错配，清掉纯属打断用户。
    const changed = prevId !== null && prevId !== id;
    // 切会话的同步收尾全部合入一次 `store.batch`：`select` 清未读/改选中、
    // `evictIdleTranscripts` 里的 `resetPagination` 等写入合并成一次通知，配合
    // React 自动批处理把单次切换的渲染压到 1-2 次（这段话以上没有 `return`/
    // 顶层 `await`，同步执行段可以整体包住）。
    store.batch(() => {
      store.select(id);
      // 记为最近使用：LRU 淘汰据此决定谁先被回收。
      residencyRef.current.touch(id);
      // 把「已读」上报给服务端：`store.select` 只清了本地蓝点，服务端水位不知道。
      // 不上报的话，下一次 `thread/listAll`（或重连后的 `seed`）会按旧水位把蓝点
      // 重新算回来；另一端也永远收不到 `thread/readStateChanged`，会一直亮着——
      // 那正是用户报的「手机读过、电脑仍亮」。不 await、失败即忽略：已读是一次
      // 幂等收敛，掉一次只会让蓝点多留一会儿，不该阻塞切会话。
      markThreadRead(id);
      sess.setCurrentId(id);
      // 只有调用点声明「这次是用户从侧栏外部导航过来」时才揭示：见函数上方注释。
      if (opts?.reveal === true) {
        revealNonce.current += 1;
        setRevealRequest({ threadId: id, nonce: revealNonce.current });
      }
      // 记到最后看的那条：下次冷启动据此复位（服务端列表仍是否存在的裁决者）。
      writeSelectedThread(localStorage, id);
      // 冷会话先拿缓存内容垫上（有则显示、无则空），随后 resume/readItems 覆盖。
      // 判据是 warm 与在途 resume，与「是否有缓存」无关：预填**不**置 warm，所以
      // 这里不会因为命中缓存而跳过 resume。这里刻意放在下方的早退分支（running
      // 会话走 readItems 而非 resume）之前——那条路径同样要先垫上缓存。
      if (!warm.current.has(id) && !inFlightResume.current.has(id))
        prefillFromCache(id);
      // 切走即把上一条会话的在途内容落盘（切回时预填的就是它）。
      if (prevId && prevId !== id) void flushContent(prevId);
      // 摘要：当前会话与刚切走的那条都豁免（后者可能还有落盘在途）。
      evictIdleTranscripts(prevId ? [id, prevId] : [id]);
      // 用户显式换会话 = 一次真实导航：退出并销毁当前旁问，递增导航代数，迟到的
      // `side/open` 回包不得再把用户拽回已离开的旁问（spec §6.1）。
      sideSessionRef.current.closeSide("session-switch");
      bumpNavRev();
      // 手机端选中会话即收起抽屉，把宽度让回聊天区。
      if (isMobile) sess.setSidebarOpen(false);
      if (changed) {
        // 换会话 = 换视图：轨迹的选中、watch 与草稿之外的一切都随之作废。
        // 先失效再收栏，任何在途回包都不会落进新会话的视图。
        trace.controller.close();
        sess.setPanelOpen(false);
      }
      // 换会话的落盘（`store.select` 与各 `setX`）已由本 batch 合并通知；
      // `sess.setPanelOpen` 是 `useState` setter。故无需全局 `force`。
      // 该对话的子 agent 列表:重进对话时重新拉取,免得依赖"通知一定到过"。
      // 冷会话（尚未 warm、也无在途 resume）在 `thread/resume` 之前服务端并不认识
      // 这条线程，此刻必被 `-32011` 拒；跳过这次无效请求，resume 成功后由下方再发
      // 一次（line ~811）。热会话、正在 resume、或非远端只读尾部/运行中会话仍
      // 立即刷新。
      const coldResume =
        !isRemoteClient() &&
        !warm.current.has(id) &&
        !inFlightResume.current.has(id) &&
        !(store.peek(id)?.status === "running" || store.peek(id)?.status === "awaiting_approval");
      if (!coldResume) void sess.refreshSubagents(id);
      // 该对话的后台进程:重进对话时重新拉取。
      void proc.refreshProcesses(id);
      if (changed) {
        // 切对话即关闭详情:详情属于特定进程,留着会指向别的对话的运行结果。
        proc.setOpenProcessId(null);
        proc.setProcessOutput(null);
      }
    });
    // 服务端对本次会话的裁决（spec §4.2）。注意 plan 以 threadId 为键直接查：
    // 被删除的会话不会出现在 listAll 里，靠 summary 反查必然查不到它的 `drop`。
    // `noneNeedsCatchUp`：裁决为 none 的缓存会话仍**可能落后于服务端尾部**——
    // none 只表示「缓存不必作废」，不是「已是最新」（spec §4.2）。锁住这一点后
    // 由下方的只读 readItems 补齐（不打断在途回合），否则会永远停在缓存尾部。
    let noneNeedsCatchUp = false;
    if (isRemoteClient()) {
      const planEntry = syncPlanRef.current.get(id);
      const cached = cacheMetaRef.current.get(id) ?? null;
      // 这条会话的正文刚被 LRU 回收过（见 `evictIdleTranscripts`）。它内存里是空的，
      // 但盘上有完整快照；此时**不能**把缓存游标当成续读起点——锚点之前的历史已经
      // 不在内存里，差量读补不回那段缺口，界面会只剩缓存之后的新帧。
      const wasEvicted = isEvictedAndEmpty(id);
      const view = store.peek(id);
      if (view) {
        const summary =
          sess.pinned.find((t) => t.thread_id === id) ??
          sess.groups
            .flatMap((g) => g.threads)
            .find((t) => t.thread_id === id) ??
          null;
        // 先取服务端裁决（plan 覆盖该会话时以它为准，否则按 listAll 版本兜底）。
        const resolved =
          planEntry?.action ??
          resolveSyncPlan({ plan: syncPlanRef.current, summary, cached });
      // 第二阶段（spec §3.2）删掉了这里唯一的客户端例外：过去「缓存被裁过 ⇒ 即使
        // 服务端正确判 none 也强升 full」。那条规则让每个长会话的冷开都要整段重放，
        // 正是本阶段要消除的最大开销。头部的缺口改由分页承载——缓存尾部直接渲染，
        // 缺的头在下方按 `hasOlder` + `beforeItemId` 按需补（见 `loadOlderItems`）。
        // 故裁决重新只回答一个问题：缓存内容是否仍属于服务端当前世代。
        const action: SyncAction = resolved;
        // 把缓存条目的已知世代先记为本地已知世代：否则本会话首见时
        // `session.contentEpoch` 仍是 null，`full`（世代已变）会被 adoptEpoch
        // 当作"首见"只记录、不作废，幽灵内容留在屏上（spec §4.2）。
        // 老条目缺 `contentEpoch`（未知）时不播种 ⇒ 保持 null ⇒ 只记录不作废，
        // 「缺字段=保守」且不误删内容。
        if (
          cached?.contentEpoch != null &&
          view.session.contentEpoch === null
        ) {
          view.session.contentEpoch = cached.contentEpoch;
        }
        if (action === "drop") {
          // 会话已不存在：丢掉本地状态与缓存，回落第一条。
          store.drop(id);
          residencyRef.current.forget(id);
          evictedTranscripts.current.delete(id);
          // 会话已删：它名下若还有在途回放的看门狗，必须一并停机，防定时器泄漏。
          syncWatchdogs.current.get(id)?.stop();
          syncWatchdogs.current.delete(id);
          cacheMetaRef.current.delete(id);
          void getContentStore().delete(id);
          cachedAt.current.delete(id);
          persistedFp.current.delete(id);   // store.peek 已为 undefined，
                                            // flushContent 会提前返回，不会自己清
          syncMetaIndex();                  // 同上：flushContent 不会替它清索引
          if (sess.currentIdRef.current === id) {
            const first =
              sess.pinned[0] ?? sess.groups.flatMap((g) => g.threads)[0];
            if (first) return selectThread(first.thread_id);
            return "empty";
          }
          return "unknown";
        }
        const epoch = planEntry?.epoch ?? summary?.content_epoch ?? 0;
        if (action === "none" && cached && !wasEvicted) {
          // 缓存有效：不必整段重放，但**不表示已是最新**——用户手上的内容很可能
          // 落后于服务端尾部（两端并存的常态，spec §4.2/§7.2）。置 `warm` 让下方
          // 的 resume 守卫接管，同时**置位补齐标记**：下方会为它做一次只读
          // `thread/readItems`（不打断任何在途回合），把落后的尾部补回来。
          // 注意这一支只在 `wasEvicted === false` 时进来：被回收过的会话内存里
          // 是空的，沿用缓存游标发差量读会留下「锚点之前的缺口」。
          view.session.adoptEpoch(epoch, cached.lastServerItemId);
          warm.current.add(id);
          noneNeedsCatchUp = true;
          // 被裁过的缓存：头部本来就不在盘上。把这一事实投影成分页态，冷开即可
          // 显示「加载更早消息」并按需补头（spec §3.2 第 2 点）。游标必须是
          // **服务端** id，故取 `firstServerItemId()`（跳过 notice/reasoning/local-*）
          // 而不是首条 item——那段可能正是本地伪项。README:在 adoptEpoch 之后取，
          // 这样 `lastServerItemId` 已经是缓存锚点。
          if (cached.trimmed) {
            // 走 `mutateThread` 而不是裸写：重新选中**同一条**已热会话时，
            // 上面的 `store.select` 会因为 id 没变而一条通知都不发，裸写就永远
            // 画不到屏上。这里本来就需要一次通知。
            store.mutateThread(id, (v2) => {
              v2.hasOlder = true;
              v2.oldestItemId = v2.session.firstServerItemId();
            });
          }
        } else {
          // full：按世代作废。epoch 取服务端的权威值（0 仅表示"未知"，用于触发作废）。
          view.session.adoptEpoch(epoch, null);
          // 内容整段作废 ⇒ 分页游标也失效：留着旧游标会去翻一段已不存在的历史。
          // `forceResume`（stale_context）同样走这里，符合 spec §3.3 第 3 点。
          store.resetPagination(id);
        }
      }
    }
    // **看**一个运行中的会话绝不走 `thread/resume`：resume 会先中断在跑的
    // turn（服务端 `interrupt_and_wait_for_persist`），而「点开看一眼」是纯
    // 被动动作，不该有把别人打断的副作用。改用只读的 `thread/readItems` 补齐
    // 内容，之后靠既有的通知流继续跟新。这对桌面端同样成立——桌面端过去没有
    // 这层保护（它被 `isRemoteClient()` 关在远端分支里），于是点开一张正在跑
    // 的看板卡就会把它打断。
    const curView = store.peek(id);
    const running =
      curView?.status === "running" || curView?.status === "awaiting_approval";

    // Remote-only (S2): keep this thread in the warm subscription window.
    // Desktop (stdio) never subscribes: its single client receives everything.
    //
    // `forceResume`（stale_context 重同步）：锚点失效意味着服务端内容已整段变化，
    // 必须走**全量** resume 重新对账。此前的 warm / 订阅窗口 / running 三道早退都会
    // 让 resume 永不发生（当前会话必在订阅窗口内），故置位时全部跳过（spec §7.3）。
    if (isRemoteClient()) {
      const inWindow = subWindow.current.has(id);
      const win = subWindow.current.touch(id);
      const c0 = clientRef.current;
      // 握手的首屏预取已经为这条会话发过一次读（`mode: "tail" | "after"`）。下面
      // 几条补齐分支若各自再发一遍，重连就会把「每连接一次」变成两三次，故先
      // 记下来供各分支复用。只认同一条会话：换了目标就是在补另一条。
      const prefetchedHere: PrefetchedTail | undefined =
        opts?.prefetched && opts.prefetched.threadId === id
          ? opts.prefetched
          : undefined;
      // 预取已经被上面的补齐分支收下（`catchingUp` / `silentTopUp`）：下面的
      // warm 早退别再收第二遍——同一条回包落地两次虽然幂等，但会让「谁负责这条
      // 读」变成两处，日后改一处必然漏另一处。
      let prefetchConsumed = false;
      if (c0) {
        void c0.request("thread/subscribe", { threadIds: win }).catch(() => {});
        // 冷+在跑（原逻辑）：内容确定要被替换，收紧门槛。
        const catchingUp = !inWindow && running && !opts?.forceResume;
        // plan 判 none 的缓存会话：服务端已判缓存有效（spec §4.2），落后是正常
        // 并存形状（§7.2）——故补齐是**静默**的，不挂「正在同步」也不拦发送，
        // 但仍要补一次尾部，否则用户永远停在缓存尾部却以为内容是最新的。
        // 每连接每会话只补一次：`toppedUp` 在 `connect()` 建新客户端时清空，故任何
        // 一次重连都会重补；`forceResume` 例外（那是 stale_context 触发的全量重放，
        // 另行会发 `thread/resume`，再补一次只读 `readItems` 是多余的）。
        const silentTopUp =
          noneNeedsCatchUp &&
          !catchingUp &&
          !toppedUp.current.has(id) &&
          !opts?.forceResume;
        if (silentTopUp) toppedUp.current.add(id);
        if (catchingUp || silentTopUp) {
          const after = store.peek(id)?.session.lastServerItemId ?? null;
          // 对账开始：内容随时可能是旧的，UI 与发送门槛据此收紧（spec §5.1）。
          if (curView && !silentTopUp) store.setSyncState(id, "syncing");
          // 握手已经为**这条会话**发过一次读（首屏预取）：静默补齐是对同一件事
          // 的第二遍，复用它即可。重复一遍不会错（`upsertItems` 幂等），但重连
          // 路径会把每连接的补齐读从一条变成两条——`toppedUp` 的「每连接一次」
          // 契约就名存实亡了。只认同一条会话：换了目标就是在补另一条。
          const reusedTopUp = prefetchedHere;
          // 复用预取的**尾部**读时，分页必须按它重建（尾部窗口给的是权威边界）；
          // 差量读则与下面的 `after` 判定同口径。
          const reuseMode = reusedTopUp?.mode;
          if (reusedTopUp) prefetchConsumed = true;
          void (async () => {
            let failed: unknown = null;
            try {
              const r = await (reusedTopUp
                ? reusedTopUp.promise
                : c0.request<ReadItemsResponse>(
                    "thread/readItems",
                    // 这个分支只在 `isRemoteClient()` 内（见上方 `if`），故一律带
                    // `compactToolCalls`：首屏补差量时大 toolCall 只回摘要。
                    after
                      ? {
                          threadId: id,
                          afterItemId: after,
                          limit: REMOTE_HISTORY_LIMITS.initialSize,
                          compactToolCalls: true,
                        }
                      : {
                          threadId: id,
                          limit: REMOTE_HISTORY_LIMITS.initialSize,
                          compactToolCalls: true,
                        },
                  ));
              if (store.peek(id)) {
                store.mutateThread(id, (v) => {
                  v.session.upsertItems(r.items);
                  // 远端的补齐读一律有界（`initialSize`）。`after` 正常命中时服务端只
                  // 回增量，分页状态不动；否则 `after` 缺失或锚点失效退化成了尾部
                  // 窗口，`v.hasOlder`/`v.oldestItemId` 必须按这次回包重建，否则用户
                  // 拿到一段被截断的尾部却翻不到更早的历史。
                  if (reuseMode === "tail" || !after || r.hasOlder === true) {
                    const pg = derivePaginationFromRead(r, v.session.firstServerItemId());
                    v.hasOlder = pg.hasOlder;
                    v.oldestItemId = pg.oldestItemId;
                  }
                  // 这条路径上不会有 live 用量通知（会话在跑、只读补齐、不 resume）：
                  // 不垫上服务端回传的上一轮快照，`/usage` 就永远显示「没有用量」。
                  v.session.adoptPersistedUsage(wireUsageToUsage(r.usage));
                  // 累计值同理：它是会话历史之和，只从服务端来，本地无从推导。
                  v.session.adoptPersistedTotals(wireTotalsToTotals(r.totals));
                  // 只读路径不会有 live subagent 用量通知：用回包里的汇总垫底；
                  // 已收到 live 值时 `Session` 会自行拒绝覆盖。
                  v.session.adoptPersistedSubagentTotals(
                    wireSubagentTotalsToTotals(r.subagentTotals),
                  );
                  // 每回合耗时：只读补齐读不 resume，不 adopt 的话耗时就永远是空的。
                  // 老服务端与空会话不带该键（`null`），保持现有状态。
                  const timings = wireTurnTimingsToTurnTimings(r.turnTimings);
                  if (timings !== null) v.session.adoptTurnTimings(timings);
                });
              }
            } catch (e) {
              // 补齐是附加能力：读失败就保留已有内容。但要记下来——否则下面那个
              // `finally` 会把它当成「已对账」，用户看到的是「既不加载也不报错」。
              failed = e;
            } finally {
              // 无论成败都必须收敛，否则用户会永久卡在"正在同步"（spec §11 风险 3）。
              if (store.peek(id)) {
                if (!silentTopUp) {
                  if (failed === null) {
                    store.setSyncState(id, "synced");
                    // 该会话已与服务端对过账：去掉"这是缓存"的标注（spec §5.3）。
                    // 静默补齐保留标注：内容仍源自缓存，离线时理应继续标注（§5.3）。
                    cachedAt.current.delete(id);
                  } else if ((store.peek(id)?.session.items.length ?? 0) === 0) {
                    // 没补到任何内容又失败了：这才是真的没东西可看。
                    // 有内容时不打扰——用户手上至少不是一片空白。
                    store.setSyncState(id, "failed", formatError(failed));
                  } else {
                    // 有内容但补齐失败：既不显示失败占位（有内容不打扰），也不能
                    // 说「已对账」。取 synced 是为了不让发送被永久拦住——内容已经
                    // 能看，用户发送是合理的。
                    store.setSyncState(id, "synced");
                  }
                }
              }
            }
          })();
        }
      }
      // Already warm, or caught up via readItems above → view-only swap.
      // `forceResume` 例外：全量重同步必须落到下面的 resume 分支（spec §7.3）。
      if ((inWindow || running) && !opts?.forceResume) {
        // 预取的是这条会话、而它已经在订阅窗口里：这条读就是它「落后于服务端
        // 尾部」的那一截（`noneNeedsCatchUp` 的缓存会话，或一条差量）。过去这里
        // 直接早退、由上面的静默补齐另发一条，等于同一次补齐打两遍线。现在把
        // 预取的结果收下，不再等第二条。
        if (prefetchedHere && curView && !prefetchConsumed) {
          void prefetchedHere.promise
            .then((r) => {
              // 期间切了会话/换了连接：这条结果不再属于当前视图。
              if (store.peek(id) !== curView || clientRef.current !== c0) return;
              adoptReadItems(id, curView, prefetchedHere.mode, r);
              cachedAt.current.delete(id);
              store.setSyncState(id, "synced");
            })
            // 预取失败：保留缓存内容，交给下一次重连或用户手动重试。不在这里
            // 翻成失败态——有内容时不该打扰（与所有补齐分支同口径）。
            .catch(() => {});
        }
        return running ? "running_read" : noneNeedsCatchUp ? "cache_none" : "warm";
      }

      // 第二阶段（spec §3.3）：冷开一个远端会话**不再 resume**。resume 会在服务端
      // 建出完整 agent 运行环境（系统提示词、工具、MCP、工作区）并把整条长历史切片
      // 回放——用户只是想看一眼最近几条消息，却要等完整初始化 + 全量中继传输。
      // 改为只读尾部：一条有界的 `thread/readItems({ limit })`，零运行环境开销；
      // 运行环境留到用户真正要发消息/看子任务时再轻量激活（`ensureRuntimeActive`）。
      //
      // 只有**真正冷**的会话走这里：命中缓存（`none`）的会话上方已置 warm 并做过
      // 静默尾部补齐，不能再被这里当成冷开——那会用一次范围受限的尾部读覆盖掉
      // 缓存已经渲染好的内容与其 `hasOlder`（裁剪缓存的头部缺口就丢了）。
      // `forceResume` 例外：它必须重新读一次尾部（spec §3.3 第 3 点）。
      //
      // 块 A 已为 full/forceResume 做过 adoptEpoch + resetPagination，这里只补内容。
      const tailClient = clientRef.current;
      if (tailClient && (!warm.current.has(id) || opts?.forceResume)) {
        const v = store.view(id);
        const slot = activeSlotRef.current;
        store.setSyncState(id, "syncing");

        // 停掉该会话可能残留的旧看门狗，避免旧计时器误伤本次冷开。
        syncWatchdogs.current.get(id)?.stop();
        let settled = false;
        const currentAttempt = () =>
          !settled &&
          clientRef.current === tailClient &&
          store.peek(id) === v &&
          activeSlotRef.current === slot;
        const clearWatchdog = (wd: Watchdog) => {
          wd.stop();
          if (syncWatchdogs.current.get(id) === wd) {
            syncWatchdogs.current.delete(id);
          }
        };
        const watchdog = createWatchdog(SYNC_IDLE_TIMEOUT_MS, () => {
          if (!currentAttempt()) return;
          settled = true;
          clearWatchdog(watchdog);
          if (v.session.items.length === 0) {
            failSync(id, tr("app.loadTimeout"));
          } else {
            store.setSyncState(id, "synced");
          }
        });
        syncWatchdogs.current.set(id, watchdog);
        store.setSyncState(id, "syncing");
        // 握手时已经提前发出过一次读（spec §3.1 阶段 3）：复用那个**在途**
        // promise，不顺着 `listAll` 重发一遍。这是首屏省掉一个中继 RTT 的全部
        // 意义所在——**无论**它是否已在早落地分支里装过内容都要复用：早落地只
        // 负责「列表还没回来就先画出来」，`warm`/`confirmedHistory`/落盘这些
        // 对账后的记账仍由这里统一完成，重发则是纯浪费。
        //
        // 只认 `threadId` 相符的那条：目标被删/用户换了会话时，等一条不相干的
        // 读会把本该显示的会话拖成空白。
        const reused = prefetchedHere;
        // 预取读的形态决定分页口径（差量不该重建分页）；这里现发的读恒为尾部。
        const readMode: "tail" | "after" = reused ? reused.mode : "tail";
        void (async () => {
          try {
            const r = await (reused
              ? reused.promise
              : tailClient.request<ReadItemsResponse>("thread/readItems", {
                  threadId: id,
                  limit: REMOTE_HISTORY_LIMITS.initialSize,
                  // 手机端冷开首屏：这一条是省流量的主战场。
                  compactToolCalls: true,
                }));
            // 快照校验：切了客户端、会话被换掉或删掉、已换到别的槽位、或已超时 ⇒ 丢弃。
            if (!currentAttempt()) return;
            settled = true;
            clearWatchdog(watchdog);
            adoptReadItems(id, v, readMode, r);
            cachedAt.current.delete(id);
            confirmedHistory.current.add(v.session);
            warm.current.add(id);
            // 完整尾部读已把内存与盘上内容对齐：这条会话不再处于「被回收」状态。
            evictedTranscripts.current.delete(id);
            // 当服务端明确告知没有更早历史时，本次尾部读就是权威快照：若会话已在
            // 服务端被清空（items 为空），`authoritative: true` 会清掉本地残留缓存。
            const authoritative = !(v.hasOlder === true);
            // 收尾的两笔状态一起写：分两次通知会让首屏多渲染一遍。
            store.mutateThread(id, (view) => {
              view.syncState = "synced";
              // 只读态：服务端可能没有这条会话的内存 agent。但若会话正在跑/待审批，
              // 服务端必然已持有它（否则无从运行），故记 active——这样 `send()` 不会
              // 去清掉一条合法设置的 activationError，也不会白发一次 skipHistory。
              view.runtimeState = running ? "active" : "cold";
            });
            void flushContent(id, { authoritative });
          } catch (e) {
            if (!currentAttempt()) return;
            settled = true;
            clearWatchdog(watchdog);
            // 失败态与 resume 路径同口径：有内容不打扰（保留已渲染的缓存/实时尾巴），
            // 一片空白才显示失败占位，并给用户一个重试入口。
            if (v.session.items.length === 0) {
              failSync(id, formatError(e));
            } else {
              store.setSyncState(id, "synced");
            }
          }
        })();
        return "readonly_tail";
      }
    }
    if (running && !isRemoteClient()) {
      // A concurrent full read must not reset the resume's replay-id collector.
      if (inFlightResume.current.has(id)) return "running_read";
      // 桌面端同样成立：**看**一个运行中的会话绝不走 `thread/resume`（resume 会先
      // 中断在跑的 turn），改用只读的 `thread/readItems` 补齐内容。
      // 快照仅是提示；首次确认必须取全量，不能把先到的 live tail 当成完整历史。
      // （远端 running 已在上面的远端分支内处理并早退；唯一走到这里的远端情形是
      // `forceResume`——那是 stale_context 触发的全量重放，必须落到 resume。）
      const c0 = clientRef.current;
      if (c0) {
        // A bounded snapshot may contain only the tail: an incremental cursor
        // would permanently skip its missing head. Keep this read-only (no resume).
        const target = store.peek(id)?.session;
        const slot = activeSlotRef.current;
        const fullSnapshot = !target || !confirmedHistory.current.has(target) ||
          cacheMetaRef.current.get(id)?.trimmed === true;
        const after = fullSnapshot ? null : target?.lastServerItemId ?? null;
        void (async () => {
          try {
            const r = await c0.request<{
              items: Item[];
              usage?: WireUsage | null;
              totals?: WireTotals | null;
              subagentTotals?: WireSubagentTotals | null;
              turnTimings?: WireTurnTiming[] | null;
            }>(
              "thread/readItems",
              after ? { threadId: id, afterItemId: after } : { threadId: id },
            );
            const v = store.peek(id);
            if (v && v.session === target && clientRef.current === c0 && activeSlotRef.current === slot &&
                !inFlightResume.current.has(id)) {
              confirmedHistory.current.add(v.session);
              evictedTranscripts.current.delete(id);
              store.mutateThread(id, (view) => {
                if (fullSnapshot) {
                  // Re-establish server order without deleting live items that
                  // arrived while the read-only snapshot was in flight.
                  view.session.beginReplay();
                  view.session.apply({ method: "items/completed", params: { thread_id: id, items: r.items } });
                  view.session.endReplay();
                } else view.session.upsertItems(r.items);
                // 同远端分支：这是运行中会话唯一的数据来源。
                view.session.adoptPersistedUsage(wireUsageToUsage(r.usage));
                view.session.adoptPersistedTotals(wireTotalsToTotals(r.totals));
                // 只读路径不会有 live subagent 用量通知：用回包里的汇总垫底；
                // 已收到 live 值时 `Session` 会自行拒绝覆盖。
                view.session.adoptPersistedSubagentTotals(
                  wireSubagentTotalsToTotals(r.subagentTotals),
                );
                // 同远端分支：运行中会话的只读快照是耗时历史的唯一来源。
                const timings = wireTurnTimingsToTurnTimings(r.turnTimings);
                if (timings !== null) view.session.adoptTurnTimings(timings);
              });
            }
          } catch {
            // 补齐是附加能力:读失败就保留已有内容,不改动会话状态。
          }
        })();
      }
      return "running_read";
    }
    if (
      (warm.current.has(id) || inFlightResume.current.has(id)) &&
      !opts?.forceResume
    ) {
      // warm → 只切视图。其中 plan 判 `none` 的缓存会话单独记成 `cache_none`：
      // 那正是快路径命中的样本，与「本来就在订阅窗口里」的 warm 不是一回事。
      return noneNeedsCatchUp ? "cache_none" : "warm";
    }
    const c = clientRef.current;
    if (!c) return "unknown";
    const slot = activeSlotRef.current;
    const localPreparation = !isRemoteClient() && usesLocalPaths(slot);
    const coldView = store.view(id);
    // 原语义：重置激活错误；只有它本来就非空时才顺带清 `lastError`（业务错误
    // 与激活失败无关，不能被这次冷开顺手抹掉）。注意这里必须用真值判断：
    // `ThreadStore.create()` 不初始化 `activationError`，新会话上它是
    // `undefined`，写成 `!== null` 会让每次冷开都误清一条无关的业务错误。
    if (coldView.activationError || coldView.activationErrorKind) {
      store.mutateThread(id, (view) => {
        view.session.lastError = null;
        view.activationError = null;
        view.activationErrorKind = null;
      });
    }
    inFlightResume.current.add(id);
    // Preparing the project is not replaying history. Start the history idle
    // budget only when the resume request actually leaves this client.
    let watchdog: Watchdog | undefined;
    let replayStarted = false;
    const replaySession = coldView.session;
    // A correlation token is not a credential. Older WebViews may lack randomUUID.
    let token: string;
    try { token = globalThis.crypto?.randomUUID?.() ?? ""; } catch { token = ""; }
    if (!token) token = `history-${Date.now()}-${Math.random().toString(16).slice(2)}`;
    let releaseHistory: () => void = () => {};
    const historyReady = new Promise<void>((resolve) => { releaseHistory = resolve; });
    let reconciled = false;
    let authoritative = false;
    const currentAttempt = () => clientRef.current === c &&
      store.peek(id)?.session === replaySession &&
      pendingResumes.current.get(id)?.token === token;
    // 失败句子的**动作提示只在这里写一次**：运行环境激活失败后没有就地重试的
    // 控件（通知条与 `retryCurrentActivation` 已随托管控制面删除），用户能做的
    // 只有重新选一次会话。`reason` 因此只描述事实，不再自带「请重试准备」这类
    // 指向已删除操作的措辞。
    const activationFailed = (reason: string, kind: ActivationErrorKind | null = null) => {
      if (!currentAttempt()) return;
      store.mutateThread(id, (view) => {
        view.activationError = reason;
        view.activationErrorKind = kind;
        view.session.lastError = formatActivationError(tr, reason, kind);
      });
      warm.current.delete(id);
    };
    const finishHistory = (confirmed = false) => {
      if (!replayStarted || reconciled || !currentAttempt()) return;
      reconciled = true;
      confirmedHistory.current.add(replaySession);
      watchdog?.stop();
      const replayed = replaySession.endReplay();
      // A correlated completion explicitly confirms even an empty transcript.
      // Legacy servers without that signal keep the no-frames safety guard.
      authoritative = replayed !== null && (confirmed || replayed.size > 0);
      if (authoritative && replayed !== null) replaySession.dropStale(replayed);
      store.setSyncState(id, "synced");
      cachedAt.current.delete(id);
      void flushContent(id, { authoritative });
      releaseHistory();
    };
    // Defer execution one microtask so even a synchronous transport reply sees
    // its barrier registered. The promise always resolves: background failures
    // are rendered below, never left as unhandled rejections.
    const activation = Promise.resolve().then(async (): Promise<boolean> => {
      try {
        if (!currentAttempt()) return false;
        store.setSyncState(id, "syncing");
        replayStarted = true;
        replaySession.beginReplay();
        watchdog = createWatchdog(SYNC_IDLE_TIMEOUT_MS, () => {
          if (currentAttempt()) failSync(id, tr("app.loadTimeout"));
        });
        syncWatchdogs.current.set(id, watchdog);
        const resumed = await c.request<ThreadResumeResult>("thread/resume", {
          threadId: id,
          ...(!isRemoteClient() ? { historyFirst: true, historyToken: token } : {}),
        });
        finishHistory();
        if (clientRef.current !== c || pendingResumes.current.get(id)?.token !== token) return false;
        // 删除竞态:resume 在途时用户可能已删掉该冷 thread,此时不能再把它
        // 加回 warm(会复活已删 id)。peek 不创建视图,仅判断是否仍存在。
        const view = store.peek(id);
        if (!view || view.session !== replaySession) return false;
        warm.current.add(id);
        // 全量 resume 已重建正文（含盘上快照），「被回收」标记到此失效。
        evictedTranscripts.current.delete(id);
        // 每回合耗时随 resume 响应回来（规格 §1.1 目标 3：冷开/回收后重开也要
        // 有准确耗时）。老服务端不带该键 ⇒ `null`，保持通知流攒下的状态不动。
        const resumedTimings = wireTurnTimingsToTurnTimings(resumed.turnTimings);
        if (resumedTimings !== null) view.session.adoptTurnTimings(resumedTimings);
        // 子 agent 列表必须**在这里**再拉一次。
        //
        // `selectThread` 开头的那次 `refreshSubagents` 跑在 resume 之前，而服务端的
        // `agent/children/list` 先过 `require_known_thread`，`threads` 表又只在
        // resume/start 时插入——那次请求必被 `-32011` 拒，拒绝被静默吞掉。服务端
        // 现在会在 resume 里自己建守望者，所以推送链路已经通了；但推送只在列表
        // **变化**时才发生（首帧被跳过，因为同一份表已经同步返回给调用方），因此
        // 首屏这份列表仍得由客户端自己拉一次，否则右侧栏要等到下一次状态变化才
        // 有内容。现在会话已登记，这一次拿得到真表。
        void sess.refreshSubagents(id);
        // 对账完成：内容已是服务端权威，解禁发送并去掉"这是缓存"的标注（spec §5.1/§5.3）。
        store.setSyncState(id, "synced");
        cachedAt.current.delete(id);
        // 不要挪进 `if (authoritative)`：false 时仍然要落盘（那是预填内容），
        // 只是不授权删除。
        void flushContent(id, { authoritative });
        // 响应直接带权威 mode：一次请求即定,不受 listAll 快照的竞态/失败影响
        // （「手机上打开会话时 YOLO 概率性没同步过来」的修复点）。
        const fromResponse = permissionModeFromResponse(resumed);
        // effort 同样以 resume 回包为权威：服务端报的是**实际建出**的 agent 的生效
        // **值**（清过覆盖时 meta 是 null，但工厂已回落条目默认，故回包仍是实际值）。
        // 这个值是「生效值」而非「覆盖值」——无覆盖时它就等于条目默认，本字段便
        // 无法自己区分两者。控件（ModelPicker）拿清单里的条目默认与之比对折回覆盖：
        // 相等即当「无覆盖」，显示「未设置（继承 X）」，不会把默认档错误打勾。故这里
        // 如实记下服务端报告的值即可（旧服务端不带该字段时记 null）。
        store.mutateThread(id, (updated) => {
          if (fromResponse !== null) updated.mode = fromResponse;
          updated.reasoningEffort =
            typeof resumed.reasoning_effort === "string"
              ? resumed.reasoning_effort
              : null;
        });
        // listAll 只是附属兜底，不能阻塞内容同步收尾或连接握手。
        // 重连/删除后晚到的列表也不能再修改旧视图。
        void sess.refreshThreads().then((gs) => {
          if (gs !== null && clientRef.current === c && store.peek(id) === view) {
            store.setMode(id, modeForThread(gs, sess.pinned, id) ?? view.mode);
          }
        }).catch(() => {
          // 内容已成功加载；附属刷新失败不能将其标为同步失败。
        });
        return true;
      } catch (e) {
        if (clientRef.current !== c || pendingResumes.current.get(id)?.token !== token) return false;
        replaySession.endReplay();
        // A runtime failure is not a transcript failure once replay is confirmed.
        const view = store.peek(id);
        if (view?.session === replaySession) {
          if (reconciled || !replayStarted) {
            if (isThreadBusyError(e)) {
              activationFailed(tr("app.threadBusy"), "thread_busy");
            } else {
              activationFailed(
                localPreparation ? tr("app.activationFailed") : formatError(e),
              );
            }
          } else {
            failSync(id, formatError(e));
            // Disposal may reject replay before the replacement client is
            // created. Preserve the same local recovery gate even after this
            // attempt's finally removes its pending entry.
            if (localPreparation && e instanceof ConnectionError) {
              activationFailed(tr("app.activationFailed"));
            }
          }
        }
        return false;
      } finally {
        // 停机是硬要求：不停的话，一次成功的加载会被这个定时器在 15s 后
        // 反向判成失败。
        watchdog?.stop();
        // 只摘**自己这条**条目。重试路径允许「上一趟仍在途」时再发一趟
        // （`forceResume` 跳过全部早退），若无条件 `delete(id)`，先落定那趟会
        // 把后起那趟的条目删掉，后者的续命信号就此丢失、健康回放被 15s 判死。
        if (syncWatchdogs.current.get(id) === watchdog) {
          syncWatchdogs.current.delete(id);
        }
        if (pendingResumes.current.get(id)?.token === token) {
          pendingResumes.current.delete(id);
          inFlightResume.current.delete(id);
        }
      }
    });
    pendingResumes.current.set(id, {
      token, client: c,
      historyReady: () => finishHistory(true), activation,
    });
    store.setSyncState(id, "syncing");
    await Promise.race([activation, historyReady]);
    // 走到这里说明这是一次全量 resume（缓存快路径的早退都在上面）。
    return "full_resume";
  };

  /**
   * 向上翻页：补拉当前已加载历史**前面**的那一页（spec §3.4 第 2 点）。
   *
   * 与冷开尾部读取互补：尾部读只拿 `initialSize`（60）条，头部更早的历史按需
   * 用 `beforeItemId` 分页补（`pageSize` 100）。这是一次纯只读读，**绝不**建运行
   * 环境，也绝不碰 `lastServerItemId`（`prependItems` 只动头部）。
   *
   * 竞态防护就是快照三件套：发起时的 `(client, epoch, cursor)`。返回后任一变化
   * （换了连接、世代被作废、游标已被别的流程推进）都说明这一页已经不该落进当前
   * 视图——静默丢弃比错拼一段历史安全得多。
   */
  const loadOlderItems = async (id: string): Promise<void> => {
    const v = store.peek(id);
    const client = clientRef.current;
    const remote = isRemoteClient();
    // 页长按客户端取值：远端经 relay 走 `REMOTE_HISTORY_LIMITS`（20/10），桌面本地
    // 仍用 `DEFAULT_LIMITS`（100/60）。桌面目前被下面的 `!remote` 早退挡在分页之外，
    // 但 `else` 分支必须留成桌面口径——否则一旦那道门被放松，桌面会静默拿到远端的
    // 小页长，正是 spec §3 非目标（"桌面行为必须不变"）要防的。
    const pageLimit = remote
      ? REMOTE_HISTORY_LIMITS.pageSize
      : DEFAULT_LIMITS.pageSize;
    const tailLimit = remote
      ? REMOTE_HISTORY_LIMITS.initialSize
      : DEFAULT_LIMITS.initialSize;
    if (!remote || !v || !client) return;
    if (!v.hasOlder || v.loadingOlder || !v.oldestItemId) return;
    const epoch = v.session.contentEpoch;
    const cursor = v.oldestItemId;
    store.mutateThread(id, (view) => {
      view.loadingOlder = true;
      view.olderError = null;
    });
    // 仍是「同一次翻页」的判据：连接、会话实例、世代、游标四者未变。
    const stillCurrent = () =>
      clientRef.current === client && store.peek(id) === v &&
      v.session.contentEpoch === epoch && v.oldestItemId === cursor;
    try {
      const r = await client.request<ReadItemsResponse>("thread/readItems", {
        threadId: id,
        beforeItemId: cursor,
        limit: pageLimit,
        // 走到这里必然 `remote`（上方早退），故一律压缩。
        compactToolCalls: true,
      });
      if (!stillCurrent()) return;
      if (r.anchorMissing) {
        // 锚点已不在服务端日志里（期间被压缩/重写）：游标作废，重置分页并按尾部
        // 重新拉一次，用户仍能继续往前翻（spec §3.4）。
        store.resetPagination(id);
        await readTailIntoView(id, v.session, tailLimit);
        return;
      }
      const added = v.session.prependItems(Array.isArray(r.items) ? r.items : []);
      const pg = derivePaginationFromRead(r, v.session.firstServerItemId());
      // 空页却仍说「还有更早」：服务端异常，若照信就会永远重发同一条空请求。
      const hasOlder =
        added === 0 && (r.items?.length ?? 0) === 0 ? false : pg.hasOlder;
      store.mutateThread(id, (view) => {
        view.hasOlder = hasOlder;
        view.oldestItemId = pg.oldestItemId;
        view.olderError = null;
      });
    } catch (e) {
      if (!stillCurrent()) return;
      store.setOlderError(id, formatError(e));
    } finally {
      // 只清**当前那个**视图的在途标记：会话被换掉时新视图有自己的状态。
      if (clientRef.current === client && store.peek(id) === v) {
        store.mutateThread(id, (view) => {
          view.loadingOlder = false;
        });
      }
    }
  };

  /**
   * 把尾部 `limit` 条读进某个视图（供 anchorMissing 重拉与冷开共用口径）。
   *
   * 只负责内容与分页元数据；调用方自己决定 `syncState` / `runtimeState`。快照
   * 判据同样在返回后复查，任何更换都丢弃。
   */
  const readTailIntoView = async (
    id: string,
    target: Session,
    limit: number,
  ): Promise<void> => {
    const client = clientRef.current;
    if (!client) return;
    const v = store.peek(id);
    if (!v || v.session !== target) return;
    const r = await client.request<ReadItemsResponse>("thread/readItems", {
      threadId: id,
      limit,
      // 桌面端与手机端共用这条函数：只有手机端经中继，才值得压缩。桌面的
      // 响应必须与加参数前逐字节一致（spec §3 非目标）。
      ...(isRemoteClient() ? { compactToolCalls: true } : {}),
    });
    if (clientRef.current !== client || store.peek(id) !== v || v.session !== target) return;
    const items = Array.isArray(r.items) ? r.items : [];
    store.mutateThread(id, (view) => {
      view.session.upsertItems(items);
      // 分页游标必须在这批条目落进 `session` **之后**再算：服务端省略
      // `oldestItemId` 时会回落到 `firstServerItemId()`，而这个回落值正是刚从
      // 本次回包 upsert 进来的第一条——先算就会拿到 null 或上一次的陈旧 id，
      // 让 `loadOlderItems` 再也发不出请求。
      const pg = derivePaginationFromRead(r, view.session.firstServerItemId());
      view.hasOlder = pg.hasOlder;
      view.oldestItemId = pg.oldestItemId;
      // 尾部只读读同样带回每回合耗时（老服务端 / 空会话缺键 ⇒ 不动现有状态）。
      const timings = wireTurnTimingsToTurnTimings(r.turnTimings);
      if (timings !== null) view.session.adoptTurnTimings(timings);
    });
  };

  /**
   * 轻量激活运行环境（spec §3.5）。
   *
   * 手机端冷开只读历史时**不**建 agent；只有用户真正要做依赖它的动作（发消息、
   * 看子任务）时才发一次 `thread/resume({ skipHistory: true })`——建环境
   * 但**跳过历史回放**，避免把已经读过的那段再传一遍。
   *
   * 返回 `true` 表示服务端现在持有这条会话的 agent，可以直接 `turn/start`。
   *
   * 并发复用走 `pendingResumes`：连点两次只发一条 resume，也顺带让 `send()` 里既有
   * 的那套等待块（提示语、保留草稿、切会话取消、就绪自动续发）原样接管。
   */
  const ensureRuntimeActive = async (id: string): Promise<boolean> => {
    if (!isRemoteClient()) return true;
    const existingView = store.peek(id);
    if (!existingView) return false;
    if (existingView.runtimeState === "active") return true;
    // 正在跑/待审批的会话，服务端必然已持有 agent（否则无从运行）；顺手记成
    // active，后续调用直接命中上面的快速路径。走 `setRuntimeState` 而不是裸写：
    // 裸写不会通知订阅者，按钮/横幅就地停在旧状态。
    if (existingView.status === "running" || existingView.status === "awaiting_approval") {
      store.setRuntimeState(id, "active");
      return true;
    }
    // 已有一次在途激活（可能是另一个调用点发起的）：复用同一个结果，不重发。
    const pending = pendingResumes.current.get(id);
    if (pending) return pending.activation;
    const c = clientRef.current;
    if (!c) return false;
    const view = existingView;
    let resolveActivation: (ok: boolean) => void = () => {};
    const activation = new Promise<boolean>((res) => { resolveActivation = res; });
    let token: string;
    try { token = globalThis.crypto?.randomUUID?.() ?? ""; } catch { token = ""; }
    if (!token) token = `activation-${Date.now()}-${Math.random().toString(16).slice(2)}`;
    // 先登记再发请求：`send()` 紧随其后读 `pendingResumes`，必须当场拿到这一条。
    // `historyReady` 是空实现——轻量激活不回放任何历史，没有「历史就绪」这回事；
    // `send()` 只用 `activation`，不碰 `historyReady`（见其等待块）。
    pendingResumes.current.set(id, {
      token, client: c,
      historyReady: () => {}, activation,
    });
    store.setRuntimeState(id, "activating", null);
    let timer: number | undefined;
    try {
      const resumed = await Promise.race([
        c.request<ThreadResumeResult>(
          "thread/resume",
          { threadId: id, skipHistory: true },
        ),
        new Promise<"timeout">((resolve) => {
          timer = window.setTimeout(() => resolve("timeout"), SYNC_IDLE_TIMEOUT_MS);
        }),
      ]);
      if (resumed === "timeout") throw new Error("timeout");
      // 期间会话被换掉/删掉/换了连接：不覆盖更新的状态，按观察到的事实作答。
      if (clientRef.current !== c || pendingResumes.current.get(id)?.token !== token) {
        resolveActivation(false);
        return false;
      }
      const now = store.peek(id);
      if (now !== view) {
        // 视图被替换：新视图自己会重算。回复 true，因为服务端此刻确实已持有它。
        resolveActivation(true);
        return true;
      }
      // 轻量激活只建运行环境、**不回放历史**（`skipHistory: true`），它不是一次
      // 对账。会话若因 LRU 被清空（或清理恰好发生在这次 resume 在途期间），
      // 置 warm 会让下次切回在 warm 早退处直接返回——既不预填缓存、也不补读，
      // 屏上就一直空着；摘掉「被回收」标记则会让远端退回缓存游标差量读，锚点
      // 之前的缺口永远补不回来。故这两件事只对「本轮连接已完成对账」的会话做。
      if (!isEvictedAndEmpty(id)) {
        warm.current.add(id);
      }
      const fromResponse = permissionModeFromResponse(resumed);
      store.mutateThread(id, (updated) => {
        updated.runtimeState = "active";
        updated.activationError = null;
        updated.activationErrorKind = null;
        if (fromResponse !== null) updated.mode = fromResponse;
        updated.reasoningEffort =
          typeof resumed.reasoning_effort === "string" ? resumed.reasoning_effort : null;
      });
      resolveActivation(true);
      return true;
    } catch (e) {
      const timedOut = e instanceof Error && e.message === "timeout";
      if (clientRef.current === c && pendingResumes.current.get(id)?.token === token) {
        const now = store.peek(id);
        // 等待期间会话开跑了（别的端启动）：服务端已持有它，不当作失败。
        if (now === view && !(now.status === "running" || now.status === "awaiting_approval")) {
          const busy = !timedOut && isThreadBusyError(e);
          store.setRuntimeState(
            id,
            "cold",
            timedOut
              ? tr("app.activationTimeout")
              : busy
                ? tr("app.threadBusy")
                : formatError(e),
            busy ? "thread_busy" : null,
          );
        } else if (now === view) {
          store.setRuntimeState(id, "active");
          resolveActivation(true);
          return true;
        }
      }
      resolveActivation(false);
      return false;
    } finally {
      window.clearTimeout(timer);
      // 只摘**自己**这条：另一趟并发的激活（token 不同）不得被本趟删掉。
      if (pendingResumes.current.get(id)?.token === token) {
        pendingResumes.current.delete(id);
      }
    }
  };


  /**
   * 配对成功后的内存重置：与 `onPaired` 里原来那段逐行等价。
   *
   * `notifyHistoryReady` / `notifySyncActivity` 是 App 里的桥接 ref，不在这里。
   */
  const resetSelectionState = useCallback((): void => {
    warm.current.clear();
    inFlightResume.current.clear();
    pendingResumes.current.clear();
    selectionRevision.current += 1;
    for (const wd of syncWatchdogs.current.values()) wd.stop();
    syncWatchdogs.current.clear();
  }, [warm, inFlightResume, pendingResumes, selectionRevision, syncWatchdogs]);

  return {
    selectThread,
    loadOlderItems,
    readTailIntoView,
    ensureRuntimeActive,
    warmRef: warm,
    inFlightResumeRef: inFlightResume,
    pendingResumesRef: pendingResumes,
    selectionRevisionRef: selectionRevision,
    syncWatchdogsRef: syncWatchdogs,
    resetSelectionState,
  };
}
