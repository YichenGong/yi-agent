/**
 * 右栏浏览器式多标签的状态引擎。
 *
 * 每个会话（`threadId`）各自持有一份 `ThreadWorkspaceState`，在内存里用
 * `Map` 保存：切走再切回来，打开的标签原样还在。所有状态转移都是导出的纯
 * 函数（不改入参、无副作用），hook 只做三件事：按 `threadId` 取桶、把纯函数
 * 算出的新状态写回 `Map`、把 `tabs` / `activeTab` 暴露给视图。
 *
 * 语义要点：
 * - 初始状态是单个 `new_tab`（新标签页启动器）。
 * - 单例标签（`files` / `subagents` / `processes` / `inference` /
 *   `preview` / `side_chat`）打开时复用已有标签：当前是 `new_tab` 就原地
 *   替换，已有同名单例就激活它并顺手去掉当前这个冗余的 `new_tab`。
 * - 文件标签按 `path` 去重（同路径只聚焦、不重复开）；标题取路径的 basename。
 * - 文件标签可带 `preview: true`（单击预览）：同一时刻最多一个干净预览标签，
 *   下一次单击在其位置原地替换（新 `id`）；双击或编辑（dirty）时自动固定。
 *   当前激活的是 `files` 时，打开文件会把它原地替换成 `file`。
 * - 关闭当前标签后激活右邻居，没有右邻居则激活左邻居；关掉最后一个标签时
 *   替换成一个全新的 `new_tab`，右栏永不塌成空白。
 */
import { useCallback, useMemo, useState } from "react";

export type SingletonTabKind =
  | "files"
  | "subagents"
  | "processes"
  | "inference"
  | "preview"
  | "side_chat";

export type WorkspaceTab =
  | { id: string; kind: "new_tab" }
  | { id: string; kind: SingletonTabKind }
  | {
      id: string;
      kind: "file";
      path: string;
      title: string;
      dirty?: boolean;
      /** 临时预览标签（单击打开，最多一个，可被下一次单击原地替换）。 */
      preview?: boolean;
      /** 每次递增触发一次静默的后台读盘刷新（不清空正文、不闪 loading）。 */
      reloadNonce?: number;
      /** 文档内跳转：`line` 配合单调递增的 `nonce` 触发滚动并临时高亮。 */
      jumpLine?: { line: number; nonce: number };
    };

type FileTab = Extract<WorkspaceTab, { kind: "file" }>;

/** 打开文件标签的选项：`preview: true` 为单击预览，默认 `false`（固定标签）。 */
export interface OpenFileTabOptions {
  preview?: boolean;
  /** 跳转到指定行（1-based）；已有标签时更新 `jumpLine`。 */
  line?: number;
  /** 已有标签被聚焦时递增 `reloadNonce`，触发一次静默刷新。 */
  refreshIfOpen?: boolean;
}

export interface ThreadWorkspaceState {
  tabs: WorkspaceTab[];
  activeTabId: string;
}

/** 标签 id 生成器：模块内单调递增，够用且不依赖 WebView 的 `crypto.randomUUID`。 */
let tabIdSeq = 0;
function nextTabId(): string {
  tabIdSeq += 1;
  return `ws-tab-${tabIdSeq}`;
}

/** 行跳转 nonce 生成器：每次设置 `jumpLine` 都分配新值，驱动视图重新滚动。 */
let jumpNonceSeq = 0;
function nextJumpNonce(): number {
  jumpNonceSeq += 1;
  return jumpNonceSeq;
}

function newLauncherTab(): Extract<WorkspaceTab, { kind: "new_tab" }> {
  return { id: nextTabId(), kind: "new_tab" };
}

/** 路径的 basename，兼容 `/` 与 `\` 分隔。 */
function basename(path: string): string {
  const parts = path.split(/[\\/]/).filter((part) => part.length > 0);
  return parts[parts.length - 1] ?? path;
}

/** 新建一个会话的初始状态：单个激活的 `new_tab` 启动器。 */
export function createInitialWorkspaceState(): ThreadWorkspaceState {
  const tab = newLauncherTab();
  return { tabs: [tab], activeTabId: tab.id };
}

/**
 * 打开一个新的 `new_tab` 启动器（标签条上的 `+`）：追加到末尾并激活，
 * 即使当前已经是 `new_tab` 也再开一个。
 */
export function openNewTab(state: ThreadWorkspaceState): ThreadWorkspaceState {
  const tab = newLauncherTab();
  return { tabs: [...state.tabs, tab], activeTabId: tab.id };
}

/**
 * 打开单例标签：
 * - 该单例已存在：激活它；若当前激活的是 `new_tab`，把这个冗余启动器移除。
 * - 该单例不存在：当前激活的是 `new_tab` 就原地替换它，否则追加到末尾。
 */
export function openSingletonTab(
  state: ThreadWorkspaceState,
  kind: SingletonTabKind,
): ThreadWorkspaceState {
  const existing = state.tabs.find((tab) => tab.kind === kind);
  const active = state.tabs.find((tab) => tab.id === state.activeTabId);

  // 已有文件标签时，「文件」入口直接聚焦文件标签（分栏宿主常驻目录树，
  // 不再需要单独的 `files` 标签）。优先当前激活的，否则取最后一个文件标签。
  if (kind === "files") {
    const fileTabs = state.tabs.filter((tab): tab is FileTab => tab.kind === "file");
    if (fileTabs.length > 0) {
      const target = active?.kind === "file" ? active : fileTabs[fileTabs.length - 1];
      if (active?.kind === "new_tab") {
        return {
          tabs: state.tabs.filter((tab) => tab.id !== active.id),
          activeTabId: target.id,
        };
      }
      if (state.activeTabId === target.id) return state;
      return { tabs: state.tabs, activeTabId: target.id };
    }
  }

  if (existing) {
    if (active?.kind === "new_tab") {
      return {
        tabs: state.tabs.filter((tab) => tab.id !== active.id),
        activeTabId: existing.id,
      };
    }
    if (state.activeTabId === existing.id) return state;
    return { tabs: state.tabs, activeTabId: existing.id };
  }

  const opened: WorkspaceTab = { id: nextTabId(), kind };
  if (active?.kind === "new_tab") {
    return {
      tabs: state.tabs.map((tab) => (tab.id === active.id ? opened : tab)),
      activeTabId: opened.id,
    };
  }
  return { tabs: [...state.tabs, opened], activeTabId: opened.id };
}

/**
 * 打开文件标签：
 * - 同路径已打开：聚焦已有标签；`preview: false` 会把预览标签原地升级为固定，
 *   已固定的标签不会被 `preview: true` 降级。
 * - 当前激活的是 `files`：原地替换该标签（不留冗余的「文件」标签）。
 * - 请求 `preview: true` 且存在干净（未 dirty）的预览标签：在其原数组位置原地
 *   替换为新标签（分配新 `id`，让 React 干净卸载旧 `FileTabPane`）。
 * - 其他情况：追加到末尾并激活。
 */
export function openFileTab(
  state: ThreadWorkspaceState,
  path: string,
  options?: OpenFileTabOptions,
): ThreadWorkspaceState {
  const preview = Boolean(options?.preview);
  const refreshIfOpen = Boolean(options?.refreshIfOpen);
  const line = options?.line;
  const existing = state.tabs.find(
    (tab): tab is FileTab => tab.kind === "file" && tab.path === path,
  );
  if (existing) {
    const unpin = !preview && Boolean(existing.preview);
    if (!unpin && !refreshIfOpen && line === undefined) {
      if (state.activeTabId === existing.id) return state;
      return { tabs: state.tabs, activeTabId: existing.id };
    }
    const nextTab: FileTab = {
      ...existing,
      ...(unpin ? { preview: false } : {}),
      ...(refreshIfOpen ? { reloadNonce: (existing.reloadNonce ?? 0) + 1 } : {}),
      ...(line !== undefined ? { jumpLine: { line, nonce: nextJumpNonce() } } : {}),
    };
    return {
      tabs: state.tabs.map((tab) => (tab.id === existing.id ? nextTab : tab)),
      activeTabId: existing.id,
    };
  }

  const opened: WorkspaceTab = {
    id: nextTabId(),
    kind: "file",
    path,
    title: basename(path),
    preview,
    ...(line !== undefined ? { jumpLine: { line, nonce: nextJumpNonce() } } : {}),
  };
  const active = state.tabs.find((tab) => tab.id === state.activeTabId);
  if (active?.kind === "files") {
    return {
      tabs: state.tabs.map((tab) => (tab.id === active.id ? opened : tab)),
      activeTabId: opened.id,
    };
  }
  if (preview) {
    const reusable = state.tabs.find(
      (tab) => tab.kind === "file" && tab.preview === true && !tab.dirty,
    );
    if (reusable) {
      return {
        tabs: state.tabs.map((tab) => (tab.id === reusable.id ? opened : tab)),
        activeTabId: opened.id,
      };
    }
  }
  return { tabs: [...state.tabs, opened], activeTabId: opened.id };
}

/**
 * 将预览标签固定（`preview: false`）；未知标签、非文件标签或已固定时
 * 原样返回（同一引用）。
 */
export function pinFileTab(
  state: ThreadWorkspaceState,
  tabId: string,
): ThreadWorkspaceState {
  const target = state.tabs.find((tab) => tab.id === tabId);
  if (!target || target.kind !== "file" || !target.preview) return state;
  return {
    tabs: state.tabs.map((tab) =>
      tab.id === tabId ? { ...target, preview: false } : tab,
    ),
    activeTabId: state.activeTabId,
  };
}

/**
 * 刷新当前激活的文件标签（回合结束时静默重读磁盘）：
 * 激活的不是文件标签时原样返回（同一引用）。
 */
export function refreshActiveFileTab(
  state: ThreadWorkspaceState,
): ThreadWorkspaceState {
  const active = state.tabs.find((tab) => tab.id === state.activeTabId);
  if (!active || active.kind !== "file") return state;
  return {
    tabs: state.tabs.map((tab) =>
      tab.id === active.id
        ? { ...active, reloadNonce: (active.reloadNonce ?? 0) + 1 }
        : tab,
    ),
    activeTabId: state.activeTabId,
  };
}

/** 激活指定标签；标签不存在或已经激活时原样返回。 */
export function activateTab(
  state: ThreadWorkspaceState,
  tabId: string,
): ThreadWorkspaceState {
  if (state.activeTabId === tabId) return state;
  if (!state.tabs.some((tab) => tab.id === tabId)) return state;
  return { tabs: state.tabs, activeTabId: tabId };
}

/**
 * 关闭标签：
 * - 关闭非当前标签：当前激活标签不变。
 * - 关闭当前标签：优先激活右邻居，没有则激活左邻居。
 * - 关掉最后一个标签：替换成一个全新的 `new_tab` 启动器。
 */
export function closeTab(
  state: ThreadWorkspaceState,
  tabId: string,
): ThreadWorkspaceState {
  const index = state.tabs.findIndex((tab) => tab.id === tabId);
  if (index === -1) return state;

  const remaining = state.tabs.filter((tab) => tab.id !== tabId);
  if (remaining.length === 0) return createInitialWorkspaceState();

  if (tabId !== state.activeTabId) {
    return { tabs: remaining, activeTabId: state.activeTabId };
  }

  const right = state.tabs[index + 1];
  const left = state.tabs[index - 1];
  const nextActive = right ?? left;
  return { tabs: remaining, activeTabId: nextActive.id };
}

/**
 * 移除某个单例标签（实验开关关掉时用）；与 `closeTab` 的区别只在「当前激活的
 * 就是它」时的回退目标：优先落到仍在的「子 agent」标签，没有才按邻居规则选。
 * - 该单例不存在：原样返回（同一引用）。
 * - 被移除的不是当前标签：当前激活不变。
 * - 被移除的是当前标签：有 `subagents` 就激活它，否则右邻居、再左邻居；
 *   一个不剩时换成全新的 `new_tab` 启动器。
 */
export function removeSingletonTab(
  state: ThreadWorkspaceState,
  kind: SingletonTabKind,
): ThreadWorkspaceState {
  const index = state.tabs.findIndex((tab) => tab.kind === kind);
  if (index === -1) return state;

  const target = state.tabs[index];
  const remaining = state.tabs.filter((tab) => tab.id !== target.id);
  if (remaining.length === 0) return createInitialWorkspaceState();

  if (target.id !== state.activeTabId) {
    return { tabs: remaining, activeTabId: state.activeTabId };
  }

  const subagents = remaining.find((tab) => tab.kind === "subagents");
  if (subagents) {
    return { tabs: remaining, activeTabId: subagents.id };
  }

  const right = state.tabs[index + 1];
  const left = state.tabs[index - 1];
  const nextActive = right ?? left;
  return { tabs: remaining, activeTabId: nextActive.id };
}

/**
 * 标记文件标签的未保存（dirty）状态；只替换目标文件标签对象，其余标签保持
 * 原引用。非文件标签、未知标签或值未变化时原样返回。
 */
export function setFileTabDirty(
  state: ThreadWorkspaceState,
  tabId: string,
  dirty: boolean,
): ThreadWorkspaceState {
  const target = state.tabs.find((tab) => tab.id === tabId);
  if (!target || target.kind !== "file") return state;
  // dirty 时自动固定预览标签：预览槽位永不滞留未保存草稿。
  const pin = dirty && Boolean(target.preview);
  if (Boolean(target.dirty) === dirty && !pin) return state;

  return {
    tabs: state.tabs.map((tab) =>
      tab.id === tabId ? { ...target, dirty, ...(pin ? { preview: false } : {}) } : tab,
    ),
    activeTabId: state.activeTabId,
  };
}

/**
 * 文件被移动后重映射已打开的文件标签路径（`fromPath` → `toPath`）：
 * - 精确匹配 `tab.path === fromPath`：路径换成 `toPath`；
 * - 目录前缀匹配 `tab.path.startsWith(`${fromPath}/`)`：前缀换成 `${toPath}/`；
 * 两者都把 `title` 更新为新路径的 basename，`id` / `dirty` 原样保留。
 * 没有任何标签变化时返回**同一个** `state` 引用。
 */
export function remapFileTabPathsInState(
  state: ThreadWorkspaceState,
  fromPath: string,
  toPath: string,
): ThreadWorkspaceState {
  const prefix = `${fromPath}/`;
  let changed = false;
  const tabs = state.tabs.map((tab) => {
    if (tab.kind !== "file") return tab;
    let nextPath: string | null = null;
    if (tab.path === fromPath) {
      nextPath = toPath;
    } else if (tab.path.startsWith(prefix)) {
      nextPath = `${toPath}/${tab.path.slice(prefix.length)}`;
    }
    if (nextPath === null || nextPath === tab.path) return tab;
    changed = true;
    return { ...tab, path: nextPath, title: basename(nextPath) };
  });
  if (!changed) return state;
  return { tabs, activeTabId: state.activeTabId };
}

/**
 * 文件（或目录）被删除后关闭对应的文件标签：
 * - 精确匹配 `tab.path === deletedPath`；目录删除时再按 `${deletedPath}/` 前缀
 *   匹配其所有后代文件标签。脏标签同样强制关闭（磁盘文件已经不在了，未保存
 *   提示没有意义）。
 * - 没有任何标签变化时返回**同一个** `state` 引用。
 * - 全被删空时退回全新的 `new_tab` 启动器。
 * - 当前激活标签被删掉时，按原位置优先激活右邻居，没有右邻居再取左邻居。
 */
export function closeFileTabsByPathInState(
  state: ThreadWorkspaceState,
  deletedPath: string,
  isDir: boolean,
): ThreadWorkspaceState {
  const prefix = `${deletedPath}/`;
  const matches = (tab: WorkspaceTab): boolean =>
    tab.kind === "file" &&
    (tab.path === deletedPath || (isDir && tab.path.startsWith(prefix)));

  const remaining = state.tabs.filter((tab) => !matches(tab));
  if (remaining.length === state.tabs.length) return state;
  if (remaining.length === 0) return createInitialWorkspaceState();

  const remainingIds = new Set(remaining.map((tab) => tab.id));
  if (remainingIds.has(state.activeTabId)) {
    return { tabs: remaining, activeTabId: state.activeTabId };
  }

  const activeIndex = state.tabs.findIndex((tab) => tab.id === state.activeTabId);
  let nextActive: WorkspaceTab | undefined;
  for (let i = activeIndex + 1; i < state.tabs.length && !nextActive; i += 1) {
    if (remainingIds.has(state.tabs[i].id)) nextActive = state.tabs[i];
  }
  for (let i = activeIndex - 1; i >= 0 && !nextActive; i -= 1) {
    if (remainingIds.has(state.tabs[i].id)) nextActive = state.tabs[i];
  }
  return { tabs: remaining, activeTabId: (nextActive ?? remaining[0]).id };
}

/**
 * 在所有已存会话的桶里移除指定单例标签。
 *
 * 开关关掉时该单例在所有会话的 per-thread 记忆里都不可再用（props 被门控掉，
 * 激活着也只剩空面板），故不能只清理当前会话。语义：
 * - 桶的激活标签就是该单例：先 `openSingletonTab(state, "subagents")`，让桶落
 *   在「子 agent」上（即便它只有这一个标签，也不会退回启动器）；
 * - 再 `removeSingletonTab(next, kind)`；
 * - 结果为新引用才放进复制的 Map；没有任何桶变化时返回**同一个** `states` 引用。
 */
export function removeSingletonTabEverywhere(
  states: Map<string, ThreadWorkspaceState>,
  kind: SingletonTabKind,
): Map<string, ThreadWorkspaceState> {
  let copy: Map<string, ThreadWorkspaceState> | null = null;
  for (const [key, state] of states) {
    const active = state.tabs.find((tab) => tab.id === state.activeTabId);
    const anchored =
      active?.kind === kind ? openSingletonTab(state, "subagents") : state;
    const next = removeSingletonTab(anchored, kind);
    if (next !== state) {
      if (copy === null) copy = new Map(states);
      copy.set(key, next);
    }
  }
  return copy ?? states;
}

/** `threadId` 为 `null`（还没有选中会话）时单独占一个桶，不串进真实会话。 */
function threadKey(threadId: string | null): string {
  return threadId ?? "\u0000no-thread";
}

export interface UseWorkspaceTabsResult {
  tabs: WorkspaceTab[];
  activeTab: WorkspaceTab;
  openNewTab: () => void;
  openSingletonTab: (kind: SingletonTabKind) => void;
  openFileTab: (path: string, options?: OpenFileTabOptions) => void;
  /** 固定指定预览文件标签（`preview: false`）。 */
  pinFileTab: (tabId: string) => void;
  activateTab: (tabId: string) => void;
  closeTab: (tabId: string) => void;
  setFileTabDirty: (tabId: string, dirty: boolean) => void;
  /** 当前激活的是文件标签时递增其 `reloadNonce`（回合结束静默刷新）；否则 no-op。 */
  refreshActiveFileTab: () => void;
  /** 移除指定单例标签；激活中时优先回退到「子 agent」，否则按邻居规则。 */
  removeSingletonTab: (kind: SingletonTabKind) => void;
  /**
   * 在所有已存会话的桶里移除指定单例标签（开关关掉时跨会话清理）。
   * 激活着该单例的桶落在「子 agent」上。
   */
  removeSingletonTabEverywhere: (kind: SingletonTabKind) => void;
  /**
   * 文件移动后重映射指定会话桶里已打开的文件标签路径（精确匹配 + 目录前缀）。
   * 目标桶由传入的 `threadId` 决定，不跟随 hook 当前激活的会话。
   */
  remapFileTabPaths: (threadId: string, fromPath: string, toPath: string) => void;
  /**
   * 文件（或目录）被删除后，关闭指定会话桶里对应的文件标签（目录按前缀匹配，
   * 脏标签也强制关闭）。目标桶由传入的 `threadId` 决定，不跟随 hook 当前激活的会话。
   */
  closeFileTabsByPath: (threadId: string, deletedPath: string, isDir: boolean) => void;
}

/**
 * 按 `threadId` 隔离的右栏标签状态。每个会话的 `ThreadWorkspaceState` 存在
 * 同一张 `Map` 里，切换会话立即展示目标会话的标签（没见过的会话拿到初始
 * `new_tab`），切回来时原样恢复。
 */
export function useWorkspaceTabs(
  threadId: string | null,
): UseWorkspaceTabsResult {
  const [states, setStates] = useState<Map<string, ThreadWorkspaceState>>(
    () => new Map(),
  );

  const key = threadKey(threadId);
  // 还没做过任何动作的会话也要有稳定的初始标签（id 不能每次渲染都变）。
  const state = useMemo(
    () => states.get(key) ?? createInitialWorkspaceState(),
    [states, key],
  );

  const apply = useCallback(
    (transition: (current: ThreadWorkspaceState) => ThreadWorkspaceState) => {
      setStates((prev) => {
        const current = prev.get(key) ?? state;
        const next = transition(current);
        if (next === current) return prev;
        const copy = new Map(prev);
        copy.set(key, next);
        return copy;
      });
    },
    [key, state],
  );

  const addNewTab = useCallback(() => apply(openNewTab), [apply]);
  const addSingletonTab = useCallback(
    (kind: SingletonTabKind) => apply((current) => openSingletonTab(current, kind)),
    [apply],
  );
  const addFileTab = useCallback(
    (path: string, options?: OpenFileTabOptions) =>
      apply((current) => openFileTab(current, path, options)),
    [apply],
  );
  const pinFile = useCallback(
    (tabId: string) => apply((current) => pinFileTab(current, tabId)),
    [apply],
  );
  const focusTab = useCallback(
    (tabId: string) => apply((current) => activateTab(current, tabId)),
    [apply],
  );
  const removeTab = useCallback(
    (tabId: string) => apply((current) => closeTab(current, tabId)),
    [apply],
  );
  const refreshActiveFile = useCallback(
    () => apply(refreshActiveFileTab),
    [apply],
  );
  const markFileDirty = useCallback(
    (tabId: string, dirty: boolean) =>
      apply((current) => setFileTabDirty(current, tabId, dirty)),
    [apply],
  );
  const removeSingleton = useCallback(
    (kind: SingletonTabKind) =>
      apply((current) => removeSingletonTab(current, kind)),
    [apply],
  );
  const removeSingletonEverywhere = useCallback(
    (kind: SingletonTabKind) =>
      setStates((prev) => removeSingletonTabEverywhere(prev, kind)),
    [],
  );
  const remapFileTabs = useCallback(
    (targetThreadId: string, fromPath: string, toPath: string) =>
      setStates((prev) => {
        const targetKey = threadKey(targetThreadId);
        const current = prev.get(targetKey) ?? createInitialWorkspaceState();
        const next = remapFileTabPathsInState(current, fromPath, toPath);
        if (next === current) return prev;
        const copy = new Map(prev);
        copy.set(targetKey, next);
        return copy;
      }),
    [],
  );

  const closeFileTabsForPath = useCallback(
    (targetThreadId: string, deletedPath: string, isDir: boolean) =>
      setStates((prev) => {
        const targetKey = threadKey(targetThreadId);
        const current = prev.get(targetKey) ?? createInitialWorkspaceState();
        const next = closeFileTabsByPathInState(current, deletedPath, isDir);
        if (next === current) return prev;
        const copy = new Map(prev);
        copy.set(targetKey, next);
        return copy;
      }),
    [],
  );

  const activeTab =
    state.tabs.find((tab) => tab.id === state.activeTabId) ?? state.tabs[0];

  return {
    tabs: state.tabs,
    activeTab,
    openNewTab: addNewTab,
    openSingletonTab: addSingletonTab,
    openFileTab: addFileTab,
    pinFileTab: pinFile,
    activateTab: focusTab,
    closeTab: removeTab,
    setFileTabDirty: markFileDirty,
    refreshActiveFileTab: refreshActiveFile,
    removeSingletonTab: removeSingleton,
    removeSingletonTabEverywhere: removeSingletonEverywhere,
    remapFileTabPaths: remapFileTabs,
    closeFileTabsByPath: closeFileTabsForPath,
  };
}
