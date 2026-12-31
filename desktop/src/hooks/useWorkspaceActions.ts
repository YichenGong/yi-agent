/**
 * 侧栏的 `WorkspaceActions` 值（原 `App.tsx` 内联的一段）。
 *
 * 侧栏动作表：**只放回调，不放数据**。`groups` / `currentId` / `statuses` 这类
 * 高频变化的数据仍是 props——它们每次列表刷新都换身份，塞进 Context 会让整棵
 * 订阅子树跟着重渲染，正是这次重构要消除的模式。这里只收「用户意图」回调。
 *
 * **为什么保留一层 ref 转发**：这些回调有的闭包了会变的渲染态（最典型的是
 * `selectThread` 读 `kanbanProject`：点会话要顺手关看板）。若把回调本身塞进
 * `useMemo(..., [])`，value 的身份是稳了，但其中每个函数都被冻在**首帧**的
 * 闭包里，之后 `kanbanProject` 再变它也读不到——表现为「打开看板后点会话，
 * 看板不关」。故每帧把最新实现写进 ref，稳定代理只做转发：身份恒定
 * （不级联重渲染），语义又永远是最新的（不读陈旧闭包）。
 *
 * 抽成 hook 只为止行数与职责：它是「把一堆回调打成 Context value」的纯装配，
 * 不持有状态，逐字搬移。
 */
import { useMemo, useRef } from "react";

import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { WorkspaceActions } from "../contexts/WorkspaceActionsContext";
import type { useSessionState } from "./useSessionState";
import type { useThreadMutations } from "./useThreadMutations";
import type { useThreadSelection } from "./useThreadSelection";
import type { useSettingsState } from "./useSettingsState";

/** 只取 hook 返回值里动作表用得到的那几个字段。 */
type SessionActions = Pick<
  ReturnType<typeof useSessionState>,
  | "createGroup"
  | "updateGroup"
  | "setGroupMembers"
  | "deleteGroup"
  | "setSidebarOpen"
>;

type MutationActions = Pick<
  ReturnType<typeof useThreadMutations>,
  | "newThread"
  | "deleteThread"
  | "renameThread"
  | "forkThread"
  | "onTogglePin"
  | "onReorderPinned"
  | "onSetTag"
  | "handleSetLeadAvatar"
  | "batchDeleteThreads"
  | "batchForkThreads"
  | "batchTogglePin"
  | "batchSetTag"
  | "removeWorkspace"
  | "browseWorkspace"
  | "onNew"
  | "linkFolder"
  | "unlinkFolder"
>;

type SelectionActions = Pick<ReturnType<typeof useThreadSelection>, "selectThread">;

type SettingsActions = Pick<ReturnType<typeof useSettingsState>, "setSettingsOpen">;

export interface UseWorkspaceActionsDeps {
  sess: SessionActions;
  mutations: MutationActions;
  selection: SelectionActions;
  prefs: SettingsActions;
  setCurrentError: (message: string) => void;
  setKanbanProject: (cwd: string | null, slot?: Slot) => void;
  setKanbanGuideOpen: (open: boolean) => void;
  /** 该看板是否已引导过（首次打开要弹一次）。 */
  hasSeenKanbanGuide: () => boolean;
  /** 把项目加入看板列表 / 从列表移除。 */
  addKanban: (cwd: string, slot?: Slot) => void;
  removeKanban: (cwd: string, slot?: Slot) => void;
  isMobile: boolean;
}

export function useWorkspaceActions({
  sess,
  mutations,
  selection,
  prefs,
  setCurrentError,
  setKanbanProject,
  setKanbanGuideOpen,
  hasSeenKanbanGuide,
  addKanban,
  removeKanban,
  isMobile,
}: UseWorkspaceActionsDeps): WorkspaceActions {
  const {
    deleteThread,
    renameThread,
    forkThread,
    onTogglePin,
    onReorderPinned,
    onSetTag,
    handleSetLeadAvatar,
    batchDeleteThreads,
    batchForkThreads,
    batchTogglePin,
    batchSetTag,
    removeWorkspace,
    browseWorkspace: onBrowse,
    onNew,
    linkFolder,
    unlinkFolder,
  } = mutations;
  const { selectThread } = selection;

  const impl: WorkspaceActions = {
    onSelect: (id, opts) => {
      void selectThread(id, opts);
    },
    // 末尾 `slot` 原样转发：远端会话的动作要发给它自己那台机器。
    onRename: (id, title, slot) => {
      void renameThread(id, title, slot);
    },
    onDelete: (id, slot) => {
      void deleteThread(id, slot);
    },
    onFork: (id, slot) => void forkThread(id, slot),
    onTogglePin: (id, pinned, slot) => onTogglePin(id, pinned, slot),
    onReorderPinned,
    onSetTag: (id, tag, slot) => onSetTag(id, tag, slot),
    onSetLeadAvatar: (id, avatar, slot) => handleSetLeadAvatar(id, avatar, slot),
    onBatchDelete: (ids, slot) => batchDeleteThreads(ids, slot),
    onBatchFork: (ids, slot) => void batchForkThreads(ids, slot),
    onBatchTogglePin: (ids, pinned, slot) => batchTogglePin(ids, pinned, slot),
    onBatchSetTag: (ids, tag, slot) => batchSetTag(ids, tag, slot),
    onCreateGroup: sess.createGroup,
    onUpdateGroup: sess.updateGroup,
    onSetGroupMembers: sess.setGroupMembers,
    onDeleteGroup: sess.deleteGroup,
    onError: setCurrentError,
    onNew,
    onRemoveWorkspace: removeWorkspace,
    onBrowse,
    // 右键项目 →「打开看板」：看板是项目级特性，入口就该在项目上。首次打开也
    // 要弹一次引导：用户可能先「添加看板」但没当场看，也可能是从旧版本升上来。
    onOpenKanban: (cwd: string, slot?: Slot) => {
      setKanbanProject(cwd, slot ?? LOCAL_SLOT);
      if (isMobile) sess.setSidebarOpen(false);
      if (!hasSeenKanbanGuide()) setKanbanGuideOpen(true);
    },
    onAddKanban: (cwd: string, slot?: Slot) => addKanban(cwd, slot ?? LOCAL_SLOT),
    onRemoveKanban: (cwd: string, slot?: Slot) =>
      removeKanban(cwd, slot ?? LOCAL_SLOT),
    onOpenSettings: () => prefs.setSettingsOpen(true),
    onLinkFolder: linkFolder,
    onUnlinkFolder: unlinkFolder,
  };

  // 每帧刷新「最新实现」；赋值发生在 render 期是刻意的：子组件的 effect 里第一次
  // 调它时（挂载后立刻点会话）必须已经指向本帧实现，用 `useEffect` 会晚一帧。
  const implRef = useRef(impl);
  implRef.current = impl;

  // 逐字段包装，只为让 Context value 的身份稳定在首帧；读值一律走 ref。
  return useMemo<WorkspaceActions>(
    () => ({
      onSelect: (id, opts) =>
        opts === undefined
          ? implRef.current.onSelect(id)
          : implRef.current.onSelect(id, opts),
      onRename: (id, title, slot) => implRef.current.onRename(id, title, slot),
      onDelete: (id, slot) => implRef.current.onDelete(id, slot),
      onFork: (id, slot) => implRef.current.onFork(id, slot),
      onTogglePin: (id, pinned, slot) =>
        implRef.current.onTogglePin(id, pinned, slot),
      onReorderPinned: (orderedIds) =>
        implRef.current.onReorderPinned(orderedIds),
      onSetTag: (id, tag, slot) => implRef.current.onSetTag(id, tag, slot),
      onSetLeadAvatar: (id, avatar, slot) =>
        implRef.current.onSetLeadAvatar?.(id, avatar, slot),
      onBatchDelete: (ids, slot) => implRef.current.onBatchDelete?.(ids, slot),
      onBatchTogglePin: (ids, pinned, slot) =>
        implRef.current.onBatchTogglePin?.(ids, pinned, slot),
      onBatchSetTag: (ids, tag, slot) =>
        implRef.current.onBatchSetTag?.(ids, tag, slot),
      onBatchFork: (ids, slot) => implRef.current.onBatchFork?.(ids, slot),
      onCreateGroup: (workspace, name, description, threadIds) =>
        implRef.current.onCreateGroup(workspace, name, description, threadIds),
      onUpdateGroup: (workspace, groupId, patch) =>
        implRef.current.onUpdateGroup(workspace, groupId, patch),
      onSetGroupMembers: (workspace, groupId, threadIds) =>
        implRef.current.onSetGroupMembers(workspace, groupId, threadIds),
      onDeleteGroup: (workspace, groupId) =>
        implRef.current.onDeleteGroup(workspace, groupId),
      onError: (msg) => implRef.current.onError(msg),
      onNew: (cwd, slot) =>
        slot === undefined
          ? implRef.current.onNew(cwd)
          : implRef.current.onNew(cwd, slot),
      onRemoveWorkspace: (cwd, slot) => implRef.current.onRemoveWorkspace(cwd, slot),
      onBrowse: () => implRef.current.onBrowse(),
      onOpenKanban: (cwd, slot) => implRef.current.onOpenKanban?.(cwd, slot),
      onAddKanban: (cwd, slot) => implRef.current.onAddKanban?.(cwd, slot),
      onRemoveKanban: (cwd, slot) => implRef.current.onRemoveKanban?.(cwd, slot),
      onOpenSettings: () => implRef.current.onOpenSettings(),
      onLinkFolder: (primary, slot) => implRef.current.onLinkFolder(primary, slot),
      onUnlinkFolder: (child, slot) => implRef.current.onUnlinkFolder(child, slot),
    }),
    [],
  );
}
