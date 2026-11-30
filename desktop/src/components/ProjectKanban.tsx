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
import {
  COLUMN_ORDER,
  COLUMN_TITLES,
  DONE_COLLAPSED_LIMIT,
  type KanbanCard,
  type KanbanMergeBlock,
  boardColumns,
  parseMergeBlock,
  toCards,
  visibleDoneCards,
} from "../lib/kanbanColumns";
import type { RpcCall } from "../lib/rpcCall";
import { MobileKanbanView } from "./MobileKanbanView";

/** 原始错误折叠在诊断里：平时不占版面，排障时一眼能看到。 */
function Diagnostics({ detail }: { detail: string }) {
  return (
    <details className="text-xs text-fg-muted">
      <summary className="cursor-pointer select-none">查看诊断信息</summary>
      <p className="mt-1 break-all">{detail}</p>
    </details>
  );
}

/** 保底态下的轻量提示：卡片还在，只是后台在忙。 */
const SYNC_NOTICE_TEXT = {
  starting: "看板服务启动中…",
  busy: "正在同步…",
} as const;

/** 某张卡正在进行的动作，用于挡住重复点击并切换按钮文案。 */
type PendingAction = "request" | "cancel";

/** 合并动作的应答形状：被拒时后端给 `reason`，用来解释为什么不能合并。 */
type MergeActionResult = { status?: string; reason?: string } | null | undefined;

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

/** 一次在线解锁可能需要的两种结论：卡仍 `running` 时必须二选一。 */
type RecoverTarget = "done" | "needs_you";

/**
 * 顶部「合并待确认 / 合并状态异常」提示条（spec §3.4 C）。
 *
 * 它**独立于四列**：被卡住的那张卡可能已经归档或被删掉，四列里根本没有它，
 * 但合并队列仍然停着——把入口绑在卡片上等于让人无处可点。
 */
function MergeBlockBanner({
  block,
  card,
  recovering,
  onOpenThread,
  onRecover,
  isMobile = false,
}: {
  block: KanbanMergeBlock;
  /** 看板里能找得到的那张卡；找不到就是 `undefined`（已归档 / 已删）。 */
  card: KanbanCard | undefined;
  recovering: boolean;
  onOpenThread?: (threadId: string) => void;
  onRecover: (
    block: Extract<KanbanMergeBlock, { kind: "uncertain" }>,
    targetState?: RecoverTarget,
  ) => void;
  /**
   * 窄屏：按钮放大到可点区域（`min-h-9`），标题允许换行而不是截断。
   *
   * 桌面端保持原来的紧凑尺寸与 `truncate`：那一版是既有 DOM，测试与视觉都
   * 按字符对齐着，不做任何改动。
   */
  isMobile?: boolean;
}) {
  const buttonClass = isMobile
    ? "shrink-0 min-h-9 rounded border border-line px-3 py-1.5 text-xs text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
    : "shrink-0 rounded border border-line px-2 py-0.5 text-[11px] text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60";
  const secondaryClass = isMobile
    ? "shrink-0 min-h-9 rounded px-2.5 py-1.5 text-xs text-fg-muted hover:bg-raised hover:text-fg"
    : "shrink-0 rounded px-1.5 py-0.5 text-[11px] text-fg-muted hover:bg-raised hover:text-fg";

  if (block.kind === "corrupt") {
    return (
      <div className="space-y-1 rounded border border-line bg-raised/60 px-2.5 py-2">
        <p className="text-xs font-medium text-fg">合并状态异常</p>
        <p className="break-all text-[11px] text-fg-muted">{block.reason}</p>
        <p className="text-[11px] text-fg-muted">
          盘上的合并记录无法读取，无法在线清理。请先确认没有合并进程在运行，
          再检查项目的合并状态文件（需要人工处理，界面不会替你删除）。
        </p>
      </div>
    );
  }

  // 卡片仍在跑：解锁前必须替它定一个结局，否则等于让界面替模型编结论。
  const running = card?.state === "running";
  const threadId = block.threadId;
  return (
    <div
      role="status"
      className="space-y-1 rounded border border-line bg-raised/60 px-2.5 py-2"
    >
      <div className="flex items-baseline justify-between gap-2">
        <p
          className={
            isMobile
              ? "min-w-0 break-words text-xs font-medium text-fg"
              : "truncate text-xs font-medium text-fg"
          }
        >
          合并待确认
          <span className="ml-1.5 font-normal text-fg-muted">
            {card?.title ?? block.cardId}
          </span>
        </p>
        {threadId && onOpenThread && (
          <button
            type="button"
            onClick={() => onOpenThread(threadId)}
            className={secondaryClass}
          >
            打开会话
          </button>
        )}
      </div>
      <p className="break-all text-[11px] text-fg-muted">
        {block.reason ??
          "上次合并在重启或异常中断后未能自动确认，合并队列已暂停。"}
      </p>
      <div className="flex flex-wrap items-center justify-end gap-1.5">
        {running ? (
          <>
            <button
              type="button"
              disabled={recovering}
              onClick={() => onRecover(block, "needs_you")}
              className={buttonClass}
            >
              {recovering ? "解锁中…" : "转为待处理并解锁"}
            </button>
            <button
              type="button"
              disabled={recovering}
              onClick={() => onRecover(block, "done")}
              className={buttonClass}
            >
              {recovering ? "解锁中…" : "标为已完成并解锁"}
            </button>
          </>
        ) : (
          <button
            type="button"
            disabled={recovering}
            onClick={() => onRecover(block)}
            className={buttonClass}
          >
            {recovering ? "解锁中…" : "确认并解锁"}
          </button>
        )}
      </div>
    </div>
  );
}
export function ProjectKanban({
  enabled,
  paused = false,
  project,
  call,
  onOpenThread,
  onOpenGuide,
  isMobile = false,
}: {
  enabled: boolean;
  /**
   * 全局看板开关关着。
   *
   * 关着时监督器已把该项目的看板进程停掉，宿主的查询 socket 不会应答，
   * 照常读只会得到一条「不可用：连不上」的底层错误——那对用户毫无信息量。
   * 这里直接说清是开关导致的暂停，并告诉他打开开关就会恢复。
   */
  paused?: boolean;
  /** 哪个项目的看板（项目根绝对路径）。 */
  project: string;
  call: RpcCall;
  onOpenThread?: (threadId: string) => void;
  /**
   * 重看新手引导。
   *
   * 可选：引导只在首次自动弹出一次，之后用户想再看只能靠这个入口。做成可选
   * 是因为本组件的绝大多数使用场景（以及既有测试）并不关心引导，传了才渲染
   * 按钮——不传就一个按钮都不多出来，免得平白占掉顶栏空间。
   */
  onOpenGuide?: () => void;
  /**
   * 窄屏（手机）布局。
   *
   * 为 `true` 且板面可用时，整块看板换成单列纵向视图（{@link MobileKanbanView}），
   * 顶部概览条固定在滚动区之外。桌面端完全不经过这条分支：默认 `false` 时渲染
   * 的 DOM 与引入本属性之前逐字节一致。
   */
  isMobile?: boolean;
}) {
  // 暂停时不轮询：进程已被停掉，每秒去问只会白刷连接失败。
  const { payload, displayBoard, syncNotice, retrying, retryNow, refresh } =
    useKanbanBoard({ enabled: enabled && !paused, call, project });

  const cards = useMemo(() => toCards(displayBoard), [displayBoard]);
  const columns = useMemo(() => boardColumns(cards), [cards]);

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

  /**
   * 当前绑定的项目。异步应答回来时用它校验「项目还没被切走」——否则 A 项目的
   * 失败提示会飘到 B 项目的板子上。
   */
  const projectRef = useRef(project);
  projectRef.current = project;

  // 换项目就清掉上一个项目的在途标记与错误条：它们只对旧项目有意义。
  // 「已完成」的展开态也一并收掉：新项目该从折叠态开始，而不是继承上一个项目
  // 的展开动作。
  useEffect(() => {
    setPendingCards({});
    setActionError(null);
    setRecovering(false);
    setDoneExpanded(false);
  }, [project]);

  // 看板开关关掉时也清一遍，避免开关重开后先闪一条旧错误。
  useEffect(() => {
    if (!enabled) {
      setPendingCards({});
      setActionError(null);
      setRecovering(false);
      setDoneExpanded(false);
    }
  }, [enabled]);

  // 已完成卡缩容到不超过折叠上限时，自动归回折叠态，避免后续重新超过上限时
  // 沿用旧的展开状态。
  useEffect(() => {
    if (columns.done.length <= DONE_COLLAPSED_LIMIT) {
      setDoneExpanded(false);
    }
  }, [columns.done.length]);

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
      method: "kanban/mergeRequest" | "kanban/mergeCancel",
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
        if (projectRef.current !== boundProject) return;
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
        if (projectRef.current !== boundProject) return;
        setActionError(errorText(error));
        // 传输层/后端拒绝同样是「板面已经比界面新」：典型是点取消时 daemon
        // 恰好已把这卡拉起来合并（`merge_cancel` 拒绝），此时看板应立刻显示
        // 「合并中」，而不是停在旧的「取消排队」上等下一轮轮询。
        refresh();
      } finally {
        if (projectRef.current === boundProject) {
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
      void runAction(cardId, "request", "kanban/mergeRequest", "无法合并这张卡");
    },
    [runAction],
  );

  const handleMergeCancel = useCallback(
    (cardId: string) => {
      void runAction(cardId, "cancel", "kanban/mergeCancel", "无法取消排队");
    },
    [runAction],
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
        if (projectRef.current !== boundProject) return;
        setActionError(null);
        refresh();
      } catch (error) {
        if (projectRef.current !== boundProject) return;
        setActionError(errorText(error));
        refresh();
      } finally {
        if (projectRef.current === boundProject) setRecovering(false);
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

  if (!enabled) return null;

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
    !paused &&
    reason !== "disabled" &&
    payload !== null &&
    !(
      displayBoard === null &&
      (reason === "starting" ||
        reason === "busy" ||
        reason === "not_added" ||
        payload.state === "unavailable")
    );

  /**
   * 板面上方的两条提示（局部错误条 + 合并异常条）。桌面端与手机端都要显示、
   * 位置都在滚动内容最上面，所以只构造一次由两边共用——避免复制出两份会逐渐
   * 不一致的 DOM。
   */
  const notices = (
    <>
      {actionError !== null && (
        <div
          role="alert"
          className="flex items-start justify-between gap-2 rounded border border-line bg-raised/60 px-2 py-1.5 text-xs text-fg"
        >
          <span className="break-all">{actionError}</span>
          <button
            type="button"
            aria-label="关闭错误提示"
            onClick={() => setActionError(null)}
            className="shrink-0 rounded px-1 text-fg-muted hover:bg-raised hover:text-fg"
          >
            ×
          </button>
        </div>
      )}
      {mergeBlock !== null && (
        <MergeBlockBanner
          block={mergeBlock}
          card={blockedCard}
          recovering={recovering}
          onOpenThread={onOpenThread}
          onRecover={handleMergeRecover}
          isMobile={isMobile}
        />
      )}
    </>
  );

  const renderCardActions = (card: KanbanCard) => {
    const pending = pendingCards[card.id];

    if (card.merging) {
      // 正在合并：只报状态，不给任何操作——这时取消没有语义（不是排队）。
      return (
        <span className="rounded bg-raised px-1.5 py-0.5 text-[11px] text-fg-muted">
          合并中
        </span>
      );
    }

    if (card.state === "merge_queued") {
      return (
        <div className="mt-1 flex items-center justify-between gap-2">
          <span className="truncate rounded bg-raised px-1.5 py-0.5 text-[11px] text-fg-muted">
            {card.mergeQueuePosition != null
              ? `合并队列 #${card.mergeQueuePosition}`
              : "合并排队中"}
          </span>
          <button
            type="button"
            disabled={pending === "cancel"}
            onClick={() => handleMergeCancel(card.id)}
            className="shrink-0 rounded border border-line px-1.5 py-0.5 text-[11px] text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
          >
            {pending === "cancel" ? "取消中…" : "取消排队"}
          </button>
        </div>
      );
    }

    if (card.state === "awaiting_merge") {
      const pendingRequest = pending === "request";
      return (
        <div className="mt-1 flex items-center justify-end">
          <button
            type="button"
            disabled={pendingRequest}
            onClick={() => handleMergeRequest(card.id)}
            className="shrink-0 rounded border border-line px-1.5 py-0.5 text-[11px] text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
          >
            {pendingRequest
              ? "提交中…"
              : mergeBusy
                ? "加入合并队列"
                : "合并"}
          </button>
        </div>
      );
    }

    return null;
  };

  return (
    <section
      aria-label="项目看板"
      className="flex min-h-0 flex-1 flex-col overflow-hidden bg-surface"
    >
      <header className="flex shrink-0 items-baseline justify-between border-b border-line px-4 py-2">
        <h2 className="text-sm font-medium text-fg">看板</h2>
        <span className="flex items-baseline gap-2 text-xs text-fg-muted">
          {/*
            保底态：卡片照常显示，后台状态只在旁边轻描一句。整页清空再重画
            那种闪屏，比多等一秒难看得多。
          */}
          {syncNotice !== null && (
            <span className="text-fg-muted">{SYNC_NOTICE_TEXT[syncNotice]}</span>
          )}
          <span>{cards.length} 张卡</span>
          {onOpenGuide && (
            <button
              type="button"
              onClick={onOpenGuide}
              className="rounded px-1.5 py-0.5 text-xs text-fg-muted hover:bg-raised hover:text-fg"
            >
              使用说明
            </button>
          )}
        </span>
      </header>
      {isMobile && isReadyBoard ? (
        // 手机端：概览条必须固定在滚动区之上（spec §3.1），所以单列视图是
        // `<section>` 的直接 flex 主体，不套外层 `overflow-y-auto p-4`——否则
        // 顶部四格概览会跟着列表一起滚走。
        <MobileKanbanView
          project={project}
          columns={columns}
          pendingCards={pendingCards}
          mergeBusy={mergeBusy}
          doneExpanded={doneExpanded}
          onToggleDoneExpanded={() => setDoneExpanded((prev) => !prev)}
          onOpenThread={onOpenThread}
          onMergeRequest={handleMergeRequest}
          onMergeCancel={handleMergeCancel}
          topNotices={notices}
        />
      ) : (
        <div className="min-h-0 flex-1 overflow-y-auto p-4">
          {paused || reason === "disabled" ? (
            // 暂停优先于一切：开关关着时读到的必然是「连不上」，那条底层错误
            // 会掩盖真正的原因（开关关了），所以这里只讲开关。
            <div className="max-w-prose space-y-1">
              <p className="text-sm text-fg">看板已暂停</p>
              <p className="text-xs text-fg-muted">
                全局开关已关闭，该项目的看板进程已被停掉。卡片数据仍然保留，
                在设置里重新打开开关即可恢复。
              </p>
            </div>
          ) : payload === null ? (
            // 还没读到第一份应答：说「正在读」，不要空白——用户刚点进来。
            <p className="text-xs text-fg-muted">正在读看板…</p>
          ) : displayBoard === null && reason === "starting" ? (
            // 冷启动是正常等待，不是故障：别用「不可用」吓人。
            <div className="max-w-prose space-y-1">
              <p className="text-sm text-fg">正在启动看板服务…</p>
              <p className="text-xs text-fg-muted">
                服务就绪后会自动刷新，通常只需几秒。
              </p>
            </div>
          ) : displayBoard === null && reason === "busy" ? (
            <div className="max-w-prose space-y-1">
              <p className="text-sm text-fg">看板响应较慢</p>
              <p className="text-xs text-fg-muted">
                服务正在处理任务，正在自动重试…
              </p>
            </div>
          ) : displayBoard === null && reason === "not_added" ? (
            <div className="max-w-prose space-y-1">
              <p className="text-sm text-fg">该项目尚未启用看板</p>
              <p className="text-xs text-fg-muted">
                在项目上右键选择「添加看板」即可开始。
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
                  查看看板使用说明
                </button>
              )}
            </div>
          ) : displayBoard === null && payload.state === "unavailable" ? (
            // 真故障（或旧后端没有 reason）：给原因、给动作、给诊断。
            <div className="max-w-prose space-y-2">
              <div className="space-y-1">
                <p className="text-sm text-fg">看板暂时不可用</p>
                <p className="text-xs text-fg-muted">
                  看板进程可能已经退出。可以立即重试，服务就绪后会自动刷新。
                </p>
              </div>
              <button
                type="button"
                onClick={retryNow}
                disabled={retrying}
                className="rounded border border-line px-2 py-1 text-xs text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
              >
                {retrying ? "重试中…" : "立即重试"}
              </button>
              <Diagnostics detail={payload.detail} />
            </div>
          ) : (
            // 读到板面就画四列——空队列也画。四列是看板的固定形状，空态只把
            // 列内换成占位，不让整块区域塌成一行字。
            <div className="space-y-2">
              {notices}
              <div className="grid grid-cols-4 gap-3">
                {COLUMN_ORDER.map((column) => {
                  const allCards = columns[column];
                  // 只有「已完成」列折叠：其余三列是活的队列，越少越好，藏起来
                  // 反而误事。列头计数始终给总数，折叠只影响列表里画几张。
                  const isDone = column === "done";
                  const shownCards = isDone
                    ? visibleDoneCards(allCards, doneExpanded)
                    : allCards;
                  const hiddenCount = isDone
                    ? Math.max(0, allCards.length - DONE_COLLAPSED_LIMIT)
                    : 0;
                  return (
                    <div
                      key={column}
                      className="flex min-h-36 min-w-0 flex-col rounded-md border border-line bg-raised/30 p-2.5"
                    >
                      <div className="mb-2 flex items-baseline justify-between text-xs font-medium text-fg-muted">
                        <span>
                          {COLUMN_TITLES[column]} ({allCards.length})
                        </span>
                      </div>
                      {allCards.length === 0 ? (
                        <p className="py-4 text-center text-xs text-fg-muted">暂无任务</p>
                      ) : (
                        <>
                          <ul className="space-y-1.5">
                            {shownCards.map((card) => (
                              <li
                                key={card.id}
                                className="rounded border border-line bg-surface px-2 py-1.5 text-xs"
                              >
                                {/*
                                  标题单独一个按钮：整张卡外面不能是按钮，否则合并 /
                                  取消排队这些按钮会嵌在里面（非法的 <button> 嵌套）。
                                */}
                                <button
                                  type="button"
                                  disabled={!card.threadId || !onOpenThread}
                                  onClick={() =>
                                    card.threadId && onOpenThread?.(card.threadId)
                                  }
                                  className="w-full truncate text-left text-xs hover:underline disabled:cursor-default disabled:no-underline"
                                  title={card.title}
                                >
                                  {card.title}
                                  {card.stale ? " · 已失联" : ""}
                                </button>
                                {renderCardActions(card)}
                              </li>
                            ))}
                          </ul>
                          {hiddenCount > 0 && (
                            <button
                              type="button"
                              onClick={() => setDoneExpanded((prev) => !prev)}
                              className="mt-2 w-full rounded border border-line px-2 py-1 text-center text-[11px] text-fg-muted hover:bg-raised hover:text-fg"
                            >
                              {doneExpanded ? "收起" : `展开其余 ${hiddenCount} 张`}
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
    </section>
  );
}
