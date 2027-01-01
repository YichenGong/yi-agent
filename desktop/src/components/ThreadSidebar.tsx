import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type {
  ApprovalRequest,
  SessionGroup,
  ThreadSummary,
  ThreadStatus,
  TurnStatus,
  Workspace,
  WorkspaceGroup,
} from "../lib/protocol";
import { layoutWorkspace } from "../lib/sessionGroups";
import { orderSidebarWorkspaces } from "../lib/sidebarWorkspaceOrder";

import { basename, groupCount, nestLinkedGroups } from "../lib/workspaceGroups";
import { useSpinPhase } from "../lib/useSpinPhase";
import {
  countRunningSessions,
  runningIndicatorItems,
  runningIndicatorSummary,
} from "../lib/runningSessions";
import { supportsWaapi } from "../lib/spinPhase";
import {
  marqueeRows,
  nextMarqueeIndex,
  safeMarqueeIndex,
  type MarqueePhase,
} from "../lib/island/marquee";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import {
  clampSidebarWidth,
  loadSidebarWidth,
  publishSidebarWidth,
  saveSidebarWidth,
} from "../lib/sidebarWidth";
import {
  loadExpandedWorkspaces,
  saveExpandedWorkspaces,
} from "../lib/workspaceExpansion";
import { isImeEnter, useImeGuard } from "../lib/imeEnter";
import { useLongPress, type LongPressTarget } from "../lib/useLongPress";
import { usePullToRefresh, type PullToRefreshState } from "../lib/usePullToRefresh";
import { resolveSidebarPressTarget } from "../lib/sidebarPress";
import { formatRelativeTime, RELATIVE_TIME_UNKNOWN } from "../lib/relativeTime";
import { filterThreadTree } from "../lib/threadSearch";
import { Popover } from "../ui/Popover";
import { LeadAvatar } from "./LeadAvatar";
import { LeadAvatarPicker } from "./LeadAvatarPicker";
import { UpdateButton } from "./UpdateButton";
import { InstallProgressBar } from "./InstallProgressBar";
import type { UpdaterState } from "../lib/appUpdater";
import { TAG_DOT_CLASS, TAG_IDS, isValidTagId, tagLabel, type TagId } from "../lib/threadTags";
import { useOptionalWorkspaceActions } from "../contexts/WorkspaceActionsContext";
import { buildThreadMenuState, resolveContextMenuTargets } from "../lib/threadContextMenu";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { KanbanTarget } from "../lib/kanbanTarget";
import type { EnvironmentServer, StatusRow } from "../hooks/useRemoteEnvironments";
import type { UnifiedWorkspace } from "../lib/unifiedWorkspace";
import { useI18n, type TranslateFn } from "../lib/i18n";
import { isMacOS, isTauriRuntime, modKeyLabel } from "../lib/platform";
import { t as translate } from "../lib/i18n";

/** 与后端 `group_store::{NAME_MAX_CHARS, DESCRIPTION_MAX_CHARS}` 一致。 */
const GROUP_NAME_MAX = 24;
const GROUP_DESCRIPTION_MAX = 120;

function unreadDotClass(status: TurnStatus): string {
  if (status === "failed") return "bg-red-400";
  if (status === "interrupted") return "bg-fg-muted";
  return "bg-blue-400";
}

/**
 * 安装阶段标识 → 本地化短文案（侧边栏紧凑行用）。
 *
 * 后端推的是 `uploading` 这类英文标识，不能直接拼进中文文案；已知阶段复用
 * 设置页的 i18n key，未知值原样回退（旧服务端/测试夹具可能发 `download`）。
 */
function remoteStageLabel(stage: string, t: TranslateFn): string {
  switch (stage) {
    case "probing":
      return t("settings.remoteServer.stage.probing");
    case "downloading":
      return t("settings.remoteServer.stage.downloading");
    case "uploading":
      return t("settings.remoteServer.stage.uploading");
    case "unpacking":
      return t("settings.remoteServer.stage.unpacking");
    case "building":
      return t("settings.remoteServer.stage.building");
    default:
      return stage;
  }
}

/**
 * 侧栏行下方那行紧凑时间。
 *
 * 时间未知时留空而不是写出「未知」：这一列只有几个字符宽，右侧紧贴未读点，
 * 一行字会把标题挤窄；而会话本身仍然可用，缺一个时间戳不需要额外解释。
 * 关键是不能编造数字——0 会被 `formatRelativeTime` 判为未知，旧实现则算出
 * 20758d（用户报的「20xxxd」）。
 */
function sidebarAge(t: ThreadSummary): string {
  // 排序键与服务端一致：有输入时间就用它，否则回落 `updated_at`。
  // 必须用 `||`：旧服务端不发该字段（undefined）与新服务端对旧 meta 发 0
  // 都要回落，`??` 只处理前者。
  const at = t.last_input_at || t.updated_at;
  const label = formatRelativeTime(at);
  return label === RELATIVE_TIME_UNKNOWN ? "" : label;
}

/**
 * The per-thread status badge.
 *
 * Two independent restart hazards, both now handled:
 *
 * 1. **Status flips** (running → awaiting_approval → running once per permission
 *    prompt): handled by rendering the *same* element in both states instead of
 *    two mutually exclusive ones.
 * 2. **Row reorders**: the sidebar list is server-sorted by `last_input_at`
 *    (falling back to `updated_at`) desc, so whenever another thread receives
 *    user input this row is *moved* in the DOM — React
 *    applies a keyed reorder as `insertBefore` on a mounted node. A CSS animation
 *    restarts from `currentTime = 0` on any such move, which snaps the ring back
 *    to 12 o'clock: the visible "回退". Preserving the node's *identity* does not
 *    help (identity is kept, the timeline still resets).
 *
 * So the rotation is driven by the **Web Animations API** via `useSpinPhase`
 * instead of the CSS `animate-spin`: a WAAPI animation is tied to the element and
 * does *not* restart on a DOM move, and its phase is anchored to the wall clock,
 * so even a genuine remount resumes in phase. `animate-spin` is kept on the class
 * only as a fallback for environments without WAAPI (e.g. jsdom); where WAAPI
 * exists it wins the cascade for `transform`.
 *
 * `memo` compares the semantic status only: `App` rebuilds the `statuses` Map on
 * every notification, so a default (identity) comparison would never hit.
 */
export const StatusBadge = memo(function StatusBadge({
  status,
  stale = false,
}: {
  status: ThreadStatus;
  stale?: boolean;
}) {
  const { t } = useI18n();
  const ref = useRef<HTMLSpanElement>(null);
  useSpinPhase(ref, status !== "idle");
  if (status === "idle") return null;
  const label = status === "running"
    ? t("sidebar.statusRunning")
    : t("sidebar.statusAwaiting");
  // Exactly one mechanism drives the spin. Where WAAPI exists it is the driver
  // and the CSS class is omitted (two animations on `transform` would be
  // ambiguous and redundant); where it does not (jsdom, ancient webviews) we fall
  // back to the CSS `animate-spin` so the indicator still rotates — losing only
  // the "survives a row reorder" property.
  const cssFallback = !supportsWaapi();
  return (
    <span
      ref={ref}
      role="img"
      aria-label={t("sidebar.statusAria")}
      data-status={status}
      data-stale={stale ? "true" : undefined}
      title={stale ? t("sidebar.statusStaleTitle", { label }) : label}
      className={`shrink-0 rounded-full ${cssFallback ? "animate-spin" : ""} ${
        stale ? "opacity-40" : ""
      } ${status === "running" ? "size-3 border-2 border-line-strong border-t-fg" : "size-2 bg-amber-400"}`}
    />
  );
}, (prev, next) => prev.status === next.status && prev.stale === next.stale);

/**
 * footer 里的「此刻有几个会话在跑」读数,紧挨设置齿轮。
 *
 * 与 `StatusBadge` 共用 `useSpinPhase`(相位锚定墙钟),避免 CSS 动画在节点重排时
 * 从头播放的视觉回退。恒为 running 形态:它只在计数 > 0 时出现,不存在
 * `awaiting_approval` 形态(那种会话根本不计入)。
 *
 * 计数为 0 时整个节点不渲染,footer 与改动前逐像素一致。
 */
const SIDEBAR_MARQUEE_INTERVAL_MS = 3000;
const SIDEBAR_MARQUEE_DURATION_MS = 260;

function ActiveSessionCount({
  count,
  subagentCount = 0,
  stale = false,
}: {
  count: number;
  subagentCount?: number;
  stale?: boolean;
}) {
  const { t } = useI18n();
  const items = runningIndicatorItems(count, subagentCount);
  const summary = runningIndicatorSummary(count, subagentCount);
  const visible = items.length > 0;
  const rotating = items.length > 1;
  const ref = useRef<HTMLSpanElement>(null);
  useSpinPhase(ref, visible);

  const [index, setIndex] = useState(0);
  const [phase, setPhase] = useState<MarqueePhase>("idle");
  const [paused, setPaused] = useState(false);

  // 条数退化为 <= 1 时归零并回到静止态；维持 2 条仅数字变化时不打断当前展示项。
  useEffect(() => {
    if (!rotating) {
      setIndex(0);
      setPhase("idle");
      // 旋转停掉时 `onMouseLeave` 被解除，若此刻仍处于 hover 暂停会永久锁死；
      // 一并复位，待下次重新旋转时从静止态正常开始。
      setPaused(false);
    }
  }, [rotating]);

  // 兜底：transitionend 可能在隐藏/无动画环境中不触发。
  useEffect(() => {
    if (phase !== "moving") return;
    const timer = setTimeout(() => {
      setIndex((current) => nextMarqueeIndex(current, items.length));
      setPhase("idle");
    }, SIDEBAR_MARQUEE_DURATION_MS + 100);
    return () => clearTimeout(timer);
  }, [phase, items.length]);

  useEffect(() => {
    if (!rotating || paused || phase === "moving") return;
    const timer = setInterval(() => {
      if (prefersReducedMotion()) {
        setIndex((current) => nextMarqueeIndex(current, items.length));
        return;
      }
      setPhase("moving");
    }, SIDEBAR_MARQUEE_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [rotating, paused, phase, items.length]);

  if (!visible) return null;

  const shownIndex = safeMarqueeIndex(index, items.length);
  const rows = marqueeRows(items, shownIndex, phase === "moving");
  const reduced = prefersReducedMotion();
  const cssFallback = !supportsWaapi();

  const advance = () => {
    setIndex((current) => nextMarqueeIndex(current, items.length));
    setPhase("idle");
  };

  return (
    <span
      role="status"
      aria-live="polite"
      aria-label={summary}
      title={stale ? t("sidebar.statusStaleTitle", { label: summary }) : summary}
      onMouseEnter={rotating ? () => setPaused(true) : undefined}
      onMouseLeave={rotating ? () => setPaused(false) : undefined}
      className={`ml-2 flex min-w-0 flex-1 items-center gap-1.5 text-xs text-fg-subtle ${
        stale ? "opacity-40" : ""
      }`}
    >
      <span
        ref={ref}
        aria-hidden="true"
        className={`shrink-0 rounded-full ${cssFallback ? "animate-spin" : ""} size-3 border-2 border-line-strong border-t-fg`}
      />
      {rotating ? (
        <span
          aria-hidden="true"
          className="relative min-w-0 flex-1 overflow-hidden"
          style={{ height: "1lh" }}
        >
          <span
            data-sidebar-marquee-track=""
            className="block"
            style={{
              transform: phase === "moving" ? "translateY(-1lh)" : "translateY(0px)",
              transition:
                reduced || phase !== "moving"
                  ? "none"
                  : `transform ${SIDEBAR_MARQUEE_DURATION_MS}ms ease`,
            }}
            onTransitionEnd={phase === "moving" ? advance : undefined}
          >
            {rows.map((text, i) => (
              <span key={`${shownIndex}-${i}`} className="block truncate" style={{ height: "1lh" }}>
                {text}
              </span>
            ))}
          </span>
        </span>
      ) : (
        <span className="truncate">{items[0]}</span>
      )}
    </span>
  );
}

/**
 * 本项目组的组长：`role === "lead"` 且 `created_at` 最早的那条。
 *
 * 与服务端 `ThreadStore::find_lead` 同一条规则（多选一取最早），但**作用域是单个
 * 项目组**：每个项目有自己的组长，全局只认一条会让其余项目的组长消失。
 * 未知 `role` 一律忽略——将来新增的 role 不该悄悄抢占组内第一行。
 */
function groupLeadId(threads: ThreadSummary[]): string | null {
  let best: ThreadSummary | null = null;
  for (const thread of threads) {
    if (thread.role !== "lead") continue;
    if (best === null || thread.created_at < best.created_at) best = thread;
  }
  return best === null ? null : best.thread_id;
}

/**
 * 手机端下拉刷新指示条。
 *
 * 高度直接取 hook 给的 `pullPx`：下拉时跟手增长，刷新与反馈态停靠在 hook 定的
 * 固定高度，回到 `idle` 时收成 0。只有「收拢 / 停靠 / 回弹」这几个阶段加 CSS 高度
 * 过渡；`pulling` / `armed` 不加——那一段要逐帧跟手，过渡会让它发滞。
 */
function PullRefreshIndicator({ state }: { state: PullToRefreshState }) {
  const { t } = useI18n();
  const spinnerRef = useRef<HTMLSpanElement>(null);
  const spinning = state.phase === "refreshing";
  useSpinPhase(spinnerRef, spinning);
  const cssFallback = !supportsWaapi();
  const animateHeight =
    !prefersReducedMotion() &&
    (state.phase === "idle" || state.phase === "refreshing" || state.phase === "feedback");

  let label = "";
  if (state.phase === "pulling") label = t("sidebar.pullToRefresh");
  else if (state.phase === "armed") label = t("sidebar.releaseToRefresh");
  else if (state.phase === "refreshing") label = t("sidebar.refreshing");
  else if (state.phase === "feedback") {
    label =
      state.feedback === "offline"
        ? t("sidebar.refreshOffline")
        : t("sidebar.refreshFailed");
  }

  return (
    <div
      data-pull-refresh-indicator=""
      data-phase={state.phase}
      role="status"
      aria-live="polite"
      style={{ height: state.pullPx }}
      className={`flex items-center justify-center gap-1.5 overflow-hidden text-xs text-fg-subtle select-none ${
        animateHeight ? "transition-[height] duration-200 ease-out" : ""
      }`}
    >
      {state.phase === "refreshing" ? (
        <span
          ref={spinnerRef}
          aria-hidden="true"
          className={`shrink-0 rounded-full ${cssFallback ? "animate-spin" : ""} size-3 border-2 border-line-strong border-t-fg`}
        />
      ) : state.phase === "pulling" || state.phase === "armed" ? (
        <svg
          viewBox="0 0 16 16"
          aria-hidden="true"
          fill="currentColor"
          className={`size-3.5 shrink-0 transition-transform duration-150 ${
            state.phase === "armed" ? "rotate-180" : ""
          }`}
        >
          <path d="M8 2.5a.75.75 0 0 1 .75.75v7.69l2.72-2.72a.75.75 0 1 1 1.06 1.06l-4 4a.75.75 0 0 1-1.06 0l-4-4a.75.75 0 1 1 1.06-1.06l2.72 2.72V3.25A.75.75 0 0 1 8 2.5Z" />
        </svg>
      ) : null}
      {label !== "" && <span>{label}</span>}
    </div>
  );
}

export const ThreadSidebar = memo(function ThreadSidebar({
  groups,
  workspaces,
  currentId,
  pinned,
  statuses,
  unread,
  clientInterrupted,
  onSelect: onSelectProp,
  onRename: onRenameProp,
  onDelete: onDeleteProp,
  onFork: onForkProp,
  onTogglePin: onTogglePinProp,
  onReorderPinned: onReorderPinnedProp,
  onSetTag: onSetTagProp,
  onSetLeadAvatar: onSetLeadAvatarProp,
  onBatchDelete: onBatchDeleteProp,
  onBatchTogglePin: onBatchTogglePinProp,
  onBatchSetTag: onBatchSetTagProp,
  onBatchFork: onBatchForkProp,
  onCreateGroup: onCreateGroupProp,
  onUpdateGroup: onUpdateGroupProp,
  onSetGroupMembers: onSetGroupMembersProp,
  onDeleteGroup: onDeleteGroupProp,
  onError: onErrorProp,
  tagNames,
  onNew: onNewProp,
  onRemoveWorkspace: onRemoveWorkspaceProp,
  onBrowse: onBrowseProp,
  onOpenKanban: onOpenKanbanProp,
  kanbanAdded = [],
  kanbanAddedBySlot,
  onAddKanban: onAddKanbanProp,
  onRemoveKanban: onRemoveKanbanProp,
  activeKanbanProject = null,
  activeKanban,
  onOpenSettings: onOpenSettingsProp,
  onLinkFolder: onLinkFolderProp,
  onUnlinkFolder: onUnlinkFolderProp,
  effectiveWidth,
  isMobile = false,
  statusStale = false,
  runningSubagents = 0,
  leadAgentEnabled = false,
  revealRequest = null,
  updater,
  onCollapseSidebar,
  onRefresh,
  refreshOffline = false,
  unifiedWorkspaces = [],
  remoteEnabled = false,
  environmentServers = [],
  environmentStatuses = {},
  groupsBySlot,
  activeSlot,
  pendingApprovalsBySlot,
  onConnectRemoteWorkspace,
  onRetryRemoteConnect,
  onTrustRemoteHost,
  onOpenRemoteSettings,
  onBrowseRemoteServer,
  onDisconnectRemoteServer,
  onRemoveRemoteWorkspace,
  expandWorkspaceRequest = null,
}: {
  groups: WorkspaceGroup[];
  /** Recent dirs for the New-thread dropdown. */
  workspaces: Workspace[];
  currentId: string | null;
  /** 服务端排好序的置顶会话（从顶到底）；置顶分区按此顺序渲染。 */
  pinned: ThreadSummary[];
  statuses: Map<string, ThreadStatus>;
  /** thread_id → 最近一轮结束状态；含 key 即有未读点。 */
  unread: Map<string, TurnStatus>;
  /**
   * 客户端观测到的「未恢复中断」会话（sidecar 退出时仍在跑的会话，见
   * `ThreadStore.markThreadsInterrupted`）。与 `thread.has_interrupted_turn`（服务端
   * 快照）取并集；缺省按空集处理，既有用法行为不变。
   */
  clientInterrupted?: ReadonlySet<string>;
  onSelect?: (id: string, opts?: { slot?: Slot }) => void;
  /** 末尾 `slot` 是该会话自己的槽位（远端工作区里的会话带服务器 id）。 */
  onRename?: (id: string, title: string, slot?: Slot) => void;
  onDelete?: (id: string, slot?: Slot) => void;
  onFork?: (id: string, slot?: Slot) => void;
  onTogglePin?: (id: string, pinned: boolean, slot?: Slot) => void;
  /** 置顶分区拖拽落点：新的从顶到底顺序。 */
  onReorderPinned?: (orderedIds: string[]) => void;
  /** 给会话打 / 清颜色标签（`TagId` 或 null=清除）。 */
  onSetTag?: (id: string, tag: TagId | null, slot?: Slot) => void;
  /**
   * 设置 / 恢复组长头像（`null` = 恢复默认）。缺省时不渲染头像选择浮层，
   * 头像仍是只读图标——宿主尚未接上 RPC 时侧栏依然可用。
   */
  onSetLeadAvatar?: (threadId: string, avatar: string | null, slot?: Slot) => void;
  /**
   * 多选菜单的批量动作。缺省时组件退化为逐条调用上面的单条回调——
   * 宿主尚未接上批量 RPC 时，多选菜单依然可用，只是多几条单条请求。
   * 末尾 `slot` 是菜单锚点行的槽位（同一批操作发给同一台机器）。
   */
  onBatchDelete?: (ids: string[], slot?: Slot) => void | Promise<void>;
  onBatchTogglePin?: (ids: string[], pinned: boolean, slot?: Slot) => void | Promise<void>;
  onBatchSetTag?: (ids: string[], tag: TagId | null, slot?: Slot) => void | Promise<void>;
  onBatchFork?: (ids: string[], slot?: Slot) => void | Promise<void>;
  /** 用选中的会话建组。成功返回新组 id，null 表示失败（保留编辑器）。 */
  onCreateGroup?: (
    workspace: string,
    name: string,
    description: string,
    threadIds: string[],
  ) => Promise<string | null>;
  /** 改组名 / 描述。`patch` 只带要改的字段。 */
  onUpdateGroup?: (
    workspace: string,
    groupId: string,
    patch: { name?: string; description?: string },
  ) => Promise<boolean>;
  onSetGroupMembers?: (workspace: string, groupId: string, threadIds: string[]) => Promise<boolean>;
  onDeleteGroup?: (workspace: string, groupId: string) => Promise<boolean>;
  /** 侧栏自身的动作错误（如跨目录建组），落进会话错误区。 */
  onError?: (message: string) => void;
  /** 已解析的标签显示名（6 键齐全，由 App 经 `resolveTagNames` 得到）。 */
  tagNames: Record<TagId, string>;
  /** No cwd → App opens the picker; with cwd → create in that dir. */
  onNew?: (cwd?: string, slot?: Slot) => void;
  onRemoveWorkspace?: (cwd: string) => void;
  /** Open the native folder picker (App adds the dir + creates a thread). */
  onBrowse?: () => void;
  /**
   * 打开某个项目的看板。
   *
   * 只在**主根**节点的菜单里出现：看板是项目级特性，附属根是「挂在某个主根
   * 下的一组会话」，没有自己的看板。缺省不传即整项不渲染——这让既有的侧栏
   * 用例与不带看板的宿主行为完全不变。
   */
  onOpenKanban?: (cwd: string, slot?: Slot) => void;
  /** 哪些项目装了看板（`added.json` 存在）。为空即没有任何看板入口。 */
  kanbanAdded?: string[];
  /** 按槽位的已装看板项目列表（远端看板入口）；缺省时回落 `kanbanAdded`。 */
  kanbanAddedBySlot?: Record<Slot, string[]>;
  /** 为某个项目装配看板。缺省即不渲染「添加看板」。 */
  onAddKanban?: (cwd: string, slot?: Slot) => void;
  /** 移除某个项目的看板。缺省即不渲染「移除看板」。 */
  onRemoveKanban?: (cwd: string, slot?: Slot) => void;
  /**
   * 当前正打开着哪个项目的看板（绝对路径）。
   *
   * 只用于把对应那一行标成选中态。侧栏里「我点的到底是哪个项目的板」必须
   * 一眼可辨：主区域整页换成看板之后，侧栏是唯一的定位参照。
   */
  activeKanbanProject?: string | null;
  /**
   * 显式槽位绑定的当前看板目标。同一路径可能同时存在于本机与远端，必须按
   * `{ slot, project }` 区分高亮；缺省回落到 `activeKanbanProject`（本机槽位）。
   */
  activeKanban?: KanbanTarget | null;
  onOpenSettings?: () => void;
  /** 把某个主根与用户选中的目录关联（由 App 弹原生目录选择器）。 */
  onLinkFolder?: (primary: string) => void;
  /** 解除某个附属根的关联。 */
  onUnlinkFolder?: (child: string) => void;
  /**
   * 收起侧边栏。缺省即不渲染收起按钮——让既有的独立侧栏用例与宿主行为不变。
   * 桌面端才渲染；手机端抽屉靠遮罩关闭，不出现此按钮。
   */
  onCollapseSidebar?: () => void;
  /**
   * 三栏共享预算算出的当前展示宽度（px）。只在桌面端生效：只改渲染宽度，
   * 不改也不落盘用户持久化的期望宽度。缺省时退回本地持久化宽度。
   */
  effectiveWidth?: number;
  /** 手机端才挂长按（= 右键）；桌面端保持现状，不装监听、不渲染会话菜单。 */
  isMobile?: boolean;
  /** 内容来自缓存、尚未与服务器对齐时置 true：徽标降透明并标注"可能过期"。
   * 仅手机端离线时为 true；桌面端恒为 false，渲染逐字节不变。 */
  statusStale?: boolean;
  /**
   * 全局运行中的 subagent 总数（由 `App` 从 `thread/listAll` 快照与
   * `agent/runningCount/updated` 维护）。侧栏指示器把它与主会话数合成两行文案：
   * 两者都有时每 3 秒向上翻一页。
   */
  runningSubagents?: number;
  /**
   * 组长功能是否开启（`flags/list` 里的 `lead_agent`）。
   *
   * 缺省 `true`：这个组件的既有用法（含测试）都不传它，缺省成 `false` 会让
   * 所有既有侧栏渲染突然少一行组长。生产路径由 `App` 显式传入真实开关值。
   */
  leadAgentEnabled?: boolean;
  /**
   * 侧栏外部导航（灵动岛点击 / 看板卡片 / 审批横幅 / fork）的一次性请求：
   * 把该会话所在的折叠层全部展开、清掉搜索与多选、滚到该行。
   *
   * `nonce` 必需：再次点开同一条会话时 `threadId` 不变，没有它就不会重跑。
   * 缺省 `null`：既有用法（含全部既有测试）行为逐字节不变。
   */
  revealRequest?: { threadId: string; nonce: number } | null;
  /** 自动更新状态与安装回调。缺省时不渲染右下角更新按钮，既有用法行为不变。 */
  updater?: { state: UpdaterState; onInstall: () => void };
  /** 移动端下拉刷新回调；返回 true 表示成功，false 表示失败。 */
  onRefresh?: () => Promise<boolean>;
  /** 移动端下拉刷新时的离线标记；为 true 时不触发 onRefresh 并短暂提示未连接。 */
  refreshOffline?: boolean;
  /** 本机 + 远程合并后的统一工作区视图模型（spec §3.3）：远程工作区由它驱动。 */
  unifiedWorkspaces?: UnifiedWorkspace[];
  /** 远端环境总闸；关闭时侧栏零远程 UI（不渲染远程工作区、`+` 菜单不展开）。 */
  remoteEnabled?: boolean;
  /** 已配置的远端服务器（`+` 菜单按它们逐台列「从 <label> 选择文件夹…」）。 */
  environmentServers?: EnvironmentServer[];
  /** 服务器 id → 状态行（兜底读 lastError / errorCode / stage）。 */
  environmentStatuses?: Record<string, StatusRow>;
  /** 按槽位的会话列表（远程工作区按 `serverId` 取行）。缺省时远程工作区只显示状态。 */
  groupsBySlot?: Record<string, WorkspaceGroup[]>;
  /** 当前活动槽位：本机槽位之外的选会话必须带 `{ slot }` 才能路由到那台机器。 */
  activeSlot?: Slot;
  /** 按槽位的待审批队列：后台槽位有请求时在对应工作区/会话行显示红点（spec §5.2）。 */
  pendingApprovalsBySlot?: Record<string, ApprovalRequest[]>;
  /** 展开未连接的远程工作区时按需建连（`ensureSlotConnected`）。
   *
   * 返回 Promise 时按「建连结果」清掉乐观的「正在连接」态：早失败（例如远端二进制
   * 不兼容，`remote_connect` 直接失败）不会让 `connectionState` 离开 `disconnected`，
   * 光靠状态事件永远等不到清除。 */
  onConnectRemoteWorkspace?: (serverId: Slot) => void | Promise<unknown>;
  /** 远程连接失败时的「重试」（`ensureSlotConnected`）。 */
  onRetryRemoteConnect?: (serverId: Slot) => void;
  /** 「信任主机指纹」（仅 `errorCode === "host_key_untrusted"` 时显示）。 */
  onTrustRemoteHost?: (serverId: Slot) => void;
  /** 跳转 设置 → 远程；`autoOpenAddForm` 表示自动展开新增服务器表单。 */
  onOpenRemoteSettings?: (autoOpenAddForm?: boolean) => void;
  /** 从 `+` 菜单为某台服务器选择文件夹（打开绑定该服务器的 RemoteDirPicker）。 */
  onBrowseRemoteServer?: (serverId: Slot) => void;
  /** 断开某台远程服务器的连接（`remote_disconnect`）。 */
  onDisconnectRemoteServer?: (serverId: Slot) => void;
  /** 从列表移除某台服务器上的远程工作区（`remote_workspace_remove`）。 */
  onRemoveRemoteWorkspace?: (serverId: Slot, path: string) => void | Promise<void>;
  /** 外部请求展开某个工作区（按 `ws.key`，如远端目录选择器选定后自动展开）。 */
  expandWorkspaceRequest?: { key: string; nonce: number } | null;
}) {
  /**
   * 动作表的来源次序：显式 prop 优先，缺省回落到 `WorkspaceActionsContext`。
   *
   * 两条路都要留。prop 让侧栏可以脱离 App 单独渲染（既有大量单测直传 props）；
   * Context 是生产路径的唯一来源（`App` 不再逐个透传 26 个回调）。次序不能反：
   * Context 若盖过显式注入，调用方就失去了覆盖能力。
   *
   * **能力项**（`onSetLeadAvatar` / `onBatch*` / `onOpenKanban` / `onAddKanban` /
   * `onRemoveKanban`）刻意**不给** `?? NOOP` 兜底：它们缺失时的语义是「入口整块
   * 不渲染」（见各自的 `{cond && onX && (...)}` 闸门），补一个空函数会把「没有
   * 这个能力」变成「有个点了没反应的按钮」。
   */
  const ctxActions = useOptionalWorkspaceActions();
  /**
   * 必填动作的兜底空实现。
   *
   * props 改成可选之后，类型上不再保证它们存在，但**语义上它们仍是必填**：`App`
   * 与既有单测恒提供。这里兜一个空函数只为类型收敛，不改变既有行为——既没有
   * Provider 也没传 prop 时，本来也无动作可做。能力项（下面那几个不带 `NOOP`
   * 的）刻意不兜：它们缺失要表现为「入口不渲染」。
   */
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const NOOP = ((..._args: any[]): void => {}) as any;
  const onSelect = onSelectProp ?? ctxActions?.onSelect ?? NOOP;
  const onRename = onRenameProp ?? ctxActions?.onRename ?? NOOP;
  const onDelete = onDeleteProp ?? ctxActions?.onDelete ?? NOOP;
  const onFork = onForkProp ?? ctxActions?.onFork ?? NOOP;
  const onTogglePin = onTogglePinProp ?? ctxActions?.onTogglePin ?? NOOP;
  const onReorderPinned = onReorderPinnedProp ?? ctxActions?.onReorderPinned ?? NOOP;
  const onSetTag = onSetTagProp ?? ctxActions?.onSetTag ?? NOOP;
  const onSetLeadAvatar = onSetLeadAvatarProp ?? ctxActions?.onSetLeadAvatar;
  const onBatchDelete = onBatchDeleteProp ?? ctxActions?.onBatchDelete;
  const onBatchTogglePin = onBatchTogglePinProp ?? ctxActions?.onBatchTogglePin;
  const onBatchSetTag = onBatchSetTagProp ?? ctxActions?.onBatchSetTag;
  const onBatchFork = onBatchForkProp ?? ctxActions?.onBatchFork;
  const onCreateGroup = onCreateGroupProp ?? ctxActions?.onCreateGroup ?? NOOP;
  const onUpdateGroup = onUpdateGroupProp ?? ctxActions?.onUpdateGroup ?? NOOP;
  const onSetGroupMembers = onSetGroupMembersProp ?? ctxActions?.onSetGroupMembers ?? NOOP;
  const onDeleteGroup = onDeleteGroupProp ?? ctxActions?.onDeleteGroup ?? NOOP;
  const onError = onErrorProp ?? ctxActions?.onError ?? NOOP;
  const onNew = onNewProp ?? ctxActions?.onNew ?? NOOP;
  const onRemoveWorkspace =
    onRemoveWorkspaceProp ?? ctxActions?.onRemoveWorkspace ?? NOOP;
  const onBrowse = onBrowseProp ?? ctxActions?.onBrowse ?? NOOP;
  const onOpenKanban = onOpenKanbanProp ?? ctxActions?.onOpenKanban;
  const onAddKanban = onAddKanbanProp ?? ctxActions?.onAddKanban;
  const onRemoveKanban = onRemoveKanbanProp ?? ctxActions?.onRemoveKanban;
  const onOpenSettings = onOpenSettingsProp ?? ctxActions?.onOpenSettings ?? NOOP;
  // `onNew(cwd, slot?)`：本地菜单仍只传 cwd（既有行为不变）；远程工作区传 slot。
  const onNewWithSlot = onNew as (cwd?: string, slot?: Slot) => void;
  // 本地工作区行的动作显式绑定本机槽位：活动槽位可能停在远端服务器上，此时
  // 「新建 / 移除 / 关联」必须仍发给本机，不能跟着活动槽位漂到远端。
  // `remoteEnabled` 关闭时保持只传首参的旧调用形态（既有单测按单参断言）。
  const localSlotArg = remoteEnabled ? LOCAL_SLOT : undefined;
  // 多槽位看板：远端项目按槽位分桶；未提供新 props 的旧调用方回落到单槽位的
  // `kanbanAdded` / `activeKanbanProject`，既有行为不变。
  const localKanbanAdded = kanbanAddedBySlot?.[LOCAL_SLOT] ?? kanbanAdded;
  const resolvedActiveKanban: KanbanTarget | null =
    activeKanban !== undefined
      ? activeKanban
      : activeKanbanProject
        ? { slot: LOCAL_SLOT, project: activeKanbanProject }
        : null;
  // 选会话的槽位感知包装：本机槽位且宿主未传 `activeSlot`（旧单测）时只传 id，
  // 保持既有 `onSelect(id)` 断言不变；否则带上 `{ slot }` 走隐式槽位路由。
  const selectThreadInSlot = (id: string, slot: Slot): void => {
    if (slot === LOCAL_SLOT && activeSlot === undefined) {
      (onSelect as (id: string) => void)(id);
      return;
    }
    (onSelect as (id: string, opts?: { slot?: Slot }) => void)(id, { slot });
  };
  const onLinkFolder = onLinkFolderProp ?? ctxActions?.onLinkFolder ?? NOOP;
  const onUnlinkFolder = onUnlinkFolderProp ?? ctxActions?.onUnlinkFolder ?? NOOP;

  /**
   * 会话动作的槽位参数：远端会话必带自己的槽位；本机会话沿用 `localSlotArg`
   * 的口径（`remoteEnabled` 关闭时不传，保持既有单参调用形态）。
   *
   * 不传 `undefined` 而是省略实参：既有单测按「两参 / 三参」精确断言调用。
   */
  const threadSlotArg = (slot: Slot): Slot | undefined =>
    slot === LOCAL_SLOT ? localSlotArg : slot;
  const callRename = (id: string, title: string, slot: Slot): void => {
    const arg = threadSlotArg(slot);
    if (arg === undefined) (onRename as (id: string, title: string) => void)(id, title);
    else onRename(id, title, arg);
  };
  const callDelete = (id: string, slot: Slot): void => {
    const arg = threadSlotArg(slot);
    if (arg === undefined) (onDelete as (id: string) => void)(id);
    else onDelete(id, arg);
  };
  const callFork = (id: string, slot: Slot): void => {
    const arg = threadSlotArg(slot);
    if (arg === undefined) (onFork as (id: string) => void)(id);
    else onFork(id, arg);
  };
  const callTogglePin = (id: string, pinned: boolean, slot: Slot): void => {
    const arg = threadSlotArg(slot);
    if (arg === undefined) (onTogglePin as (id: string, pinned: boolean) => void)(id, pinned);
    else onTogglePin(id, pinned, arg);
  };
  const callSetTag = (id: string, tag: TagId | null, slot: Slot): void => {
    const arg = threadSlotArg(slot);
    if (arg === undefined) (onSetTag as (id: string, tag: TagId | null) => void)(id, tag);
    else onSetTag(id, tag, arg);
  };
  const callSetLeadAvatar = (id: string, avatar: string | null, slot: Slot): void => {
    const arg = threadSlotArg(slot);
    if (arg === undefined)
      (onSetLeadAvatar as (id: string, avatar: string | null) => void)(id, avatar);
    else onSetLeadAvatar?.(id, avatar, arg);
  };
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draft, setDraft] = useState("");
  const { t } = useI18n();
  // 当前展开头像选择浮层的组长行 thread_id（null = 无）。与 `menu` 互斥：
  // 打开头像浮层前先关掉会话菜单。
  const [avatarMenuId, setAvatarMenuId] = useState<string | null>(null);
  // 侧栏搜索关键词。仅影响渲染，不进 ThreadStore，也不落盘。
  const [query, setQuery] = useState("");
  // 桌面端搜索框的展开态：默认收起，藏在 Workspaces 标题行的放大镜按钮后面，
  // 点开后自动聚焦。手机端不认这个开关（搜索框常驻展开，见 `searchVisible`）。
  const [searchOpen, setSearchOpen] = useState(false);
  const searchInputRef = useRef<HTMLInputElement>(null);
  // 手机端始终可见；桌面端「已展开」或「有查询词」时可见。带查询词却显示不出输入框
  // 会让人没法清空它，所以 query 非空也强制可见——这条同时兜住「外部程序化写入
  // query」的路径。
  const searchVisible = isMobile || searchOpen || query !== "";
  // 已展开的工作区路径集合（正极性）：不在集合中即默认收起。初值来自本机持久化，
  // 故上次的展开状态跨重启保留；无记录/损坏/存储不可用时为空集，即全部收起。
  const [expanded, setExpanded] = useState<Set<string>>(() => loadExpandedWorkspaces());
  // 置顶分区自身的折叠状态（与工作区分组的折叠互不影响）。
  const [pinnedCollapsed, setPinnedCollapsed] = useState(false);
  // 「看板会话」小节的折叠状态：独立于项目组的 `expanded`，键为 workspace。
  const [boardCollapsed, setBoardCollapsed] = useState<Set<string>>(new Set());
  const toggleBoardCollapse = (ws: string) => {
    setBoardCollapsed((prev) => {
      const next = new Set(prev);
      if (next.has(ws)) next.delete(ws);
      else next.add(ws);
      return next;
    });
  };
  /** 判定「这是拖拽而不是点击」的位移阈值（CSS 像素）。 */
  const DRAG_THRESHOLD_PX = 4;
  // 置顶分区内的拖拽：拖动中的 thread_id + 当前悬停的行下标。
  const [dragId, setDragId] = useState<string | null>(null);
  const [dropIndex, setDropIndex] = useState<number | null>(null);
  /**
   * 指针拖拽的起手：按在哪一行、按下点在哪。
   *
   * 为什么整块不用 HTML5 拖放（`draggable` + `dragstart`）：Tauri v2 默认开启
   * `dragDropEnabled`，在 macOS 上给 WKWebView 装了原生拖放处理器，它对任何拖拽
   * 都返回「已消费」且不再调 super，于是 WebKit 自己永远收不到落点——`dragstart`
   * 照常触发，但 `dragover` / `drop` 一个都不派发，表现成「能拿起来、放不下去」。
   * 关掉它又会丢掉「从访达拖路径进输入框」，故改走指针事件：不经过原生拖放会话。
   */
  const [dragOrigin, setDragOrigin] = useState<{
    id: string;
    kind: "group" | "pinned";
    x: number;
    y: number;
    pointerId: number;
  } | null>(null);
  /** 是否已越过阈值（越过之后才是拖拽，之前仍算点击）。 */
  const [dragActive, setDragActive] = useState(false);
  // Self-drawn per-group / per-thread context menu. A fixed transparent backdrop
  // (rendered with each menu) closes it on an outside click.
  const [menu, setMenu] = useState<
    | { kind: "group"; ws: string }
    | { kind: "child"; ws: string }
    | {
        kind: "thread";
        anchorId: string;
        anchorRowKind: "group" | "pinned";
        targetIds: string[];
      }
    | { kind: "groupBox"; ws: string; groupId: string }
    | null
  >(null);
  // 组框的展开集合（键为 group id）：与 workspace 折叠分开，折叠目录不等于折叠组。
  const [expandedGroups, setExpandedGroups] = useState<Set<string>>(new Set());
  // 外部导航的两阶段揭示：阶段 1 展开折叠层并登记本状态，阶段 2 在 DOM
  // 提交后量位置并滚动。`pendingScroll` 自身是 state，所以即使一个折叠
  // 开关都没变（目录本来就展开），也保证有一次 commit 后的测量机会。
  const [pendingScroll, setPendingScroll] = useState<{
    threadId: string;
    nonce: number;
  } | null>(null);
  const lastRevealNonceRef = useRef<number | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  // 手机端下拉刷新：只在宿主给了 onRefresh 时接管手势，桌面端完全不注册监听。
  const pullRefreshEnabled = isMobile && Boolean(onRefresh);
  const noopRefresh = useCallback(async () => true, []);
  const pullRefresh = usePullToRefresh({
    enabled: pullRefreshEnabled,
    containerRef: scrollRef,
    offline: refreshOffline,
    onRefresh: onRefresh ?? noopRefresh,
  });
  /**
   * 是否有修饰键（Cmd/Ctrl/Shift）正被按住。
   *
   * 多选靠点击攒起来。拖拽若在按着修饰键时也能起手，「按下 + 轻微移动」就会
   * 被当成拖拽起点、click 随之消失——「点了三条只记到两条」正是这条路。按下
   * 修饰键时不起手拖拽，点击语义回到加手势之前。
   *
   * 用 `e.key` 判定而不是 `e.metaKey`：`keyup` 时 `metaKey` 已经为 false，
   * 读不到「刚才松开的是谁」。
   */
  const [modifierDown, setModifierDown] = useState(false);
  useEffect(() => {
    const onDown = (e: KeyboardEvent) => {
      if (e.key === "Meta" || e.key === "Control" || e.key === "Shift") setModifierDown(true);
    };
    const onUp = (e: KeyboardEvent) => {
      if (e.key === "Meta" || e.key === "Control" || e.key === "Shift") setModifierDown(false);
    };
    // 窗口失焦（Cmd+Tab 切走）后 keyup 不会到达，必须复位，否则侧栏永久不可拖。
    const onBlur = () => setModifierDown(false);
    document.addEventListener("keydown", onDown);
    document.addEventListener("keyup", onUp);
    window.addEventListener("blur", onBlur);
    return () => {
      document.removeEventListener("keydown", onDown);
      document.removeEventListener("keyup", onUp);
      window.removeEventListener("blur", onBlur);
    };
  }, []);
  // 多选：会话行的选择集。Ctrl/Cmd+点击进出，Shift+点击按当前行序区间选择。
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [selectionAnchor, setSelectionAnchor] = useState<string | null>(null);
  // 就地编辑：正在编辑的组字段与草稿。
  const [editingGroup, setEditingGroup] = useState<
    { workspace: string; groupId: string; field: "name" | "description" } | null
  >(null);
  const [groupDraft, setGroupDraft] = useState("");
  // 新建组的输入态：框属于哪个 workspace、组名与描述草稿。
  const [newGroup, setNewGroup] = useState<{
    workspace: string;
    name: string;
    description: string;
  } | null>(null);
  // 顶部 “+ New thread” 按钮的点击涟漪：按下时按指针位置生成一圈扩散，
  // `animationend` 后移除，避免节点堆积。键盘激活没有坐标，退化为居中涟漪。
  const [ripples, setRipples] = useState<{ id: number; x: number; y: number; size: number }[]>([]);
  const rippleSeq = useRef(0);
  // 展开桌面搜索框后把焦点交给输入框：点放大镜的目的就是马上打字，
  // 还让用户再点一次输入区是多余的。手机端不走这条路（它的搜索框本来就开着）。
  useEffect(() => {
    if (!isMobile && searchOpen) {
      searchInputRef.current?.focus();
    }
  }, [isMobile, searchOpen]);
  const [width, setWidth] = useState(loadSidebarWidth);
  const widthRef = useRef(width);
  // 桌面端展示宽度优先用三栏预算下发的值（可能是缩窄后的），持久化宽度不动。
  const renderedWidth = !isMobile && effectiveWidth !== undefined ? effectiveWidth : width;
  // 把宽度广播出去：旁支的返回条要跟这颗「+ New thread」一样宽，而它只能靠
  // 广播拿到拖动中的实时值（落盘的 `loadSidebarWidth()` 要等松手才更新）。
  useEffect(() => {
    publishSidebarWidth(width);
  }, [width]);
  const cleanupDrag = useRef<(() => void) | null>(null);
  // The rename field is a plain text input, so an IME confirm-Enter must not
  // commit the draft (and unmount the field) mid-composition.
  const ime = useImeGuard();
  const runningCount = countRunningSessions(statuses);

  const onHandleDown = (e: React.MouseEvent) => {
    e.preventDefault();
    // A prior drag may have missed its mouseup (e.g. released outside the window);
    // unwind it before starting a new one so listeners/body styles can't stack.
    cleanupDrag.current?.();
    const startX = e.clientX;
    // 从用户实际看到的宽度起拖，预算缩窄过的侧栏不会起拖就跳。
    const startWidth = renderedWidth;
    const prevCursor = document.body.style.cursor;
    const prevUserSelect = document.body.style.userSelect;

    const onMove = (ev: MouseEvent) => {
      const next = clampSidebarWidth(startWidth + (ev.clientX - startX));
      widthRef.current = next;
      setWidth(next);
    };

    const cleanup = () => {
      document.removeEventListener("mousemove", onMove);
      document.removeEventListener("mouseup", onUp);
      window.removeEventListener("blur", onBlur);
      document.body.style.cursor = prevCursor;
      document.body.style.userSelect = prevUserSelect;
      cleanupDrag.current = null;
    };

    const onUp = () => {
      cleanup();
      saveSidebarWidth(widthRef.current);
    };

    const onBlur = () => {
      cleanup();
      saveSidebarWidth(widthRef.current);
    };

    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";
    document.addEventListener("mousemove", onMove);
    document.addEventListener("mouseup", onUp);
    window.addEventListener("blur", onBlur);
    cleanupDrag.current = cleanup;
  };

  // Remove any lingering document listeners if we unmount mid-drag.
  useEffect(() => () => cleanupDrag.current?.(), []);

  // 远程工作区的右键菜单（按 `ws.key`）与 `+` 菜单的开合。
  const [remoteMenuKey, setRemoteMenuKey] = useState<string | null>(null);
  const [addMenuOpen, setAddMenuOpen] = useState(false);
  /**
   * 用户已为哪些远程工作区点过「连接」（按 `ws.key`）。
   *
   * 点击后真实状态要等 `remote_status` 事件回来才变「连接中」，这之前按
   * 「已请求」乐观显示连接态——特别是展开态被持久化、重启后服务器是断开的
   * 工作区，不能因为 `!isCollapsed && !isConnected` 就永远画成「正在连接」。
   */
  const [connectRequested, setConnectRequested] = useState<Set<string>>(new Set());

  const closeMenus = useCallback(() => {
    setMenu(null);
    setRemoteMenuKey(null);
    setAddMenuOpen(false);
  }, []);

  // 长按 → 打开对应菜单。落点判定复用 sidebarPress 的标记属性；桌面端 enabled=false
  // 时 hook 不装任何监听。
  const longPress = useLongPress({
    enabled: isMobile,
    resolveTarget: (e): LongPressTarget | null => {
      const el = resolveSidebarPressTarget(e.target as Element);
      if (!el) return null;
      // 编辑态的行不弹菜单（否则长按会打断正在输入的标题）。
      if (el.dataset.threadRow !== undefined) {
        if (editingId === el.dataset.threadRow) return null;
        return { kind: "thread", id: el.dataset.threadRow, el };
      }
      // 附属根小节头：长按只给「取消关联」，不给 New thread here（附属根不能作 cwd）。
      if (el.dataset.linkedChild !== undefined) {
        return { kind: "child", ws: el.dataset.linkedChild, el };
      }
      return { kind: "group", ws: el.dataset.wsHeader ?? "", el };
    },
    onLongPress: (t) => {
      setMenu(
        t.kind === "thread"
          ? {
              kind: "thread",
              anchorId: t.id,
              anchorRowKind: t.el.hasAttribute("data-pinned-row") ? "pinned" : "group",
              targetIds: [t.id],
            }
          : t.kind === "child"
            ? { kind: "child", ws: t.ws }
            : { kind: "group", ws: t.ws },
      );
    },
  });

  // Reduced-motion users get no ripple at all (rather than a fast one): the
  // decoration is pure feedback and the click itself is unaffected.
  const reduceMotion = useCallback(() => {
    if (typeof window === "undefined" || !window.matchMedia) return false;
    return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  }, []);

  // `rippleSeq` only ever grows, so ids are unique per mount.
  const addRipple = useCallback(
    (x: number, y: number, size: number) => {
      const id = rippleSeq.current++;
      setRipples((prev) => [...prev, { id, x, y, size }]);
    },
    [],
  );

  const removeRipple = useCallback((id: number) => {
    setRipples((prev) => prev.filter((r) => r.id !== id));
  }, []);

  /** Radius that reaches the button's farthest corner from the press point. */
  const rippleSizeFor = (rect: DOMRect, x: number, y: number) => {
    const dx = Math.max(x, rect.width - x);
    const dy = Math.max(y, rect.height - y);
    return Math.hypot(dx, dy) * 2;
  };

  const onNewThreadPointerDown = (e: React.PointerEvent<HTMLButtonElement>) => {
    if (reduceMotion()) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const x = e.clientX - rect.left;
    const y = e.clientY - rect.top;
    addRipple(x, y, rippleSizeFor(rect, x, y));
  };

  // Keyboard activation has no pointer coordinates, so it gets a centred ripple.
  // Handling it on keydown (rather than guessing from `click`) keeps the pointer
  // and keyboard paths independent: a real Enter/Space fires keydown *and* the
  // browser's synthesized click, so reacting in `click` would double-fire.
  const onNewThreadKeyDown = (e: React.KeyboardEvent<HTMLButtonElement>) => {
    if (e.repeat || reduceMotion()) return;
    if (e.key !== "Enter" && e.key !== " ") return;
    const rect = e.currentTarget.getBoundingClientRect();
    const x = rect.width / 2;
    const y = rect.height / 2;
    addRipple(x, y, rippleSizeFor(rect, x, y));
  };

  const onNewThreadClick = () => {
    setMenu(null);
    onNew();
  };

  const commit = (id: string, slot: Slot) => {
    const title = draft.trim();
    if (title) callRename(id, title, slot);
    setEditingId(null);
  };

  /**
   * 工作区展开状态的三个写入口。**所有**变更都经过这里，从而保证：
   * 1. 内存 `expanded` 与 `localStorage` 永远同步（不会出现「界面展开了、重启又收起」）；
   * 2. 只在集合真的变化时收窄/落盘，`prev` 不变时直接返回原引用，不触发多余渲染。
   *
   * `expanded` 是正极性集合：加入 = 展开，删除 = 收起。
   */
  const toggleCollapse = (ws: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(ws)) next.delete(ws);
      else next.add(ws);
      saveExpandedWorkspaces(next);
      return next;
    });
  };

  /** 只展开（reveal 用）：已在集合中则原样返回，绝不收起用户已展开的其它目录。 */
  const expandWorkspace = (ws: string) => {
    setExpanded((prev) => {
      if (prev.has(ws)) return prev;
      const next = new Set(prev);
      next.add(ws);
      saveExpandedWorkspaces(next);
      return next;
    });
  };

  // 外部请求展开某工作区（如远端目录选择器选定后自动展开该远程工作区）。
  useEffect(() => {
    if (expandWorkspaceRequest === null) return;
    expandWorkspace(expandWorkspaceRequest.key);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- expandWorkspace 身份每次渲染都变，只按请求 nonce 触发
  }, [expandWorkspaceRequest]);

  /** 工作区被显式移除时清掉它的展开记录，避免同名路径重新加入时带着过时状态。 */
  const forgetWorkspaceExpansion = (ws: string) => {
    setExpanded((prev) => {
      if (!prev.has(ws)) return prev;
      const next = new Set(prev);
      next.delete(ws);
      saveExpandedWorkspaces(next);
      return next;
    });
  };

  /**
   * 落点提交：把拖动中的行移到 `index` 处；顺序真的变了才回调。
   *
   * 语义 = 「占住悬停行的位置」：`index` 是悬停行在**原始**列表里的下标。
   * 先摘下被拖动项再插入，故插入位置就是 `index`（`index` 落在尾部时 clamp）。
   * 悬停行原本在拖动项下方时会左移一位，于是被拖动项落在它之后；反之落在它之前。
   * 这样「把第一行拖到第二行」得到交换，而不是原地不动；拖到自己身上是 no-op。
   */
  const commitPinDrop = (index: number) => {
    const from = pinned.findIndex((t) => t.thread_id === dragOrigin?.id);
    clearDrag();
    if (from < 0) return;
    const ids = pinned.map((t) => t.thread_id);
    const [moved] = ids.splice(from, 1);
    const to = Math.min(Math.max(index, 0), ids.length);
    ids.splice(to, 0, moved);
    if (ids.join(",") !== pinned.map((t) => t.thread_id).join(",")) onReorderPinned(ids);
  };

  // 拖动中的行下标：既用于指示线方向（向上/向下），也用于抑制"落在自己身上"的指示线。
  const dragFromIndex =
    dragOrigin?.kind !== "pinned" ? -1 : pinned.findIndex((t) => t.thread_id === dragOrigin.id);

  /**
   * 正在被拖动的会话（进/出组用），一批。
   *
   * 存数组而不是单条：多选时拖任意一条 = 整批操作。payload 在越过阈值那一刻
   * 快照一次，拖拽途中不再变（否则拖过界时选择集被改，落点会跟着漂）。
   */
  const [dragPayload, setDragPayload] = useState<string[] | null>(null);
  const [groupDropTarget, setGroupDropTarget] = useState<string | null>(null);
  /** 框外会话行作为「移出」落点时的悬停 id（画描边）。 */
  const [dropOverThread, setDropOverThread] = useState<string | null>(null);

  /** 复位所有拖拽态。松手、取消、提交三处都走它，避免漏掉一个状态。 */
  function clearDrag() {
    setDragOrigin(null);
    setDragActive(false);
    setDragPayload(null);
    setGroupDropTarget(null);
    setDropOverThread(null);
  }

  /** 该会话当前所在的组（多对多，取第一个；"拖出"只从它所在的框里移除）。 */
  const groupOf = (id: string) => groupsForThread(id)[0] ?? null;

  /**
   * 越过阈值：此刻才确定「拖的是哪一批」。
   *
   * 在选择集里就带上整批，否则只带这一条——用户拖了一条没选中的行，意图显然
   * 只是这一条。置顶区拖拽只带自己（它是重排，不参与成组）。
   */
  const beginDragPayload = () => {
    if (!dragOrigin) return;
    if (dragOrigin.kind === "pinned") {
      setDragId(dragOrigin.id);
      return;
    }
    setDragPayload(isSelected(dragOrigin.id) ? effectiveSelection() : [dragOrigin.id]);
  };

  /** 指针按下：记下起手行与按下点。是否成拖由 window 上的位移判定。 */
  const onRowPointerDown = (id: string, kind: "group" | "pinned", e: React.PointerEvent) => {
    // 只认主键。
    if (e.button !== 0) return;
    if (editingId === id) return;
    // 进组拖拽按着修饰键时不起手：那时用户在点选，不是在拖。
    // 置顶区不设这道门——那里拖拽就是重排，与多选不争同一个动作。
    if (kind === "group" && modifierDown) return;
    // 必须挡住原生文本拖拽：会话行标题是可选中文本，WebKit 在「按下 + 拖动」
    // 时会先启动原生 NSDragging 会话（jsdom 与普通浏览器里看不出来，因为那些
    // 环境没有 Tauri 装的原生拖放处理器）。而 Tauri 的处理器会把这次原生拖拽
    // 判为「已消费」，于是后续 pointermove/pointerup 一个都不再派发到页面——
    // 拖拽永远走不到 4px 阈值。preventDefault 让 WebKit 放弃启动该会话。
    e.preventDefault();
    // 但 preventDefault 也一并抑制了**焦点转移**，于是在组名/描述输入框里编辑
    // 时点会话行不会触发 blur，那两处「点别处 = 保存」就永远不保存。这里补上
    // 焦点语义：把焦点从正在编辑的控件上主动移走，让它的 onBlur 照常跑。
    const focused = document.activeElement;
    if (focused instanceof HTMLElement && focused !== e.currentTarget && !e.currentTarget.contains(focused)) {
      focused.blur();
    }
    setDragOrigin({ id, kind, x: e.clientX, y: e.clientY, pointerId: e.pointerId });
    setDragActive(false);
  };

  /**
   * 松手时用的最新落点。
   *
   * window 上的 listener 只在起手时装一次（deps 是起手态），读不到后续 setState 的
   * 新值；而落点正是在拖拽过程中被 pointerenter 不断更新的。用 ref 镜像一份，
   * 保证「松手那一刻」读到的是当前落点，而不是起手时的快照。
   */
  const dropTargetRef = useRef({
    groupDropTarget: null as string | null,
    dropOverThread: null as string | null,
    dropIndex: null as number | null,
    payload: null as string[] | null,
  });
  dropTargetRef.current = { groupDropTarget, dropOverThread, dropIndex, payload: dragPayload };

  // 位移判定与松手提交都挂在 window 上：拖拽中指针会离开起手行，甚至离开窗口。
  useEffect(() => {
    if (!dragOrigin) return;
    const { x, y, pointerId, kind } = dragOrigin;

    const onMove = (e: PointerEvent) => {
      if (e.pointerId !== pointerId || dragActive) return;
      // 阈值：手抖一两像素仍是点击。整行可拖之后，「拖拽抢走点击」就是这条路。
      if (Math.abs(e.clientX - x) < DRAG_THRESHOLD_PX && Math.abs(e.clientY - y) < DRAG_THRESHOLD_PX)
        return;
      setDragActive(true);
      beginDragPayload();
    };
    const onUp = (e: PointerEvent) => {
      if (e.pointerId !== pointerId) return;
      // 没越过阈值 = 一次普通点击，什么都不提交（点击本身已由 onClick 处理）。
      if (!dragActive) {
        clearDrag();
        return;
      }
      const drop = dropTargetRef.current;
      if (kind === "pinned") {
        if (drop.dropIndex !== null) commitPinDrop(drop.dropIndex);
        else clearDrag();
        return;
      }
      if (drop.groupDropTarget !== null) {
        const group = groups
          .flatMap((g) => (g.groups ?? []).map((x) => ({ workspace: g.workspace, group: x })))
          .find((entry) => entry.group.id === drop.groupDropTarget);
        if (group) dropIntoGroup(group.workspace, group.group);
        else clearDrag();
        return;
      }
      if (drop.dropOverThread !== null) {
        dropOutOfGroup();
        return;
      }
      clearDrag();
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
    };
  }, [dragOrigin, dragActive]);

  /**
   * 拖到组框上：批量加入该组。
   *
   * 已在组里的跳过（幂等）——重发一次仍是一次多余的写，且会让组内顺序抖动。
   * 跨 workspace 的落点直接忽略：拖拽的失败反馈应当是"没反应"，而不是一条
   * 打断操作的红字。
   */
  const dropIntoGroup = (workspace: string, group: SessionGroup) => {
    const ids = dragPayload;
    clearDrag();
    if (!ids || ids.length === 0) return;
    const add = ids.filter(
      (id) => workspaceOfThread(id) === workspace && !group.threadIds.includes(id),
    );
    if (add.length === 0) return;
    void onSetGroupMembers(workspace, group.id, [...group.threadIds, ...add]);
  };

  /**
   * 拖到框外**会话行**上：批量移出。
   *
   * 目标组 = 起手那一行所在的第一个组：多选跨越两个组时，从 A 组拖出来只解散
   * A 组那批，B 组的成员不动——"拖出这个框"就是它字面的意思。
   *
   * 落点只看会话行，目录标题与空白处都不认（它们不是会话，当落点等于让用户猜）。
   * 落点是哪一行也不影响结果：顺序仍由服务端排序键（`last_input_at || updated_at`）决定，本次不做排序。
   */
  const dropOutOfGroup = () => {
    const ids = dragPayload;
    const originId = dragOrigin?.id;
    clearDrag();
    if (!originId) return;
    const current = groupOf(originId);
    if (!current) return;
    const drop = new Set((ids ?? [originId]).filter((id) => current.group.threadIds.includes(id)));
    if (drop.size === 0) return;
    void onSetGroupMembers(
      current.workspace,
      current.group.id,
      current.group.threadIds.filter((x) => !drop.has(x)),
    );
  };

  /**
   * 多选区间的锚点顺序：与侧栏实际渲染顺序一致（组框成员摊平在框的位置上）。
   *
   * 只用于 Shift 区间选择，取的是**渲染序**而非服务端序——两者在框内相同，
   * 但框让行序与 `threads` 不再一一对应，用户看到的是哪一个就该按哪一个选。
   */
  /**
   * Cmd/Ctrl + 点击：把一条会话加进 / 移出选择集。
   *
   * 抽成函数是因为**两种行**都要用它——普通行与组长行。组长行原先没接这个
   * 分支，Cmd+点它会直接 `onSelect` 跳走：用户以为选中了三条，实际只记到
   * 两条（现场报的「选了三个、按钮显示 2」）。
   */
  /**
   * 选择集里是否包含这条会话。
   *
   * 空集时把**当前打开的那条**算作已选：用户眼里的"前面那条会话"就是它，
   * 第一次 Cmd+点别的会话时，那条也该一并进组——否则前台一条 + Cmd 点两条
   * 只会得到 2，与用户数出来的 3 对不上。
   *
   * 这个规则只影响**显示与首次成集**，不往 state 里写：一旦用户自己动过选择
   * （哪怕只点了一条），就以 `selected` 为准，前台那条也能被单独取消。
   */
  const isSelected = (id: string) =>
    selected.size === 0 ? id === currentId : selected.has(id);

  /**
   * 「当前有效选择集」：显式选择为空时，前台那条算一条。
   *
   * `isSelected` 的显示规则与它必须同源，否则会出现「看起来选中、拖起来却是空的一批」
   * ——`beginDragPayload` 曾直接拿 `isSelected` 判定、却取 `selected` 的原值，
   * 于是拖前台那条等于拖一个空数组，松手什么都不发生（用户报的「当前会话拖不动」）。
   */
  const effectiveSelection = (): string[] =>
    selected.size === 0 ? (currentId === null ? [] : [currentId]) : [...selected];

  function toggleSelected(id: string) {
    setSelected((prev) => {
      // 空集 + 点的不是前台那条 → 先把前台那条收进来，再切换点击的这条。
      // 这样"前台一条 + Cmd 点两条" = 3，且用户不必先补点一次前台。
      const next = new Set(prev);
      if (prev.size === 0 && currentId !== null && currentId !== id) next.add(currentId);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
    setSelectionAnchor(id);
  }

  const visibleThreadIds = useMemo(
    () =>
      groups.flatMap((g) =>
        layoutWorkspace(g).flatMap((row) =>
          row.kind === "thread" ? [row.thread.thread_id] : row.members.map((t) => t.thread_id),
        ),
      ),
    [groups],
  );

  /** thread_id → 它所在 workspace 的路径（用于建组时的同目录校验）。 */
  const workspaceOfThread = useCallback(
    (id: string): string | null => {
      for (const g of groups) {
        if (g.threads.some((t) => t.thread_id === id)) return g.workspace;
      }
      return null;
    },
    [groups],
  );

  /** 某个会话当前所在的全部组（多对多；"移出"取第一个，与 `groupByThread` 同序）。 */
  const groupsForThread = useCallback(
    (id: string) =>
      groups.flatMap((g) =>
        layoutWorkspace(g)
          .filter((row): row is Extract<typeof row, { kind: "group" }> => row.kind === "group")
          .filter((row) => row.members.some((t) => t.thread_id === id))
          .map((row) => ({ workspace: g.workspace, group: row.group })),
      ),
    [groups],
  );

  /** 退出多选：批量动作完成后选择态不该继续留着。 */
  const clearSelection = () => {
    setSelected(new Set());
    setSelectionAnchor(null);
  };

  /**
   * thread_id → 会话摘要，菜单计算所需。
   *
   * 先放 `pinned` 条目再被 `groups` 条目覆盖：两处都是服务端的同一份数据，
   * `groups` 是侧栏行序的来源，以它为准即可；`pinned` 只补 `groups` 里缺失的条目。
   */
  const threadsById = useMemo(() => {
    const map = new Map<string, ThreadSummary>();
    // 远端槽位里的会话（侧栏统一工作区渲染的行）也要能算菜单状态：`groups` /
    // `pinned` 只装本机槽位，缺了它们右键远端会话只剩一个空菜单。
    if (groupsBySlot) {
      for (const gs of Object.values(groupsBySlot)) {
        for (const g of gs) for (const t of g.threads) map.set(t.thread_id, t);
      }
    }
    for (const t of pinned) map.set(t.thread_id, t);
    for (const g of groups) for (const t of g.threads) map.set(t.thread_id, t);
    return map;
  }, [pinned, groups, groupsBySlot]);

  /** 每个项目组各自的组长（多选时跳过它们的置顶 / 删除）。 */
  const leadIds = useMemo(() => {
    const ids = new Set<string>();
    if (!leadAgentEnabled) return ids;
    for (const g of groups) {
      const id = groupLeadId(g.threads);
      if (id !== null) ids.add(id);
    }
    return ids;
  }, [groups, leadAgentEnabled]);

  /**
   * 打开会话菜单。右键 / Enter-Space 都走这里，按键集规则与 Finder 一致：
   * 多选态下点已选行 → 整批；点未选行 → 清空选择、只针对该行。
   *
   * `anchorRowKind` 区分 Pinned 区与分组区：置顶且在组框里的会话会渲染两行，
   * 只在被点击的那一行上打开 Popover，避免叠出两份菜单。
   */
  const openThreadMenu = (clickedId: string, anchorRowKind: "group" | "pinned") => {
    const { targetIds, clearSelection: clear } = resolveContextMenuTargets(
      clickedId,
      selected,
      visibleThreadIds,
    );
    if (clear) clearSelection();
    setMenu({ kind: "thread", anchorId: clickedId, anchorRowKind, targetIds });
  };

  /** 当前会话菜单的目标集合解析结果；菜单没开时为 null。 */
  const threadMenuState =
    menu?.kind === "thread"
      ? buildThreadMenuState({
          targetIds: menu.targetIds,
          threadsById,
          leadIds,
        })
      : null;

  // 批量动作：多选走 batch 回调，宿主没传就逐条回落到单条回调。
  // `slot` 是菜单锚点行的槽位：同一批动作发给同一台机器（多选只会在同一片
  // 列表里发生，锚点行即用户下手的那台）。
  const runSetTag = (ids: string[], tag: TagId | null, slot: Slot) => {
    const arg = threadSlotArg(slot);
    if (ids.length > 1) {
      if (onBatchSetTag) {
        if (arg === undefined) (onBatchSetTag as (ids: string[], tag: TagId | null) => void)(ids, tag);
        else onBatchSetTag(ids, tag, arg);
      } else ids.forEach((id) => callSetTag(id, tag, slot));
    } else if (ids.length === 1) {
      callSetTag(ids[0], tag, slot);
    }
  };

  const runTogglePin = (ids: string[], nextPinned: boolean, slot: Slot) => {
    const arg = threadSlotArg(slot);
    if (ids.length > 1) {
      if (onBatchTogglePin) {
        if (arg === undefined)
          (onBatchTogglePin as (ids: string[], pinned: boolean) => void)(ids, nextPinned);
        else onBatchTogglePin(ids, nextPinned, arg);
      } else ids.forEach((id) => callTogglePin(id, nextPinned, slot));
    } else if (ids.length === 1) {
      callTogglePin(ids[0], nextPinned, slot);
    }
  };

  const runFork = (ids: string[], slot: Slot) => {
    const arg = threadSlotArg(slot);
    if (ids.length > 1) {
      if (onBatchFork) {
        if (arg === undefined) (onBatchFork as (ids: string[]) => void)(ids);
        else onBatchFork(ids, arg);
      } else ids.forEach((id) => callFork(id, slot));
    } else if (ids.length === 1) {
      callFork(ids[0], slot);
    }
  };

  const runDelete = (ids: string[], slot: Slot) => {
    const arg = threadSlotArg(slot);
    if (ids.length > 1) {
      if (onBatchDelete) {
        if (arg === undefined) (onBatchDelete as (ids: string[]) => void)(ids);
        else onBatchDelete(ids, arg);
      } else ids.forEach((id) => callDelete(id, slot));
    } else if (ids.length === 1) {
      callDelete(ids[0], slot);
    }
  };

  /**
   * 一个分组框：标题常显、描述只在展开时显示、成员缩进一档。
   *
   * 框是**纯视图**：成员仍随服务端的排序键（`last_input_at || updated_at`）排序，框本身没有自己的排序
   * 状态（spec 明确不做手动排序），这样「记得住」靠的是位置稳定，而不是靠
   * 用户维护顺序。
   */
  const renderGroupBox = (
    workspace: string,
    group: SessionGroup,
    members: ThreadSummary[],
    indentLevel: 0 | 2,
  ) => {
    // 与同级普通会话左起点对齐：主项目直属行 pl-7 → 框 ml-7；附属目录行 pl-12 → 框 ml-12。
    const boxMargin = indentLevel === 2 ? "ml-12 mr-2 my-1" : "ml-7 mr-2 my-1";
    // 搜索期间强制展开（与目录折叠同一口径）：命中成员被折叠挡住等于搜不到。
    const boxExpanded = searching || expandedGroups.has(group.id);
    const editing =
      editingGroup?.groupId === group.id && editingGroup.workspace === workspace
        ? editingGroup.field
        : null;
    const menuOpen = menu?.kind === "groupBox" && menu.groupId === group.id;
    const commitField = async (field: "name" | "description") => {
      const patch = { [field]: groupDraft } as { name?: string; description?: string };
      const ok = await onUpdateGroup(workspace, group.id, patch);
      if (ok) {
        setEditingGroup(null);
        setGroupDraft("");
      }
    };
    return (
      <div
        key={group.id}
        data-group-box={group.id}
        {...(groupDropTarget === group.id ? { "data-group-drop-active": "" } : {})}
        onPointerEnter={() => {
          // 只认「正在拖一条没在组里的会话」：其余情况（置顶重排、拖的是组内成员）
          // 框不是落点，亮起来等于骗人。
          if (!dragActive || dragOrigin?.kind !== "group" || dragPayload === null) return;
          setGroupDropTarget(group.id);
        }}
        onPointerLeave={() => setGroupDropTarget((cur) => (cur === group.id ? null : cur))}
        className={`${boxMargin} rounded-md border ${
          groupDropTarget === group.id
            ? "border-fg-subtle bg-raised/40 ring-1 ring-fg-subtle"
            : "border-line-strong"
        }`}
      >
        <div className="flex items-center gap-1 px-2 py-1">
          <button
            type="button"
            aria-label={
              boxExpanded
                ? t("sidebar.group.collapseAria", { name: group.name })
                : t("sidebar.group.expandAria", { name: group.name })
            }
            title={boxExpanded ? t("sidebar.collapse") : t("sidebar.expand")}
            onClick={() =>
              setExpandedGroups((prev) => {
                const next = new Set(prev);
                if (next.has(group.id)) next.delete(group.id);
                else next.add(group.id);
                return next;
              })
            }
            className="shrink-0 px-0.5 text-fg-subtle hover:text-fg-muted"
          >
            {boxExpanded ? "▾" : "▸"}
          </button>
          {editing === "name" ? (
            <input
              data-group-name-input=""
              autoFocus
              value={groupDraft}
              maxLength={GROUP_NAME_MAX}
              onChange={(e) => setGroupDraft(e.target.value)}
              onCompositionStart={ime.onCompositionStart}
              onCompositionEnd={ime.onCompositionEnd}
              onBlur={() => {
                ime.resetComposition();
                void commitField("name");
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !isImeEnter(e, ime.composing.current))
                  void commitField("name");
                if (e.key === "Escape") setEditingGroup(null);
              }}
              className="min-w-0 flex-1 rounded bg-surface px-1 py-0.5 text-sm text-fg outline-none"
            />
          ) : (
            <div
              className="min-w-0 flex-1 truncate text-sm font-medium text-fg-muted"
              title={group.name}
              onClick={() => {
                setEditingGroup({ workspace, groupId: group.id, field: "name" });
                setGroupDraft(group.name);
              }}
              onContextMenu={(e) => {
                e.preventDefault();
                setMenu({ kind: "groupBox", ws: workspace, groupId: group.id });
              }}
            >
              {group.name}
            </div>
          )}
          <span className="shrink-0 text-xs text-fg-faint" data-group-count="">
            {members.length}
          </span>
        </div>
        {boxExpanded && (
          <div className="border-t border-line-strong/60 px-2 py-1">
            {editing === "description" ? (
              <textarea
                data-group-description-input=""
                autoFocus
                value={groupDraft}
                maxLength={GROUP_DESCRIPTION_MAX}
                rows={2}
                onChange={(e) => setGroupDraft(e.target.value)}
                onBlur={() => void commitField("description")}
                onKeyDown={(e) => {
                  if (e.key === "Escape") setEditingGroup(null);
                }}
                className="w-full rounded bg-surface px-1 py-0.5 text-xs text-fg-muted outline-none"
              />
            ) : (
              <div
                data-group-description=""
                className="line-clamp-2 cursor-text text-xs text-fg-subtle"
                onClick={() => {
                  setEditingGroup({ workspace, groupId: group.id, field: "description" });
                  setGroupDraft(group.description);
                }}
              >
                {group.description || t("sidebar.group.descriptionPlaceholder")}
              </div>
            )}
          </div>
        )}
        {boxExpanded && (
          <div className="py-1">
            {members.map((t) =>
              renderThread(t, { rowAttr: "group", indentLevel, inGroupBox: true }),
            )}
          </div>
        )}
        <Popover open={menuOpen} onClose={closeMenus}>
          <div
            role="menu"
            data-group-menu=""
            className="absolute left-4 z-20 rounded-md border border-line-strong bg-raised py-1 shadow-xl"
          >
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                closeMenus();
                void onDeleteGroup(workspace, group.id);
              }}
              className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
            >
              {t("sidebar.group.delete")}
            </button>
          </div>
        </Popover>
      </div>
    );
  };

  const renderThread = (
    thread: ThreadSummary,
    opts: {
      rowAttr?: "group" | "pinned";
      dragIndex?: number;
      /** 行相对项目组的缩进档位：0=普通会话行（项目组直属），1=看板会话行（嵌在
       * 「看板会话」小节里），2=附属根小节里的会话行（嵌在缩进的附属根小节里）。
       * 默认 0，保持既有渲染逐像素不变。 */
      indentLevel?: 0 | 1 | 2;
      /** 位于分组框内部：框本身已用 ml-7 / ml-12 对齐同级会话，成员只需相对框内左缘缩进一档（pl-5）。 */
      inGroupBox?: boolean;
      /**
       * 本行是本项目组的组长。只影响三处呈现：图标位换成 `LeadAvatar`、
       * 隐藏置顶/删除按钮、带上 `data-lead-row`（移动端长按菜单据此跳过）。
       * 置顶与否、拖拽语义、选中逻辑一概不变——它仍是一条普通会话。
       */
      isLead?: boolean;
      /** 该会话所属槽位（远程工作区里的会话带服务器 id，选中时据此路由）。 */
      slot?: Slot;
    } = {},
  ) => {
    const active = thread.thread_id === currentId;
    const st = statuses.get(thread.thread_id) ?? "idle";
    const un = unread.get(thread.thread_id);
    // 后台槽位的待审批红点：审批只会在活动槽位的正文区弹窗，后台槽位必须在
    // 侧栏给出可见提示（spec §5.2）。当前活动槽位不重复画点。
    const threadSlot = opts.slot ?? LOCAL_SLOT;
    const waitingApproval =
      threadSlot !== activeSlot &&
      (pendingApprovalsBySlot?.[threadSlot] ?? []).some(
        (req) => req.params.thread_id === thread.thread_id,
      );
    // 未恢复中断徽标：服务端快照（`has_interrupted_turn`，仅 idle 且磁盘留有
    // 未完成回合）与客户端侧集合（sidecar 退出时仍在跑）取并集；只在 idle 时
    // 亮，running / awaiting_approval 有自己的状态徽标。与未读点不同，它**不**
    // 受「当前选中会话不显示」的过滤限制——用户正看着它时也应该知道上次没跑完。
    const interrupted =
      st === "idle" &&
      (thread.has_interrupted_turn === true ||
        (clientInterrupted !== undefined && clientInterrupted.has(thread.thread_id)));
    const isPinned = thread.pinned ?? false;
    const dragging = opts.rowAttr === "pinned";
    // 整行可拖：手柄几乎没人发现，而拖拽是「把会话放进框」最直觉的表达。
    // 按着修饰键时不拖——那时用户点的是多选，不是拖拽（见 `modifierDown`）。
    const canDragIntoGroup = opts.rowAttr === "group";
    // 缩进逐档递增，与工作区组头（mx-1 + px-2 + caret + folder icon ≈ 28px）对齐：
    // 0→pl-7（直属会话，落在文件夹图标起点）、1→pl-10（看板会话）、
    // 2→pl-12（附属根内会话）；分组框内成员用相对框内的 pl-5（框已用 ml-7 / ml-12 对齐）；
    // 置顶区没有工作区头，保持 pl-3。
    const indent =
      opts.rowAttr === "pinned"
        ? "pl-3"
        : opts.inGroupBox
          ? "pl-5"
          : opts.indentLevel === 2
            ? "pl-12"
            : opts.indentLevel === 1
              ? "pl-10"
              : "pl-7";
    const isLead = opts.isLead === true;
    const rowKind: "group" | "pinned" = opts.rowAttr === "pinned" ? "pinned" : "group";
    const isThreadMenuOpen =
      menu?.kind === "thread" &&
      menu.anchorId === thread.thread_id &&
      menu.anchorRowKind === rowKind &&
      threadMenuState !== null &&
      threadMenuState.count > 0;
    // 行内浮层（会话菜单 / 组长头像选择器）渲染在行 div 内部，而会话行带
    // `content-visibility: auto` 会裁掉溢出内容。这里只给「宿主行」打标记，
    // CSS 侧据此放宽裁切，别的行不受影响。
    // 注意：标记只落在真正承载浮层的行上——置顶区与组框内可能是同一条会话的
    // 两行，只有被点击那一行带标记。
    const isAvatarMenuOpen =
      isLead && Boolean(onSetLeadAvatar) && avatarMenuId === thread.thread_id;
    const hasOpenRowPopover = isThreadMenuOpen || isAvatarMenuOpen;
    const dataAttr =
      rowKind === "pinned" ? { "data-pinned-row": "" } : { "data-group-row": "" };
    // 「移出分组」的落点只认会话行：拖动一批组内成员时，悬停到框外任意一行都能
    // 松手移出。置顶行不做落点——它自己的拖拽是重排，两套语义别混。
    const canAcceptGroupDrop = dragPayload !== null && !dragging;
    return (
      <div
        key={thread.thread_id}
        {...dataAttr}
        {...(isLead ? { "data-lead-row": "" } : {})}
        {...(hasOpenRowPopover ? { "data-row-popover-open": "" } : {})}
        data-thread-row={thread.thread_id}
        // 长按（移动端）菜单只知道 DOM 目标：把槽位挂在行上让它也能算出归属。
        data-thread-slot={remoteEnabled ? threadSlot : undefined}
        aria-current={active ? "true" : undefined}
        // 指针拖拽：按下先只记起点，越过 4px 阈值才算拖（否则仍是点击）。
        onPointerDown={
          dragging
            ? (e) => onRowPointerDown(thread.thread_id, "pinned", e)
            : canDragIntoGroup
              ? (e) => onRowPointerDown(thread.thread_id, "group", e)
              : undefined
        }
        {...(canAcceptGroupDrop && dropOverThread === thread.thread_id
          ? { "data-group-drop-target": thread.thread_id }
          : {})}
        onPointerEnter={
          // 置顶行：重排落点。其它行：移出分组的落点。两者互斥。
          dragging
            ? () => {
                if (!dragActive) return;
                setDropIndex(opts.dragIndex ?? null);
              }
            : canAcceptGroupDrop
              ? () => {
                  // 拖着的东西压根不在任何组里时，哪儿都不是「移出」落点，
                  // 否则整片侧栏都会亮起来而松手无事发生。
                  if (!dragOrigin || !groupOf(dragOrigin.id)) return;
                  setDropOverThread(thread.thread_id);
                }
              : undefined
        }
        onPointerLeave={
          canAcceptGroupDrop
            ? () => setDropOverThread((cur) => (cur === thread.thread_id ? null : cur))
            : undefined
        }
        onClick={(e) => {
          if (editingId) return;
          // 多选：Ctrl/Cmd 切换单选，Shift 按当前行序区间选择。没有修饰键时
          // 照旧打开会话——选择态只是「临时搭建的动作上下文」，不该改变单击的含义。
          //
          // 双击保护必须放在修饰键分支**之后**：macOS 上连续两次 Cmd+点击的
          // 第二次 `detail` 是 2（浏览器按连击计数，修饰键不参与判定），放在前面
          // 会把那次加选直接吞掉——多选两条、最后只进去一条。
          if (e.metaKey || e.ctrlKey) {
            e.preventDefault();
            toggleSelected(thread.thread_id);
            return;
          }
          if (e.shiftKey && selectionAnchor) {
            e.preventDefault();
            const from = visibleThreadIds.indexOf(selectionAnchor);
            const to = visibleThreadIds.indexOf(thread.thread_id);
            if (from >= 0 && to >= 0) {
              const [lo, hi] = from < to ? [from, to] : [to, from];
              setSelected(new Set(visibleThreadIds.slice(lo, hi + 1)));
            }
            return;
          }
          // 双击会先派发两次 click 再派发 dblclick;忽略第二次 click,
          // 避免对同一 thread 触发两次 onSelect(即两次 thread/resume)。
          // 只拦无修饰键的普通点击：多选/区间选择在上面的分支里已经 return。
          if (e.detail > 1) return;
          if (selected.size > 0) {
            // 有选择时点普通行 = 退出多选，而不是跳转——否则一次误点就把
            // 辛苦攒起来的选择清空并切走了会话。
            setSelected(new Set());
            setSelectionAnchor(null);
            return;
          }
          selectThreadInSlot(thread.thread_id, opts.slot ?? LOCAL_SLOT);
        }}
        onContextMenu={(e) => {
          // 桌面端打标签的入口：右键会话行打开与手机长按**同一份**菜单。
          e.preventDefault();
          if (editingId === thread.thread_id) return;
          openThreadMenu(thread.thread_id, rowKind);
        }}
        tabIndex={0}
        aria-haspopup="menu"
        aria-expanded={isThreadMenuOpen}
        onKeyDown={(e) => {
          // 键盘等价于右键：Enter/Space 开关本行的菜单。
          if (e.target !== e.currentTarget) return;
          if (e.key !== "Enter" && e.key !== " ") return;
          e.preventDefault();
          if (isThreadMenuOpen) {
            setMenu(null);
          } else {
            openThreadMenu(thread.thread_id, rowKind);
          }
        }}
        className={`group relative mx-1 flex items-center justify-between gap-1 rounded-lg ${indent} pr-2 py-2 text-[13px] transition-colors ${
          dragId === thread.thread_id ? "opacity-50" : ""
        } ${
          dropOverThread === thread.thread_id ? "ring-1 ring-amber-400 ring-inset" : ""
        } ${
          active
            ? "bg-accent-tint font-medium text-accent-fg"
            : isSelected(thread.thread_id)
              ? "bg-accent-tint/70 text-fg ring-1 ring-accent-border ring-inset"
              : "text-fg-muted hover:bg-raised/60"
        } cursor-pointer`}
      >
        {editingId === thread.thread_id ? (
          <input
            data-rename-input=""
            autoFocus
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            onCompositionStart={ime.onCompositionStart}
            onCompositionEnd={ime.onCompositionEnd}
            onBlur={() => {
              ime.resetComposition();
              commit(thread.thread_id, threadSlot);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !isImeEnter(e, ime.composing.current))
                commit(thread.thread_id, threadSlot);
              if (e.key === "Escape") setEditingId(null);
            }}
            className="w-full rounded bg-surface px-1 py-0.5 text-sm text-fg outline-none"
          />
        ) : (
          <>
            {isLead &&
              (onSetLeadAvatar ? (
                <div className="relative shrink-0">
                  <button
                    type="button"
                    aria-label={t("sidebar.leadAvatar")}
                    aria-haspopup="dialog"
                    aria-expanded={avatarMenuId === thread.thread_id}
                    onClick={(e) => {
                      e.stopPropagation();
                      closeMenus();
                      setAvatarMenuId((cur) => (cur === thread.thread_id ? null : thread.thread_id));
                    }}
                    onPointerDown={(e) => e.stopPropagation()}
                    onContextMenu={(e) => e.stopPropagation()}
                    className="rounded-full focus-visible:outline-none"
                  >
                    <LeadAvatar avatar={thread.avatar} />
                  </button>
                  <Popover
                    open={avatarMenuId === thread.thread_id}
                    onClose={() => setAvatarMenuId(null)}
                    backdropProps={{
                      onClick: (e) => {
                        // 遮罩点击只关浮层，绝不能让行自身的 onClick 把这次
                        // 点击当成「选中会话」。
                        e.stopPropagation();
                        setAvatarMenuId(null);
                      },
                    }}
                  >
                    <div
                      className="absolute top-full left-0 z-20 mt-1"
                      onClick={(e) => e.stopPropagation()}
                    >
                      <LeadAvatarPicker
                        current={thread.avatar}
                        onSelect={(avatar) => {
                          setAvatarMenuId(null);
                          callSetLeadAvatar(thread.thread_id, avatar, threadSlot);
                        }}
                      />
                    </div>
                  </Popover>
                </div>
              ) : (
                <LeadAvatar avatar={thread.avatar} />
              ))}
            {dragging && dropIndex === opts.dragIndex && dragId !== null && dragFromIndex >= 0 && (
              <div
                data-pin-drop-indicator=""
                className={`absolute inset-x-0 h-0.5 bg-amber-400 ${
                  dragFromIndex < opts.dragIndex! ? "bottom-0" : "top-0"
                }`}
              />
            )}
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-1.5">
                <StatusBadge status={st} stale={statusStale} />
                {isValidTagId(thread.tag) && (
                  <span
                    data-thread-tag={thread.tag}
                    aria-label={tagLabel(thread.tag, tagNames)}
                    title={tagLabel(thread.tag, tagNames)}
                    className={`size-2 shrink-0 rounded-full ${TAG_DOT_CLASS[thread.tag]}`}
                  />
                )}
                <div
                  className="truncate"
                  title={thread.title ?? thread.thread_id}
                  onDoubleClick={() => {
                    setEditingId(thread.thread_id);
                    setDraft(thread.title ?? "");
                  }}
                >
                  {thread.title ?? "(untitled)"}
                </div>
              </div>
              <div className={`text-xs ${active ? "text-accent-fg/80" : "text-fg-faint"}`}>
                {sidebarAge(thread)}
              </div>
            </div>
            {interrupted && (
              <span
                data-testid="thread-interrupted-dot"
                aria-label={t("sidebar.thread.interruptedTooltip")}
                title={t("sidebar.thread.interruptedTooltip")}
                className="size-2 shrink-0 rounded-full bg-amber-500"
              />
            )}
            {waitingApproval && (
              <span
                data-approval-dot=""
                role="img"
                aria-label={t("sidebar.statusAwaiting")}
                title={t("sidebar.statusAwaiting")}
                className="size-2 shrink-0 rounded-full bg-red-500"
              />
            )}
            {un && !active && (
              <span
                aria-label={t("sidebar.unreadAria")}
                title={t("sidebar.unreadTitle")}
                className={`size-2 shrink-0 rounded-full ${unreadDotClass(un)}`}
              />
            )}
            {!isLead && (
              <button
                type="button"
                aria-label={isPinned ? t("sidebar.unpinAria") : t("sidebar.pinAria")}
              aria-pressed={isPinned}
              title={isPinned ? t("sidebar.unpinShort") : t("sidebar.pinShort")}
              onClick={(e) => {
                e.stopPropagation();
                callTogglePin(thread.thread_id, !isPinned, threadSlot);
              }}
              className={`shrink-0 rounded px-1 ${
                isPinned
                  ? "text-amber-400 hover:text-amber-300"
                  : "pointer-events-none text-fg-subtle opacity-0 group-hover:pointer-events-auto group-hover:opacity-100 hover:text-amber-300 focus-visible:pointer-events-auto focus-visible:opacity-100"
              }`}
            >
              <svg viewBox="0 0 16 16" className="size-3.5" fill="currentColor" aria-hidden="true">
                <path d="M9.5 1 15 6.5l-2.6.6-1 3.1-2.6-2.6L4.3 12 3 13l1-4.4L6.6 6 4 3.4l3.1-1L9.5 1Z" />
              </svg>
              </button>
            )}
            {!isLead && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  callDelete(thread.thread_id, threadSlot);
                }}
                title={t("sidebar.deleteShort")}
                aria-label={t("sidebar.deleteAria")}
                className="pointer-events-none shrink-0 rounded px-1 text-fg-subtle opacity-0 group-hover:pointer-events-auto group-hover:opacity-100 hover:text-red-400 focus-visible:pointer-events-auto focus-visible:opacity-100"
              >
                ×
              </button>
            )}
          </>
        )}
        {/*
          三个菜单互斥（见 `menu` 联合类型的注释），任何时刻至多一个 Popover 生效，
          故 Escape 的关闭条件与原手写 effect 完全一致。

          `data-thread-menu-overlay` 是 useLongPress 吞 click 的白名单、也是测试的
          选择器；`backdropProps` 最后展开，故这里必须自己给 onClick——且要先
          stopPropagation，否则行自身的 onClick 会顺手把这次点击当成选中会话。
        */}
        <Popover
          open={isThreadMenuOpen}
          onClose={closeMenus}
          backdropProps={{
            "data-thread-menu-overlay": "",
            onClick: (e) => {
              e.stopPropagation();
              closeMenus();
            },
          }}
        >
          {threadMenuState !== null && (
            <div
              role="menu"
              data-thread-menu=""
              onClick={(e) => e.stopPropagation()}
              className="absolute top-full left-3 z-20 mt-0.5 min-w-32 rounded-md border border-line-strong bg-raised py-1 shadow-xl"
            >
              {threadMenuState.isMulti && (
                <div className="border-b border-line px-3 py-1 text-xs text-fg-subtle">
                  {t("sidebar.menu.selectedCount", { count: threadMenuState.count })}
                </div>
              )}
              <div
                role="group"
                aria-label={t("sidebar.menu.tagsAria")}
                className="flex items-center gap-1.5 border-b border-line px-2 py-1.5"
              >
                {TAG_IDS.map((id) => {
                  const active = threadMenuState.checkedTag === id;
                  const name = tagLabel(id, tagNames);
                  return (
                    <button
                      key={id}
                      type="button"
                      role="menuitemradio"
                      aria-checked={active}
                      aria-label={name}
                      title={name}
                      onClick={() => {
                        closeMenus();
                        runSetTag(threadMenuState.targetIds, id, threadSlot);
                        if (threadMenuState.isMulti) clearSelection();
                      }}
                      className={`size-3.5 rounded-full ${TAG_DOT_CLASS[id]} ${
                        active ? "ring-2 ring-fg ring-offset-1 ring-offset-raised" : ""
                      }`}
                    />
                  );
                })}
                <button
                  type="button"
                  role="menuitemradio"
                  aria-checked={threadMenuState.checkedTag === "none"}
                  onClick={() => {
                    closeMenus();
                    runSetTag(threadMenuState.targetIds, null, threadSlot);
                    if (threadMenuState.isMulti) clearSelection();
                  }}
                  className="ml-auto px-1 text-xs whitespace-nowrap text-fg-muted hover:text-fg"
                >
                  {t("sidebar.menu.noTags")}
                </button>
              </div>
              <button
                type="button"
                role="menuitem"
                data-fork-thread=""
                onClick={() => {
                  closeMenus();
                  runFork(threadMenuState.forkTargetIds, threadSlot);
                  if (threadMenuState.isMulti) clearSelection();
                }}
                className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
              >
                {threadMenuState.isMulti
                  ? t("sidebar.menu.forkMulti", {
                      count: threadMenuState.forkTargetIds.length,
                    })
                  : t("sidebar.menu.fork")}
              </button>
              {threadMenuState.canRename && (
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    closeMenus();
                    setEditingId(thread.thread_id);
                    setDraft(thread.title ?? "");
                  }}
                  className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
                >
                  {t("sidebar.menu.rename")}
                </button>
              )}
              {threadMenuState.pinAction !== null && (
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    closeMenus();
                    runTogglePin(
                      threadMenuState.pinAction!.targetIds,
                      threadMenuState.pinAction!.nextPinned,
                      threadSlot,
                    );
                    if (threadMenuState.isMulti) clearSelection();
                  }}
                  className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
                >
                  {threadMenuState.isMulti
                    ? (threadMenuState.pinAction.nextPinned
                        ? t("sidebar.menu.pinMulti", {
                            count: threadMenuState.pinAction.displayCount,
                          })
                        : t("sidebar.menu.unpinMulti", {
                            count: threadMenuState.pinAction.displayCount,
                          }))
                    : threadMenuState.pinAction.nextPinned
                      ? t("sidebar.menu.pin")
                      : t("sidebar.menu.unpin")}
                </button>
              )}
              {threadMenuState.deleteTargetIds.length > 0 && (
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    closeMenus();
                    if (
                      threadMenuState.isMulti &&
                      !window.confirm(
                        translate("sidebar.menu.deleteConfirm", {
                          count: threadMenuState.deleteTargetIds.length,
                        }),
                      )
                    ) {
                      return;
                    }
                    runDelete(threadMenuState.deleteTargetIds, threadSlot);
                    if (threadMenuState.isMulti) clearSelection();
                  }}
                  className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
                >
                  {threadMenuState.isMulti
                    ? t("sidebar.menu.deleteMulti", {
                        count: threadMenuState.deleteTargetIds.length,
                      })
                    : t("sidebar.menu.delete")}
                </button>
              )}
            </div>
          )}
        </Popover>
      </div>
    );
  };

  /**
   * 项目组内的「驱动会话」小节：只收 `driver_ref` 非空的会话，默认折叠。
   * 折叠状态独立于项目组（键 `board:${workspace}`），互不牵连。
   *
   * 这是**通用**分组：`driver_ref` 表示"这条会话由某个插件驱动"，宿主并不知道
   * 是哪个插件、也不该知道。以前这里按看板命名，是因为只有一个驱动；现在任何
   * 插件都可以驱动会话，宿主只认得这个字段本身。
   */
  const renderDriverThreads = (g: WorkspaceGroup) => {
    const cards = g.threads.filter((t) => !t.pinned && t.driver_ref);
    if (cards.length === 0) return null;
    // 搜索期间一律展开，且**关掉这一小节自身的折叠开关**：此时渲染忽略折叠态，
    // 点了看不到任何反馈，却会悄悄写进 `boardCollapsed`，清空搜索后视图就被改掉了。
    const isBoardCollapsed = searching ? false : !boardCollapsed.has(g.workspace);
    return (
      <div key={`board-threads:${g.workspace}`}>
        <button
          type="button"
          aria-label={t("sidebar.driverThreads")}
          aria-expanded={!isBoardCollapsed}
          disabled={searching}
          onClick={() => toggleBoardCollapse(g.workspace)}
          className="flex w-full items-center gap-1 py-1 pr-2 pl-7 text-xs text-fg-subtle hover:bg-raised/50 focus:bg-raised/50 focus:outline-none"
        >
          <span className="shrink-0 px-0.5">{isBoardCollapsed ? "▸" : "▾"}</span>
          <span className="min-w-0 flex-1 truncate text-left">
            {t("sidebar.driverThreadsLabel", { count: cards.length })}
          </span>
        </button>
        {!isBoardCollapsed && cards.map((t) => renderThread(t, { rowAttr: "group", indentLevel: 1 }))}
      </div>
    );
  };

  // 渲染时过滤：不持有第二份列表副本，服务端刷新后自动跟随。
  const searching = query.trim() !== "";
  const filtered = filterThreadTree(groups, pinned, query, tagNames);
  // 置顶区是一条独立的分流，`filterThreadTree` 不会替我们滤掉驱动会话；
  // 它们在这里照常可见，组内的分组由 `renderDriverThreads` 负责。
  const visiblePinned = filtered.pinned;
  // 过滤之后再按 linked_to 归拢：搜索 / 置顶 / 看板会话三个既有分支都不受影响。
  // 搜索期间不复用归拢结果——`filterThreadTree` 只留下命中的组，附属根会临时回到
  // 顶层；渲染时用下面的 isLinkedChild 兜住"顶层但其实是附属根"这一情形。
  const nested = useMemo(
    () => nestLinkedGroups(filtered.groups, workspaces),
    [filtered.groups, workspaces],
  );
  const linkedChildOf = useMemo(() => {
    const m = new Map<string, string>();
    for (const w of workspaces) if (w.linked_to) m.set(w.path, w.linked_to);
    return m;
  }, [workspaces]);
  // 搜索期间忽略折叠状态；三个 Set 全程不被写入，清空后原样恢复。
  const pinnedCollapsedNow = searching ? false : pinnedCollapsed;

  // 阶段 1：只在这里写折叠与干扰态。展开**只增不减**——只从收起集合里摘、
  // 只往展开集合里加、只置 false，绝不把用户刚展开的东西关掉。
  useEffect(() => {
    if (revealRequest === null) return;
    if (lastRevealNonceRef.current === revealRequest.nonce) return;
    lastRevealNonceRef.current = revealRequest.nonce;
    const threadId = revealRequest.threadId;

    // 清干扰态：搜索会把目标行过滤掉，多选会让旧行的 ring 盖过当前行，
    // 打开的菜单会挡住行本身，未退出的行内重命名会拦截后续点击。
    setQuery("");
    // 外部导航揭示目标行时顺带收起桌面搜索框：清空后若还留着一条空搜索条，
    // 被展开的面板会占掉列表高度、让「揭示」后的目标行仍需滚动才能看见。
    setSearchOpen(false);
    setSelected(new Set());
    setSelectionAnchor(null);
    setMenu(null);
    setEditingId(null);

    const inPinned = pinned.some((t) => t.thread_id === threadId);
    const owner = workspaceOfThread(threadId);
    const boxes = groupsForThread(threadId);
    const summary =
      pinned.find((t) => t.thread_id === threadId) ??
      groups.flatMap((g) => g.threads).find((t) => t.thread_id === threadId) ??
      null;

    // ① 置顶分区
    if (inPinned) setPinnedCollapsed(false);

    // ② 组框：目录与框本身是两个键，都要展开。与渲染同构——置顶但在框里的
    //    会话在 Pinned 区与框内各出现一次，必须两处都可见。
    for (const { workspace, group } of boxes) {
      expandWorkspace(workspace);
      setExpandedGroups((prev) => {
        if (prev.has(group.id)) return prev;
        const next = new Set(prev);
        next.add(group.id);
        return next;
      });
    }

    // ③ 驱动会话：只有未置顶的才由「驱动会话」小节渲染（那里过滤 !t.pinned），
    //    置顶的只在 Pinned 区出现，故不展开该小节。
    if (!inPinned && summary?.driver_ref) {
      if (owner !== null) {
        expandWorkspace(owner);
        setBoardCollapsed((prev) => {
          if (prev.has(owner)) return prev;
          const next = new Set(prev);
          next.add(owner);
          return next;
        });
      }
    }

    // ④ 普通会话（未置顶、非驱动、不在任何组框里）：只展开所在目录。
    if (!inPinned && !summary?.driver_ref && boxes.length === 0 && owner !== null) {
      expandWorkspace(owner);
    }

    setPendingScroll({ threadId, nonce: revealRequest.nonce });
  }, [revealRequest, pinned, groups, workspaceOfThread, groupsForThread]);

  // 阶段 2：折叠状态已提交进 DOM 之后才量位置。依赖里带上四个折叠开关与
  // `query`/`groups`，是为了「展开改变了布局、行被推到别处」时也能重新对齐；
  // 而 `pendingScroll` 自身的 state 变化保证即使它们都没变也会跑一次。
  //
  // ⚠️ `pendingScroll` 必须留在 useState 里，不能图省事换成 ref。今天它看起来
  // 「换成 ref 也照样滚」，是因为阶段 1 每次都 `setSelected(new Set())`——新引用，
  // 必然弄脏一次 state，那次 commit 顺带把 ref 里的值送进本 effect。一旦有人
  // 给阶段 1 的 setter 加上「没变就 bail out」的优化（例如
  // `setSelected(prev => prev.size ? new Set() : prev)`），这个隐性依赖就断了，
  // 折叠态全没变时不会有任何 commit，ref 版本会让揭示静默地不再滚动，而现有
  // 用例**测不出来**（实测：state 版与 ref 版在单次 render 下 scrollTop 都是 164）。
  useLayoutEffect(() => {
    if (pendingScroll === null) return;
    const container = scrollRef.current;
    if (container === null) {
      setPendingScroll(null);
      return;
    }
    // 按属性值逐个比对，不用模板字符串拼选择器：thread_id 含引号/反斜杠时
    // `[data-thread-row="..."]` 会抛 DOMException，jsdom 也没有 CSS.escape。
    // 该属性在「置顶且属于某组」时不唯一，取 DOM 顺序第一个（顶部 Pinned 区）。
    const row = Array.from(
      container.querySelectorAll<HTMLElement>("[data-thread-row]"),
    ).find((el) => el.getAttribute("data-thread-row") === pendingScroll.threadId);
    if (row !== undefined) {
      const boxRect = container.getBoundingClientRect();
      if (boxRect.height > 0) {
        const rowRect = row.getBoundingClientRect();
        if (rowRect.top < boxRect.top || rowRect.height >= boxRect.height) {
          // 行顶在视口之上，或行本身比视口还高：对齐顶部。
          container.scrollTop += rowRect.top - boxRect.top;
        } else if (rowRect.bottom > boxRect.bottom) {
          // 行底在视口之下：对齐底部。
          container.scrollTop += rowRect.bottom - boxRect.bottom;
        }
        // 否则已完整可见：不动，避免无意义跳动。
      }
    }
    setPendingScroll(null);
  }, [pendingScroll, expanded, boardCollapsed, expandedGroups, pinnedCollapsed, query, groups]);

  const clearQuery = () => setQuery("");

  /**
   * 桌面端放大镜按钮：已展开就收起（顺带清空，避免"看不见却还在过滤"），
   * 未展开就展开并聚焦。
   */
  const toggleDesktopSearch = () => {
    if (searchVisible) {
      setQuery("");
      setSearchOpen(false);
    } else {
      setSearchOpen(true);
    }
  };

  /**
   * Workspaces 标题行。桌面端固定在滚动容器之外（不随会话列表滚走），手机端放进
   * 滚动容器里随列表滚。手机端不渲染放大镜按钮——那边的搜索框常驻展开，多一颗
   * 开关只会让人以为它能把搜索收起来。
   */
  const workspacesHeader = (
    <div
      data-workspaces-header=""
      className="flex items-center justify-between px-3 pt-2.5 pb-1"
    >
      <span className="text-sm font-medium text-fg-subtle select-none">
        {t("sidebar.workspaces")}
      </span>
      <div className="flex items-center gap-0.5">
        {!isMobile && (
          <button
            type="button"
            data-sidebar-search-toggle=""
            aria-label={t("sidebar.toggleSearch")}
            aria-expanded={searchVisible}
            title={t("sidebar.search")}
            onClick={toggleDesktopSearch}
            className={`flex size-7 items-center justify-center rounded-md transition-colors ${
              searchVisible
                ? "bg-raised text-fg"
                : "text-fg-subtle hover:bg-raised/70 hover:text-fg"
            }`}
          >
            <svg
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.5"
              strokeLinecap="round"
              strokeLinejoin="round"
              className="size-3.5"
              aria-hidden="true"
            >
              <circle cx="7.25" cy="7.25" r="4.5" />
              <path d="m10.75 10.75 3 3" />
            </svg>
          </button>
        )}
        {/* `remoteEnabled === false`：保持原单点弹本地目录对话框；打开远端总闸
            后改为轻量菜单（本机文件夹 / 各服务器的远端文件夹 / 管理远程服务器）。 */}
        <div className="relative">
          <button
            type="button"
            data-sidebar-add-workspace=""
            aria-label={t("sidebar.addWorkspace")}
            aria-haspopup={remoteEnabled ? "menu" : undefined}
            aria-expanded={remoteEnabled ? addMenuOpen : undefined}
            title={t("sidebar.addWorkspace")}
            onClick={remoteEnabled ? () => setAddMenuOpen((v) => !v) : onBrowse}
            className="flex size-7 items-center justify-center rounded-md text-fg-subtle transition-colors hover:bg-raised/70 hover:text-fg"
          >
            <svg
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.4"
              strokeLinecap="round"
              strokeLinejoin="round"
              className="size-3.5"
              aria-hidden="true"
            >
              <path d="M2 4.25A1.25 1.25 0 0 1 3.25 3h2.8a1.25 1.25 0 0 1 .94.43l.76.87c.19.22.46.35.75.35h4.25A1.25 1.25 0 0 1 14 5.9v5.85A1.25 1.25 0 0 1 12.75 13h-9.5A1.25 1.25 0 0 1 2 11.75v-7.5Z" />
              <path d="M8 6.8v3.6M6.2 8.6h3.6" />
            </svg>
          </button>
          {remoteEnabled && (
            <Popover open={addMenuOpen} onClose={closeMenus}>
              <div
                role="menu"
                data-sidebar-add-menu=""
                className="absolute top-8 right-0 z-30 min-w-[200px] rounded-md border border-line-strong bg-raised py-1 shadow-xl"
              >
                <button
                  type="button"
                  role="menuitem"
                  data-sidebar-add-local=""
                  onClick={() => {
                    closeMenus();
                    onBrowse();
                  }}
                  className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised/80"
                >
                  {t("sidebar.addLocalFolder")}
                </button>
                {environmentServers.map((server) => (
                  <button
                    key={server.id}
                    type="button"
                    role="menuitem"
                    data-sidebar-add-remote={server.id}
                    onClick={() => {
                      closeMenus();
                      onBrowseRemoteServer?.(server.id);
                    }}
                    className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised/80"
                  >
                    {t("sidebar.browseRemoteServer", {
                      label: server.label?.trim() || server.host,
                    })}
                  </button>
                ))}
                {environmentServers.length > 0 && (
                  <div className="my-1 border-t border-line/70" />
                )}
                <button
                  type="button"
                  role="menuitem"
                  data-sidebar-manage-remote=""
                  onClick={() => {
                    closeMenus();
                    onOpenRemoteSettings?.(false);
                  }}
                  className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised/80"
                >
                  {t("sidebar.manageRemoteServers")}
                </button>
              </div>
            </Popover>
          )}
        </div>
      </div>
    </div>
  );

  const searchBar = (
    <div className="px-2.5 pb-2">
      {/* 按钮的定位父级必须是输入框自身这一层：外层 `pb-2` 会让 `top-1/2`
          落在「输入框 + 8px 下留白」的中心，按钮因此在视觉上偏低 4px。 */}
      <div className="relative">
        {/* 放大镜只是装饰：`pointer-events-none` 让它不吃点击，点哪儿都能聚焦输入框。 */}
        <svg
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.5"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-fg-faint"
        >
          <circle cx="7.25" cy="7.25" r="4.5" />
          <path d="m10.75 10.75 3 3" />
        </svg>
        <input
          ref={searchInputRef}
          type="search"
          aria-label={t("sidebar.search")}
          placeholder={t("sidebar.searchPlaceholder")}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            // 两段式 Escape：有内容先清空（幂等，不做 IME 特判——输入法组合期按
            // Esc 取消候选也不会损坏状态），已经是空的了才收起（仅桌面端）。
            if (e.key === "Escape") {
              if (query !== "") {
                clearQuery();
              } else if (!isMobile) {
                setSearchOpen(false);
              }
            }
          }}
          className="thread-search-input w-full rounded-lg border border-accent-soft-border bg-accent-soft py-1.5 pr-8 pl-7 text-sm text-fg placeholder:text-fg-faint focus:border-fg-subtle focus:outline-none"
        />
        {query !== "" && (
          <button
            type="button"
            aria-label={t("sidebar.clearSearch")}
            title={t("sidebar.clearSearch")}
            onClick={clearQuery}
            className="absolute top-1/2 right-2.5 -translate-y-1/2 rounded px-1 text-fg-subtle hover:text-fg"
          >
            ×
          </button>
        )}
      </div>
    </div>
  );

  /** 远程工作区（`kind === "remote"`，仅在远端总闸打开时出现）。 */
  const remoteNodes = useMemo<Extract<UnifiedWorkspace, { kind: "remote" }>[]>(
    () =>
      remoteEnabled
        ? unifiedWorkspaces.filter(
            (w): w is Extract<UnifiedWorkspace, { kind: "remote" }> => w.kind === "remote",
          )
        : [],
    [remoteEnabled, unifiedWorkspaces],
  );

  /** 本地与已连接远程工作区按最近会话输入时间统一混排（纯函数，见 `sidebarWorkspaceOrder`）。 */
  const orderedWorkspaces = useMemo(
    () => orderSidebarWorkspaces(nested.top, remoteNodes, groupsBySlot),
    [nested.top, remoteNodes, groupsBySlot],
  );

  // 乐观「已请求」标记只服务于「点了连接、状态事件还没回来」这一瞬间：
  // 真实状态一旦离开 disconnected（连上 / 连接中 / 出错）就把它丢掉，
  // 否则之后用户断开服务器会永远停在「正在连接」。
  useEffect(() => {
    setConnectRequested((prev) => {
      if (prev.size === 0) return prev;
      const next = new Set<string>();
      let changed = false;
      for (const key of prev) {
        const ws = remoteNodes.find((w) => w.key === key);
        if (ws && ws.connectionState === "disconnected") next.add(key);
        else changed = true;
      }
      return changed ? next : prev;
    });
  }, [remoteNodes]);

  /** 丢掉某台服务器上所有工作区的乐观「已请求」标记（断开服务器时调用）。 */
  const clearConnectRequestedForServer = (serverId: Slot) => {
    setConnectRequested((prev) => {
      if (prev.size === 0) return prev;
      const next = new Set<string>();
      let changed = false;
      for (const key of prev) {
        const ws = remoteNodes.find((w) => w.key === key);
        if (ws && ws.serverId === serverId) changed = true;
        else next.add(key);
      }
      return changed ? next : prev;
    });
  };

  /** 丢掉某个工作区的乐观「已请求」标记（建连早失败时调用）。 */
  const clearConnectRequestedKey = (key: string) => {
    setConnectRequested((prev) => {
      if (!prev.has(key)) return prev;
      const next = new Set(prev);
      next.delete(key);
      return next;
    });
  };

  /**
   * 请求连接某台远程服务器并记下「已请求」（按 `ws.key`）。
   *
   * 真实连接状态由 App 的 `remote_status` 事件随后带来；在这之前状态行先按
   * 「正在连接」显示，点击立即有反馈。展开态被持久化的工作区重启后服务器是
   * 断开的，此时不能假装正在连接——只在用户真的点了连接之后才算。
   *
   * 建连请求返回 Promise 时还要盯住它的结果：远端不兼容之类的早失败根本不会
   * 让 `connectionState` 离开 `disconnected`，上面那个 `useEffect` 永远等不到
   * 清除，乐观态就会一直挂在「正在连接」。
   */
  const requestRemoteConnect = (ws: Extract<UnifiedWorkspace, { kind: "remote" }>) => {
    setConnectRequested((prev) => {
      if (prev.has(ws.key)) return prev;
      const next = new Set(prev);
      next.add(ws.key);
      return next;
    });
    const result = onConnectRemoteWorkspace?.(ws.serverId);
    if (result && typeof (result as Promise<unknown>).then === "function") {
      void (result as Promise<unknown>).then(
        (client) => {
          if (client == null) clearConnectRequestedKey(ws.key);
        },
        () => clearConnectRequestedKey(ws.key),
      );
    }
  };

  /**
   * 渲染一个远程工作区节点（spec §5.2）。
   *
   * 折叠箭头 + 远程图标 + 目录名 + 服务器标签徽标 + 状态点。未连接时展开即按需
   * 建连，并在展开区展示内联状态行（离线 + 连接 / 连接中 / 安装中 / 失败 +
   * 重试 / 信任主机 / 打开远程设置）。已连接时渲染该服务器上这个目录的会话行。
   */
  const renderRemoteWorkspaceNode = (
    ws: Extract<UnifiedWorkspace, { kind: "remote" }>,
  ) => {
    const isCollapsed = searching ? false : !expanded.has(ws.key);
    const menuOpen = remoteMenuKey === ws.key;
    const statusRow = environmentStatuses[ws.serverId];
    const state = ws.connectionState;
    // 用户点过连接、状态事件还没回来：立刻按「正在连接」显示，别停在离线行。
    const viewState =
      state === "disconnected" && connectRequested.has(ws.key) ? "connecting" : state;
    const lastError = ws.lastError ?? statusRow?.lastError ?? null;
    const errorCode = ws.errorCode ?? statusRow?.errorCode ?? null;
    const isConnected = state === "connected";
    const dotClass =
      viewState === "connected"
        ? "bg-emerald-400"
        : viewState === "error"
          ? "bg-red-400"
          : viewState === "disconnected"
            ? "bg-fg-faint"
            : "bg-blue-400";
    const dotTitle =
      viewState === "connected"
        ? t("env.dot.connected")
        : viewState === "error"
          ? t("env.dot.error")
          : viewState === "disconnected"
            ? t("env.dot.offline")
            : t("env.dot.busy");
    const threads = (groupsBySlot?.[ws.serverId] ?? [])
      .filter((g) => g.workspace === ws.path)
      .flatMap((g) => g.threads);
    const remoteKanbanAdded = (kanbanAddedBySlot?.[ws.slot] ?? []).includes(ws.path);
    const isRemoteKanbanActive =
      resolvedActiveKanban?.slot === ws.slot &&
      resolvedActiveKanban.project === ws.path;
    return (
      <div key={ws.key} className="relative">
        <div
          data-remote-workspace={ws.key}
          tabIndex={0}
          aria-haspopup="menu"
          aria-expanded={menuOpen}
          aria-label={t("sidebar.remoteWorkspaceAria", {
            label: ws.serverLabel,
            name: basename(ws.path),
          })}
          onContextMenu={(e) => {
            e.preventDefault();
            closeMenus();
            setRemoteMenuKey(ws.key);
          }}
          onKeyDown={(e) => {
            if (e.target !== e.currentTarget) return;
            if (e.key !== "Enter" && e.key !== " ") return;
            e.preventDefault();
            setRemoteMenuKey((cur) => (cur === ws.key ? null : ws.key));
          }}
          className="mx-1 flex items-center gap-1.5 rounded-lg px-2 py-1.5 text-[15px] font-medium text-fg hover:bg-raised/60 focus:bg-raised/60 focus:outline-none"
        >
          <button
            type="button"
            onClick={() => {
              if (isCollapsed && !isConnected) {
                requestRemoteConnect(ws);
              }
              toggleCollapse(ws.key);
            }}
            disabled={searching}
            aria-label={isCollapsed ? t("sidebar.expand") : t("sidebar.collapse")}
            title={isCollapsed ? t("sidebar.expand") : t("sidebar.collapse")}
            className="shrink-0 px-0.5 text-fg-subtle hover:text-fg-muted"
          >
            {isCollapsed ? "▸" : "▾"}
          </button>
          <svg
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.4"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
            data-remote-workspace-icon=""
            className={`size-4 shrink-0 ${ws.exists ? "text-fg-subtle" : "text-fg-faint"}`}
          >
            <rect x="2" y="2.5" width="12" height="5" rx="1.2" />
            <rect x="2" y="8.5" width="12" height="5" rx="1.2" />
            <path d="M4.5 5h.01M4.5 11h.01" />
          </svg>
          <div
            className={`min-w-0 flex-1 truncate ${
              ws.exists ? "text-fg" : "text-fg-faint"
            }`}
            title={`${ws.serverHost}:${ws.path}`}
          >
            {basename(ws.path)}
            {!ws.exists && ` ${t("sidebar.missing")}`}
          </div>
          <span
            data-remote-server-badge=""
            className="max-w-[110px] shrink-0 truncate rounded bg-raised px-1.5 py-0.5 text-[10px] font-normal text-fg-subtle"
          >
            {ws.serverLabel}
          </span>
          {ws.slot !== activeSlot &&
            (pendingApprovalsBySlot?.[ws.slot] ?? []).length > 0 && (
              <span
                data-remote-approval-dot=""
                role="img"
                aria-label={t("sidebar.statusAwaiting")}
                title={t("sidebar.statusAwaiting")}
                className="size-2 shrink-0 rounded-full bg-red-500"
              />
            )}
          <span
            data-remote-status-dot=""
            data-status={viewState}
            role="img"
            title={dotTitle}
            aria-label={dotTitle}
            className={`size-2 shrink-0 rounded-full ${dotClass}`}
          />
        </div>
        <Popover open={menuOpen} onClose={closeMenus}>
          <div
            role="menu"
            data-remote-menu=""
            className="absolute top-7 left-4 z-20 rounded-md border border-line-strong bg-raised py-1 shadow-xl"
          >
            <button
              type="button"
              role="menuitem"
              data-remote-menu-new=""
              onClick={() => {
                closeMenus();
                onNewWithSlot(ws.path, ws.slot);
              }}
              className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
            >
              {t("sidebar.newThreadHere")}
            </button>
            {isConnected && ws.exists && (() => {
              if (remoteKanbanAdded) {
                return (
                  <>
                    <button
                      type="button"
                      role="menuitem"
                      data-remote-menu-open-kanban=""
                      onClick={() => {
                        closeMenus();
                        onOpenKanban?.(ws.path, ws.slot);
                      }}
                      className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
                    >
                      {t("sidebar.openKanban")}
                    </button>
                    {onRemoveKanban && (
                      <button
                        type="button"
                        role="menuitem"
                        data-remote-menu-remove-kanban=""
                        onClick={() => {
                          closeMenus();
                          onRemoveKanban(ws.path, ws.slot);
                        }}
                        className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg-muted hover:bg-raised"
                      >
                        {t("sidebar.removeKanban")}
                      </button>
                    )}
                  </>
                );
              }
              if (!onAddKanban) return null;
              return (
                <button
                  type="button"
                  role="menuitem"
                  data-remote-menu-add-kanban=""
                  onClick={() => {
                    closeMenus();
                    onAddKanban(ws.path, ws.slot);
                  }}
                  className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
                >
                  {t("sidebar.addKanban")}
                </button>
              );
            })()}
            {(state === "connected" || state === "connecting") && (
              <button
                type="button"
                role="menuitem"
                data-remote-menu-disconnect=""
                onClick={() => {
                  closeMenus();
                  clearConnectRequestedForServer(ws.serverId);
                  onDisconnectRemoteServer?.(ws.serverId);
                }}
                className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
              >
                {t("sidebar.disconnectServer")}
              </button>
            )}
            <button
              type="button"
              role="menuitem"
              data-remote-menu-remove=""
              onClick={() => {
                closeMenus();
                onRemoveRemoteWorkspace?.(ws.serverId, ws.path);
                forgetWorkspaceExpansion(ws.key);
              }}
              className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
            >
              {t("sidebar.removeFromList")}
            </button>
          </div>
        </Popover>
        {!isCollapsed && !isConnected && (
          <div
            data-remote-status-row={
              viewState === "error"
                ? "error"
                : viewState === "installing"
                  ? "installing"
                  : viewState === "disconnected"
                    ? "disconnected"
                    : "connecting"
            }
            className="mx-1 ml-7 flex flex-col gap-1 rounded-lg px-2 py-1.5 text-xs text-fg-subtle"
          >
            {viewState === "error" ? (
              <>
                <span className="min-w-0 truncate" title={lastError ?? undefined}>
                  {lastError
                    ? t("sidebar.remoteError", { error: lastError })
                    : t("sidebar.remoteErrorGeneric")}
                </span>
                <div className="flex flex-wrap items-center gap-1">
                  <button
                    type="button"
                    data-remote-retry=""
                    onClick={() => onRetryRemoteConnect?.(ws.serverId)}
                    className="rounded border border-line-strong px-1.5 py-0.5 text-[11px] text-fg hover:bg-raised"
                  >
                    {t("sidebar.remoteRetry")}
                  </button>
                  {errorCode === "host_key_untrusted" && (
                    <button
                      type="button"
                      data-remote-trust-host=""
                      onClick={() => onTrustRemoteHost?.(ws.serverId)}
                      className="rounded border border-line-strong px-1.5 py-0.5 text-[11px] text-fg hover:bg-raised"
                    >
                      {t("sidebar.remoteTrustHost")}
                    </button>
                  )}
                  <button
                    type="button"
                    data-remote-open-settings=""
                    onClick={() => onOpenRemoteSettings?.(false)}
                    className="rounded border border-line-strong px-1.5 py-0.5 text-[11px] text-fg hover:bg-raised"
                  >
                    {t("sidebar.remoteOpenSettings")}
                  </button>
                </div>
              </>
            ) : viewState === "installing" ? (
              <InstallProgressBar
                compact
                label={
                  ws.stage
                    ? `${t("sidebar.remoteInstalling", { label: ws.serverLabel })} · ${remoteStageLabel(ws.stage, t)}`
                    : t("sidebar.remoteInstalling", { label: ws.serverLabel })
                }
                progress={ws.progress}
              />
            ) : viewState === "disconnected" ? (
              <>
                <span className="min-w-0 truncate">
                  {t("sidebar.remoteOffline", { label: ws.serverLabel })}
                </span>
                <div className="flex flex-wrap items-center gap-1">
                  <button
                    type="button"
                    data-remote-connect=""
                    onClick={() => requestRemoteConnect(ws)}
                    className="rounded border border-line-strong px-1.5 py-0.5 text-[11px] text-fg hover:bg-raised"
                  >
                    {t("sidebar.remoteConnect")}
                  </button>
                </div>
              </>
            ) : (
              <span>{t("sidebar.remoteConnecting", { label: ws.serverLabel })}</span>
            )}
          </div>
        )}
        {!isCollapsed && isConnected && remoteKanbanAdded && (
          <button
            type="button"
            data-kanban-row={ws.key}
            aria-label={t("sidebar.openKanbanAria", { name: basename(ws.path) })}
            aria-current={isRemoteKanbanActive ? "page" : undefined}
            onClick={() => onOpenKanban?.(ws.path, ws.slot)}
            className={`mx-1 flex w-[calc(100%-0.5rem)] items-center gap-1 rounded-lg py-1 pl-7 pr-2 text-left text-xs hover:bg-raised/50 focus:bg-raised/50 focus:outline-none ${
              isRemoteKanbanActive
                ? "bg-raised/40 text-fg"
                : "text-fg-subtle"
            }`}
          >
            <span className="shrink-0 px-0.5" aria-hidden="true">
              ▦
            </span>
            <span className="min-w-0 flex-1 truncate">{t("sidebar.kanbanRow")}</span>
          </button>
        )}
        {!isCollapsed &&
          isConnected &&
          threads.map((thread) =>
            renderThread(thread, {
              rowAttr: "group",
              indentLevel: 0,
              slot: ws.slot,
            }),
          )}
      </div>
    );
  };

  /**
   * 渲染一个目录分组节点。`indent === 0` 是主根（顶层组头，功能齐全）；`indent === 1`
   * 是附属根小节（缩进一档，菜单只有「取消关联」）。
   *
   * 两种节点共用这一份渲染，差异只在「入口开关」与缩进：附属根不能作会话 `cwd`
   * （cwd 决定 agent base prompt / store 定位 / skills 发现 / 权限相对路径），所以
   * 不提供「New thread here」；看板是**主根级**项目特性，附属根小节只承担"会话在
   * 这里"这一件事。若把两套菜单各写一遍，下次加菜单项时两边口径必然悄悄漂移。
   *
   * 搜索期间也不复用归拢结果：`filterThreadTree` 只留下命中的组，附属根会临时落到
   * 顶层——`linkedChildOf` 兜住这种"顶层但其实是附属根"的情形，菜单口径保持一致。
   */
  const renderGroupNode = (g: WorkspaceGroup, children: WorkspaceGroup[], indent: 0 | 1) => {
    const isChild = indent === 1 || linkedChildOf.has(g.workspace);
    // 搜索期间忽略折叠（与置顶分区同一口径）：否则命中附属根的会话行会被折叠状态
    // 挡住，搜到了却看不见。
    const isCollapsed = searching ? false : !expanded.has(g.workspace);
    const menuKind: "group" | "child" = isChild ? "child" : "group";
    const menuOpen = menu?.kind === menuKind && menu.ws === g.workspace;
    const added = localKanbanAdded.includes(g.workspace);
    const isLocalKanbanActive =
      resolvedActiveKanban?.slot === LOCAL_SLOT &&
      resolvedActiveKanban.project === g.workspace;
    return (
      <div key={g.workspace} className={isChild ? "relative pl-3" : "relative"}>
        <div
          tabIndex={0}
          {...(isChild
            ? { "data-linked-child": g.workspace }
            : { "data-ws-header": g.workspace })}
          aria-haspopup="menu"
          aria-expanded={menuOpen}
          onContextMenu={(e) => {
            e.preventDefault();
            closeMenus();
            setMenu({ kind: menuKind, ws: g.workspace });
          }}
          /*
            目录标题不是「移出分组」的落点：它不是会话，把它当落点等于让用户猜。
            移出只认会话行（见 `renderThread` 的 `canAcceptGroupDrop`）。
          */
          onKeyDown={(e) => {
            // 键盘等价于右键:Enter/Space 打开(或关闭)该组的菜单。
            // 只处理组头自身获焦的情况——caret 按钮是子元素,其 keydown 会冒泡到
            // 此处;若在此 preventDefault 会吞掉 caret 的 Enter/Space 激活,
            // 导致键盘无法折叠分组(回归)。
            if (e.target !== e.currentTarget) return;
            if (e.key !== "Enter" && e.key !== " ") return;
            e.preventDefault();
            setMenu((cur) =>
              cur?.kind === menuKind && cur.ws === g.workspace
                ? null
                : { kind: menuKind, ws: g.workspace },
            );
          }}
          className={
            isChild
              ? "mx-1 flex items-center gap-1.5 rounded-lg px-2 py-1 text-sm font-medium text-fg-subtle hover:bg-raised/60 focus:bg-raised/60 focus:outline-none"
              : "mx-1 flex items-center gap-1.5 rounded-lg px-2 py-1.5 text-[15px] font-medium text-fg hover:bg-raised/60 focus:bg-raised/60 focus:outline-none"
          }
        >
          <button
            type="button"
            onClick={() => toggleCollapse(g.workspace)}
            disabled={searching}
            aria-label={isCollapsed ? t("sidebar.expand") : t("sidebar.collapse")}
            title={isCollapsed ? t("sidebar.expand") : t("sidebar.collapse")}
            className="shrink-0 px-0.5 text-fg-subtle hover:text-fg-muted"
          >
            {isCollapsed ? "▸" : "▾"}
          </button>
          {/* 工作区文件夹图标：对象是"目录"，用文件夹轮廓比任何文字前缀都直观。
              附属根与缺失目录降一档到 `text-fg-faint`，与目录名的弱化口径一致。 */}
          <svg
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.4"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
            data-workspace-folder-icon=""
            className={`size-4 shrink-0 ${
              isChild || !g.exists ? "text-fg-faint" : "text-fg-subtle"
            }`}
          >
            <path d="M2 4.25A1.25 1.25 0 0 1 3.25 3h2.8a1.25 1.25 0 0 1 .94.43l.76.87c.19.22.46.35.75.35h4.25A1.25 1.25 0 0 1 14 5.9v5.85A1.25 1.25 0 0 1 12.75 13h-9.5A1.25 1.25 0 0 1 2 11.75v-7.5Z" />
          </svg>
          <div
            className={`min-w-0 flex-1 truncate ${
              isChild ? "text-fg-faint" : g.exists ? "text-fg" : "text-fg-faint"
            }`}
            title={g.workspace}
          >
            {basename(g.workspace)}
            {!g.exists && ` ${t("sidebar.missing")}`}
          </div>
        </div>
        <Popover open={menuOpen} onClose={closeMenus}>
          <div
            role="menu"
            className={`absolute ${
              isChild ? "top-6" : "top-7"
            } left-4 z-20 rounded-md border border-line-strong bg-raised py-1 shadow-xl`}
          >
            {!isChild && (
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  closeMenus();
                  if (localSlotArg !== undefined) onNew(g.workspace, localSlotArg);
                  else onNew(g.workspace);
                }}
                className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
              >
                {t("sidebar.newThreadHere")}
              </button>
            )}
            {!isChild && (() => {
              if (!added && !onAddKanban) return null;
              return (
                <>
                  {added ? (
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        closeMenus();
                        onOpenKanban?.(g.workspace);
                      }}
                      className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
                    >
                      {t("sidebar.openKanban")}
                    </button>
                  ) : (
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        closeMenus();
                        onAddKanban?.(g.workspace);
                      }}
                      className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
                    >
                      {t("sidebar.addKanban")}
                    </button>
                  )}
                  {added && onRemoveKanban && (
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        closeMenus();
                        onRemoveKanban(g.workspace);
                      }}
                      className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg-muted hover:bg-raised"
                    >
                      {t("sidebar.removeKanban")}
                    </button>
                  )}
                </>
              );
            })()}
            {isChild ? (
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  closeMenus();
                  if (localSlotArg !== undefined) onUnlinkFolder(g.workspace, localSlotArg);
                  else onUnlinkFolder(g.workspace);
                }}
                className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
              >
                {t("sidebar.unlink")}
              </button>
            ) : (
              <>
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    closeMenus();
                    if (localSlotArg !== undefined) onLinkFolder(g.workspace, localSlotArg);
                    else onLinkFolder(g.workspace);
                  }}
                  className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
                >
                  {t("sidebar.linkFolder")}
                </button>
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    closeMenus();
                    if (localSlotArg !== undefined) onRemoveWorkspace(g.workspace, localSlotArg);
                    else onRemoveWorkspace(g.workspace);
                    forgetWorkspaceExpansion(g.workspace);
                  }}
                  className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
                >
                  {t("sidebar.removeFromList")}
                </button>
              </>
            )}
          </div>
        </Popover>
        {/*
          项目目录下方的常驻看板入口。

          与右键菜单是同一动作的两条路：右键是「我知道这里有」，这一行是
          「直接看得见」。看板属于项目，所以挂在组头之下、会话之上——它描述的是
          这个目录，而不是某个会话。只在主根渲染（附属根没有自己的板）。

          这一行由 `kanbanAdded` 决定：添加过看板的项目就要露出入口。
        */}
        {!isChild && added && !isCollapsed && (
          <button
            type="button"
            data-kanban-row={g.workspace}
            /*
              无障碍名点明它打开的是什么（「打开 X 的看板」），这样读屏与测试都能
              准确选中目标。<span> 里的文本是「看板」，只在行内可见，不构成名称歧义
              ——会话页那条折叠看板栏已于 2026-11-26 删除，现在只剩这一处入口。
            */
            aria-label={t("sidebar.openKanbanAria", { name: basename(g.workspace) })}
            aria-current={isLocalKanbanActive ? "page" : undefined}
            onClick={() => onOpenKanban?.(g.workspace)}
            className={`mx-1 flex w-[calc(100%-0.5rem)] items-center gap-1 rounded-lg py-1 pl-7 pr-2 text-left text-xs hover:bg-raised/50 focus:bg-raised/50 focus:outline-none ${
              isLocalKanbanActive
                ? "bg-raised/40 text-fg"
                : "text-fg-subtle"
            }`}
          >
            <span className="shrink-0 px-0.5" aria-hidden="true">
              ▦
            </span>
            <span className="min-w-0 flex-1 truncate">{t("sidebar.kanbanRow")}</span>
          </button>
        )}
        {!isCollapsed && renderDriverThreads(g)}
        {!isCollapsed &&
          (() => {
            // 本组的组长：每个项目组各自一条，排在本组列表第一位（spec §6.1）。
            //
            // 旧实现只在全列表里取一条最早的 `role === "lead"`，于是第二个项目
            // 的组长永远不出现——多项目下这就是「我的组长不见了」。归位到组内后
            // 组与组之间互不干扰。
            //
            // 判定与展示同源：只在开关打开时特殊化；关掉时组长按普通会话自然呈现
            // （数据不删）。历史并发产生的多条组长里取 `created_at` 最早的一条。
            const leadId = leadAgentEnabled ? groupLeadId(g.threads) : null;
            // `!pinned` 只作用于**框外**的行：置顶的组内会话仍留在框里（spec 刻意例外），
            // 于是同一个会话可以在顶部 Pinned 区与框内各出现一次。
            const rows = layoutWorkspace(g).filter((row) =>
              row.kind === "thread"
                ? !row.thread.pinned && !row.thread.driver_ref
                : true,
            );
            // 组长排第一位：只重排直属会话行，不越过组框（组框有自己的标题与
            // 折叠语义，把组长塞进去会让它跟着框一起消失）。
            if (leadId !== null) {
              const index = rows.findIndex(
                (row) => row.kind === "thread" && row.thread.thread_id === leadId,
              );
              if (index > 0) {
                const [leadRow] = rows.splice(index, 1);
                rows.unshift(leadRow);
              }
            }
            return rows.map((row) =>
              row.kind === "thread"
                ? renderThread(row.thread, {
                    rowAttr: "group",
                    indentLevel: isChild ? 2 : 0,
                    isLead: row.thread.thread_id === leadId,
                  })
                : renderGroupBox(g.workspace, row.group, row.members, isChild ? 2 : 0),
            );
          })()}
        {children.map((child) => renderGroupNode(child, [], 1))}
      </div>
    );
  };

  /** 提交新建组；失败时保留输入态，让用户改完再试。 */
  const submitNewGroup = async () => {
    if (!newGroup) return;
    const id = await onCreateGroup(
      newGroup.workspace,
      newGroup.name,
      newGroup.description,
      [...selected],
    );
    if (id) {
      // 建完立刻展开新框：折叠态下只看得到「▸ 组名 2」，用户无从确认
      // 选中的每一条都进去了。
      setExpandedGroups((prev) => new Set(prev).add(id));
      setNewGroup(null);
      setSelected(new Set());
      setSelectionAnchor(null);
    }
  };

  /**
   * 多选操作条：只在有选择时出现。
   *
   * 建组要求所选会话同属一个 workspace——组不跨目录是硬约束（spec），在客户端
   * 先拦一道能给出可读提示，而不是让服务端回一个 -32602。
   */
  const selectionBar = selected.size === 0 ? null : (
    <div
      data-selection-bar=""
      className="sticky bottom-0 border-t border-line-strong bg-surface px-2 py-2"
    >
      {newGroup ? (
        <div className="flex flex-col gap-1">
          <input
            data-new-group-name=""
            autoFocus
            placeholder={t("sidebar.group.namePlaceholder")}
            maxLength={GROUP_NAME_MAX}
            value={newGroup.name}
            onChange={(e) => setNewGroup({ ...newGroup, name: e.target.value })}
            onCompositionStart={ime.onCompositionStart}
            onCompositionEnd={ime.onCompositionEnd}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !isImeEnter(e, ime.composing.current)) {
                void submitNewGroup();
              }
              if (e.key === "Escape") setNewGroup(null);
            }}
            className="w-full rounded-md border border-line bg-surface px-2 py-1.5 text-sm text-fg placeholder:text-fg-faint outline-none focus:border-fg-subtle"
          />
          <input
            data-new-group-description=""
            placeholder={t("sidebar.group.descriptionFieldPlaceholder")}
            maxLength={GROUP_DESCRIPTION_MAX}
            value={newGroup.description}
            onChange={(e) => setNewGroup({ ...newGroup, description: e.target.value })}
            className="w-full rounded-md border border-line bg-surface px-2 py-1.5 text-xs text-fg-muted placeholder:text-fg-faint outline-none focus:border-fg-subtle"
          />
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() => void submitNewGroup()}
              className="rounded-md bg-raised px-3 py-1 text-xs text-fg hover:bg-raised/80"
            >
              {t("sidebar.group.create")}
            </button>
            <button
              type="button"
              onClick={() => setNewGroup(null)}
              className="rounded-md px-3 py-1 text-xs text-fg-subtle hover:text-fg"
            >
              {t("sidebar.group.cancel")}
            </button>
          </div>
        </div>
      ) : (
        <button
          type="button"
          onClick={() => {
            const ids = [...selected];
            const owner = workspaceOfThread(ids[0]);
            if (!owner) return;
            if (ids.some((id) => workspaceOfThread(id) !== owner)) {
              onError(t("sidebar.group.crossWorkspace"));
              setSelected(new Set());
              setSelectionAnchor(null);
              return;
            }
            setNewGroup({ workspace: owner, name: "", description: "" });
          }}
          className="w-full rounded-md bg-raised px-3 py-2 text-sm text-fg hover:bg-raised/80"
        >
          {t("sidebar.group.newGroupButton", { count: selected.size })}
        </button>
      )}
    </div>
  );

  const hasOverlayTitlebar = isMacOS() && isTauriRuntime();
  const collapseButton =
    !isMobile && onCollapseSidebar ? (
      <button
        type="button"
        data-sidebar-collapse=""
        aria-label={t("app.aria.sidebarCollapse")}
        title={t("app.sidebar.collapse", { mod: modKeyLabel() })}
        onClick={onCollapseSidebar}
        className="flex items-center rounded p-1 text-fg-muted hover:bg-raised/50 hover:text-fg"
      >
        <svg viewBox="0 0 16 16" className="size-4" fill="currentColor" aria-hidden="true">
          <path d="M1.5 3.5h13v9h-13v-9Zm1.2 1.2v6.6h3.1V4.7H2.7Zm4.3 0v6.6h6.3V4.7H7Z" />
        </svg>
      </button>
    ) : null;

  return (
    <aside
      {...(isMobile ? { ...longPress, "data-sidebar-longpress": "" } : {})}
      className="relative flex shrink-0 flex-col border-r border-line bg-panel"
      style={{ width: isMobile ? `min(${width}px, 85vw)` : renderedWidth }}
    >
      {/*
       * 通顶的侧栏头部：底色用 `--panel-top` 比下方列表区（`--panel`）略深，
       * 还原参考稿里「顶部品牌区 + 下方列表」的冷暖层次。整块不滚走——品牌、
       * 环境切换器与「新建会话」都是回答「这个侧栏是什么」的前提。
       */}
      <div data-sidebar-top="" className="shrink-0 border-b border-line/70 bg-panel-top">
        {/* 桌面端给 macOS 交通灯留出拖拽净空；手机端/Windows/Web 由 CSS 隐藏。 */}
        <div
          data-tauri-drag-region
          className="app-titlebar flex h-9 shrink-0 items-center justify-end pr-2.5"
        >
          {hasOverlayTitlebar ? collapseButton : null}
        </div>
        {/*
          上内边距不能指望上面那条拖拽条：手机端/Windows/Web 下 `.app-titlebar` 被整条
          `display: none` 隐藏，净空随之消失，`Yi-Agent` 会贴着 `aside` 的安全区
          边缘（非刘海机型 `env(safe-area-inset-top)` 为 0，就是完全贴顶）。
          因此品牌块自带上下对称的留白，两种布局都不贴顶；在无自绘拖拽条的桌面宿主
          （Windows / Linux / 浏览器 Web）上，收起按钮落在本行右端。
        */}
        <div className="flex items-center justify-between gap-2 px-3.5 pt-2.5 pb-2.5">
          <div
            data-testid="sidebar-brand"
            className="text-base font-semibold tracking-tight text-fg select-none"
          >
            Yi-Agent
          </div>
          {!hasOverlayTitlebar ? collapseButton : null}
        </div>
        <div className="relative px-2.5 pb-3">
          <button
            type="button"
            onPointerDown={onNewThreadPointerDown}
            onKeyDown={onNewThreadKeyDown}
            onClick={onNewThreadClick}
            className="relative w-full overflow-hidden rounded-xl border border-accent-soft-border bg-accent-soft px-3 py-2 text-center text-sm font-medium text-fg transition-colors hover:bg-accent-soft-hover"
          >
            {ripples.map((r) => (
              <span
                key={r.id}
                data-ripple
                aria-hidden="true"
                onAnimationEnd={() => removeRipple(r.id)}
                className="thread-ripple"
                style={{ left: r.x, top: r.y, width: r.size, height: r.size }}
              />
            ))}
            <span className="relative">{t("sidebar.newThreadButton")}</span>
          </button>
        </div>
      </div>
      {!isMobile && (
        <>
          {workspacesHeader}
          {searchVisible && searchBar}
        </>
      )}
      <div ref={scrollRef} data-sidebar-scroller="" className="subtle-scrollbar flex-1 overflow-y-auto">
        {pullRefreshEnabled && <PullRefreshIndicator state={pullRefresh} />}
        {isMobile && (
          <>
            {workspacesHeader}
            {searchBar}
          </>
        )}
        <div data-thread-list-content="" className="pr-4">
          {groupCount(groups) === 0 && !searching && (
            <p className="px-3 py-2 text-xs text-fg-faint">{t("sidebar.chooseDirectory")}</p>
          )}
          {searching && filtered.empty && (
            <p className="px-3 py-2 text-xs text-fg-faint">{t("sidebar.noMatches")}</p>
          )}
          {visiblePinned.length > 0 && (
            <div>
              <div className="flex items-center gap-1 px-2 py-1.5 text-xs text-fg-subtle">
                <button
                  type="button"
                  onClick={() => setPinnedCollapsed((v) => !v)}
                  disabled={searching}
                  aria-label={
              pinnedCollapsedNow ? t("sidebar.expandPinned") : t("sidebar.collapsePinned")
            }
                  title={pinnedCollapsedNow ? t("sidebar.expand") : t("sidebar.collapse")}
                  className="shrink-0 px-0.5 text-fg-subtle hover:text-fg-muted"
                >
                  {pinnedCollapsedNow ? "▸" : "▾"}
                </button>
                <div className="min-w-0 flex-1 truncate text-fg-muted">{t("sidebar.pinned")}</div>
              </div>
              {!pinnedCollapsedNow &&
                visiblePinned.map((t, i) => renderThread(t, { rowAttr: "pinned", dragIndex: i }))}
            </div>
          )}
          {/* 分组之间留一档空档：无间距时上一条会话与下一个文件夹头紧贴，多个文件夹
              连成一整列、看不出边界。`space-y-2` 只作用于兄弟之间，故首个分组之前
              不多出空白，也不动置顶分区与组之间既有的留白。
              辅助线画在**每个分组的上面**（`> * + *` 排除了第一个分组）：文件夹名升到
              text-base 之后，仅靠间距仍不够一眼分清"这条会话属于上面那个文件夹还是
              下面那个"，一条线把归属切断。用上边框而非 `divide-y`——后者画在下一个
              兄弟的**下边框**上，线会落在上一个分组的末尾、离文件夹头还有 8px（实测
              上边框宽度 0px），不是"文件夹上方那条线"。颜色用语义 token `border-line`，
              跟随主题。 */}
          <div
            data-workspace-list=""
            className="space-y-2 [&>*+*]:border-t [&>*+*]:border-line"
          >
            {orderedWorkspaces.map((item) =>
              item.kind === "local"
                ? renderGroupNode(item.node.group, item.node.children, 0)
                : renderRemoteWorkspaceNode(item.workspace),
            )}
          </div>
        </div>
      </div>
      {selectionBar}
      <div
        data-sidebar-footer=""
        className="mt-auto flex h-[var(--app-footer-height)] shrink-0 items-center gap-1.5 border-t border-line px-2"
      >
        <button
          type="button"
          aria-label={t("sidebar.settings")}
          title={t("sidebar.settings")}
          onClick={onOpenSettings}
          className="shrink-0 rounded p-1 text-fg-subtle hover:bg-raised/50 hover:text-fg"
        >
          <svg viewBox="0 0 16 16" className="size-4" fill="currentColor" aria-hidden="true">
            <path d="M8 10.5a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5Z" />
            <path d="M6.9 1.3a.7.7 0 0 0-.7.6l-.1.9a5.4 5.4 0 0 0-.9.5l-.9-.3a.7.7 0 0 0-.8.3l-.7 1.2a.7.7 0 0 0 .1.9l.7.6a5.5 5.5 0 0 0 0 1l-.7.6a.7.7 0 0 0-.1.9l.7 1.2a.7.7 0 0 0 .8.3l.9-.3c.3.2.6.4.9.5l.1.9a.7.7 0 0 0 .7.6h1.4a.7.7 0 0 0 .7-.6l.1-.9c.3-.1.6-.3.9-.5l.9.3a.7.7 0 0 0 .8-.3l.7-1.2a.7.7 0 0 0-.1-.9l-.7-.6a5.5 5.5 0 0 0 0-1l.7-.6a.7.7 0 0 0 .1-.9l-.7-1.2a.7.7 0 0 0-.8-.3l-.9.3a5.4 5.4 0 0 0-.9-.5l-.1-.9a.7.7 0 0 0-.7-.6H6.9Zm1.1 8a1.6 1.6 0 1 1 0-3.2 1.6 1.6 0 0 1 0 3.2Z" />
          </svg>
        </button>
        <div className="min-w-0 flex-1">
          <ActiveSessionCount
            count={runningCount}
            subagentCount={runningSubagents}
            stale={statusStale}
          />
        </div>
        {updater && (
          <div className="ml-auto shrink-0">
            <UpdateButton
              state={updater.state}
              runningCount={runningCount}
              onInstall={updater.onInstall}
            />
          </div>
        )}
      </div>
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label={t("sidebar.resizeAria")}
        onMouseDown={onHandleDown}
        className="absolute inset-y-0 right-0 z-30 w-1.5 cursor-col-resize hover:bg-raised/50"
      />
    </aside>
  );
});
