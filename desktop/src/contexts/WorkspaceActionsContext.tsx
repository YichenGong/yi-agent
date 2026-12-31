/**
 * 面向侧栏与工作区 UI 的动作回调表（Layer 2 的第二个「只放稳定引用」Context）。
 *
 * 为什么单独立一个 Context 而不是塞进 `AppServicesContext`：两张表的消费者与
 * 变更节奏不同。服务表是「宿主能力」（RPC 代理、store、registry），动作表是
 * 「用户意图」（选会话、删会话、连目录）。前者几乎恒定，后者由 `App` 在编排
 * hook 组装完成后一次性给出。混在一张表里，任何一处动作接线变动都会让只读
 * 服务表的组件跟着重渲染。
 *
 * **只放函数引用，不放数据**：本 Context 的值由宿主用 `useMemo(..., [])` 构造
 * 一次，引用恒定。高频变化的数据（会话列表、状态、未读）仍走 props 或
 * `useSyncExternalStore` 订阅——把 `groups` 之类的数据放进来，每次列表刷新都会
 * 让整棵子树级联重渲染，正是这次重构要消除的模式。
 *
 * 每个成员都带 `useOptionalWorkspaceActions()` 的回退语义：组件里写
 * `prop ?? actions?.onX`，这样独立组件单测可以继续直传 props（既有测试零破坏），
 * 生产路径则完全由 `App` 注入一次。
 */
import { createContext, useContext } from "react";
import type { ReactNode } from "react";
import type { TagId } from "../lib/threadTags";
import type { Slot } from "../lib/slots";
import type { SelectThreadOptions } from "../hooks/useThreadSelection";

/**
 * 动作表。
 *
 * 签名逐字对齐 `ThreadSidebar.tsx` 的 props 声明与 `App.tsx` 的实际传值——
 * 两者是这份类型唯一的权威来源。几处与初版设计稿不同的地方，都是被真实代码
 * 纠正的：
 *
 * - 颜色标签用 `TagId`（`"red" | "orange" | …`），不是设计稿里的 `ThreadTag`：
 *   仓库里没有 `ThreadTag` 这个类型，标签的权威定义是 `threadTags.ts` 的 `TagId`。
 * - 组长头像传 `string | null`（emoji 之类的不透明值），不是 `LeadAvatar`：
 *   `LeadAvatar` 是**渲染组件**，数据层的值是 `ThreadSummary.avatar?: string | null`。
 * - 四个分组动作都以 `workspace` 打头：组是工作区的子集，只给 `groupId` 定位不到
 *   它属于哪个项目。设计稿漏了这一维，`useSessionState` 的 `createGroup` /
 *   `updateGroup` / `setGroupMembers` / `deleteGroup` 都收 `workspace` 首参。
 */
export interface WorkspaceActions {
  /**
   * 选中会话。第二参 `opts.slot` 为隐式槽位路由入口（spec §5.3）：侧栏在远程
   * 工作区里点会话、或活动槽位不是本机时带上所属槽位；省略时保持旧行为。
   */
  onSelect: (id: string, opts?: SelectThreadOptions & { slot?: Slot }) => void;
  /*
   * 会话级动作的末尾 `slot` 是**该会话所属槽位**：侧栏同时渲染本机与远端会话，
   * 重命名/删除/复制/置顶/标签/头像必须发给会话自己那台机器。省略按活动槽位
   * （旧调用方与单测的调用形态不变）。
   */
  onRename: (id: string, title: string, slot?: Slot) => Promise<void> | void;
  onDelete: (id: string, slot?: Slot) => Promise<void> | void;
  onFork: (id: string, slot?: Slot) => Promise<void> | void;
  /** 第二参是**目标值**（置顶/取消置顶），不是「切换」：批量与单条共用一条判据。 */
  onTogglePin: (
    id: string,
    pinned: boolean,
    slot?: Slot,
  ) => Promise<void> | void;
  onReorderPinned: (orderedIds: string[]) => Promise<void> | void;
  onSetTag: (id: string, tag: TagId | null, slot?: Slot) => Promise<void> | void;
  /*
   * 以下 5 项是**能力项**，`?` 是功能契约而不是可选风格：侧栏用
   * `prop ?? actions?.onX` 取值，取不到时对应用户入口整块不渲染（而不是渲染
   * 一个点了没反应的按钮）。把某个能力留给宿主不提供，是合法的降级路径。
   */
  onSetLeadAvatar?: (
    id: string,
    avatar: string | null,
    slot?: Slot,
  ) => Promise<void> | void;
  onBatchDelete?: (ids: string[], slot?: Slot) => Promise<void> | void;
  onBatchTogglePin?: (
    ids: string[],
    pinned: boolean,
    slot?: Slot,
  ) => Promise<void> | void;
  onBatchSetTag?: (
    ids: string[],
    tag: TagId | null,
    slot?: Slot,
  ) => Promise<void> | void;
  onBatchFork?: (ids: string[], slot?: Slot) => Promise<void> | void;
  /** 建组成功返回新组 id（侧栏据此展开新框），`null` = 失败。 */
  onCreateGroup: (
    workspace: string,
    name: string,
    description: string,
    threadIds: string[],
  ) => Promise<string | null>;
  onUpdateGroup: (
    workspace: string,
    groupId: string,
    patch: { name?: string; description?: string },
  ) => Promise<boolean>;
  onSetGroupMembers: (
    workspace: string,
    groupId: string,
    threadIds: string[],
  ) => Promise<boolean>;
  onDeleteGroup: (workspace: string, groupId: string) => Promise<boolean>;
  onError: (msg: string) => void;
  /** 无 cwd 时宿主弹目录选择器；带 cwd 时直接在该目录新建（`slot` 指定所属槽位）。 */
  onNew: (cwd?: string, slot?: Slot) => Promise<void> | void;
  onRemoveWorkspace: (cwd: string, slot?: Slot) => Promise<void> | void;
  onBrowse: () => Promise<void> | void;
  /**
   * 打开某个项目的看板。
   *
   * 也是**能力项**（`?`）：侧栏那一行由数据（`kanbanAdded` 是否包含该项目）
   * 决定是否出现，回调缺失时该入口整体不渲染。`App` 生产路径恒提供它。
   */
  onOpenKanban?: (cwd: string, slot?: Slot) => void;
  /** 看板装配/移除：缺省即隐藏「添加看板」/「移除看板」菜单项（见上方能力项说明）。 */
  onAddKanban?: (cwd: string, slot?: Slot) => Promise<void> | void;
  onRemoveKanban?: (cwd: string, slot?: Slot) => Promise<void> | void;
  onOpenSettings: () => void;
  onLinkFolder: (parentCwd: string, slot?: Slot) => Promise<void> | void;
  /**
   * 解除某个附属根与主根的关联。
   *
   * 只收**子目录**（`child`）：主根由宿主从菜单项自身的位置知道，不需要再传；
   * 真实调用点 `ThreadSidebar.tsx` 的 `onUnlinkFolder(g.workspace)` 与 `App.tsx`
   * 的 `unlinkFolder(child)` 都只给一个参数。
   */
  onUnlinkFolder: (child: string, slot?: Slot) => Promise<void> | void;
}

const WorkspaceActionsContext = createContext<WorkspaceActions | null>(null);

export function WorkspaceActionsProvider({
  value,
  children,
}: {
  value: WorkspaceActions;
  children: ReactNode;
}) {
  return (
    <WorkspaceActionsContext.Provider value={value}>
      {children}
    </WorkspaceActionsContext.Provider>
  );
}

/**
 * 取动作表。**只在确定宿主已装配 Provider 的地方用**——未装配即抛错，
 * 免得一个空表把「按钮点了没反应」伪装成功能缺失。
 */
export function useWorkspaceActions(): WorkspaceActions {
  const actions = useContext(WorkspaceActionsContext);
  if (actions === null) {
    throw new Error(
      "useWorkspaceActions() 必须在 <WorkspaceActionsProvider> 内使用；" +
        "独立渲染的组件请改用 useOptionalWorkspaceActions() 并通过 props 注入。",
    );
  }
  return actions;
}

/**
 * 取动作表的**可选**版本：未装配 Provider 时返回 `null`。
 *
 * 组件的标准写法是 `prop ?? actions?.onX`：props 优先（既有单测继续直传），
 * Provider 兜底（生产路径不再逐层透传）。
 */
export function useOptionalWorkspaceActions(): WorkspaceActions | null {
  return useContext(WorkspaceActionsContext);
}
