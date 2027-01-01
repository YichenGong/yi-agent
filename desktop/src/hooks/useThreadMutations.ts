/**
 * `App.tsx` 的「会话 / 工作区变更」编排。
 *
 * 从 `App` 原样搬出：新建会话、删除（单条 + 批量）、重命名、复制、置顶与拖拽
 * 排序、标签、组长头像，以及工作区的增删与文件夹关联。搬迁是**逐字**的——这些
 * 函数连着乐观更新与回滚、确认框、worktree 残留告知、内容缓存与看门狗清理，
 * 任何"顺手整理"都容易踩到不变量，故函数体一个字符不改。
 *
 * 依赖经 `deps` 整体注入而不是从模块导入：它们全是 `App` 的闭包（refs、store、
 * sess 句柄、若干辅助函数）。整体注入还有个副作用是**漏接会被 tsc 直接报出来**
 * （解构到不存在的字段），比逐个参数漏掉后静默读错变量安全。
 *
 * 这里**不做刷新聚合**：每个动作自己在末尾调 `sess.refreshThreads()` /
 * `refreshWorkspaces()`，与搬移前逐处一致。`refreshThreads` 是 `useCallback`
 * 稳定引用，闭包捕获它不会读到陈旧实现。
 */
import type {
  ConnectionContext,
  ContentCacheLedger,
  SelectionLedger,
} from "./appLedgers";
import { useRef } from "react";
import { formatError } from "../lib/errorMessage";
import { t as translate } from "../lib/i18n";
import { isRemoteClient, isTauriRuntime } from "../lib/platform";
import { permissionModeFromResponse, setPermissionModeParams, type ThreadMode } from "../lib/threadPermissionMode";
import { writeSelectedThread } from "../lib/selectedThread";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import { applyAvatarChange } from "../lib/threadListUpdate";
import { threadStartParams, usesLocalPaths, type ThreadStartOptions } from "../lib/threadStart";
import { patchNewThreadDefaults } from "../lib/newThreadDefaults";
import { clearUnsupportedRememberedEffort } from "../lib/newThreadEffort";
import type { RpcClient } from "../lib/rpc";
import { remoteWorkspaceKey } from "../lib/unifiedWorkspace";
import type { ThreadStartResult, ThreadSummary, WorkspaceGroup } from "../lib/protocol";
import type { TagId } from "../lib/threadTags";

/**
 * `useThreadMutations` 的依赖 = 三份领域账本的窄切片 + 本 hook 专属的渲染
 * 快照/App 闭包。
 *
 * `sess.pinned` 刻意**不**进账本：它是渲染时的快照、不是 ref（见 `sess` 注释），
 * 按领域账本「只放稳定引用」的约束，它必须继续作为显式快照参数传入。
 */
export interface ThreadMutationsDeps
  extends Pick<
      ConnectionContext,
      | "activeSlotRef"
      | "clientRef"
      | "registryRef"
      | "store"
      | "subWindow"
      | "listSyncedRef"
      | "tr"
      | "trace"
    >,
    Pick<SelectionLedger, "warm" | "syncWatchdogs">,
    Pick<
      ContentCacheLedger,
      | "cachedAt"
      | "deleteCachedContent"
      | "evictedTranscripts"
      | "persistTimers"
      | "residencyRef"
    > {
  bumpNavRev: () => void;
  captureTranscriptRef: { current: (() => void) | null };
  dismissedApprovals: { current: Set<string> };
  /** 从 `thread/listAll` 的列表里读回某会话的权限模式（`App.tsx` 的同名模块函数）。 */
  modeForThread: (
    groups: WorkspaceGroup[],
    pinned: ThreadSummary[],
    id: string,
  ) => ThreadMode | null;
  /** 远端槽位下「浏览目录」改开 `RemoteDirPicker`（本机对话框列的是本机磁盘）。 */
  setRemotePickerOpen: (open: boolean) => void;
  /**
   * 记录目录选择器要浏览哪个槽位。既有入口都按当前活动槽位打开（缺省可选，
   * 方便只关心打开/关闭的旧测试）；Task 6 的远程工作区入口会显式传目标服务器。
   */
  setRemotePickerSlot?: (slot: Slot) => void;
  /**
   * 读取目录选择器当前绑定的槽位（`remotePickerSlot` 的 ref 影子）。确认目录时
   * 据此决定把 `workspace/add` 发给哪台机器；缺省按活动槽位（旧行为）。
   */
  remotePickerSlotRef?: { current: Slot };
  /** 确保某槽位已连接（按需建连，失败返回 null）。 */
  ensureSlotConnected?: (slot: Slot) => Promise<unknown>;
  /** 静默对齐活动槽位（选中的目录属于哪台机器，焦点就对齐到哪台）。 */
  focusSlot?: (slot: Slot) => void;
  /** 把目录记进服务器持久化工作区列表（`remote_workspace_add`）。 */
  onRemoteWorkspaceAdded?: (serverId: string, path: string) => Promise<void> | void;
  /** 侧栏自动展开某个工作区（按 `ws.key`，远端为 `remote:<server>:<path>`）。 */
  onExpandWorkspace?: (key: string) => void;
  /**
   * 某会话被删除：清掉它的跨端熔断计数（spec §6.4）。
   *
   * 会话没了，这一对端点的自动交互历史也就没有意义；留着只会让**同名 id 的
   * 新会话**（服务端可能复用）一出生就带着旧计数。缺省（单测夹具）不做事。
   */
  onPeerRelayThreadReset?: (threadId: string, slot?: Slot) => void;
  /** 远端预热的前置：连接是否可用（生命周期 effect 维护的两个只读开关）。 */
  offline: boolean;
  /** 轻量激活（`useThreadSelection` 提供），预热只在判据全过时才调用。 */
  ensureRuntimeActive: (id: string) => Promise<boolean>;
  /** 清空「已选中会话」的持久化记录。 */
  revealNonce: { current: number };
  sess: {
    currentId: string | null;
    groupsRef: { current: WorkspaceGroup[] };
    pinnedRef: { current: ThreadSummary[] };
    /**
     * 渲染时的 `pinned` 快照（不是 ref）。
     *
     * `newThread` / `onReorderPinned` 搬移前读的就是这个绑定的值，不是 ref：
     * 两者只在"本次渲染之后、await 之前又被别处改了 pinned"时有差别，而原
     * 实现取的是渲染快照，逐字照搬才不会改变语义。
     */
    pinned: ThreadSummary[];
    setCurrentId: (id: string | null) => void;
    setGroups: (groups: WorkspaceGroup[]) => void;
    setPinned: (pinned: ThreadSummary[]) => void;
    setPanelOpen: (open: boolean) => void;
    refreshThreads: (slot?: Slot) => Promise<WorkspaceGroup[] | null>;
    refreshWorkspaces: (slot?: Slot) => Promise<unknown>;
    refreshSubagents: (threadId: string) => Promise<unknown>;
    forgetView: (threadId: string) => void;
  };
  setCurrentError: (msg: string) => void;
  setKanbanProject: (threadId: string | null) => void;
  setRevealRequest: (request: { threadId: string; nonce: number } | null) => void;
  sideSession: { closeSide: () => void };
  serverBindingGeneration: (slot: Slot) => number;
  /**
   * 进入草稿态（`App` 的 `enterDraftThread`）。
   *
   * 侧栏新建、右键工作区新建、以及「浏览目录并加入工作区」完成后都走它：只建
   * 客户端草稿，直到发首条消息才真正 `thread/start`。未注入时退回旧行为
   * （立即 `newThread`），便于只测本 hook 的旧用例继续成立。
   */
  onEnterDraft?: (preferredCwd?: string | null, slot?: Slot) => void;
  /**
   * 「添加工作区 / 打开目录」选定路径后的落位回调（`App` 的 `adoptBrowsedWorkspace`）。
   *
   * 与 `onEnterDraft`（明确新建空白草稿）分离：若当前处于草稿态（尤其是未选工作区时
   * 已输入长文本/附件），应原地补填 `cwd` 而不清空草稿。未注入时回退到 `onEnterDraft`。
   */
  onWorkspaceBrowsed?: (cwd: string, slot?: Slot) => void;
}

export interface ThreadMutations {
  newThread: (input?: string | ThreadStartOptions) => Promise<string | null>;
  /**
   * 删除一条会话的完整流程（不发刷新）。`slot` 是会话所属槽位：侧栏同时渲染
   * 本机与远端会话，跨槽动作必须发给会话自己那台机器；省略按活动槽位。
   */
  deleteThreadInternal: (
    id: string,
    slot?: Slot,
  ) => Promise<
    { status: "deleted" | "cancelled" } | { status: "error"; message: string }
  >;
  deleteThread: (id: string, slot?: Slot) => Promise<void>;
  renameThread: (id: string, title: string, slot?: Slot) => Promise<void>;
  forkThread: (id: string, slot?: Slot) => Promise<void>;
  onTogglePin: (id: string, next: boolean, slot?: Slot) => Promise<void>;
  onReorderPinned: (orderedIds: string[]) => Promise<void>;
  onSetTag: (id: string, tag: TagId | null, slot?: Slot) => Promise<void>;
  handleSetLeadAvatar: (
    id: string,
    avatar: string | null,
    slot?: Slot,
  ) => Promise<void>;
  saveTagName: (tagId: TagId, name: string) => Promise<void>;
  batchDeleteThreads: (ids: string[], slot?: Slot) => Promise<void>;
  batchTogglePin: (ids: string[], next: boolean, slot?: Slot) => Promise<void>;
  batchSetTag: (ids: string[], tag: TagId | null, slot?: Slot) => Promise<void>;
  batchForkThreads: (ids: string[], slot?: Slot) => Promise<void>;
  setThreadMode: (next: ThreadMode) => Promise<void>;
  /** 模型选择器写入成功后的**已应用**覆盖值（`null` = 已清除覆盖）。 */
  changeThreadModel: (id: string, ref: string | null, model: string | null) => void;
  /** effort 控件写入成功后的**已应用**档位（`null` = 已清除覆盖）。 */
  changeThreadEffort: (id: string, effort: string | null) => void;
  removeWorkspace: (path: string, slot?: Slot) => Promise<void>;
  browseWorkspace: () => Promise<void>;
  /**
   * 远端（含纯浏览器宿主）目录选择器的确认回调：待关联主根为空时按「加入
   * 最近目录 + 新建会话」处理，否则走 `workspace/link` 把这台机器上的目录
   * 关联到之前点「关联文件夹」的主根。
   */
  selectRemoteDir: (path: string) => Promise<void>;
  /** 关上远端目录选择器，并清掉待关联主根（取消不留下副作用）。 */
  closeRemotePicker: () => void;
  /** 带上 cwd 直接新建；没有 cwd 时退化为目录选择器（侧栏入口）。未注入草稿入口时的回退。 */
  onNew: (cwd?: string, slot?: Slot) => Promise<void>;
  /**
   * 侧栏 `+` 菜单的「从 <label> 选择文件夹…」：把目录选择器绑定到该服务器，
   * 按需建连后打开（确认后走 `selectRemoteDir`）。
   */
  browseRemoteServer: (serverId: Slot) => Promise<void>;
  /**
   * 草稿提交时若 `cwd === null`：本机弹原生目录选择器 / 远端打开
   * `RemoteDirPicker`，等到用户选定（或取消）后 resolve 选中路径或 `null`。
   * 选中目录会先 `workspace/add` 并刷新工作区列表。取消不影响草稿内容。
   */
  ensureDraftCwd: (slot?: Slot) => Promise<string | null>;
  linkFolder: (primary: string, slot?: Slot) => Promise<void>;
  unlinkFolder: (child: string, slot?: Slot) => Promise<void>;
  /**
   * 远端冷会话的预热（`App` 的 `maybePrewarmRuntime`）。
   *
   * 它**不是**变更动作，但和这里同源：判据里 `activationError`/`syncState` 的
   * 阈值与新建/删除路径共享同一套 store 视图；放在一处，规则的改动不会分叉。
   * 激活本身仍由调用方的 `ensureRuntimeActive` 执行。
   */
  maybePrewarmRuntime: (id: string) => void;
}

export function useThreadMutations(deps: ThreadMutationsDeps): ThreadMutations {
  const {
    activeSlotRef,
    bumpNavRev,
    cachedAt,
    captureTranscriptRef,
    clientRef,
    deleteCachedContent,
    dismissedApprovals,
    evictedTranscripts,
    modeForThread,
    setRemotePickerOpen,
    setRemotePickerSlot = () => {},
    remotePickerSlotRef,
    ensureSlotConnected,
    focusSlot,
    onRemoteWorkspaceAdded,
    onExpandWorkspace,
    onPeerRelayThreadReset,
    offline,
    listSyncedRef,
    ensureRuntimeActive,
    persistTimers,
    registryRef,
    revealNonce,
    residencyRef,
    sess,
    setCurrentError,
    setKanbanProject,
    setRevealRequest,
    sideSession,
    store,
    subWindow,
    syncWatchdogs,
    trace,
    tr,
    warm,
    serverBindingGeneration,
    onEnterDraft,
    onWorkspaceBrowsed,
  } = deps;
  // 「关联文件夹」先弹远端目录选择器时要记住主根，等选择器回调里再发
  // `workspace/link`；选择器关掉或普通浏览时清空，避免串到下一次浏览。
  const remotePickerLinkPrimaryRef = useRef<string | null>(null);
  // 草稿提交时等待远端目录选择结果的 resolver：`selectRemoteDir` resolve 选中
  // 路径，`closeRemotePicker` resolve `null`（取消）。同一时刻只允许一个等待者。
  const pendingDirPickRef = useRef<((path: string | null) => void) | null>(null);

  /**
   * 以「取消」结束等待中的 `ensureDraftCwd`（若有），并清掉 resolver。
   *
   * 同一时刻只允许一个等待者：再次打开远端选择器（浏览 / 关联文件夹 / 再提交
   * 一次草稿）时，旧的等待者必须先收到 `null`，否则那条 Promise 永远悬着。
   */
  const cancelPendingDirPick = (): void => {
    const stale = pendingDirPickRef.current;
    pendingDirPickRef.current = null;
    stale?.(null);
  };

  /**
   * 解析某槽位要用的 RPC 客户端：注册表优先，活动槽位回落到 live `clientRef`。
   *
   * 侧栏同时渲染本机与远端会话（统一工作区），会话动作必须发给**该会话所在
   * 槽位**的连接——用活动槽位的 `clientRef` 会把「重命名远端会话」发到本机。
   */
  const clientForSlot = (slot: Slot): RpcClient | null =>
    registryRef.current.get(slot) ??
    (slot === activeSlotRef.current ? clientRef.current : null);

  const maybePrewarmRuntime = (id: string): void => {
    if (!isRemoteClient()) return;
    if (offline || !listSyncedRef.current || !clientRef.current) return;
    const view = store.peek(id);
    if (!view) return;
    if (view.runtimeState !== "cold") return;
    if (view.activationError) return;
    if (view.status === "running" || view.status === "awaiting_approval") return;
    if (view.syncState === "syncing" || view.syncState === "failed") return;
    void ensureRuntimeActive(id);
  };

  const newThread = async (
    input?: string | ThreadStartOptions,
  ): Promise<string | null> => {
    const c = clientRef.current;
    if (!c) return null;
    // 发包前捕获槽位：RPC 飞行期间用户可能切走，成功后的列表刷新必须仍落在
    // 新建会话所在的那台服务器上。
    const targetSlot = activeSlotRef.current;
    try {
      const t = await c.request<ThreadStartResult>(
        "thread/start",
        threadStartParams(input),
      );
      warm.current.add(t.thread_id);
      // 新建即已建出运行环境 ⇒ 免激活（spec §3.5 触发点清单）。四个字段一次
      // `batch` 落地：这本来就是一次「新会话就绪」的原子状态，分开写会白白多
      // 通知几轮。
      const permissionMode = permissionModeFromResponse(t) ?? "normal";
      store.batch(() => {
        const fresh = store.view(t.thread_id);
        fresh.runtimeState = "active";
        fresh.info = {
          cwd: t.cwd,
          model: t.model,
          // 回包带的是实际生效的模型引用（旧服务端可能缺省 ⇒ null 跟随默认）。
          model_ref: t.model_ref ?? null,
        };
        // `thread/start` 也接受 `reasoningEffort` 覆盖；回包报的是实际**生效值**
        // （传入的覆盖、解析出的条目默认，或条目/配置都没有时的 null）。与 resume 同款：
        // 值本身分不出「覆盖」与「条目默认」，交给控件按清单条目默认比对折回覆盖。
        fresh.reasoningEffort =
          typeof t.reasoning_effort === "string" ? t.reasoning_effort : null;
        // `thread/start` 也接受 `permissionMode` 覆盖；以响应字段为准（服务端是权威），
        // 缺失时回退 normal。
        fresh.mode = permissionMode;
        store.mutateThread(t.thread_id, () => {});
      });
      captureTranscriptRef.current?.();
      store.select(t.thread_id);
      sess.setCurrentId(t.thread_id);
      writeSelectedThread(localStorage, t.thread_id);
      // 新会话同样是「当前会话变了」：旧轨迹必须退场。
      trace.controller.close();
      sess.setPanelOpen(false);
      // 新建会话也是导航：用户要看到的是新会话，而不是仍占满主区域的看板。
      // `newThread` 与 `deleteThread` 都不经过 `selectThread`（那里是清看板的
      // 唯一入口），所以这两条路径必须各自显式退出看板。
      setKanbanProject(null);
      // Remote-only (S2): register the fresh thread in the subscription window
      // *now*. It picks a new id (not previously warm) and gets `warm` below, so
      // selectThread would skip it — yet without a subscription its content
      // notifications would be filtered out and the turn would appear to crawl
      // in from `thread/listAll` reads alone.
      if (isRemoteClient()) {
        const win = subWindow.current.touch(t.thread_id);
        void clientRef.current
          ?.request("thread/subscribe", { threadIds: win })
          .catch(() => {});
      }
      // 新会话的子 agent 列表：这条路径从不经过 `selectThread`，不在这里拉一次，
      // 新会话里派出的子 agent 要等到下一次列表变化才会由推送带出来（服务端在
      // `thread/start` 里已建好守望者，推送只在变化时发）。
      void sess.refreshSubagents(t.thread_id);
      void sess
        .refreshThreads(targetSlot)
        .then((gs) => {
          if (gs !== null) {
            const v = store.view(t.thread_id);
            store.setMode(t.thread_id, modeForThread(gs, sess.pinned, t.thread_id) ?? v.mode);
          }
        })
        .catch(() => {
          // 列表刷新是后台兜底：失败不影响新会话已就绪，也不阻塞后续发送。
        })
        .then(() => {
          // 新建会话后揭示该行：若所属工作区处于收起态，自动展开并计入持久化状态，
          // 避免用户新建后在侧栏看不到刚创建的会话。必须在 refreshThreads 之后发出，
          // 这样侧栏才能在最新 groups 里定位到新会话的所属工作区。
          revealNonce.current += 1;
          setRevealRequest({ threadId: t.thread_id, nonce: revealNonce.current });
        });
      return t.thread_id;
    } catch (e) {
      setCurrentError(formatError(e));
      return null;
    }
  };

  /**
   * 侧栏「移除项目」。
   *
   * 两个槽位都走 `workspace/remove`，但**发给不同的服务端**：本机槽位发给本机
   * 侧车，远端槽位发给那台服务器上的侧车（`registry.get(activeSlot)` 即该槽位
   * 的连接）。v2 里槽位就是服务器，一台服务器可以挂任意多个项目目录，所以
   * 「移除这个分组」绝不能翻译成删掉服务器配置——那会把该机器的其它项目一起
   * 带走，是不可撤销的数据丢失。
   */
  const removeWorkspace = async (path: string, slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    const c =
      registryRef.current.get(targetSlot) ??
      (targetSlot === activeSlotRef.current ? clientRef.current : null);
    try {
      await c?.request("workspace/remove", { path });
    } catch (e) {
      setCurrentError(formatError(e));
    }
    // 「移除」只是视图操作,不删数据:目录离开索引后 thread/listAll 不再扫描它,
    // 分组随之从侧栏消失,但 <dir>/.yi-agent/ 下的对话文件仍然保留。
    // 失败时也刷新,保证 UI 与服务端状态一致。刷新必须发给目标槽位：活动槽位
    // 可能是另一台远程服务器（例如远程会话开着时移除本机项目）。
    await sess.refreshThreads(targetSlot);
    await sess.refreshWorkspaces(targetSlot);
  };

  /** 打开原生文件夹选择器，返回选中的绝对路径（取消则 null）。 */
  const pickDirectory = async (): Promise<string | null> => {
    // 纯浏览器 / 远程（iOS）/ 配对后走中继的构建没有可用的本机目录语义：
    // 不动态 import，直接当作取消（调用方已改走 `RemoteDirPicker`）。
    if (!isTauriRuntime() || isRemoteClient()) return null;
    const { open } = await import("@tauri-apps/plugin-dialog");
    const picked = await open({ directory: true, multiple: false });
    return typeof picked === "string" ? picked : null;
  };

  /**
   * 目录选择（本地原生对话框）→ 加入最近目录 → 刷新工作区列表。
   * 取消或加入失败返回 null。草稿浏览与草稿提交补 cwd 共用这一条。
   */
  const pickLocalDirAndAdd = async (slot: Slot = LOCAL_SLOT): Promise<string | null> => {
    try {
      const dir = await pickDirectory();
      if (!dir) return null;
      // 本机目录必须加进本机槽位的最近目录：活动槽位可能是远端服务器，不能把
      // 这台机器的路径写进它的 `workspaces.json`。
      const c =
        registryRef.current.get(slot) ??
        (slot === activeSlotRef.current ? clientRef.current : null);
      try {
        await c?.request("workspace/add", { path: dir });
      } catch (e) {
        setCurrentError(formatError(e));
        return null;
      }
      await sess.refreshWorkspaces(slot);
      return dir;
    } catch (e) {
      setCurrentError(formatError(e));
      return null;
    }
  };

  /**
   * 打开目录选择器 → 加入最近目录 → 进入草稿态（预选该目录）。
   *
   * 远端槽位**不能**弹本机对话框：它列的是这台机器的磁盘，选出的绝对路径在
   * SSH 那台机器上并不存在，用户看到的是「新建会话失败」。所以远端改开
   * `RemoteDirPicker`，由服务端 `fs/listDir` 浏览它自己的目录。
   */
  const onBrowse = async () => {
    // 侧栏 `+` 菜单的「添加本地文件夹…」/「打开目录」永远面向本机槽位：活动
    // 槽位可能是远端服务器，此时既不能弹那台机器的 `RemoteDirPicker`，也不能
    // 把本机路径加进它的最近目录（spec §6.1）。
    if (!isTauriRuntime() || isRemoteClient()) {
      remotePickerLinkPrimaryRef.current = null;
      cancelPendingDirPick();
      setRemotePickerSlot(LOCAL_SLOT);
      setRemotePickerOpen(true);
      return;
    }
    const dir = await pickLocalDirAndAdd(LOCAL_SLOT);
    if (!dir) return;
    // 有草稿入口：只进草稿并预选目录，发首条消息时才建会话（spec §3.1）。
    // 优先走「添加工作区」落位回调：草稿态原地补填 cwd，不清空已输入内容。
    if (onWorkspaceBrowsed) {
      onWorkspaceBrowsed(dir, LOCAL_SLOT);
      return;
    }
    if (onEnterDraft) {
      onEnterDraft(dir, LOCAL_SLOT);
      return;
    }
    // 未注入草稿入口时的回退（旧行为：立即新建）。
    await newThread(dir);
  };

  /**
   * 草稿提交时确保有目标目录：本机弹原生选择器；远端/浏览器打开
   * `RemoteDirPicker` 并等待用户选定。选定路径先加入工作区并刷新；取消返回 null。
   */
  const ensureDraftCwd = async (slot?: Slot): Promise<string | null> => {
    // 目标槽位是草稿自己的槽位（不是活动槽位）：活动槽位可能停在别的服务器上，
    // 本机草稿不能因此弹出远端选择器。
    const targetSlot = slot ?? activeSlotRef.current;
    if (isTauriRuntime() && usesLocalPaths(targetSlot) && !isRemoteClient()) {
      return pickLocalDirAndAdd(targetSlot);
    }
    remotePickerLinkPrimaryRef.current = null;
    // 同一时刻只留一个等待者：已有等待者时先以「取消」结束它。
    cancelPendingDirPick();
    setRemotePickerSlot(targetSlot);
    setRemotePickerOpen(true);
    return new Promise<string | null>((resolve) => {
      pendingDirPickRef.current = resolve;
    });
  };

  /**
   * 侧栏入口：进入草稿态（带 cwd 则预选该目录）；无草稿入口时回退旧行为。
   *
   * `slot` 来自远程工作区的「在此新建会话」：草稿挂到该服务器上（按需建连）。
   */
  const onNew = async (cwd?: string, slot?: Slot) => {
    if (onEnterDraft) {
      if (slot === undefined) onEnterDraft(cwd ?? undefined);
      else onEnterDraft(cwd ?? undefined, slot);
      return;
    }
    if (cwd) {
      await newThread(cwd);
      // thread/start 会顺带把该目录写入最近目录索引。
      await sess.refreshWorkspaces();
    } else {
      await onBrowse();
    }
  };

  /**
   * 侧栏 `+` 菜单的「从 <label> 选择文件夹…」：把目录选择器绑定到该服务器，
   * 按需建连后打开。确认后由 `selectRemoteDir` 发 `workspace/add` 并挂草稿。
   */
  const browseRemoteServer = async (serverId: Slot): Promise<void> => {
    remotePickerLinkPrimaryRef.current = null;
    cancelPendingDirPick();
    setRemotePickerSlot(serverId);
    if (serverId !== LOCAL_SLOT) {
      await ensureSlotConnected?.(serverId);
    }
    setRemotePickerOpen(true);
  };

  /**
   * 关联文件夹：原生选目录 → `workspace/link` → 刷新分组与最近目录。
   *
   * 关联只在**新建会话时**快照进 `ThreadMeta.extra_roots`，所以这里不需要碰任何
   * 已在跑的会话：它们的根集在设计上就固定了（改关联只影响之后新建的会话）。
   */
  const linkFolder = async (primary: string, slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    // 没有 Tauri dialog（纯浏览器 / 远端）时由 `RemoteDirPicker` 选目录：
    // 先记下主根，选择器确认后走 `selectRemoteDir` 发 `workspace/link`。
    if (!isTauriRuntime() || !usesLocalPaths(targetSlot)) {
      remotePickerLinkPrimaryRef.current = primary;
      cancelPendingDirPick();
      setRemotePickerSlot(targetSlot);
      setRemotePickerOpen(true);
      return;
    }
    let child: string | null = null;
    try {
      child = await pickDirectory();
      if (!child) return;
      const c =
        registryRef.current.get(targetSlot) ??
        (targetSlot === activeSlotRef.current ? clientRef.current : null);
      await c?.request("workspace/link", { primary, child });
    } catch (e) {
      setCurrentError(formatError(e));
      return;
    }
    // 成功后刷新：附属根要从顶层分组挪进主根的嵌套小节，两份数据都得重新拉。
    // 刷新发给目标槽位：活动槽位可能是另一台机器。
    await sess.refreshThreads(targetSlot);
    await sess.refreshWorkspaces(targetSlot);
  };

  /**
   * `RemoteDirPicker` 的确认回调：有关联主根时关联，否则加入工作区并进入草稿。
   *
   * 槽位路由（spec §6.1）：选择器绑定的槽位（`remotePickerSlot`）决定
   * `workspace/add` 发给哪台机器——用户在看着本机会话时也可以从 `+` 菜单/草稿
   * `WorkspaceBubble` 为某台服务器选目录。远程槽位确认时还要：
   * 按需建连、把目录记进该服务器的持久化工作区（`remote_workspace_add`）、
   * 展开侧栏里对应的远程工作区、对齐活动槽位并让草稿挂到该槽位。
   */
  const selectRemoteDir = async (path: string): Promise<void> => {
    const slot = remotePickerSlotRef?.current ?? activeSlotRef.current;
    const isRemote = slot !== LOCAL_SLOT;
    const clientFor = (): RpcClient | null =>
      registryRef.current.get(slot) ??
      (slot === activeSlotRef.current ? clientRef.current : null);
    const ensureClient = async (): Promise<RpcClient | null> => {
      let client = clientFor();
      if (client === null && isRemote && ensureSlotConnected) {
        await ensureSlotConnected(slot);
        client = clientFor();
      }
      return client;
    };
    const primary = remotePickerLinkPrimaryRef.current;
    if (primary !== null) {
      // 成功前不清待关联主根：`RemoteDirPicker` 会把失败内联显示并留在弹窗里，
      // 用户重试时必须仍走 `workspace/link`，不能退化成 `workspace/add`。
      // 取消关闭由 `closeRemotePicker` 负责清掉。
      const linkClient = await ensureClient();
      // 远端建连失败时中止：让 `RemoteDirPicker` 留在弹窗里内联报错，而不是关掉
      // 弹窗假装已确认。
      if (linkClient === null && isRemote) throw new Error(translate("app.remoteDraftOffline"));
      // 请求失败原样抛给选择器（内联显示）；成功前不清待关联主根。
      await linkClient?.request("workspace/link", { primary, child: path });
      remotePickerLinkPrimaryRef.current = null;
      await sess.refreshThreads(slot);
      await sess.refreshWorkspaces(slot);
      return;
    }
    const client = await ensureClient();
    // 远端建连失败时中止：不能继续持久化工作区、展开侧栏或把焦点留在死槽位；
    // 抛给选择器让它内联显示原因并留在弹窗里。
    if (client === null && isRemote) throw new Error(translate("app.remoteDraftOffline"));
    await client?.request("workspace/add", { path });
    if (isRemote) {
      await onRemoteWorkspaceAdded?.(slot, path);
      onExpandWorkspace?.(remoteWorkspaceKey(slot, path));
      focusSlot?.(slot);
      await sess.refreshWorkspaces(slot);
      await sess.refreshThreads(slot);
    } else {
      await sess.refreshWorkspaces(slot);
    }
    // 本机槽位的选择要显式带槽位：活动槽位可能是远端服务器，`undefined` 会让
    // `adoptBrowsedWorkspace` 回落到活动（远端）槽位。
    const slotArg = isRemote || slot !== activeSlotRef.current ? slot : undefined;
    // 草稿提交在等目录：把选中路径交回调用方，不在此处另起草稿/会话。
    const resolver = pendingDirPickRef.current;
    if (resolver) {
      pendingDirPickRef.current = null;
      resolver(path);
      return;
    }
    if (onWorkspaceBrowsed) {
      if (slotArg === undefined) onWorkspaceBrowsed(path);
      else onWorkspaceBrowsed(path, slotArg);
      return;
    }
    if (onEnterDraft) {
      if (slotArg === undefined) onEnterDraft(path);
      else onEnterDraft(path, slotArg);
      return;
    }
    await newThread(path);
  };

  /** 关掉 `RemoteDirPicker`：清掉待关联主根，并把等待中的草稿目录请求以取消结束。 */
  const closeRemotePicker = (): void => {
    const resolver = pendingDirPickRef.current;
    pendingDirPickRef.current = null;
    resolver?.(null);
    remotePickerLinkPrimaryRef.current = null;
    setRemotePickerOpen(false);
  };

  /** 解除关联。失败也刷新，保证 UI 与服务端一致（与 removeWorkspace 同口径）。 */
  const unlinkFolder = async (child: string, slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    const c =
      registryRef.current.get(targetSlot) ??
      (targetSlot === activeSlotRef.current ? clientRef.current : null);
    try {
      await c?.request("workspace/unlink", { child });
    } catch (e) {
      setCurrentError(formatError(e));
    }
    await sess.refreshThreads(targetSlot);
    await sess.refreshWorkspaces(targetSlot);
  };

  const renameThread = async (id: string, title: string, slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    const c = clientForSlot(targetSlot);
    if (!c) return;
    try {
      await c.request("thread/rename", { threadId: id, title });
    } catch (e) {
      setCurrentError(formatError(e));
    }
    await sess.refreshThreads(targetSlot);
  };

  /**
   * 复制一份会话，源会话不动。
   *
   * **刻意不切会话**：从侧栏复制一个会话，用户的注意力不该被抢走。新条目靠
   * `(fork)` 标题 + 更新时间出现在列表顶部，这本身就是反馈（桌面端没有 toast）。
   */
  const forkThread = async (id: string, slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    const c = clientForSlot(targetSlot);
    if (!c) return;
    try {
      await c.request("thread/fork", { threadId: id });
    } catch (e) {
      setCurrentError(formatError(e));
      return;
    }
    await sess.refreshThreads(targetSlot);
  };

  /**
   * 删除一条会话的完整流程，**不发刷新、不重渲染**。
   *
   * 单条删除与批量删除共用它：拆出来是为了让批量路径也拿到确认流程、worktree
   * 残留在 `window.alert` 里的告知、本地清理与 `currentId` 复位这一整套语义。
   * 刷新交给调用方——批量只该在整批落定后各做一次。
   *
   * `cancelled` 只表示用户在确认框上拒绝了：什么都没删，调用方不得据此刷新。
   */
  const deleteThreadInternal = async (
    id: string,
    slot?: Slot,
  ): Promise<{ status: "deleted" | "cancelled" } | { status: "error"; message: string }> => {
    const targetSlot = slot ?? activeSlotRef.current;
    const c = clientForSlot(targetSlot);
    if (!c) return { status: "cancelled" };
    // 删除成功后若 worktree 回收失败，会话本身已经没了、无法在应用内再删一次；
    // 若不在这里弹给用户，残留在磁盘上的那个目录就成了他永远看不见的孤儿。
    // 于是把「删除失败」的成功响应记下来，等确认流程走完再统一告知。
    let failed: { path: string; reason: string } | null = null;
    try {
      // 删除是不可逆的，而这个会话可能还有子代理在跑、或挂着一张卡片 worktree。
      // 服务端在未带强制标记时只回答「还有几个子代理 / worktree 将删还是留」，
      // 不动任何东西；据此问一句，用户同意后才带强制标记重发。子代理活在 daemon
      // 里，worktree 是不可逆的磁盘目录，都不能不问自删。
      const first = await c.request<{
        status?: string;
        active_children?: number;
        worktree?: {
          path: string;
          action: "remove" | "keep";
          reason: string;
          removed?: boolean;
        };
      }>("thread/delete", { threadId: id });
      if (first?.worktree?.removed === false) {
        failed = { path: first.worktree.path, reason: first.worktree.reason };
      }
      if (first?.status === "needs_confirmation") {
        const count = first.active_children ?? 0;
        const lines: string[] = [];
        if (count > 0) {
          lines.push(tr("app.delete.childrenRunning", { count }));
        }
        if (first.worktree) {
          lines.push(
            first.worktree.action === "remove"
              ? tr("app.delete.worktreeRemove", {
                  path: first.worktree.path,
                  reason: first.worktree.reason,
                })
              : tr("app.delete.worktreeKeep", { reason: first.worktree.reason }),
          );
        }
        // 兜底：后端返回了需要确认、却没给出任何可读原因时，绝不弹空框。
        if (lines.length === 0) lines.push(tr("app.delete.irreversible"));
        lines.push(tr("app.delete.continue"));
        const ok = window.confirm(lines.join("\n"));
        if (!ok) return { status: "cancelled" };
        const forced = await c.request<{
          worktree?: {
            path: string;
            action: "remove" | "keep";
            reason: string;
            removed?: boolean;
          };
        }>("thread/delete", { threadId: id, force: true });
        if (forced?.worktree?.removed === false) {
          failed = {
            path: forced.worktree.path,
            reason: forced.worktree.reason,
          };
        }
      }
    } catch (e) {
      return { status: "error", message: formatError(e) };
    }
    if (failed) {
      // 会话已删除，应用内无法重删；这里把残留的 worktree 路径与 git 报错原样
      // 告诉用户，让他能自己去处理，而不是让目录无声地留在磁盘上。
      window.alert(
        tr("app.delete.worktreeLeft", {
          path: failed.path,
          reason: failed.reason,
        }),
      );
    }
    // dismissedApprovals 以 approval id 为键;删除 thread 前先摘掉它名下那条
    // 审批,否则按 thread id delete 是 no-op 且会留下永不过期的条目。
    const v = store.peek(id);
    if (v?.approval) dismissedApprovals.current.delete(v.approval.id);
    store.drop(id);
    residencyRef.current.forget(id);
    evictedTranscripts.current.delete(id);
    // 删除会话：先停掉可能仍在计时的回放看门狗（设计 §6 不变量 5）。
    syncWatchdogs.current.get(id)?.stop();
    syncWatchdogs.current.delete(id);
    warm.current.delete(id);
    sess.forgetView(id);
    // 这条会话不存在了：它的轨迹记录（含草稿与令牌）一并丢弃。按槽位 + 绑定
    // 代际定点删除，别的绑定上同名的 thread id 不受影响。
    trace.controller.dropThread(
      targetSlot,
      serverBindingGeneration(targetSlot),
      id,
    );
    // 会话已删:内容缓存与在途的落盘/预填登记一并清掉,否则下次冷启会把一个
    // 服务端已经没有的会话画回侧栏里。
    deleteCachedContent(id);
    persistTimers.current.delete(id);
    cachedAt.current.delete(id);
    if (id === sess.currentId) {
      bumpNavRev();
      sideSession.closeSide();
      sess.setCurrentId(null);
      // 记住值也一并清掉：否则下次冷启动会去找一个已经不存在的会话。
      writeSelectedThread(localStorage, null);
      // 没有当前会话了，面板也必须退场：留着就是一片无主的旧内容。
      trace.controller.close();
      sess.setPanelOpen(false);
      // 删掉当前会话也是导航：主区域若还占着项目看板，用户会以为删除没生效。
      // 与 `newThread` 同理，这条路径不经过 `selectThread`。
      setKanbanProject(null);
    }
    // 会话已删：与它相关的跨端熔断计数一并清掉（spec §6.4）。
    onPeerRelayThreadReset?.(id, targetSlot);
    return { status: "deleted" };
  };

  /** 单条删除：保持既有外部行为——出错写错误位并重渲染，取消则什么都不做。 */
  const deleteThread = async (id: string, slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    const result = await deleteThreadInternal(id, slot);
    if (result.status === "error") {
      setCurrentError(result.message);
      return;
    }
    if (result.status === "cancelled") return;
    // 删除已从 store 里摘掉视图（`store.drop` 会通知），这里只需重拉列表。
    await sess.refreshThreads(targetSlot);
  };

  /** 置顶 / 取消置顶；成功后重拉列表，以服务端顺序为权威。 */
  const onTogglePin = async (id: string, next: boolean, slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    const c = clientForSlot(targetSlot);
    if (!c) return;
    try {
      await c.request("thread/setPinned", { threadId: id, pinned: next });
      await sess.refreshThreads(targetSlot);
    } catch (e) {
      setCurrentError(formatError(e));
      // 失败也要重拉：本地不做乐观更新，UI 不能停在"看起来置顶了"的状态。
      await sess.refreshThreads(targetSlot);
    }
  };

  /**
   * 设置 / 恢复组长头像（`null` = 恢复默认）。
   *
   * 与置顶/标签不同，这里做**乐观更新**：头像切换要求即时反馈，等一次 RPC 往返
   * 就会「点了没反应」。先把本地 `groups`/`pinned` 里该会话的 `avatar` 改掉，
   * 失败再回滚到旧值并提示错误。服务端随后广播 `thread/avatarChanged`，届时
   * 通知路由会用权威值再落一次笔（幂等）。
   */
  const handleSetLeadAvatar = async (
    id: string,
    avatar: string | null,
    slot?: Slot,
  ) => {
    const c = clientForSlot(slot ?? activeSlotRef.current);
    if (!c) return;
    const prevGroups = sess.groupsRef.current;
    const prevPinned = sess.pinnedRef.current;
    const optimistic = applyAvatarChange(prevGroups, prevPinned, id, avatar);
    // 两个 `useState` setter 各自驱动重渲染，无需额外的手动刷新。
    sess.setGroups(optimistic.groups);
    sess.setPinned(optimistic.pinned);
    try {
      await c.request("thread/setAvatar", { threadId: id, avatar });
    } catch (e) {
      // 回滚到点击前的快照（不是「再改回旧头像」：这期间别处可能已改动列表）。
      sess.setGroups(prevGroups);
      sess.setPinned(prevPinned);
      setCurrentError(tr("app.avatarFailed", { error: formatError(e) }));
    }
  };

  /** 设置 / 清除某会话的颜色标签；成功后重拉列表，以服务端为权威。 */
  const onSetTag = async (id: string, tag: TagId | null, slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    const c = clientForSlot(targetSlot);
    if (!c) return;
    try {
      await c.request("thread/setTag", { threadId: id, tag });
      await sess.refreshThreads(targetSlot);
    } catch (e) {
      setCurrentError(formatError(e));
      // 失败也要重拉：本地不做乐观更新，UI 不能停在「看起来打上了」的状态。
      await sess.refreshThreads(targetSlot);
    }
  };

  /**
   * 批量动作的失败汇总：全批只有一条失败时原样说，否则报「几项里失败几项」。
   *
   * 逐条弹窗会让一批 10 条的错误糊满屏幕，只报最后一条又会让用户以为前面的
   * 都成功了。首条错误足以让用户判断原因（同一批往往是同一个原因，如会话正
   * 在跑），其余由「N/M」给出规模。
   */
  const summarizeBatchErrors = (errors: string[], total: number): string =>
    errors.length === 1 && total === 1
      ? errors[0]
      : tr("app.batchErrors", { failed: errors.length, total, first: errors[0] });

  /**
   * 批量删除：**串行**逐条走完整删除流程。
   *
   * 不能并行——每条都可能弹一个阻塞确认框，多个 `window.confirm` 叠在一起
   * 用户根本分不清回答的是哪一条。串行也让每条的处理顺序与服务端所见一致。
   * 整批结束后只刷一次列表、只重渲染一次：逐条刷会让侧栏闪动 N 次。
   */
  const batchDeleteThreads = async (ids: string[], slot?: Slot) => {
    if (ids.length === 0) return;
    const targetSlot = slot ?? activeSlotRef.current;
    const errors: string[] = [];
    let touched = false;
    for (const id of ids) {
      const result = await deleteThreadInternal(id, targetSlot);
      if (result.status === "error") {
        errors.push(result.message);
        touched = true;
      } else if (result.status === "deleted") {
        touched = true;
      }
      // `cancelled` 什么都没删：不刷新，也不影响其余条目。
    }
    if (errors.length > 0) setCurrentError(summarizeBatchErrors(errors, ids.length));
    if (!touched) return;
    await sess.refreshThreads(targetSlot);
  };

  /**
   * 批量 fork / 置顶 / 打标签：三者都是彼此独立的幂等写，可以并行。
   *
   * 用 `allSettled` 而不是 `all`：一条失败不该把其余已成功的回包丢掉——它们
   * 在服务端已经生效，列表刷新会把结果带回来。失败的只汇总成一条错误。
   */
  const runBatchWrites = async (
    ids: string[],
    write: (id: string) => Promise<unknown>,
    slot?: Slot,
  ): Promise<void> => {
    if (ids.length === 0) return;
    const results = await Promise.allSettled(ids.map(write));
    const errors = results
      .filter((r): r is PromiseRejectedResult => r.status === "rejected")
      .map((r) => formatError(r.reason));
    if (errors.length > 0) setCurrentError(summarizeBatchErrors(errors, ids.length));
    await sess.refreshThreads(slot ?? activeSlotRef.current);
  };

  const batchForkThreads = (ids: string[], slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    const c = clientForSlot(targetSlot);
    if (!c) return Promise.resolve();
    return runBatchWrites(
      ids,
      (id) => c.request("thread/fork", { threadId: id }),
      targetSlot,
    );
  };

  const batchTogglePin = (ids: string[], next: boolean, slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    const c = clientForSlot(targetSlot);
    if (!c) return Promise.resolve();
    return runBatchWrites(
      ids,
      (id) => c.request("thread/setPinned", { threadId: id, pinned: next }),
      targetSlot,
    );
  };

  const batchSetTag = (ids: string[], tag: TagId | null, slot?: Slot) => {
    const targetSlot = slot ?? activeSlotRef.current;
    const c = clientForSlot(targetSlot);
    if (!c) return Promise.resolve();
    return runBatchWrites(
      ids,
      (id) => c.request("thread/setTag", { threadId: id, tag }),
      targetSlot,
    );
  };

  /**
   * 保存单个颜色标签的显示名。
   *
   * 只提交改动的那一个键（服务端按键合并），成功后用**服务端**读回的覆盖项重建
   * 本地映射——服务端是权威，本端不自行猜测合并结果。广播随后到达，两端一致。
   */
  const saveTagName = async (tagId: TagId, name: string) => {
    // 全局设置一律写**本机**槽位（CONTRACTS「Frontend slot semantics」）：
    // 用户在这里改的是本机的标签显示名，不是某台服务器的。
    const c = registryRef.current.get(LOCAL_SLOT) ?? clientRef.current;
    if (!c) return;
    try {
      await c.request("ui/settings/write", { tag_names: { [tagId]: name } });
      // 服务端随后广播 `ui/tagNames/updated`，由路由里的 `setTagOverrides` 落笔并
      // 触发重渲染；这里不再本地兜底。
    } catch (e) {
      setCurrentError(formatError(e));
    }
  };

  /** 置顶分区内拖拽排序落盘；乐观更新 + 失败回滚重拉。 */
  const onReorderPinned = async (orderedIds: string[]) => {
    const c = clientRef.current;
    if (!c) return;
    const prev = sess.pinned;
    const byId = new Map(prev.map((t) => [t.thread_id, t]));
    // 乐观：先按落点顺序重排，`pin_seq` 的权威值仍由服务端在重拉时给出。
    sess.setPinned(
      orderedIds
        .map((id) => byId.get(id))
        .filter((t): t is ThreadSummary => !!t),
    );
    try {
      await c.request("thread/reorderPinned", { threadIds: orderedIds });
    } catch (e) {
      setCurrentError(formatError(e));
      sess.setPinned(prev);
      await sess.refreshThreads();
    }
  };

  /** 切换当前 thread 的权限模式;仅当 RPC 成功后才更新本地状态。 */
  const setThreadMode = async (next: ThreadMode) => {
    const c = clientRef.current;
    const id = store.currentId;
    if (!c || !id) return;
    try {
      await c.request(
        "thread/setPermissionMode",
        setPermissionModeParams(id, next),
      );
      store.setMode(id, next);
      // 实时记忆：新建会话沿用最近一次成功切换的模式（spec §2.3）。
      patchNewThreadDefaults(activeSlotRef.current, { mode: next });
    } catch (e) {
      setCurrentError(formatError(e));
    }
  };

  /**
   * 记下某会话模型选择器写入成功后的**已应用**覆盖值。
   *
   * 只更新被点名的那条会话：写入在途时用户可能已切走，按 id 落笔才不会落到别人
   * 头上。写入方（ModelPicker）已确认 RPC 成功、并以服务端回包为准，这里不再乐观
   * 推断。跨客户端改的走 `thread/modelChanged` 通知。
   */
  const changeThreadModel = (
    id: string,
    ref: string | null,
    model: string | null,
  ) => {
    const view = store.peek(id);
    if (!view) return;
    if (view.info) {
      const prevInfo = view.info;
      store.setInfo(id, {
        ...prevInfo,
        model_ref: ref,
        model: model ?? prevInfo.model,
      });
    }
    const slot = activeSlotRef.current;
    patchNewThreadDefaults(slot, { modelRef: ref });
    // 新模型不支持原记忆的 reasoning effort 时，记忆同步清成 null（spec §2.3）。
    // 能力在 `model/list` 里，读不到或能力未知时不清理。
    const c = clientRef.current;
    if (c) {
      void clearUnsupportedRememberedEffort(
        (method, params) => c.request(method, params),
        slot,
        ref,
      ).catch(() => {});
    }
  };

  /**
   * 记下某会话 effort 控件写入成功后的**已应用**档位（`null` = 已清除覆盖）。
   *
   * 与 `changeThreadModel` 同理：只更新被点名的那条会话，写入在途时用户可能已切走，
   * 按 id 落笔才不会落到别人头上。写入方（ModelPicker）已确认 RPC 成功、并以服务端
   * 回包为准，这里不再乐观推断。跨客户端改的走 `thread/reasoningEffortChanged`。
   */
  const changeThreadEffort = (id: string, effort: string | null) => {
    if (!store.peek(id)) return;
    store.setReasoningEffort(id, effort);
    // 实时记忆：新建会话沿用最近一次成功切换的 effort（spec §2.3）。
    patchNewThreadDefaults(activeSlotRef.current, { reasoningEffort: effort });
  };

  return {
    newThread,
    deleteThreadInternal,
    deleteThread,
    renameThread,
    forkThread,
    onTogglePin,
    onReorderPinned,
    onSetTag,
    handleSetLeadAvatar,
    saveTagName,
    batchDeleteThreads,
    batchTogglePin,
    batchSetTag,
    batchForkThreads,
    setThreadMode,
    changeThreadModel,
    changeThreadEffort,
    removeWorkspace,
    browseWorkspace: onBrowse,
    browseRemoteServer,
    selectRemoteDir,
    closeRemotePicker,
    onNew,
    linkFolder,
    unlinkFolder,
    maybePrewarmRuntime,
    ensureDraftCwd,
  };
}
