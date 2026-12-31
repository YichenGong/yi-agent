import { useCallback, useEffect, useRef, useState, type SetStateAction } from "react";
import { isRemoteClient } from "../lib/platform";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import { DESKTOP_THREAD_LIST_CACHE_KEY, writeListCache, type ThreadListCache } from "../lib/sessionCache";
import { formatError } from "../lib/errorMessage";
import { readSidebarCollapsed, writeSidebarCollapsed } from "../lib/shortcuts";
import type {
  AgentChildrenListResult,
  ListAllResponse,
  ThreadSummary,
  Workspace,
  WorkspaceGroup,
} from "../lib/protocol";
import type { RpcClient } from "../lib/rpc";
import type { SubagentRailStore } from "../lib/subagents";
import type { ThreadStore } from "../lib/threadStore";
import type { ViewAnchor } from "../lib/viewAnchor";

/** 稳定的空数组：没有该槽位数据时对外返回同一个引用，避免无谓重渲染。 */
const EMPTY_GROUPS: WorkspaceGroup[] = [];
const EMPTY_PINNED: ThreadSummary[] = [];
const EMPTY_WORKSPACES: Workspace[] = [];

/**
 * 构造 `thread/listAll` 请求参数：仅远端客户端在内存已有非空列表且持有有效
 * ETag 时才附带 `ifNoneMatch`，避免空列表命中 304 或影响桌面端本地路径。
 */
/** 列表缓存延迟落盘的等待窗口（空闲/防抖合并窗口）。 */
const LIST_CACHE_WRITE_DELAY_MS = 150;

export function buildListAllParams(
  remote: boolean,
  groups: WorkspaceGroup[],
  pinned: ThreadSummary[],
  etag: string | null,
): Record<string, unknown> {
  if (!remote || !etag) return {};
  if (groups.length === 0 && pinned.length === 0) return {};
  return { ifNoneMatch: etag };
}

/**
 * 会话关注点：会话列表（按槽位分组 + 置顶）、最近目录、侧栏抽屉、右侧详情栏的
 * 开合，以及维持这些状态所需的 ref 影子与读取器。
 *
 * 多槽位（spec §3.3）：`groupsBySlot` / `pinnedBySlot` 是权威数据，按槽位索引；
 * 对外的 `groups` / `pinned` / `workspaces` 是**当前活动槽位**的派生视图。
 * 非活动槽位的刷新只写自己的槽位，不 seed 当前 `store`、不改运行中 subagent
 * 计数，也不把列表写进本机桌面缓存。会话列表缓存只持久化 `"local"` 槽位。
 *
 * 归属是这里唯一的硬约束：分组、置顶、最近目录、栏的开合都必须答得出
 * 「这是**哪条**会话 / 哪个视图的」，故它们与 `currentId` 同属一处。`currentId`
 * 本身也由本 hook 持有并对内消费：`railRows` 用它取暂留区；对外则要供
 * `useProcessState`、diff 的归属判据 `currentIdRef`、以及 App 的会话 JSX
 * （`changeThreadModel` 的 id 等都从这里读）使用。
 *
 * **子 agent 详情不在这里**：它的选中任务、轨迹行、草稿与两阶段取消属于
 * `hooks/useSubagentTrace.ts` 的控制器。放回本 hook 就必然要在这里再存一份
 * 「当前打开的任务」，而两份状态一旦不同步，通知就会落进错误的视图。
 *
 * `rpc` 是 4a/4b 那条「取当前活动客户端」的 getter；未连接时返回 null，动作
 * **静默返回**。`getClient(slot)` 取**指定槽位**的客户端；省略时退化为 `rpc()`。
 * 列表是附属视图，断线读不到不该在对话里留一条红字，更不该漏出一个没人 catch 的
 * rejection；`refreshThreads` 另把 null 用作「未知」的返回值，调用方必须按未知
 * 处理（见它的注释）。
 */
export function useSessionState({
  rpc,
  store,
  setCurrentError,
  railStore,
  initialListCache,
  cacheLocal,
  pairingVersion,
  activeSlot: activeSlotProp = LOCAL_SLOT,
  activeSlotRef,
  getClient,
}: {
  /** 取当前活动槽位的 RPC 客户端；未连接即 null（各动作据此静默返回）。 */
  rpc: () => RpcClient | null;
  /** 会话存储：列表刷新要按全集 seed，写入缓存要读当前会话 id。 */
  store: ThreadStore;
  /** 往当前会话的 session 上写一条错误（分组写动作的失败路径）。 */
  setCurrentError: (msg: string) => void;
  /** App 的子 agent 暂留区（`refreshSubagents` 的回包落盘处），也是 `railRows` 的数据源。 */
  railStore: SubagentRailStore;
  /** 首屏列表快照；本地 desktop 与 paired remote 分键存储。 */
  initialListCache: ThreadListCache | null;
  /** Whether the active desktop host is local (remote slots must not persist). */
  cacheLocal?: () => boolean;
  /** 配对版本号；每次成功配对/重配自增。用于丢弃上一个服务端的会话列表。 */
  pairingVersion: number;
  /** 当前活动槽位（渲染影子；若给了 `activeSlotRef` 以 ref 为准）。 */
  activeSlot?: Slot;
  /** 活动槽位的 live 影子（逻辑判据一律读它）。 */
  activeSlotRef?: { current: Slot };
  /** 取指定槽位的客户端；省略时使用 `rpc()`。 */
  getClient?: (slot: Slot) => RpcClient | null;
}) {
  const [currentId, setCurrentId] = useState<string | null>(null);

  const activeSlot: Slot = activeSlotRef?.current ?? activeSlotProp ?? LOCAL_SLOT;
  const activeSlotGetterRef = useRef<() => Slot>(
    () => activeSlotRef?.current ?? activeSlotProp ?? LOCAL_SLOT,
  );
  activeSlotGetterRef.current = () =>
    activeSlotRef?.current ?? activeSlotProp ?? LOCAL_SLOT;
  const resolveActiveSlot = () => activeSlotGetterRef.current();
  const getClientRef = useRef<(slot: Slot) => RpcClient | null>(() => rpc());
  getClientRef.current = getClient ?? (() => rpc());
  const getClientForSlot = (slot: Slot): RpcClient | null =>
    getClientRef.current(slot);

  const [groupsBySlot, setGroupsBySlot] = useState<Record<Slot, WorkspaceGroup[]>>(
    () => ({ [LOCAL_SLOT]: initialListCache?.groups ?? [] }),
  );
  const [pinnedBySlot, setPinnedBySlot] = useState<Record<Slot, ThreadSummary[]>>(
    () => ({ [LOCAL_SLOT]: initialListCache?.pinned ?? [] }),
  );
  // 远端槽位已连接后 `workspace/list` 的 live 结果（本机最近目录仍走 `workspaces`）。
  const [remoteWorkspacesBySlot, setRemoteWorkspacesBySlot] = useState<
    Record<Slot, Workspace[]>
  >({});
  // 全局运行中的 subagent 总数（与「会话数」分开：一个会话可以跑多个 subagent）。
  // 冷启缺省 0；`thread/listAll` 全量响应与 `agent/runningCount/updated` 都会更新它。
  const [runningSubagents, setRunningSubagents] = useState(0);
  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [sidebarOpen, setSidebarOpen] = useState(false);
  // 桌面端左侧栏折叠状态（持久化在 localStorage）。手机端的抽屉另由
  // `sidebarOpen` 管：桌面折叠后顶栏才出现展开按钮。
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(() => readSidebarCollapsed());
  const toggleSidebarCollapsed = useCallback(() => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      writeSidebarCollapsed(next);
      return next;
    });
  }, []);

  // 活动槽位的派生视图：对外 `groups` / `pinned` / `workspaces` 都取它。
  const groups = groupsBySlot[activeSlot] ?? EMPTY_GROUPS;
  const pinned = pinnedBySlot[activeSlot] ?? EMPTY_PINNED;
  const activeWorkspaces =
    activeSlot === LOCAL_SLOT
      ? workspaces
      : (remoteWorkspacesBySlot[activeSlot] ?? EMPTY_WORKSPACES);

  // 按槽位的 live 影子：通知回调在 `wireClient` 的一次性闭包里读不到渲染期最新
  // state，故每组 state 各维护一份 ref。
  const groupsBySlotRef = useRef(groupsBySlot);
  groupsBySlotRef.current = groupsBySlot;
  const pinnedBySlotRef = useRef(pinnedBySlot);
  pinnedBySlotRef.current = pinnedBySlot;

  // 服务端上一次全量 `listAll` 返回的 ETag（按槽位）。远端客户端在内存已有非空
  // 列表时可带上它做条件请求（命中 304 就跳过重播种）。首屏来自
  // `initialListCache` 的 ETag（仅本机槽位），重配后必须清空（见下方 pairingVersion effect）。
  const etagBySlotRef = useRef<Record<Slot, string | null>>({
    [LOCAL_SLOT]: initialListCache?.etag ?? null,
  });
  // 每个槽位上正在飞的 `thread/listAll` 请求：single-flight + trailing rerun。
  // 同一槽位并发到来时不并发打出多条 RPC，但记录 `rerunNeeded = true` 并在当前
  // 请求落定后立即补发唯一一次尾随重拉，确保高 RTT（远端 SSH）下旧请求绝不会
  // 吞掉 `mark_input` 或新通知之后的排序更新。
  type InFlightRefreshEntry = {
    client: RpcClient;
    promise: Promise<WorkspaceGroup[] | null>;
    rerunNeeded: boolean;
    followUpPromise: Promise<WorkspaceGroup[] | null> | null;
    resolveFollowUp: ((value: WorkspaceGroup[] | null) => void) | null;
  };
  const inFlightRefreshRef = useRef<
    Record<Slot, InFlightRefreshEntry | undefined>
  >({});
  // 丢弃某槽位的在飞记录：若有等待尾随重拉的调用方，立即以 `null` 解析，
  // 避免清理槽位/重配时挂起 Promise；同时关掉 `rerunNeeded`，防止已存在的
  // 在飞请求落定后又对已清空的槽位发起尾随重拉。
  const cancelInFlightRefresh = (slot: Slot) => {
    const entry = inFlightRefreshRef.current[slot];
    if (!entry) return;
    delete inFlightRefreshRef.current[slot];
    entry.rerunNeeded = false;
    entry.followUpPromise = null;
    const resolveFollowUp = entry.resolveFollowUp;
    entry.resolveFollowUp = null;
    resolveFollowUp?.(null);
  };
  // `handshakeRecovery` 通过 `sess.listEtagRef.current` 读写**活动槽位**的 ETag。
  // 用一个带 getter/setter 的代理对象把访问落到活动槽位对应的表项上。
  const listEtagHolderRef = useRef<{ current: string | null } | null>(null);
  if (listEtagHolderRef.current === null) {
    listEtagHolderRef.current = {
      get current() {
        return etagBySlotRef.current[activeSlotGetterRef.current()] ?? null;
      },
      set current(v: string | null) {
        etagBySlotRef.current[activeSlotGetterRef.current()] = v;
      },
    };
  }
  const listEtagRef = listEtagHolderRef.current;

  // 通知回调在 `wireClient` 的闭包里只注册一次，读不到渲染期最新的 currentId；
  // 通知里 `threadId` 为 null（"当前会话"）时需要知道此刻选中的是谁，故与
  // `groupsRef` 一样放进 ref。
  const currentIdRef = useRef<string | null>(null);
  useEffect(() => {
    currentIdRef.current = currentId;
  }, [currentId]);
  // 同上：`thread/titleChanged` 的处理也在 `wireClient` 的一次性闭包里，读不到最新
  // 的 groups/pinned。标题就地更新需要「当前列表」做底，故各放一个 ref 影子，
  // 且始终镜像**活动槽位**的最新数组。
  const groupsRef = useRef<WorkspaceGroup[]>(groups);
  const pinnedRef = useRef<ThreadSummary[]>(pinned);
  groupsRef.current = groups;
  pinnedRef.current = pinned;

  // 右侧会话详情栏的开合。栏由主区顶部拖拽条右端那颗图标开合；面板里的标签状态
  // （浏览器式多标签）由 `useWorkspaceTabs` 按会话独立维护，不在这里。
  const [panelOpen, setPanelOpen] = useState(false);

  /**
   * 每条会话的阅读位置。`null` = 上次离开时贴底；没有键 = 从没记过。
   *
   * 放 **ref** 不放 state：`ChatView` 每轮滚动都会上报，若进 state 就是滚动期
   * 一次重渲染。它只在切会话时被读一次（`ChatView` 的 `anchor` 属性），
   * 天然不需要驱动渲染。
   */
  const viewAnchors = useRef(new Map<string, ViewAnchor | null>());

  /**
   * 写某槽位的列表/置顶。同步更新 ref 影子：通知路由的下一次读取立刻能看见，
   * 不必等 React 重渲染；若该槽位正是活动槽位，`groupsRef`/`pinnedRef` 也一起
   * 跟上（标题/标签的就地落笔只服务活动槽位）。
   */
  const setGroupsForSlot = useCallback(
    (slot: Slot, updater: SetStateAction<WorkspaceGroup[]>) => {
      const prev = groupsBySlotRef.current[slot] ?? EMPTY_GROUPS;
      const next =
        typeof updater === "function"
          ? (updater as (prev: WorkspaceGroup[]) => WorkspaceGroup[])(prev)
          : updater;
      groupsBySlotRef.current = { ...groupsBySlotRef.current, [slot]: next };
      if (slot === activeSlotGetterRef.current()) groupsRef.current = next;
      setGroupsBySlot((state) => ({ ...state, [slot]: next }));
    },
    [],
  );

  const setPinnedForSlot = useCallback(
    (slot: Slot, updater: SetStateAction<ThreadSummary[]>) => {
      const prev = pinnedBySlotRef.current[slot] ?? EMPTY_PINNED;
      const next =
        typeof updater === "function"
          ? (updater as (prev: ThreadSummary[]) => ThreadSummary[])(prev)
          : updater;
      pinnedBySlotRef.current = { ...pinnedBySlotRef.current, [slot]: next };
      if (slot === activeSlotGetterRef.current()) pinnedRef.current = next;
      setPinnedBySlot((state) => ({ ...state, [slot]: next }));
    },
    [],
  );

  const setGroups = useCallback(
    (updater: SetStateAction<WorkspaceGroup[]>) =>
      setGroupsForSlot(activeSlotGetterRef.current(), updater),
    [setGroupsForSlot],
  );
  const setPinned = useCallback(
    (updater: SetStateAction<ThreadSummary[]>) =>
      setPinnedForSlot(activeSlotGetterRef.current(), updater),
    [setPinnedForSlot],
  );

  /**
   * 丢弃一个槽位的全部缓存数据（服务器被删除 / 开关关闭）。清掉列表、ETag 与
   * 在飞请求记录；不影响其他槽位。
   */
  const clearSlot = useCallback((slot: Slot) => {
    groupsBySlotRef.current = (() => {
      const next = { ...groupsBySlotRef.current };
      delete next[slot];
      return next;
    })();
    pinnedBySlotRef.current = (() => {
      const next = { ...pinnedBySlotRef.current };
      delete next[slot];
      return next;
    })();
    setGroupsBySlot((prev) => {
      if (!(slot in prev)) return prev;
      const next = { ...prev };
      delete next[slot];
      return next;
    });
    setPinnedBySlot((prev) => {
      if (!(slot in prev)) return prev;
      const next = { ...prev };
      delete next[slot];
      return next;
    });
    setRemoteWorkspacesBySlot((prev) => {
      if (!(slot in prev)) return prev;
      const next = { ...prev };
      delete next[slot];
      return next;
    });
    delete etagBySlotRef.current[slot];
    cancelInFlightRefresh(slot);
    if (slot === activeSlotGetterRef.current()) {
      groupsRef.current = EMPTY_GROUPS;
      pinnedRef.current = EMPTY_PINNED;
    }
  }, []);

  /**
   * 丢弃所有非本机槽位的数据（关闭 `remote_ssh` 实验开关）。
   */
  const clearRemoteSlots = useCallback(() => {
    const dropNonLocal = <T,>(prev: Record<Slot, T>): Record<Slot, T> => {
      const next: Record<Slot, T> = {};
      for (const key of Object.keys(prev)) {
        if (key === LOCAL_SLOT) next[key] = prev[key];
      }
      return next;
    };
    groupsBySlotRef.current = dropNonLocal(groupsBySlotRef.current);
    pinnedBySlotRef.current = dropNonLocal(pinnedBySlotRef.current);
    setGroupsBySlot((prev) => {
      const next = dropNonLocal(prev);
      return Object.keys(next).length === Object.keys(prev).length ? prev : next;
    });
    setPinnedBySlot((prev) => {
      const next = dropNonLocal(prev);
      return Object.keys(next).length === Object.keys(prev).length ? prev : next;
    });
    setRemoteWorkspacesBySlot((prev) =>
      Object.keys(prev).length === 0 ? prev : {},
    );
    for (const key of Object.keys(etagBySlotRef.current)) {
      if (key !== LOCAL_SLOT) delete etagBySlotRef.current[key];
    }
    for (const key of Object.keys(inFlightRefreshRef.current)) {
      if (key !== LOCAL_SLOT) cancelInFlightRefresh(key);
    }
    if (activeSlotGetterRef.current() !== LOCAL_SLOT) {
      groupsRef.current = groupsBySlotRef.current[LOCAL_SLOT] ?? EMPTY_GROUPS;
      pinnedRef.current = pinnedBySlotRef.current[LOCAL_SLOT] ?? EMPTY_PINNED;
    }
  }, []);

  // 重配后必须丢掉上一个服务端的列表：这是同一个 App 实例续跑，不是冷启动，
  // `store` 换成新的了，但这些 state 属于本 hook，跟着一起清。
  //
  // 判据是「版本号变了」，不是「首帧已过」：
  //   - groups/pinned 的初值来自 initialListCache（首屏画缓存的来源），首帧
  //     执行本 effect 时**不能**清掉它；
  //   - `main.tsx` 用 `<React.StrictMode>` 包着 `<App/>`，开发模式下 effect 会
  //     跑两遍（挂载 → 清理 → 再挂载）。若用 `useRef(false)` 记「首帧已过」，
  //     第二遍就会把首屏缓存清空——手机上表现为「开发构建首屏永远是空的」，
  //     而生产构建不复现，极难排查。
  //   - 版本号比对对两种情形都安全：挂载时相等 → 直接返回；自增时不等 → 清一次
  //     并把新值记下来，重复跑不再清。
  //
  // 也不能判断 `pairingVersion === 0`：那把语义绑在「0 是特殊值」上，将来若
  // 持久化该值，初值不再是 0，就会静默失效且无任何报错。
  const lastPairingVersion = useRef(pairingVersion);
  useEffect(() => {
    if (lastPairingVersion.current === pairingVersion) return;
    lastPairingVersion.current = pairingVersion;
    // 列表与选中项。所有槽位的列表/ETag 都属于上一台机器。
    setCurrentId(null);
    setGroupsBySlot({});
    setPinnedBySlot({});
    setRemoteWorkspacesBySlot({});
    groupsBySlotRef.current = {};
    pinnedBySlotRef.current = {};
    groupsRef.current = EMPTY_GROUPS;
    pinnedRef.current = EMPTY_PINNED;
    etagBySlotRef.current = {};
    for (const key of Object.keys(inFlightRefreshRef.current)) {
      cancelInFlightRefresh(key);
    }
    inFlightRefreshRef.current = {};
    setRunningSubagents(0);
    setWorkspaces([]);
    setPanelOpen(false);
    // 阅读位置按 thread_id 记，A 的 id 在 B 上没有意义，留着只是占内存。
    viewAnchors.current.clear();
    // 上一台服务端的挂起落盘也必须作废：写下去会把旧列表塞给新主机。
    pendingListCacheRef.current = null;
    clearListCacheTimer();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pairingVersion]);

  // 列表快照落盘：唯一出口 + 延迟合并。
  //
  // 过去这里有两条同步写路径：`currentId` 变化触发全量 `writeListCache`（1000 条
  // 约 248–352 KB JSON），以及 `refreshThreads` 回包后立即再写一遍。现在：
  // 1. 依赖里**没有** `currentId`：切会话只写轻量的 `selectedThread` 键
  //    （`useThreadSelection` 已独立完成），不再把整份列表重新序列化。
  // 2. 列表变更与 `refreshThreads` 全量回包都汇入同一个 `scheduleListCache`，
  //    在 150 ms 空闲窗口里合并写出一次；同一批变更只会落盘一次。
  // 3. 页面隐藏/卸载时同步 flush，不丢最后一次列表快照。
  // 4. **只持久化本机槽位**：活动槽位切到远端时，远端列表不进桌面缓存。
  const pendingListCacheRef = useRef<{
    groups: WorkspaceGroup[];
    pinned: ThreadSummary[];
    etag: string | null;
  } | null>(null);
  const listCacheTimerRef = useRef<number | null>(null);
  const clearListCacheTimer = () => {
    if (listCacheTimerRef.current !== null) {
      window.clearTimeout(listCacheTimerRef.current);
      listCacheTimerRef.current = null;
    }
  };
  // 用 ref 读最新的 `cacheLocal`：调用方传内联箭头（单测常见）时，函数身份每
  // 次渲染都变；若直接写进 effect 依赖，任何重渲染（包括切会话）都会重跑
  // 调度，等于把删掉的「切会话就重写缓存」偷偷加回来。
  const cacheLocalRef = useRef(cacheLocal);
  cacheLocalRef.current = cacheLocal;
  const flushListCache = () => {
    clearListCacheTimer();
    const pending = pendingListCacheRef.current;
    pendingListCacheRef.current = null;
    if (!pending) return;
    if (isRemoteClient()) {
      writeListCache(
        localStorage,
        pending.groups,
        pending.pinned,
        store.currentId,
        undefined,
        pending.etag,
      );
    } else if (cacheLocalRef.current?.()) {
      writeListCache(
        localStorage,
        pending.groups,
        pending.pinned,
        store.currentId,
        DESKTOP_THREAD_LIST_CACHE_KEY,
      );
    }
  };
  const flushListCacheRef = useRef(flushListCache);
  flushListCacheRef.current = flushListCache;
  const scheduleListCache = (
    nextGroups: WorkspaceGroup[],
    nextPinned: ThreadSummary[],
    etag: string | null,
  ) => {
    pendingListCacheRef.current = { groups: nextGroups, pinned: nextPinned, etag };
    if (listCacheTimerRef.current !== null) return;
    listCacheTimerRef.current = window.setTimeout(() => {
      listCacheTimerRef.current = null;
      flushListCacheRef.current();
    }, LIST_CACHE_WRITE_DELAY_MS);
  };
  // 桌面本地列表变更：只随**本机槽位**的 groups/pinned 变化调度，不依赖
  // `currentId`，也不依赖 `cacheLocal` 的函数身份（见上面的 ref 说明）。
  // 记录上次调度过的本机数组引用：远端槽位变化时本地数组引用不变，跳过重写。
  const lastLocalScheduledRef = useRef<{
    groups: WorkspaceGroup[];
    pinned: ThreadSummary[];
  } | null>(null);
  useEffect(() => {
    if (isRemoteClient() || !cacheLocalRef.current?.()) return;
    const localGroups = groupsBySlot[LOCAL_SLOT] ?? EMPTY_GROUPS;
    const localPinned = pinnedBySlot[LOCAL_SLOT] ?? EMPTY_PINNED;
    if (!localGroups.length && !localPinned.length) return;
    const prev = lastLocalScheduledRef.current;
    if (prev && prev.groups === localGroups && prev.pinned === localPinned) return;
    lastLocalScheduledRef.current = { groups: localGroups, pinned: localPinned };
    scheduleListCache(localGroups, localPinned, null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [groupsBySlot, pinnedBySlot]);
  // 切后台 / 关页：同步 flush 挂起的快照（等定时器会丢最后一次列表）。
  useEffect(() => {
    const onVisibility = () => {
      if (document.visibilityState === "hidden") flushListCacheRef.current();
    };
    const onBeforeUnload = () => flushListCacheRef.current();
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("beforeunload", onBeforeUnload);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("beforeunload", onBeforeUnload);
      clearListCacheTimer();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const refreshThreads = (slot?: Slot): Promise<WorkspaceGroup[] | null> => {
    const targetSlot = slot ?? resolveActiveSlot();
    const c = getClientForSlot(targetSlot);
    if (!c) return Promise.resolve(null);
    const inFlight = inFlightRefreshRef.current[targetSlot];
    if (inFlight?.client === c) {
      inFlight.rerunNeeded = true;
      if (inFlight.followUpPromise === null) {
        inFlight.followUpPromise = new Promise<WorkspaceGroup[] | null>(
          (resolve) => {
            inFlight.resolveFollowUp = resolve;
          },
        );
      }
      return inFlight.followUpPromise;
    }
    const promise = (async (): Promise<WorkspaceGroup[] | null> => {
      try {
        const slotGroups = groupsBySlotRef.current[targetSlot] ?? EMPTY_GROUPS;
        const slotPinned = pinnedBySlotRef.current[targetSlot] ?? EMPTY_PINNED;
        const remoteMode = targetSlot !== LOCAL_SLOT || isRemoteClient();
        const params = buildListAllParams(
          remoteMode,
          slotGroups,
          slotPinned,
          etagBySlotRef.current[targetSlot] ?? null,
        );
        const r = await c.request<ListAllResponse>("thread/listAll", params);
        // A late list belongs to the connection that requested it, not whichever
        // host is active now. Never render or persist another host's response.
        if (getClientForSlot(targetSlot) !== c) return null;
        if (r.unchanged === true) {
          if (typeof r.etag === "string" && r.etag.length > 0) {
            etagBySlotRef.current[targetSlot] = r.etag;
          }
          // 列表未变：内存里的 groups/pinned 已是权威值，跳过重写缓存，
          // 避免无意义的重渲染与落盘。返回值与全量响应一致，调用方无感。
          //
          // 但该槽位此刻若是活动槽位，仍要把已缓存快照喂给 `store.seed`：这份
          // ETag 可能是它在**非活动**期间拿到的（那时不 seed），切回后正是靠
          // 这一步把权威状态同步进共享 `ThreadStore`——否则后台期间已经跑完的
          // 会话会一直滞留 `running`。对已有 `statusSource === "live"` 的条目
          // `seed` 内部有守卫，不会回滚实时状态，故重复播种是幂等的。
          const cached = groupsBySlotRef.current[targetSlot] ?? EMPTY_GROUPS;
          if (targetSlot === resolveActiveSlot()) {
            store.seed(cached.flatMap((g) => g.threads));
          }
          return cached;
        }
        const nextEtag = typeof r.etag === "string" && r.etag.length > 0 ? r.etag : null;
        etagBySlotRef.current[targetSlot] = nextEtag;
        const nextGroups = r.groups;
        const nextPinned = r.pinned ?? [];
        setGroupsForSlot(targetSlot, nextGroups);
        setPinnedForSlot(targetSlot, nextPinned);
        // 只有活动槽位才更新「当前视图」的计数与 store 元信息；非活动槽位
        // 刷新不该污染眼前这个槽位的数字。
        if (targetSlot === resolveActiveSlot()) {
          // 全量响应携带全局 subagent 运行数；旧服务端没有该字段时保持现值。
          if (typeof r.running_subagents === "number") {
            setRunningSubagents(r.running_subagents);
          }
          // seed 喂全集：置顶项仍在分组里，所以不会漏；store 的视图与侧栏的分区
          // 划分无关（状态徽章、未读点都按 thread_id 查 store）。
          store.seed(nextGroups.flatMap((g) => g.threads));
        }
        // 统一走异步合并落盘：只持久化本机槽位，远端槽位的列表不进桌面缓存。
        if (targetSlot === LOCAL_SLOT) {
          if (isRemoteClient()) {
            scheduleListCache(nextGroups, nextPinned, nextEtag);
          } else if (cacheLocal?.()) {
            scheduleListCache(nextGroups, nextPinned, null);
          }
        }
        return nextGroups;
      } catch {
        // 列表刷新失败不打断对话。返回 null 表示"未知":调用方必须把 null
        // 当作未知处理,不得回退成 normal。注意权限模式不会因此自动恢复——
        // 它保持未知,直到下一次切换线程时重新从 listAll 回读。
        return null;
      }
    })();
    const entry: InFlightRefreshEntry = {
      client: c,
      promise,
      rerunNeeded: false,
      followUpPromise: null,
      resolveFollowUp: null,
    };
    inFlightRefreshRef.current[targetSlot] = entry;
    void promise.finally(() => {
      if (inFlightRefreshRef.current[targetSlot] === entry) {
        delete inFlightRefreshRef.current[targetSlot];
      }
      if (entry.rerunNeeded) {
        const resolveFollowUp = entry.resolveFollowUp;
        if (getClientForSlot(targetSlot) === c) {
          void refreshThreads(targetSlot).then(
            (next) => resolveFollowUp?.(next),
            () => resolveFollowUp?.(null),
          );
        } else {
          resolveFollowUp?.(null);
        }
      }
    });
    return promise;
  };

  const refreshWorkspaces = async (slot?: Slot) => {
    const targetSlot = slot ?? resolveActiveSlot();
    const c = getClientForSlot(targetSlot);
    if (!c) return;
    try {
      const r = await c.request<{ workspaces: Workspace[] }>("workspace/list", {});
      if (getClientForSlot(targetSlot) !== c) return;
      if (targetSlot === LOCAL_SLOT) {
        setWorkspaces(r.workspaces);
      } else {
        setRemoteWorkspacesBySlot((prev) => ({
          ...prev,
          [targetSlot]: r.workspaces,
        }));
      }
    } catch {
      // 最近目录刷新失败不影响当前对话。
    }
  };

  /**
   * 取某对话当前的子 agent 列表。
   *
   * 失败即放弃:暂留区是附属视图,列表读不到就保持上一次的值(或空),绝不因为
   * 它把对话打断。daemon 未 attach 时服务端返回空表,这里不会走到 catch。
   */
  const refreshSubagents = async (threadId: string) => {
    const c = rpc();
    if (!c) return;
    try {
      const r = await c.request<AgentChildrenListResult>("agent/children/list", {
        threadId,
      });
      // `railStore.set` 自己会广播该 thread 的新版本，App 挂着
      // `useSubagentRailVersion` 即可重渲染，故这里不需要手动重渲染。
      railStore.set(threadId, r.children);
    } catch {
      // 附属视图:读失败不改动已有内容。
    }
  };

  /**
   * 分组写操作。四个动作的失败处理一致：写进会话错误并强制重渲染，返回
   * `false` 让调用方（侧栏的就地编辑器）知道该保留输入框。
   *
   * 成功路径**不**就地改本地 `groups`：服务端紧接着广播 `thread/groupsChanged`，
   * `App` 收到后重拉列表。就地改一份、再被重拉覆盖，会让输入框在两次数据之间
   * 闪一下。
   */
  const groupCall = async (method: string, params: Record<string, unknown>): Promise<boolean> => {
    const c = getClientForSlot(resolveActiveSlot());
    if (!c) return false;
    try {
      await c.request(method, params);
      return true;
    } catch (e) {
      // `setCurrentError` 经 `store.setSessionError` 写入并广播，无需手动重渲染。
      setCurrentError(formatError(e));
      return false;
    }
  };

  /**
   * 建组。成功时返回新组的 id——侧栏据此把新框**立即展开**并进入改名态：
   * 框默认折叠，建完不展开的话，用户只能看到一个「▸ 组名 2」，看不出
   * 两条会话确实都进去了（这正是此前「一条在里一条在外」的观感来源）。
   */
  const createGroup = async (
    workspace: string,
    name: string,
    description: string,
    threadIds: string[],
  ): Promise<string | null> => {
    const c = getClientForSlot(resolveActiveSlot());
    if (!c) return null;
    try {
      const r = await c.request<{ group: { id: string } }>("thread/group/create", {
        workspace,
        name,
        description,
        threadIds,
      });
      return r.group?.id ?? null;
    } catch (e) {
      // `setCurrentError` 经 `store.setSessionError` 写入并广播，无需手动重渲染。
      setCurrentError(formatError(e));
      return null;
    }
  };

  const updateGroup = (
    workspace: string,
    groupId: string,
    patch: { name?: string; description?: string },
  ) => groupCall("thread/group/update", { workspace, groupId, ...patch });

  const setGroupMembers = (workspace: string, groupId: string, threadIds: string[]) =>
    groupCall("thread/group/setMembers", { workspace, groupId, threadIds });

  const deleteGroup = (workspace: string, groupId: string) =>
    groupCall("thread/group/delete", { workspace, groupId });

  /** 记下某条会话此刻的阅读位置（`null` = 贴底）。 */
  const rememberView = (threadId: string, anchor: ViewAnchor | null) => {
    viewAnchors.current.set(threadId, anchor);
  };

  /**
   * 某条会话的阅读位置。**没记过返回 `undefined`**——它与「记过且贴底」（`null`）
   * 语义不同：前者走首次进入的默认（到底），后者明确表示「我看的是最新」。
   */
  const anchorFor = (threadId: string): ViewAnchor | null | undefined =>
    viewAnchors.current.get(threadId);

  /** 会话被删时丢弃它的位置，免得列表里再出现同名 id 时被旧锚点劫持。 */
  const forgetView = (threadId: string) => {
    viewAnchors.current.delete(threadId);
  };

  return {
    // state：会话 JSX、`selectThread`/`newThread` 等编排者与生命周期 effect 都要用。
    currentId,
    groups,
    pinned,
    // 按槽位的权威数据（侧栏统一工作区 / 远端槽位列表用）。
    groupsBySlot,
    pinnedBySlot,
    remoteWorkspacesBySlot,
    // 全局运行中的 subagent 总数（侧栏指示器与「会话数」并列展示）。
    runningSubagents,
    // 当前活动槽位的最近目录（旧调用方沿用）。
    workspaces: activeWorkspaces,
    // LOCAL_SLOT 的最近目录：统一工作区视图（本机 + 远端）永远只把这份当
    // 「本机」；活动槽位切到远端时不能用 `workspaces`（那是远端那份）冒充。
    localWorkspaces: workspaces,
    sidebarOpen,
    sidebarCollapsed,
    // 当前对话的子 agent 行。状态栏入口（数量徽标、是否有内容）与右侧面板共用同一份，
    // 故在此派生一次，不在 JSX 里重复取。
    railRows: currentId ? railStore.get(currentId) : [],
    panelOpen,
    // setters：编排者与 JSX 直接写它们（切会话收起栏、标题就地更新等）。
    setCurrentId,
    setGroups,
    setPinned,
    setGroupsForSlot,
    setPinnedForSlot,
    setRunningSubagents,
    setWorkspaces,
    setSidebarOpen,
    toggleSidebarCollapsed,
    setPanelOpen,
    clearSlot,
    clearRemoteSlots,
    // refs：App 的一次性通知闭包直接读——通知里的空 `threadId` 认领当前会话，
    // `thread/titleChanged` 认领当前列表。子 agent 详情不再经过这里：它的归属
    // 判据在 `useSubagentTrace` 的控制器里，闭包读不到 React state 也照样安全。
    currentIdRef,
    groupsRef,
    pinnedRef,
    // 按槽位只读 ref：通知路由在 `ownsThreadView` 之前判断非活动槽位的
    // `thread/started` 是否为未知会话，需要读该槽位自己的列表而非活动视图。
    groupsBySlotRef,
    pinnedBySlotRef,
    // 最近一次全量 listAll 的 ETag（活动槽位）。App 的握手恢复
    // （`handshakeRecovery`）要读它做条件请求，故随 hook 一并返回。
    listEtagRef,
    // readers：App 的动作与生命周期 effect 都要调（切会话刷新、进详情、拉目录）。
    refreshThreads,
    refreshWorkspaces,
    rememberView,
    anchorFor,
    forgetView,
    refreshSubagents,
    // 分组动作：侧栏的多选建组、就地编辑、组菜单都走这四个。
    createGroup,
    updateGroup,
    setGroupMembers,
    deleteGroup,
  };
}
