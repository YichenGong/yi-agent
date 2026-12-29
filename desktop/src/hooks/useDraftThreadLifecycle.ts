/**
 * `App.tsx` 的「新建会话草稿态生命周期」关注点。
 *
 * 从 `App` 原样搬出：草稿进入/清空、草稿字段修改（workspace/mode/model/effort）、
 * 目录浏览选择、新建参数默认值记忆与看板项目安全切换。搬迁是**逐字**的——这些
 * 函数连着草稿重入清理、旁支退出与模型切换后的 effort 清理，任何"顺手整理"都
 * 容易踩到不变量，故函数体一个字符不改（唯一改动是 `ensureDraftCwd` 经 ref 桥接，
 * 见下）。
 *
 * 依赖经 `deps` 整体注入：它们全是 `App` 的闭包（refs、store、sess 快照、状态
 * setter）。`current` 保持渲染期快照（不是 ref）——搬移前 `enterDraftThread` 读的
 * 就是当次渲染的绑定值。模块级导入（`readNewThreadDefaults` / `resolveDraftCwd` /
 * `patchNewThreadDefaults` / `clearUnsupportedRememberedEffort` /
 * `DRAFT_ATTACHMENT_KEY`）直接在此文件导入，无需注入。
 *
 * `browseDraftWorkspace` 调用的 `ensureDraftCwd` 由 `useThreadMutations` 返回，而
 * 该 hook 在本 hook 之后才创建（它消费这里的 `enterDraftThread`）。用 ref 桥接拿到
 * 最新实现——与 `App` 里的 `ensureRuntimeActiveRef` 同一模式，避免 const 的 TDZ；
 * `browseDraftWorkspace` 只由用户交互触发，届时 ref 已指向真实实现，行为不变。
 */
import { DRAFT_ATTACHMENT_KEY, type DraftThread } from "../lib/draftThread";
import {
  patchNewThreadDefaults,
  readNewThreadDefaults,
  resolveDraftCwd,
} from "../lib/newThreadDefaults";
import { clearUnsupportedRememberedEffort } from "../lib/newThreadEffort";
import type { PendingAttachment } from "../lib/attachmentLimits";
import type { PendingQuote } from "../lib/textQuoteAnchor";
import type { RpcClient } from "../lib/rpc";
import type { Slot } from "../lib/slots";
import type { ThreadMode } from "../lib/threadPermissionMode";
import type { ThreadStore, ThreadView } from "../lib/threadStore";
import type { Workspace } from "../lib/protocol";

export interface UseDraftThreadLifecycleDeps {
  /** 当前活动槽位；判据一律读 `current`，不捕获渲染期快照。 */
  activeSlotRef: { current: Slot };
  /** 取当前的 RPC 客户端；`changeDraftModel` 未连接时跳过 effort 清理。 */
  clientRef: { current: RpcClient | null };
  /**
   * 渲染期的当前会话视图快照（`sess.currentId ? store.view(sess.currentId) : null`）。
   *
   * 搬移前 `enterDraftThread` 读的就是这个绑定值（不是 ref），故原样按值注入。
   */
  current: ThreadView | null;
  /** 草稿对象 ref；与 `draftThread` state 同步。 */
  draftThreadRef: { current: DraftThread | null };
  /**
   * 目录选择（`useThreadMutations` 的 `ensureDraftCwd`）。
   *
   * 该 hook 在本 hook 之后创建，用 ref 桥接拿最新实现（与 `ensureRuntimeActiveRef`
   * 同一模式）；调用时机只在用户交互之后，届时已指向真实实现。
   */
  ensureDraftCwdRef: { current: () => Promise<string | null> };
  /** 会话态（草稿进入要读工作区列表并清选中/收侧栏面板）。 */
  sess: {
    workspaces: Workspace[];
    setCurrentId: (id: string | null) => void;
    setPanelOpen: (open: boolean) => void;
  };
  /** 写/清草稿错误提示。 */
  setDraftError: (msg: string | null) => void;
  /** 写草稿对象 state。 */
  setDraftThread: (draft: DraftThread | null) => void;
  /** 写看板项目 state。 */
  setKanbanProject: (cwd: string | null) => void;
  /** 待发附件 map state（草稿键为 `DRAFT_ATTACHMENT_KEY`）。 */
  setPending: (
    update: (
      prev: Record<string, PendingAttachment[]>,
    ) => Record<string, PendingAttachment[]>,
  ) => void;
  /** 待发引用 map state（草稿键为 `DRAFT_ATTACHMENT_KEY`）。 */
  setPendingQuotes?: (
    update: (
      prev: Record<string, PendingQuote[]>,
    ) => Record<string, PendingQuote[]>,
  ) => void;
  /** 旁支会话句柄（草稿进入要退出旁支）。 */
  sideSessionRef: { current: { closeSide: (reason?: string) => void } };
  /** 会话存储（草稿进入要清选中）。 */
  store: ThreadStore;
  /** 子代理轨迹（草稿进入要收起轨迹视图）。 */
  trace: { controller: { close: () => void } };
}

export function useDraftThreadLifecycle({
  activeSlotRef,
  clientRef,
  current,
  draftThreadRef,
  ensureDraftCwdRef,
  sess,
  setDraftError,
  setDraftThread,
  setKanbanProject,
  setPending,
  setPendingQuotes,
  sideSessionRef,
  store,
  trace,
}: UseDraftThreadLifecycleDeps) {
  /**
   * 退出新建草稿态：清 `draftThread`、草稿错误与 `__draft__` 附件。
   *
   * 注意不能先调 `store.view`/`setDraftState` 之类去「清空」草稿——草稿没有
   * 真实 thread id，不往 store 写任何东西。
   */
  const clearDraftState = (): void => {
    draftThreadRef.current = null;
    setDraftThread(null);
    setDraftError(null);
    setPending((prev) => {
      if (!(DRAFT_ATTACHMENT_KEY in prev)) return prev;
      return { ...prev, [DRAFT_ATTACHMENT_KEY]: [] };
    });
    setPendingQuotes?.((prev) => {
      if (!(DRAFT_ATTACHMENT_KEY in prev)) return prev;
      return { ...prev, [DRAFT_ATTACHMENT_KEY]: [] };
    });
  };

  /**
   * 进入新建会话草稿态（spec §2.1 / §3.1）。
   *
   * - 先抓当前会话的工作区（清选中后就读不到了）；
   * - 默认值按优先级解析：显式 `preferredCwd` → 当前会话 cwd → 记忆 cwd →
   *   第一个可用 workspace → null；
   * - mode / modelRef / reasoningEffort 取本槽位记忆，mode 回退 `"normal"`；
   * - 清选中并收起会话附属视图（看板/旁支/轨迹），发首条消息时才真正建线；
   *   离开活动的旁问必须先 closeSide，否则 `conversation.kind === "side"` 会让用户
   *   停在旁支视图里，既看不到草稿首页也看不到工作区气泡。
   */
  const enterDraftThread = (preferredCwd?: string | null): void => {
    const currentThreadCwd = current?.info?.cwd ?? null;
    const defaults = readNewThreadDefaults(activeSlotRef.current);
    const cwd = resolveDraftCwd({
      preferredCwd: preferredCwd ?? undefined,
      currentThreadCwd,
      rememberedCwd: defaults.cwd ?? undefined,
      workspaces: sess.workspaces,
    });
    const draft: DraftThread = {
      cwd,
      mode: defaults.mode ?? "normal",
      modelRef: defaults.modelRef ?? null,
      reasoningEffort: defaults.reasoningEffort ?? null,
      text: "",
      links: [],
    };
    draftThreadRef.current = draft;
    setDraftThread(draft);
    setDraftError(null);
    // 草稿态重入（如草稿 A 里挂了附件，又从工作区 B 右键「新建会话」）：旧草稿的
    // 文本/链接随新 draft 重置，待发附件也必须一并清掉，否则 A 的附件会带给 B。
    setPending((prev) => {
      if (!(DRAFT_ATTACHMENT_KEY in prev)) return prev;
      return { ...prev, [DRAFT_ATTACHMENT_KEY]: [] };
    });
    setPendingQuotes?.((prev) => {
      if (!(DRAFT_ATTACHMENT_KEY in prev)) return prev;
      return { ...prev, [DRAFT_ATTACHMENT_KEY]: [] };
    });
    store.clearSelection();
    sess.setCurrentId(null);
    // 与切会话同款：新建草稿也是导航，活动旁问要退出并销毁（迟到的 `side/open`
    // 回包不得把用户拽回旁支，且草稿首页要求 `conversation.kind === "main"`）。
    sideSessionRef.current.closeSide("new-draft");
    sess.setPanelOpen(false);
    trace.controller.close();
    setKanbanProject(null);
  };

  const dismissDraftError = (): void => setDraftError(null);

  /** 当前草稿对象的更新（同步 ref，保证连续调用读到最新值）。 */
  const updateDraft = (updater: (draft: DraftThread) => DraftThread): void => {
    const prev = draftThreadRef.current;
    if (prev === null) return;
    const next = updater(prev);
    draftThreadRef.current = next;
    setDraftThread(next);
  };

  /** 草稿工作区切换：记住新工作区并更新草稿。 */
  const changeDraftWorkspace = (cwd: string | null): void => {
    if (cwd !== null) {
      patchNewThreadDefaults(activeSlotRef.current, { cwd });
    }
    updateDraft((d) => ({ ...d, cwd: cwd ?? d.cwd }));
  };

  /** 草稿权限模式切换：实时记忆（spec §2.3）。 */
  const changeDraftMode = (mode: ThreadMode): void => {
    patchNewThreadDefaults(activeSlotRef.current, { mode });
    updateDraft((d) => ({ ...d, mode }));
  };

  const changeDraftModel = (ref: string | null, _model: string | null): void => {
    const slot = activeSlotRef.current;
    patchNewThreadDefaults(slot, { modelRef: ref });
    updateDraft((d) => ({ ...d, modelRef: ref }));
    // 规格 §2.3：切模型后若记忆的 reasoningEffort 不被新模型支持，同步清掉；
    // 草稿仍在同一模型时一并清空（与已有会话路径共用同一条清理口径）。
    const call = clientRef.current;
    if (call === null) return;
    void clearUnsupportedRememberedEffort((m, params) => call.request(m, params), slot, ref)
      .then((res) => {
        if (!res.cleared) return;
        updateDraft((d) => (d.modelRef === ref ? { ...d, reasoningEffort: null } : d));
      })
      .catch(() => {});
  };

  const changeDraftEffort = (effort: string | null): void => {
    patchNewThreadDefaults(activeSlotRef.current, { reasoningEffort: effort });
    updateDraft((d) => ({ ...d, reasoningEffort: effort }));
  };

  /**
   * 草稿态从 WorkspaceBubble 浏览目录或提交时补 cwd：走目录选择（本机原生 /
   * 远端 picker），选中后加入工作区、刷新列表并更新草稿。
   */
  const browseDraftWorkspace = (): void => {
    void ensureDraftCwdRef.current().then((picked) => {
      if (picked === null) return;
      changeDraftWorkspace(picked);
    });
  };

  /** 草稿态选工作区（WorkspaceBubble 菜单项）：只改草稿 + 记忆。 */
  const selectDraftWorkspace = (cwd: string): void => {
    changeDraftWorkspace(cwd);
  };

  /** 记忆补丁：供 composer 草稿提交与切换时清理使用。 */
  const persistNewThreadDefaults = (patch: Parameters<typeof patchNewThreadDefaults>[1]): void => {
    patchNewThreadDefaults(activeSlotRef.current, patch);
  };

  /** 打开看板时退出草稿态；关闭看板（null）不动草稿。 */
  const setKanbanProjectSafe = (cwd: string | null): void => {
    if (cwd !== null) clearDraftState();
    setKanbanProject(cwd);
  };

  return {
    clearDraftState,
    enterDraftThread,
    dismissDraftError,
    updateDraft,
    changeDraftWorkspace,
    changeDraftMode,
    changeDraftModel,
    changeDraftEffort,
    browseDraftWorkspace,
    selectDraftWorkspace,
    persistNewThreadDefaults,
    setKanbanProjectSafe,
  };
}
