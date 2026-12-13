/**
 * 抽屉里的「依赖关系」区块：前置清单、下游清单、以及可编辑时的增删控件。
 *
 * 为什么单独成组件：整块逻辑自成闭环（候选过滤、检索词、在途提交、就地报错），
 * 与抽屉其余的「展示快照」部分没有共享状态。留在抽屉里会把一个只读面板撑到
 * 七百多行，读一处改动要在十几个无关分支之间来回找。
 *
 * 组件不持有看板数据：`card` 是宿主当轮的快照，`allCards` 只用来回答两件事——
 * 某张前置是否仍在板面上（在才可跳转）、哪些候选会成环（`eligibleDependencyCandidates`
 * 负责判定）。提交走 `onSetDeps`，永远发整份列表：命令是覆盖语义，发增量会把
 * 用户没动过的依赖一起抹掉。
 */

import { useEffect, useRef, useState } from "react";

import { useI18n } from "../lib/i18n";
import {
  type KanbanCard,
  type KanbanDependencyStatus,
  type KanbanStatusTone,
  cardStatusMeta,
  dependencyStateLabel,
  eligibleDependencyCandidates,
} from "../lib/kanbanColumns";

export interface KanbanCardDependencySectionProps {
  /** 当前展示的卡；调用方保证非空。 */
  card: KanbanCard;
  /** 整块板上的卡；用来决定可跳转目标与候选集合。 */
  allCards?: KanbanCard[];
  /** 点击前置/下游行时把抽屉切到那张卡。目标不在 `allCards` 时不会触发。 */
  onSelectCard?: (cardId: string) => void;
  /**
   * 提交依赖整份列表。传了才允许编辑（且只有 `queued` 的实现卡）。
   * 被拒时区块就地展示错误，不吞掉异常。
   */
  onSetDeps?: (cardId: string, dependsOn: string[]) => Promise<void>;
}

/** 语义色只用于状态点与轻描边；色值全部走 `--trace-*` 派生的工具类。 */
function toneDotClass(tone: KanbanStatusTone): string {
  switch (tone) {
    case "success":
      return "bg-trace-success";
    case "warning":
      return "bg-trace-warning";
    case "danger":
      return "bg-trace-danger";
    case "info":
      return "bg-trace-info";
    default:
      return "bg-fg-faint";
  }
}

/** 依赖状态的色点：满足是成功色，异常是红色，等待/未知走中性色。 */
function dependencyTone(status: KanbanDependencyStatus): KanbanStatusTone {
  switch (status) {
    case "satisfied":
      return "success";
    case "failed":
    case "cancelled":
    case "missing":
      return "danger";
    default:
      return "neutral";
  }
}

export function KanbanCardDependencySection({
  card,
  allCards,
  onSelectCard,
  onSetDeps,
}: KanbanCardDependencySectionProps) {
  const { t } = useI18n();
  /** 依赖提交在途：挡住重复点击，并隐藏可能让用户以为没反应的双击。 */
  const [busy, setBusy] = useState(false);
  /** 依赖提交失败的原话：就地展示，不抬成整页错误。 */
  const [error, setError] = useState<string | null>(null);
  /** 候选选择器的检索词。 */
  const [query, setQuery] = useState("");
  /**
   * 上一次提交成功后的依赖列表。
   *
   * `card` 是宿主的轮询快照：提交成功后要等下一次刷新才会变。连点两次
   * 「移除 A」「添加 B」时，第二次若还拿 `card.dependsOn` 拼，就会把刚移除
   * 的 A 又发回去。先在本地记下提交结果，等宿主送来新的 `dependsOn` 再让位
   * 给服务端真值。
   */
  const [draft, setDraft] = useState<string[] | null>(null);
  /**
   * 提交请求的序号。抽屉换卡时本组件不卸载，而在途请求仍属于上一张卡；
   * 序号一变就说明这次提交已经过期，绝不再写 state——否则上一张卡的结果
   * 会落到下一张卡上（草稿串味、错误挂错人、忙碌态被提前清掉）。
   */
  const serialRef = useRef(0);

  // 换卡就清掉忙碌/错误/检索/草稿：上一张卡的失败挂在新卡上，看起来就像
  // 新卡也坏了；上一张卡的草稿更是直接的数据错误。
  useEffect(() => {
    serialRef.current += 1;
    setBusy(false);
    setError(null);
    setQuery("");
    setDraft(null);
  }, [card.id]);

  // 宿主的快照追上来（刷新完成）时丢掉本地草稿，之后一律以服务端为准。
  const serverDepsKey = (card.dependsOn ?? []).join("\u0000");
  useEffect(() => {
    setDraft(null);
  }, [serverDepsKey]);

  /** 当前生效的依赖列表：本地草稿优先，其次宿主快照。 */
  const currentDeps = draft ?? card.dependsOn ?? [];
  const dependencyItems = card.dependencyItems ?? [];
  const dependents = card.dependents ?? [];
  // 只有 `queued` 的实现卡可改：离开队列后服务端会拒绝，界面就不该给控件。
  const canEdit =
    onSetDeps !== undefined &&
    card.state === "queued" &&
    card.kind === "implementation" &&
    !card.merging;
  const hasRelations = dependencyItems.length > 0 || dependents.length > 0;
  // 只读且一条关系都没有时整块隐藏：空的「依赖关系」只是多占一屏。
  if (!hasRelations && !canEdit) return null;

  // 跳转只在目标仍存在于板面时才给：归档 / 已删除的卡没有可切换的对象。
  const boardIds = new Set((allCards ?? []).map((entry) => entry.id));
  const trimmedQuery = query.trim().toLowerCase();
  // 候选必须基于**当前生效**的列表：刚添加的立刻从候选里消失，刚移除的
  // 立刻可再选。用 `card.dependsOn` 会等到下一次轮询才纠正。
  const dependencyCandidates = canEdit
    ? eligibleDependencyCandidates(
        { ...card, dependsOn: currentDeps },
        allCards ?? [],
      ).filter((candidate) => {
        if (trimmedQuery === "") return true;
        return (
          candidate.title.toLowerCase().includes(trimmedQuery) ||
          candidate.id.toLowerCase().includes(trimmedQuery)
        );
      })
    : [];

  /** 提交整份依赖列表；失败时就地展示原话，绝不让异常静默消失。 */
  const submit = async (next: string[]) => {
    if (!onSetDeps || busy) return;
    const serial = serialRef.current;
    setBusy(true);
    setError(null);
    try {
      await onSetDeps(card.id, next);
      if (serial !== serialRef.current) return;
      setDraft(next);
    } catch (failure) {
      if (serial !== serialRef.current) return;
      // 被拒时板面多半已经比界面新：草稿作废，等宿主的刷新结果说话。
      setDraft(null);
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      if (serial === serialRef.current) setBusy(false);
    }
  };

  const errorLine =
    error === null ? null : (
      <p role="alert" className="text-[11px] text-trace-danger">
        {t("kanban.drawer.deps.errorPrefix")}
        {error}
      </p>
    );

  return (
    <section
      role="region"
      aria-label={t("kanban.drawer.section.deps")}
      className="space-y-2"
    >
      <h3 className="text-[11px] font-medium text-fg-muted">
        {t("kanban.drawer.section.deps")}
      </h3>

      {hasRelations ? (
        <>
          {dependencyItems.length > 0 && (
            <div className="space-y-1">
              <h4 className="text-[11px] text-fg-faint">
                {t("kanban.drawer.deps.upstream")}
              </h4>
              {dependencyItems.map((item) => {
                const onBoard = boardIds.has(item.id);
                const label = dependencyStateLabel(item);
                const tone = dependencyTone(item.status);
                const content = (
                  <>
                    <span className="min-w-0 flex-1 truncate text-fg">
                      {item.title || item.id}
                    </span>
                    {item.archived && (
                      <span className="shrink-0 rounded bg-raised px-1.5 py-0.5 text-[10px] text-fg-subtle">
                        {t("kanban.drawer.deps.archived")}
                      </span>
                    )}
                    <span className="inline-flex shrink-0 items-center gap-1 text-[10px] text-fg-muted">
                      <span
                        aria-hidden="true"
                        className={`size-1.5 rounded-full ${toneDotClass(tone)}`}
                      />
                      {label}
                    </span>
                    <span className="shrink-0 font-mono text-[10px] text-fg-faint">
                      {item.id}
                    </span>
                  </>
                );
                return (
                  <div
                    key={item.id}
                    data-dependency-id={item.id}
                    data-dependency-status={item.status}
                    className="flex items-center gap-2 rounded border border-line px-2 py-1 text-[11px]"
                  >
                    {onBoard && onSelectCard ? (
                      <button
                        type="button"
                        onClick={() => onSelectCard(item.id)}
                        aria-label={t("kanban.drawer.deps.jump", {
                          title: item.title || item.id,
                        })}
                        className="-mx-1 flex min-w-0 flex-1 items-center gap-2 rounded px-1 py-0.5 text-left hover:bg-raised"
                      >
                        {content}
                      </button>
                    ) : (
                      <div className="flex min-w-0 flex-1 items-center gap-2">
                        {content}
                      </div>
                    )}
                    {canEdit && (
                      <button
                        type="button"
                        disabled={busy}
                        aria-label={t("kanban.drawer.deps.remove", {
                          title: item.title || item.id,
                        })}
                        onClick={() =>
                          void submit(currentDeps.filter((id) => id !== item.id))
                        }
                        className="shrink-0 rounded px-1.5 py-0.5 text-[11px] text-fg-muted hover:bg-raised hover:text-trace-danger disabled:cursor-default disabled:opacity-60"
                      >
                        ×
                      </button>
                    )}
                  </div>
                );
              })}
            </div>
          )}

          {dependents.length > 0 && (
            <div className="space-y-1">
              <h4 className="text-[11px] text-fg-faint">
                {t("kanban.drawer.deps.downstream")}
              </h4>
              {dependents.map((dependent) => {
                const onBoard = boardIds.has(dependent.id);
                const content = (
                  <>
                    <span className="min-w-0 flex-1 truncate text-fg">
                      {dependent.title || dependent.id}
                    </span>
                    <span className="shrink-0 rounded bg-raised px-1.5 py-0.5 text-[10px] text-fg-muted">
                      {dependencyStateLabel({
                        state: dependent.state,
                        status: "waiting",
                      })}
                    </span>
                    <span className="shrink-0 font-mono text-[10px] text-fg-faint">
                      {dependent.id}
                    </span>
                  </>
                );
                return (
                  <div
                    key={dependent.id}
                    data-dependent-id={dependent.id}
                    className="flex items-center gap-2 rounded border border-line px-2 py-1 text-[11px]"
                  >
                    {onBoard && onSelectCard ? (
                      <button
                        type="button"
                        onClick={() => onSelectCard(dependent.id)}
                        aria-label={t("kanban.drawer.deps.jump", {
                          title: dependent.title || dependent.id,
                        })}
                        className="-mx-1 flex min-w-0 flex-1 items-center gap-2 rounded px-1 py-0.5 text-left hover:bg-raised"
                      >
                        {content}
                      </button>
                    ) : (
                      <div className="flex min-w-0 flex-1 items-center gap-2">
                        {content}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </>
      ) : (
        <p className="text-[11px] text-fg-faint">
          {t("kanban.drawer.deps.none")}
        </p>
      )}

      {canEdit && (
        <div className="space-y-1.5 rounded border border-line bg-raised/40 px-2 py-2">
          {dependencyCandidates.length === 0 && trimmedQuery === "" ? (
            <p className="text-[11px] text-fg-faint">
              {t("kanban.drawer.deps.noCandidate")}
            </p>
          ) : (
            <>
              <p className="text-[11px] font-medium text-fg-muted">
                {t("kanban.drawer.deps.add")}
              </p>
              <label className="block">
                <span className="sr-only">{t("kanban.drawer.deps.search")}</span>
                <input
                  type="search"
                  role="searchbox"
                  aria-label={t("kanban.drawer.deps.search")}
                  placeholder={t("kanban.drawer.deps.searchPlaceholder")}
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                  className="w-full rounded border border-line bg-surface px-2 py-1 text-[11px] text-fg placeholder:text-fg-faint focus:border-line-strong focus:outline-none"
                />
              </label>
              <div className="max-h-32 space-y-0.5 overflow-y-auto">
                {dependencyCandidates.length === 0 ? (
                  <p className="text-[11px] text-fg-faint">
                    {t("kanban.drawer.deps.noCandidate")}
                  </p>
                ) : (
                  dependencyCandidates.map((candidate) => (
                    <button
                      key={candidate.id}
                      type="button"
                      disabled={busy}
                      onClick={() => void submit([...currentDeps, candidate.id])}
                      className="flex w-full items-center gap-2 rounded px-1.5 py-1 text-left text-[11px] text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
                    >
                      <span className="min-w-0 flex-1 truncate">
                        {candidate.title || candidate.id}
                      </span>
                      <span className="shrink-0 rounded bg-raised px-1.5 py-0.5 text-[10px] text-fg-muted">
                        {cardStatusMeta(candidate).label}
                      </span>
                      <span className="shrink-0 font-mono text-[10px] text-fg-faint">
                        {candidate.id}
                      </span>
                    </button>
                  ))
                )}
              </div>
            </>
          )}
          {busy && (
            <p className="text-[11px] text-fg-muted">
              {t("kanban.drawer.deps.saving")}
            </p>
          )}
          {errorLine}
        </div>
      )}

      {/* 只读态下的失败没有控件可改，但仍要让人知道刚才被抓到了。 */}
      {!canEdit && errorLine}
    </section>
  );
}
