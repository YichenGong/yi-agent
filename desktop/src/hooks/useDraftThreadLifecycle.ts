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
import { useRef } from "react";
import {
  DRAFT_ATTACHMENT_KEY,
  draftSlot,
  hasDraftContent,
  type DraftThread,
} from "../lib/draftThread";
import {
  patchNewThreadDefaults,
  readNewThreadDefaults,
  resolveDraftCwd,
} from "../lib/newThreadDefaults";
import { clearUnsupportedRememberedEffort } from "../lib/newThreadEffort";
import type { PendingAttachment } from "../lib/attachmentLimits";
import type { PendingQuote } from "../lib/textQuoteAnchor";
import type { RpcClient } from "../lib/rpc";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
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
  ensureDraftCwdRef: { current: (slot?: Slot) => Promise<string | null> };
  /** 静默对齐活动槽位（`useSlotSwitching.focusSlot`）。 */
  focusSlot?: (slot: Slot) => void;
  /** 确保某槽位已连接（`useSlotSwitching.ensureSlotConnected`）。 */
  ensureSlotConnected?: (slot: Slot) => Promise<unknown>;
  /** 取某槽位的最近目录列表；缺省回落到 `sess.workspaces`。 */
  workspacesForSlot?: (slot: Slot) => Workspace[];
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
  /**
   * 导航代数递增（切会话 / 切项目 / 切槽位都会递增；进入草稿也是一次导航）。
   * 让旧会话桶里残留的 `side_chat` 标签收敛（spec §4.2.4），并作废在途
   * `side/open` 回包。
   */
  bumpNavRev?: () => void;
  /** 会话存储（草稿进入要清选中）。 */
  store: ThreadStore;
  /** 子代理轨迹（草稿进入要收起轨迹视图）。 */
  trace: { controller: { close: () => void } };
  /** 当前草稿待发附件（`pending[DRAFT_ATTACHMENT_KEY]`），用于判断离开时是否暂存草稿。 */
  draftAttachments?: readonly PendingAttachment[];
  /** 当前草稿待发引用（`pendingQuotes[DRAFT_ATTACHMENT_KEY]`），用于判断离开时是否暂存草稿。 */
  draftQuotes?: readonly PendingQuote[];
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
  bumpNavRev,
  store,
  trace,
  draftAttachments = [],
  draftQuotes = [],
  focusSlot,
  ensureSlotConnected,
  workspacesForSlot,
}: UseDraftThreadLifecycleDeps) {
  /** 离开视图时暂存的非空草稿；仅存客户端内存，切槽位/发送成功时彻底清空。 */
  const stashedDraftRef = useRef<DraftThread | null>(null);

  /** 清空 `__draft__` 下的待发附件与待发引用（键不存在时保持原 map 引用）。 */
  const clearDraftBuckets = (): void => {
    setPending((prev) => {
      if (!(DRAFT_ATTACHMENT_KEY in prev)) return prev;
      return { ...prev, [DRAFT_ATTACHMENT_KEY]: [] };
    });
    setPendingQuotes?.((prev) => {
      if (!(DRAFT_ATTACHMENT_KEY in prev)) return prev;
      return { ...prev, [DRAFT_ATTACHMENT_KEY]: [] };
    });
  };

  /** 进入/恢复草稿页共用的导航收尾：清选中并收起会话附属视图。 */
  const focusDraftNavigation = (): void => {
    setDraftError(null);
    store.clearSelection();
    sess.setCurrentId(null);
    // 与切会话同款：新建草稿也是导航，活动旁问要退出并销毁（迟到的 `side/open`
    // 回包不得把用户拽回旁支，且草稿首页要求 `conversation.kind === "main"`）。
    sideSessionRef.current.closeSide("new-draft");
    // 与切会话同款：草稿也是导航。`navRev` 递增让旧会话桶里残留的 `side_chat`
    // 标签收敛（`opening` 阶段进入草稿 / 打开失败后标签仍在时，`prevSideIdRef`
    // 的「非空 → 空」判据捕不到）。
    bumpNavRev?.();
    sess.setPanelOpen(false);
    trace.controller.close();
    setKanbanProject(null);
  };

  /**
   * 彻底销毁新建草稿态：清 `draftThread`、暂存草稿、草稿错误与 `__draft__`
   * 附件/引用。发送首条消息成功、切换环境槽位时调用——这些边界必须连暂存草稿
   * 一起清掉，避免旧草稿（或本机路径 / 远端 uploadId）泄漏到下一次新建。
   *
   * 注意不能先调 `store.view`/`setDraftState` 之类去「清空」草稿——草稿没有
   * 真实 thread id，不往 store 写任何东西。
   */
  const clearDraftState = (): void => {
    stashedDraftRef.current = null;
    draftThreadRef.current = null;
    setDraftThread(null);
    setDraftError(null);
    clearDraftBuckets();
  };

  /**
   * 离开新建草稿视图（切到已有会话或打开看板）：
   * - 当前不在草稿态时直接早退，绝不覆盖此前已暂存的草稿；
   * - 草稿有未发送内容（非空白文本、链接、附件或引用）时暂存并保留 `__draft__` 桶；
   * - 草稿为空时彻底清空，避免空草稿抢占下次进入时的默认 cwd。
   */
  const leaveDraftThread = (): void => {
    const active = draftThreadRef.current;
    if (active === null) return;
    if (hasDraftContent(active, draftAttachments, draftQuotes)) {
      stashedDraftRef.current = active;
      draftThreadRef.current = null;
      setDraftThread(null);
      setDraftError(null);
      return;
    }
    clearDraftState();
  };

  /**
   * 进入新建会话草稿态（spec §2.1 / §3.1）。
   *
   * 共用导航收尾见 `focusDraftNavigation`。分四条路径：
   * - 显式 `preferredCwd`（工作区右键「New thread here」）：
   *   清空暂存草稿与旧附件/引用，按指定工作区开空白草稿；
   * - 通用入口且已在草稿态：保留当前草稿与附件/引用，只做导航收尾；
   * - 通用入口且有暂存草稿：校验 `cwd`（已删除工作区回退到有效工作区），
   *   恢复文本/链接/配置并保留附件/引用；
   * - 通用入口且无活动/暂存草稿：按既有优先级解析 `cwd` 与默认值开空白草稿。
   */
  /** 把焦点对齐到目标槽位（草稿要发给哪台机器，活动槽位就得是哪台）。 */
  const alignSlotForDraft = (target: Slot, explicit: boolean): void => {
    if (!explicit) return;
    if (target !== activeSlotRef.current) {
      focusSlot?.(target);
      // `focusSlot` 在 App 里同步改写同一个 ref；这里再兜一层，保证即便宿主
      // 没注入 `focusSlot`（旧测试）或它是异步实现，后续读到的槽位也一致。
      activeSlotRef.current = target;
    }
    if (target !== LOCAL_SLOT) {
      void ensureSlotConnected?.(target);
    }
  };

  const workspacesOf = (slot: Slot): Workspace[] =>
    workspacesForSlot ? workspacesForSlot(slot) : sess.workspaces;

  const enterDraftThread = (preferredCwd?: string | null, slot?: Slot): void => {
    const explicitWorkspace = preferredCwd != null;
    const targetSlot = slot ?? activeSlotRef.current;
    alignSlotForDraft(targetSlot, slot !== undefined);
    const currentThreadCwd = current?.info?.cwd ?? null;
    const defaults = readNewThreadDefaults(targetSlot);
    const slotWorkspaces = workspacesOf(targetSlot);

    if (!explicitWorkspace) {
      // 只在草稿本就属于目标槽位时复用；草稿挂在另一台机器上时继续走创建
      // 分支，为新槽位开出对齐后的草稿（否则槽位会错配）。
      if (
        draftThreadRef.current !== null &&
        draftSlot(draftThreadRef.current) === targetSlot
      ) {
        focusDraftNavigation();
        return;
      }
      const stashed = stashedDraftRef.current;
      if (stashed !== null && (stashed.slot ?? activeSlotRef.current) === targetSlot) {
        stashedDraftRef.current = null;
        const cwd = resolveDraftCwd({
          preferredCwd: stashed.cwd ?? undefined,
          currentThreadCwd,
          rememberedCwd: defaults.cwd ?? undefined,
          workspaces: slotWorkspaces,
        });
        const restored: DraftThread = { ...stashed, slot: targetSlot, cwd };
        draftThreadRef.current = restored;
        setDraftThread(restored);
        focusDraftNavigation();
        return;
      }
    }

    stashedDraftRef.current = null;
    const cwd = resolveDraftCwd({
      preferredCwd: preferredCwd ?? undefined,
      currentThreadCwd,
      rememberedCwd: defaults.cwd ?? undefined,
      workspaces: slotWorkspaces,
    });
    const draft: DraftThread = {
      slot: targetSlot,
      cwd,
      mode: defaults.mode ?? "normal",
      modelRef: defaults.modelRef ?? null,
      reasoningEffort: defaults.reasoningEffort ?? null,
      text: "",
      links: [],
      persistentMode: false,
    };
    draftThreadRef.current = draft;
    setDraftThread(draft);
    // 草稿态重入（如草稿 A 里挂了附件，又从工作区 B 右键「新建会话」）：旧草稿的
    // 文本/链接随新 draft 重置，待发附件也必须一并清掉，否则 A 的附件会带给 B。
    clearDraftBuckets();
    focusDraftNavigation();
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

  /**
   * 草稿工作区切换：记住新工作区并更新草稿。
   *
   * `slot` 提供时对齐活动槽位并把草稿改挂到该槽位（选中的是远端工作区时，
   * 首条消息与默认值都必须落到那台服务器上）。
   */
  const changeDraftWorkspace = (cwd: string | null, slot?: Slot): void => {
    const targetSlot = slot ?? draftThreadRef.current?.slot ?? activeSlotRef.current;
    alignSlotForDraft(targetSlot, slot !== undefined);
    if (cwd !== null) {
      patchNewThreadDefaults(targetSlot, { cwd });
    }
    updateDraft((d) => ({ ...d, slot: targetSlot, cwd: cwd ?? d.cwd }));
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
    // 草稿在哪个槽位，目录选择就面向哪个槽位：本机草稿不能因活动槽位在远端
    // 而弹出那台服务器的 `RemoteDirPicker`。
    const slot =
      draftThreadRef.current !== null
        ? draftSlot(draftThreadRef.current)
        : activeSlotRef.current;
    void ensureDraftCwdRef.current(slot).then((picked) => {
      if (picked === null) return;
      changeDraftWorkspace(picked, slot);
    });
  };

  /** 草稿态选工作区（WorkspaceBubble 菜单项）：只改草稿 + 记忆并按需对齐槽位。 */
  const selectDraftWorkspace = (cwd: string, slot?: Slot): void => {
    changeDraftWorkspace(cwd, slot);
  };

  /**
   * 侧栏「添加工作区」或快捷键打开目录选定 `cwd` 后的草稿落位：
   * - 当前已在草稿态：就地回填/切换 `cwd` 并记忆，完整保留正文、链接、附件、引用与草稿选项；
   * - 当前不在草稿态，但有未绑定工作区（`cwd === null`）的暂存草稿：恢复该草稿并回填 `cwd`；
   * - 其余场景（已有会话/看板/空态且无无目录暂存草稿）：记忆 `cwd` 并按既有路径进入该目录的空白草稿。
   */
  const adoptBrowsedWorkspace = (cwd: string, slot?: Slot): void => {
    const targetSlot = slot ?? activeSlotRef.current;
    alignSlotForDraft(targetSlot, slot !== undefined);
    if (draftThreadRef.current !== null) {
      changeDraftWorkspace(cwd, slot);
      focusDraftNavigation();
      return;
    }
    const stashed = stashedDraftRef.current;
    if (stashed !== null && stashed.cwd === null) {
      stashedDraftRef.current = null;
      patchNewThreadDefaults(targetSlot, { cwd });
      const restored: DraftThread = { ...stashed, slot: targetSlot, cwd };
      draftThreadRef.current = restored;
      setDraftThread(restored);
      focusDraftNavigation();
      return;
    }
    patchNewThreadDefaults(targetSlot, { cwd });
    enterDraftThread(cwd, slot);
  };

  /** 记忆补丁：供 composer 草稿提交与切换时清理使用。 */
  const persistNewThreadDefaults = (patch: Parameters<typeof patchNewThreadDefaults>[1]): void => {
    patchNewThreadDefaults(activeSlotRef.current, patch);
  };

  /** 打开看板时离开草稿视图（非空暂存）；关闭看板（null）不动草稿。 */
  const setKanbanProjectSafe = (cwd: string | null): void => {
    if (cwd !== null) leaveDraftThread();
    setKanbanProject(cwd);
  };

  return {
    clearDraftState,
    leaveDraftThread,
    enterDraftThread,
    dismissDraftError,
    updateDraft,
    changeDraftWorkspace,
    changeDraftMode,
    changeDraftModel,
    changeDraftEffort,
    browseDraftWorkspace,
    selectDraftWorkspace,
    adoptBrowsedWorkspace,
    persistNewThreadDefaults,
    setKanbanProjectSafe,
  };
}
