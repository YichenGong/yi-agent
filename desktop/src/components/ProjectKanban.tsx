/**
 * 项目级看板：挂在项目目录下方的一整块四列区域。
 *
 * 这是看板在桌面端**唯一**的呈现。曾经还有一条挂在会话页里的折叠栏
 * （`KanbanPanel`），已随「按项目显式添加」一起删掉：会话的主体是对话，
 * 一块面板不该抢位置，而用户要看板时是点名要看某个项目的板。
 *
 * 本组件是**项目级**视图，由用户主动打开（右键已添加的项目 →「打开看板」）。
 * 既然是用户点名要看的，空白就是信息缺失：不可用要说原因，空队列要**看见四
 * 个列框**，而不是留一片让人以为界面坏了的白。四列是看板的固定形状，空板也
 * 该画出来——用户需要知道「板子在、只是还没卡」，而不是猜自己有没有连上。
 *
 * 但「不可用」有好几种，用户该做的事完全不同，所以文案按 `reason` 分流：
 * 冷启动是正常的等待，开关关了要去设置里打开，进程挂了才需要「立即重试」。
 * 把它们都写成「看板不可用」只会让用户以为坏了。原始底层错误（socket 路径、
 * 连接拒绝）收在可折叠的诊断里：排障时需要，平时不该占版面。
 *
 * 顶栏只有一层（{@link KanbanHeader}）：项目名、计数、搜索、筛选、刷新与关闭
 * 都在这里，原先 `App.tsx` 里那行「项目名 + 关闭看板」已被吸收，避免两行顶栏
 * 平权、窄屏上要先读完两行才知道自己在哪里。
 *
 * 数据来源是宿主接口，且必须带 `project`：看板的状态目录、清单与查询 socket
 * 都在 `<项目>/.yi-agent/` 下，而桌面 sidecar 的 workdir 是用户主目录，不带
 * 项目就永远读不到。
 *
 * 合并动作（`mergeRequest` / `mergeCancel`）的反馈是**局部**的：它只针对某张
 * 卡的一次点击，不该占满整页的错误位置（`setCurrentError` 是给「这一屏读不出来
 * 了」用的）。被拒时板子上的状态多半已经比界面新，所以顺手重读一次。
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  type KanbanBoardPayload,
  useKanbanBoard,
} from "../hooks/useKanbanBoard";
import { useI18n } from "../lib/i18n";
import { parseKanbanActivity } from "../lib/kanbanActivity";
import {
  COLUMN_ORDER,
  DONE_COLLAPSED_LIMIT,
  type KanbanCardRelation,
  type KanbanColumn,
  type KanbanMergeBlock,
  boardColumns,
  filterCards,
  getColumnTitles,
  isCardAttention,
  parseBoardMeta,
  parseMergeBlock,
  toCards,
  visibleDoneCards,
} from "../lib/kanbanColumns";
import type { RpcCall } from "../lib/rpcCall";
import { KanbanActivityModal } from "./KanbanActivityModal";
import { KanbanCardDrawer } from "./KanbanCardDrawer";
import { KanbanCardItem } from "./KanbanCardItem";
import { KanbanHeader } from "./KanbanHeader";
import { KanbanSystemBanners } from "./KanbanSystemBanners";
import { MobileKanbanView } from "./MobileKanbanView";

/** 原始错误折叠在诊断里：平时不占版面，排障时一眼能看到。 */
function Diagnostics({ detail }: { detail: string }) {
  const { t } = useI18n();
  return (
    <details className="text-xs text-fg-muted">
      <summary className="cursor-pointer select-none">{t("kanban.diagnostics.summary")}</summary>
      <p className="mt-1 break-all">{detail}</p>
    </details>
  );
}

/** 某张卡正在进行的动作，用于挡住重复点击并切换按钮文案。 */
type PendingAction = "request" | "cancel" | "prioritize" | "resume" | "cancelCard";

/** 合并动作的应答形状：被拒时后端给 `reason`，用来解释为什么不能合并。 */
type MergeActionResult = { status?: string; reason?: string } | null | undefined;

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

/** 列头语义色点：只做状态指示，不承担文字对比度。 */
const COLUMN_DOT: Record<KanbanColumn, string> = {
  queued: "bg-fg-faint",
  doing: "bg-trace-info",
  needDecision: "bg-trace-warning",
  done: "bg-trace-success",
};

export function ProjectKanban({
  enabled,
  project,
  serverLabel,
  call,
  onOpenThread,
  onOpenSettings,
  onOpenGuide,
  onClose,
  isMobile = false,
}: {
  enabled: boolean;
  /** 哪个项目的看板（项目根绝对路径）。 */
  project: string;
  /** 远端服务器显示名；非空时顶栏渲染服务器徽章，本机看板不传。 */
  serverLabel?: string | null;
  call: RpcCall;
  onOpenThread?: (threadId: string) => void;
  /**
   * 打开「看板」设置页（并发上限）。
   *
   * 可选：与 {@link onOpenGuide} 一样，只在宿主给出入口时渲染，不让既有只读
   * 使用场景平白多出一个按钮。
   */
  onOpenSettings?: () => void;
  /**
   * 重看新手引导。
   *
   * 可选：引导只在首次自动弹出一次，之后用户想再看只能靠这个入口。做成可选
   * 是因为本组件的绝大多数使用场景（以及既有测试）并不关心引导，传了才渲染
   * 按钮——不传就一个按钮都不多出来，免得平白占掉顶栏空间。
   */
  onOpenGuide?: () => void;
  /** 退出看板、回到会话视图。由顶栏的「关闭看板」按钮触发。 */
  onClose?: () => void;
  /**
   * 窄屏（手机）布局。
   *
   * 为 `true` 且板面可用时，整块看板换成单列纵向视图（{@link MobileKanbanView}），
   * 顶部概览条固定在滚动区之外。桌面端完全不经过这条分支。
   */
  isMobile?: boolean;
}) {
  const { t } = useI18n();
  const columnTitles = getColumnTitles();
  const { payload, displayBoard, syncNotice, retrying, retryNow, refresh } =
    useKanbanBoard({ enabled, call, project });

  const cards = useMemo(() => toCards(displayBoard), [displayBoard]);
  const columns = useMemo(() => boardColumns(cards), [cards]);
  /** 过去一年每日提交数：优先取后端 `activity.days`，旧 daemon 缺字段时回退到可见卡。 */
  const activityDays = useMemo(
    () => parseKanbanActivity(displayBoard, cards),
    [displayBoard, cards],
  );
  /** 看板顶层的健康 / 阻塞字段（暂停派发、排空、Skill 冲突）。 */
  const boardMeta = useMemo(() => parseBoardMeta(displayBoard), [displayBoard]);

  /** 按 `card.id` 记在途动作：挡重复点击，并让按钮显示「提交中…」。 */
  const [pendingCards, setPendingCards] = useState<Record<string, PendingAction>>(
    {},
  );
  /** 局部错误条。刻意不走 `setCurrentError`：它不是整页故障。 */
  const [actionError, setActionError] = useState<string | null>(null);
  /** 一次在线解锁正在进行：挡住重复点击。 */
  const [recovering, setRecovering] = useState(false);
  /**
   * 「已完成」列是否展开。看板上的终态卡只增不减，全量铺开会把整块看板拉得
   * 很长；默认只留最新 {@link DONE_COLLAPSED_LIMIT} 张，其余藏在一个按钮后面。
   * 展开态不持久化：切项目或重开看板都回到折叠。
   */
  const [doneExpanded, setDoneExpanded] = useState(false);
  /** 顶栏检索词。空串即不筛选。 */
  const [searchQuery, setSearchQuery] = useState("");
  /** 「需关注」开关：只看需要用户动手的卡。 */
  const [onlyAttention, setOnlyAttention] = useState(false);
  /** 详情抽屉里那张卡的 id；`null` 表示抽屉关闭。 */
  const [selectedCardId, setSelectedCardId] = useState<string | null>(null);
  /** 「年度提交活跃度」热力图弹窗是否打开。 */
  const [activityOpen, setActivityOpen] = useState(false);

  /**
   * 当前绑定的项目。异步应答回来时用它校验「项目还没被切走」——否则 A 项目的
   * 失败提示会飘到 B 项目的板子上。
   */
  const projectRef = useRef(project);
  projectRef.current = project;

  /**
   * 组件是否仍挂载。合并动作是异步的，用户可以在应答回来之前直接关掉看板；
   * `projectRef` 只能挡住「换了项目」，挡不住「整个组件已经卸载」——那时再写
   * state 就是往一个已经不存在的树里写。卸载后一律不再写。
   */
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // 换项目就清掉上一个项目的在途标记、错误条与筛选态：它们只对旧项目有意义。
  // 「已完成」的展开态也一并收掉：新项目该从折叠态开始，而不是继承上一个项目
  // 的展开动作。
  useEffect(() => {
    setPendingCards({});
    setActionError(null);
    setRecovering(false);
    setDoneExpanded(false);
    setSearchQuery("");
    setOnlyAttention(false);
    setSelectedCardId(null);
    setActivityOpen(false);
  }, [project]);

  // 看板开关关掉时也清一遍，避免开关重开后先闪一条旧错误或一个旧筛选。
  useEffect(() => {
    if (!enabled) {
      setPendingCards({});
      setActionError(null);
      setRecovering(false);
      setDoneExpanded(false);
      setSearchQuery("");
      setOnlyAttention(false);
      setSelectedCardId(null);
      setActivityOpen(false);
    }
  }, [enabled]);

  // 已完成卡缩容到不超过折叠上限时，自动归回折叠态，避免后续重新超过上限时
  // 沿用旧的展开状态。判据用**筛选后**的列表：按钮操作的就是这个列表。
  const filteredCards = useMemo(
    () => filterCards(cards, searchQuery, onlyAttention),
    [cards, searchQuery, onlyAttention],
  );
  const filteredColumns = useMemo(
    () => boardColumns(filteredCards),
    [filteredCards],
  );
  const attentionCount = useMemo(
    () => cards.filter(isCardAttention).length,
    [cards],
  );
  const selectedCard = useMemo(
    () => cards.find((card) => card.id === selectedCardId) ?? null,
    [cards, selectedCardId],
  );

  useEffect(() => {
    if (filteredColumns.done.length <= DONE_COLLAPSED_LIMIT) {
      setDoneExpanded(false);
    }
  }, [filteredColumns.done.length]);

  /**
   * 选中卡的直接上下游：`upstream` 是它 `dependsOn` 里仍存在的卡，`downstream`
   * 是 `dependents` 里仍在板面上的卡。
   *
   * 只算**直接**邻居：间接上下游若也描边，一张关键路径上的卡会让半块板都亮
   * 起来，反而看不出「它到底挨着谁」。不在板面上的 id（已归档/已删除）自然
   * 被过滤掉——那里没有可描边的元素。
   */
  const relatedCardIds = useMemo(() => {
    const relations: Record<string, KanbanCardRelation> = {};
    if (selectedCard === null) return relations;
    const visibleIds = new Set(cards.map((card) => card.id));
    for (const dependencyId of selectedCard.dependsOn ?? []) {
      if (visibleIds.has(dependencyId)) relations[dependencyId] = "upstream";
    }
    for (const dependent of selectedCard.dependents ?? []) {
      if (visibleIds.has(dependent.id)) relations[dependent.id] = "downstream";
    }
    // 自己若同时出现在两端（脏数据），以「不是自己」为准。
    delete relations[selectedCard.id];
    return relations;
  }, [cards, selectedCard]);

  // 选中的卡从板面消失（合并后被归档、被删）时，把 id 也一并清掉。
  // 只把 `selectedCard` 算成 `null` 还不够：id 留着的话，同一张卡若在本轮会话
  // 里又回到板面上（重读、重新入队），抽屉会自己莫名其妙地又弹开。
  // 只在这个 id 确实已经不存在时才写，避免 `cards` 每轮轮询都触发多余渲染。
  useEffect(() => {
    if (
      selectedCardId !== null &&
      !cards.some((card) => card.id === selectedCardId)
    ) {
      setSelectedCardId(null);
    }
  }, [cards, selectedCardId]);

  /** 把动作结果收敛成一句可读的话；`ok` 返回 null（没有错误）。 */
  const resultError = useCallback(
    (result: MergeActionResult, fallback: string): string | null => {
      if (result && typeof result === "object" && result.status === "denied") {
        return result.reason && result.reason.trim() !== ""
          ? result.reason
          : fallback;
      }
      return null;
    },
    [],
  );

  const runAction = useCallback(
    async (
      cardId: string,
      kind: PendingAction,
      method:
        | "kanban/mergeRequest"
        | "kanban/mergeCancel"
        | "kanban/mergePrioritize"
        | "kanban/resumeStale"
        | "kanban/cancelCard",
      deniedFallback: string,
    ) => {
      if (pendingCards[cardId]) return;
      const boundProject = project;
      setPendingCards((prev) => ({ ...prev, [cardId]: kind }));
      try {
        const result = (await call(method, {
          project: boundProject,
          cardId,
        })) as MergeActionResult;
        if (!mountedRef.current || projectRef.current !== boundProject) return;
        const denied = resultError(result, deniedFallback);
        if (denied !== null) {
          setActionError(denied);
          // 被拒说明板面已经比界面新，立刻重读而不是等下一轮轮询。
          refresh();
          return;
        }
        setActionError(null);
        refresh();
      } catch (error) {
        if (!mountedRef.current || projectRef.current !== boundProject) return;
        setActionError(errorText(error));
        // 传输层/后端拒绝同样是「板面已经比界面新」：典型是点取消时 daemon
        // 恰好已把这卡拉起来合并（`merge_cancel` 拒绝），此时看板应立刻显示
        // 「合并中」，而不是停在旧的「取消排队」上等下一轮轮询。
        refresh();
      } finally {
        if (mountedRef.current && projectRef.current === boundProject) {
          setPendingCards((prev) => {
            if (!(cardId in prev)) return prev;
            const next = { ...prev };
            delete next[cardId];
            return next;
          });
        }
      }
    },
    [call, pendingCards, project, refresh, resultError],
  );

  const handleMergeRequest = useCallback(
    (cardId: string) => {
      void runAction(cardId, "request", "kanban/mergeRequest", t("kanban.merge.requestFailed"));
    },
    [runAction, t],
  );

  const handleMergeCancel = useCallback(
    (cardId: string) => {
      void runAction(cardId, "cancel", "kanban/mergeCancel", t("kanban.merge.cancelFailed"));
    },
    [runAction, t],
  );

  const handleMergePrioritize = useCallback(
    (cardId: string) => {
      void runAction(
        cardId,
        "prioritize",
        "kanban/mergePrioritize",
        t("kanban.merge.prioritizeFailed"),
      );
    },
    [runAction, t],
  );

  const handleResumeStale = useCallback(
    (cardId: string) => {
      void runAction(cardId, "resume", "kanban/resumeStale", t("kanban.resume.failed"));
    },
    [runAction, t],
  );

  const handleCancelCard = useCallback(
    (cardId: string) => {
      void runAction(cardId, "cancelCard", "kanban/cancelCard", t("kanban.card.cancelFailed"));
    },
    [runAction, t],
  );

  /**
   * 卡片列表与手机端只认识合并三态（合并 / 取消 / 置顶）；「恢复中」对它们等同
   * 「没在忙」。抽屉拿完整的 `pendingCards`，才能把恢复按钮切到「恢复中…」并禁用。
   */
  const mergePendingCards = useMemo(() => {
    const next: Record<string, "request" | "cancel" | "prioritize"> = {};
    for (const [cardId, action] of Object.entries(pendingCards)) {
      if (action === "request" || action === "cancel" || action === "prioritize") {
        next[cardId] = action;
      }
    }
    return next;
  }, [pendingCards]);

  /**
   * 提交某张卡的整份依赖列表。
   *
   * 失败时**抛回给抽屉**，由它在依赖区块里就地展示原话：错误属于那一次点击，
   * 不是「这一屏读不出来了」。无论成败都重读板面——被拒的典型原因是卡片恰好
   * 已被调度器认领为 `running`，此时板面已经比界面新。
   */
  const handleSetDeps = useCallback(
    async (cardId: string, dependsOn: string[]) => {
      const boundProject = project;
      try {
        await call("kanban/setDeps", {
          project: boundProject,
          card_id: cardId,
          depends_on: dependsOn,
        });
      } catch (error) {
        if (mountedRef.current && projectRef.current === boundProject) {
          refresh();
        }
        throw error;
      }
      if (!mountedRef.current || projectRef.current !== boundProject) return;
      refresh();
    },
    [call, project, refresh],
  );

  /** 顶层的「合并被卡住」视图：`uncertain` 可在线解锁，`corrupt` 只能解释。 */
  const mergeBlock = useMemo(
    () => parseMergeBlock(displayBoard),
    [displayBoard],
  );

  /**
   * 在线解锁一条 `uncertain` 的合并。卡片仍 `running` 时必须带结论（`done` /
   * `needs_you`），否则不带 `targetState`。
   *
   * 成功后立刻 `refresh()`：记录被删掉了，界面再显示「合并待确认」就是撒谎。
   * 失败时同样重读——典型失败原因是主仓库还有 `MERGE_HEAD`，而那句错误本身
   * 才是用户该看到的，板面不必停在旧状态。
   */
  const handleMergeRecover = useCallback(
    async (
      block: Extract<KanbanMergeBlock, { kind: "uncertain" }>,
      targetState?: "done" | "needs_you",
    ) => {
      if (recovering) return;
      const boundProject = project;
      setRecovering(true);
      try {
        await call("kanban/mergeRecover", {
          project: boundProject,
          cardId: block.cardId,
          actionId: block.actionId,
          ...(targetState === undefined ? {} : { targetState }),
        });
        if (!mountedRef.current || projectRef.current !== boundProject) return;
        setActionError(null);
        refresh();
      } catch (error) {
        if (!mountedRef.current || projectRef.current !== boundProject) return;
        setActionError(errorText(error));
        refresh();
      } finally {
        if (mountedRef.current && projectRef.current === boundProject) {
          setRecovering(false);
        }
      }
    },
    [call, project, recovering, refresh],
  );

  /**
   * 已有一张卡在合并或已在队列里时，合并要排队：按钮改说「加入合并队列」。
   * 计算的是**整块板**，不只是当前列——队列是全局的。合并被卡住（`uncertain`
   * / `corrupt`）时也算「忙」：此时队列已经暂停，别的卡按钮不该说「合并」。
   */
  const mergeBusy =
    mergeBlock !== null ||
    cards.some((card) => card.merging || card.state === "merge_queued");

  /** 清掉全部筛选（检索词 + 需关注）。桌面与手机的「清除筛选」共用这一个。 */
  const clearFilters = useCallback(() => {
    setSearchQuery("");
    setOnlyAttention(false);
  }, []);

  const unavailable: Extract<KanbanBoardPayload, { state: "unavailable" }> | null =
    payload?.state === "unavailable" ? payload : null;
  const reason = unavailable?.reason;

  /**
   * 被卡住的那张卡（如果能找到）。找不到不代表不用解锁：卡可能已经归档，
   * 但合并队列仍然停着，所以提示条本身不依赖它存在。
   */
  const blockedCard =
    mergeBlock !== null && mergeBlock.kind === "uncertain"
      ? cards.find((card) => card.id === mergeBlock.cardId)
      : undefined;
  /**
   * 板面可用（能画出来）——与下面那条 `if/else` 链的最后一个 `else` 分支是
   * 同一个条件。手机端要判断「该不该换单列视图」只能问这一句，所以抽成布尔量，
   * 而不是在别处再抄一遍分支条件：两处任何一处改了都应该同步，抄写迟早漂移。
   */
  const isReadyBoard =
    reason !== "disabled" &&
    payload !== null &&
    !(
      displayBoard === null &&
      (reason === "starting" ||
        reason === "busy" ||
        reason === "not_added" ||
        payload.state === "unavailable")
    );

  // 板面一旦不可用就关掉活跃度弹窗：若只按 `activityOpen && isReadyBoard` 隐藏，
  // 板面「就绪 → 不可用 → 恢复就绪」时弹窗会自己弹回来，用户没再点过它。
  // effect 必须在 `if (!enabled) return null;` 之前，保证 hooks 调用次序稳定。
  useEffect(() => {
    if (!isReadyBoard) setActivityOpen(false);
  }, [isReadyBoard]);

  if (!enabled) return null;

  const filterActive = searchQuery.trim() !== "" || onlyAttention;

  /**
   * 有筛选、且筛选后一张都不剩。桌面端四列会各自说「无匹配卡片」，但那样
   * 用户只能自己去顶栏找开关；这里额外给一行可点的出口，和手机端措辞一致。
   * 板子本来就空（`cards.length === 0`）不算筛选空态——那该是四列「暂无任务」。
   */
  const filterHidesEverything =
    filterActive && cards.length > 0 && filteredCards.length === 0;

  /**
   * 板面上方的系统提示区（局部错误 / 合并异常 / 暂停派发 / 排空 / 冲突）。
   * 桌面端与手机端共用同一份：手机端把它塞进滚动区最上方（`topNotices`）。
   */
  const systemBanners = (
    <KanbanSystemBanners
      actionError={actionError}
      onDismissActionError={() => setActionError(null)}
      mergeBlock={mergeBlock}
      blockedCard={blockedCard}
      recovering={recovering}
      onOpenThread={onOpenThread}
      onRecover={handleMergeRecover}
      meta={boardMeta}
      isMobile={isMobile}
    />
  );

  return (
    <section
      aria-label={t("kanban.aria.project")}
      className="relative flex min-h-0 flex-1 flex-col overflow-hidden bg-surface"
    >
      {/*
        顶栏始终渲染（含非就绪态）：项目名、同步状态、使用说明与关闭入口
        任何时候都该够得到，不能因为板子没读出来就把退出口一起藏掉。
      */}
      <KanbanHeader
        project={project}
        serverLabel={serverLabel}
        totalCount={cards.length}
        filteredCount={filteredCards.length}
        attentionCount={attentionCount}
        isReadyBoard={isReadyBoard}
        isMobile={isMobile}
        syncNotice={syncNotice}
        searchQuery={searchQuery}
        onSearchQueryChange={setSearchQuery}
        onlyAttention={onlyAttention}
        onToggleOnlyAttention={() => setOnlyAttention((prev) => !prev)}
        onRefresh={refresh}
        onOpenSettings={onOpenSettings}
        onOpenGuide={onOpenGuide}
        onClose={onClose}
        onOpenActivity={() => setActivityOpen(true)}
      />
      {isMobile && isReadyBoard ? (
        // 手机端：概览条必须固定在滚动区之上（spec §4.5），所以单列视图是
        // `<section>` 的直接 flex 主体，不套外层 `overflow-y-auto p-4`——否则
        // 顶部四格概览会跟着列表一起滚走。
        <MobileKanbanView
          project={project}
          columns={filteredColumns}
          totalColumns={columns}
          isFiltered={filterActive}
          onClearFilters={clearFilters}
          selectedCardId={selectedCardId}
          onSelectCard={setSelectedCardId}
          relatedCardIds={relatedCardIds}
          pendingCards={mergePendingCards}
          mergeBusy={mergeBusy}
          doneExpanded={doneExpanded}
          onToggleDoneExpanded={() => setDoneExpanded((prev) => !prev)}
          onOpenThread={onOpenThread}
          onMergeRequest={handleMergeRequest}
          onMergeCancel={handleMergeCancel}
          onMergePrioritize={handleMergePrioritize}
          topNotices={systemBanners}
        />
      ) : (
        <div className="min-h-0 flex-1 overflow-y-auto p-4">
          {reason === "disabled" ? (
            // 看板服务被暂停时读到的必然是「连不上」，那条底层错误会掩盖真正
            // 的原因（服务停了），所以这里只讲暂停、并说明数据仍在。
            <div className="max-w-prose space-y-1">
              <p className="text-sm text-fg">{t("kanban.state.disabled.title")}</p>
              <p className="text-xs text-fg-muted">
                {t("kanban.state.disabled.body")}
              </p>
            </div>
          ) : payload === null ? (
            // 还没读到第一份应答：说「正在读」，不要空白——用户刚点进来。
            <p className="text-xs text-fg-muted">{t("kanban.state.loading")}</p>
          ) : displayBoard === null && reason === "starting" ? (
            // 冷启动是正常等待，不是故障：别用「不可用」吓人。
            <div className="max-w-prose space-y-1">
              <p className="text-sm text-fg">{t("kanban.state.starting.title")}</p>
              <p className="text-xs text-fg-muted">
                {t("kanban.state.starting.body")}
              </p>
            </div>
          ) : displayBoard === null && reason === "busy" ? (
            <div className="max-w-prose space-y-1">
              <p className="text-sm text-fg">{t("kanban.state.slow.title")}</p>
              <p className="text-xs text-fg-muted">
                {t("kanban.state.slow.body")}
              </p>
            </div>
          ) : displayBoard === null && reason === "not_added" ? (
            <div className="max-w-prose space-y-1">
              <p className="text-sm text-fg">{t("kanban.state.notAdded.title")}</p>
              <p className="text-xs text-fg-muted">
                {t("kanban.state.notAdded.body")}
              </p>
              {/*
                空态是最需要解释「看板到底怎么用」的时刻：板子是空的，用户手里
                没有任何卡可以点。入口放在这里，正好接住「我加了但不知道下一步」。
              */}
              {onOpenGuide && (
                <button
                  type="button"
                  onClick={onOpenGuide}
                  className="mt-2 rounded border border-line px-2 py-1 text-xs text-fg hover:bg-raised"
                >
                  {t("kanban.state.notAdded.guide")}
                </button>
              )}
            </div>
          ) : displayBoard === null && payload.state === "unavailable" ? (
            // 真故障（或旧后端没有 reason）：给原因、给动作、给诊断。
            <div className="max-w-prose space-y-2">
              <div className="space-y-1">
                <p className="text-sm text-fg">{t("kanban.state.unavailable.title")}</p>
                <p className="text-xs text-fg-muted">
                  {t("kanban.state.unavailable.body")}
                </p>
              </div>
              <button
                type="button"
                onClick={retryNow}
                disabled={retrying}
                className="rounded border border-line px-2 py-1 text-xs text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
              >
                {retrying ? t("kanban.retrying") : t("kanban.retry")}
              </button>
              <Diagnostics detail={payload.detail} />
            </div>
          ) : (
            // 读到板面就画四列——空队列也画。四列是看板的固定形状，空态只把
            // 列内换成占位，不让整块区域塌成一行字。
            <div className="space-y-2">
              {systemBanners}
              {filterHidesEverything && (
                <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-line/70 bg-raised/20 px-3 py-2 text-xs text-fg-muted">
                  <span>{t("kanban.filter.empty")}</span>
                  <button
                    type="button"
                    onClick={clearFilters}
                    className="rounded border border-line px-2 py-1 text-[11px] text-fg hover:bg-raised"
                  >
                    {t("kanban.filter.clear")}
                  </button>
                </div>
              )}
              <div className="grid grid-cols-4 gap-3">
                {COLUMN_ORDER.map((column) => {
                  const allCards = columns[column];
                  const visibleCards = filteredColumns[column];
                  // 只有「已完成」列折叠：其余三列是活的队列，越少越好，藏起来
                  // 反而误事。列头计数始终给总数，折叠只影响列表里画几张。
                  const isDone = column === "done";
                  const shownCards = isDone
                    ? visibleDoneCards(visibleCards, doneExpanded)
                    : visibleCards;
                  const hiddenCount = isDone
                    ? Math.max(0, visibleCards.length - DONE_COLLAPSED_LIMIT)
                    : 0;
                  // 计数胶囊：真实总数优先；筛选后变少时给 `可见/总数`。
                  const pillText =
                    filterActive && visibleCards.length < allCards.length
                      ? `${visibleCards.length}/${allCards.length}`
                      : `${allCards.length}`;
                  const highlight =
                    column === "needDecision" && allCards.length > 0;
                  const emptyCopy =
                    allCards.length > 0 ? t("kanban.filter.noMatch") : t("kanban.empty");
                  return (
                    <div
                      key={column}
                      data-kanban-column={column}
                      className={`flex min-h-36 min-w-0 flex-col rounded-lg border p-2.5 ${
                        highlight
                          ? "border-trace-warning/50 bg-panel"
                          : "border-line bg-panel/70"
                      }`}
                    >
                      <div className="flex items-center justify-between px-1 pb-2.5">
                        <div className="flex min-w-0 items-center gap-1.5">
                          <span
                            aria-hidden="true"
                            className={`size-2 shrink-0 rounded-full ${COLUMN_DOT[column]}`}
                          />
                          <span className="truncate text-xs font-medium text-fg">
                            {columnTitles[column]}
                          </span>
                        </div>
                        <span className="rounded-full bg-raised px-1.5 py-0.5 text-[11px] tabular-nums text-fg-muted">
                          {pillText}
                        </span>
                      </div>
                      {visibleCards.length === 0 ? (
                        <p className="py-4 text-center text-xs text-fg-muted">
                          {emptyCopy}
                        </p>
                      ) : (
                        <>
                          <ul className="space-y-1.5">
                            {shownCards.map((card) => (
                              <KanbanCardItem
                                key={card.id}
                                card={card}
                                selected={card.id === selectedCardId}
                                related={relatedCardIds[card.id] ?? null}
                                pendingAction={mergePendingCards[card.id]}
                                mergeBusy={mergeBusy}
                                onSelect={setSelectedCardId}
                                onOpenThread={onOpenThread}
                                onMergeRequest={handleMergeRequest}
                                onMergeCancel={handleMergeCancel}
                                onMergePrioritize={handleMergePrioritize}
                              />
                            ))}
                          </ul>
                          {hiddenCount > 0 && (
                            <button
                              type="button"
                              onClick={() => setDoneExpanded((prev) => !prev)}
                              className="mt-2 w-full rounded border border-line px-2 py-1 text-center text-[11px] text-fg-muted hover:bg-raised hover:text-fg"
                            >
                              {doneExpanded ? t("kanban.done.collapse") : t("kanban.done.expand", { count: hiddenCount })}
                            </button>
                          )}
                        </>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          )}
        </div>
      )}
      {/*
        详情抽屉必须是 `<section>` 的最后一个子节点：它自带 `absolute inset-0`
        遮罩与右侧面板，只有落在 `relative` 的看板区域内才盖得住四列而不挤压宽度。
      */}
      <KanbanCardDrawer
        card={selectedCard}
        pendingAction={selectedCard ? pendingCards[selectedCard.id] : undefined}
        mergeBusy={mergeBusy}
        isMobile={isMobile}
        allCards={cards}
        onSelectCard={setSelectedCardId}
        onSetDeps={handleSetDeps}
        onClose={() => setSelectedCardId(null)}
        onOpenThread={onOpenThread}
        onMergeRequest={handleMergeRequest}
        onMergeCancel={handleMergeCancel}
        onMergePrioritize={handleMergePrioritize}
        onResumeStale={handleResumeStale}
        onCancelCard={handleCancelCard}
      />
      <KanbanActivityModal
        open={activityOpen && isReadyBoard}
        project={project}
        days={activityDays}
        onClose={() => setActivityOpen(false)}
      />
    </section>
  );
}
