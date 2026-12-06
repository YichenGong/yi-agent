/**
 * 主对话旁的子 agent 列。
 *
 * 两种形态，共用同一份树渲染：
 * - **嵌进右栏**（`embedded`）：`ThreadDetailPanel` 的「子 agent」Tab 内容，外框
 *   与页眉（Tab 条）由面板提供，这里只出汇总条 + 列表；
 * - **独立一列**：自带 `aside` 外框与标题栏。此形态保留给仍需要独立列的场景。
 *
 * 无论哪种，点一行都回调 `onOpen(taskId)` 进入轨迹详情。
 *
 * 三条克制：
 * - **状态只从共享表读**（`subagentState`），不在这里再写一份 switch：本地 switch
 *   一旦落后，侧栏就会给 `blocked` 配灰色、给 `cancelled` 配红色，和详情页对不上；
 * - **没有元数据就显示 ID**。生产上 `objective` 常为 null，编一个「目标」是用户
 *   无法验证的谎；uuid 读不动，所以缩到前八位，完整值留在 `aria-label` 里；
 * - **颜色不是唯一信号**。状态文案始终进副行或无障碍名——只靠色相区分，色弱用户
 *   与「深色主题里 warning 和 danger 都偏暖」都会失读。
 */
import { type Ref, useState } from "react";
import { formatCompact } from "../lib/compactNumber";
import { useI18n } from "../lib/i18n";
import { buildSubagentTree, type SubagentTreeNode } from "../lib/subagentTree";
import {
  formatSubagentModel,
  formatSubagentRoleLabel,
  shortTaskId,
  subagentState,
  totalTokens,
  type SubagentRow,
} from "../lib/subagents";
import { SubagentStatusIcon } from "./SubagentStatusIcon";

/** 每层缩进的宽度：引导线之间的水平距离。 */
const INDENT_PX = 14;

/**
 * 一行自己的 token 用量（input + output）。
 *
 * `usage` 是 `SubagentRow` 的必填字段，但托盘数据可能来自更旧的来源（老 daemon
 * 不回该字段、或浏览器夹具手工构造行）：缺了就按「没有用量」处理，不在渲染里炸。
 */
function rowTokens(row: SubagentRow): number {
  return totalTokens(row.usage ?? { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 });
}

/**
 * 该行是否用「已结束、一切正常」的弱化标题色。
 *
 * 只有成功终态才弱化：`cancelled` 虽然是终态，但它是被打断，不该看起来像正常收尾。
 */
function isQuietCompletion(state: string): boolean {
  return subagentState(state).tone === "success";
}

/**
 * 这一行的副行该说些什么（spec §4.2）。
 *
 * - `running`：最新步骤就是「在干什么」，环已经说明它在跑，不再重复「运行中」；
 *   没有步骤时才退回状态词。
 * - 正常完成：不解释，`已完成` 只是把对勾念一遍；`completed_no_changes` 例外，
 *   「无变更」是用户需要知道的结果。
 * - 其余（等待、排队、暂停、阻塞、未知）：状态词必须可见，颜色不是唯一信号；
 *   等待类若带着旧步骤，一并附上，用「·」分隔。
 */
function sublineFor(row: SubagentRow): string[] {
  const parts = stateParts(row);
  // 实际解析出的模型名接在状态/步骤之后：用户要能看出这一路真的跑在哪个模型上。
  // 只在非空时追加，避免出现悬空的「·」。
  const model = formatSubagentModel(row.model);
  if (model !== null) parts.push(model);
  return parts;
}

/** 状态相关的副行内容（不含模型名），按 spec §4.2 的规则生成。 */
function stateParts(row: SubagentRow): string[] {
  const state = subagentState(row.state);
  // 终态与暂停都不展示旧步骤：一个旅程已结束，一个停下来了，继续写「正在跑测试」
  // 会让人以为它还在动。
  const step = !row.finished && row.state !== "paused" ? row.lastStep : null;

  if (row.state === "running") return step === null ? [state.label] : [step];
  if (state.tone === "success") return row.state === "completed_no_changes" ? [state.label] : [];
  return step === null ? [state.label] : [state.label, step];
}

/** 一条引导线的列位置（列 0 在缩进区最左侧）。 */
function columnX(level: number): number {
  return level * INDENT_PX + INDENT_PX / 2;
}

/**
 * 拐角的横线高度：对齐状态图标的竖直中心。
 *
 * 行本身高度是可变的（副行有没有内容差别很大），所以横线不能按百分比放在
 * 行中间——那样图标在上一行、线在下一行。图标恒为 12px、行上内边距 6px、图标
 * 自身再下移 2px，于是中心落在 6 + 2 + 6 = 14px 处；引导线区块从内边距之内开始，
 * 减去 6px 就是 8px。
 */
const ELBOW_Y = 8;

/**
 * 横线跨过「引导线列 → 图标」之间的 `gap-2`（8px），让引导线真正接上图标。
 *
 * 不接上时引导线是悬在文字左边的一小撇，读起来像装饰而不是「这行属于上面那行」。
 */
const ARM_GAP_PX = 8;

/**
 * 缩进区的引导线：祖先列的延续线 + 本行的 ├─ / └─ 拐角。
 *
 * 列 0 对应 `visualDepth` 最外侧，本行的拐角画在列 `visualDepth - 1`。
 * 祖先列 k（0..visualDepth-2）的延续标记来自 `ancestorGuides[k + 1]`——树构建器
 * 的数组是「列 k-1 是否有后续兄弟」，下标 0 记录的是根层（根行不画列）。错位读会
 * 在本行拐角所在的列上再压一条通高竖线，于是 ├ 变成下面多出一截的假 ├。
 */
function TreeGuides({ node }: { node: SubagentTreeNode }) {
  const ownLevel = node.visualDepth - 1;
  if (ownLevel < 0) return null;
  const own = columnX(ownLevel);
  const ancestorColumns = node.ancestorGuides.slice(1, node.visualDepth);
  return (
    <span
      aria-hidden="true"
      className="relative shrink-0 self-stretch"
      style={{ width: node.visualDepth * INDENT_PX }}
    >
      {ancestorColumns.map((guide, index) =>
        // 该列下面还有叔伯兄弟，竖线继续穿过去；否则该列到此为止。
        guide ? (
          <span
            key={index}
            data-guide="ancestor"
            className="absolute top-0 bottom-0 w-px bg-line"
            style={{ left: columnX(index) }}
          />
        ) : null,
      )}
      {/* 本行自己的拐角：末位兄弟只连到中线（└），否则竖线贯通（├）。 */}
      <span
        data-guide="elbow"
        className="absolute w-px bg-line"
        style={{ left: own, top: 0, bottom: node.isLastSibling ? undefined : 0, height: node.isLastSibling ? ELBOW_Y : undefined }}
      />
      <span
        data-guide="arm"
        className="absolute h-px bg-line"
        style={{ left: own, top: ELBOW_Y, width: INDENT_PX / 2 + ARM_GAP_PX }}
      />
    </span>
  );
}

/** 一行：状态图标 + 标题 + 用量 + 悬停箭头。 */
function TreeRow({
  node,
  selected,
  onOpen,
  rowRef,
}: {
  node: SubagentTreeNode;
  selected: boolean;
  onOpen: (taskId: string) => void;
  rowRef?: (taskId: string, node: HTMLButtonElement | null) => void;
}) {
  const { t } = useI18n();
  const { row, depth } = node;
  const state = subagentState(row.state);
  const tokens = rowTokens(row);
  const sublineParts = sublineFor(row);
  const roleLabel = formatSubagentRoleLabel(row.subagentRole);

  return (
    <li className="min-w-0">
      <button
        type="button"
        ref={(node) => rowRef?.(row.taskId, node)}
        onClick={() => onOpen(row.taskId)}
        aria-current={selected ? "true" : undefined}
        // 完整 taskId 与状态词恒在无障碍名里：屏幕外也要能分辨「哪一个、什么状态」。
        // 角色同理——徽标是颜色+边框信号，不写进名字的话读屏用户完全感知不到。
        aria-label={t("subagent.rail.rowAria", {
          taskId: row.taskId,
          state: state.label,
          role: roleLabel !== null ? `·${roleLabel}` : "",
        })}
        data-depth={depth}
        className={`group flex w-full min-w-0 items-start gap-2 border-l-2 py-1.5 pr-2 text-left transition-colors hover:bg-panel focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle ${
          selected ? "border-fg bg-raised" : "border-transparent"
        }`}
      >
        <TreeGuides node={node} />
        <span className="mt-0.5 flex shrink-0">
          <SubagentStatusIcon state={row.state} />
        </span>
        <span className="min-w-0 flex-1">
          <span className="flex min-w-0 items-start gap-1.5">
            {depth > 3 ? (
              // 缩进到三层就停；从第四层（L5）起靠角标说清自己在第几层。
              // spec §4.2 的 `depth > 3` 就是这条界：L4 恰好还能靠缩进看懂，
              // 再往右缩会挤掉标题。
              //
              // `items-start` + `leading-5`：标题是 `text-sm` / 行高 20px 的
              // `line-clamp-2`，折成两行时整块高 40px。居中对齐会把角标放到两行
              // 之间的空白里；把角标行高也定成 20px 再顶端对齐，它才落在第一行。
              <span
                aria-hidden="true"
                className="shrink-0 font-mono text-[10px] leading-5 text-fg-faint"
              >
                {`L${depth + 1}`}
              </span>
            ) : null}
            <span
              className={`line-clamp-2 min-w-0 break-words text-sm ${
                isQuietCompletion(row.state) ? "text-fg-muted" : "text-fg"
              }`}
            >
              {row.objective ?? shortTaskId(row.taskId)}
            </span>
            {roleLabel !== null ? (
              // 角色角标与标题同排：它说明「这一路为何跑在这个模型上」。
              // 没有角色时整个节点不渲染，不留空壳与悬空间隔。
              <span
                data-subagent-role=""
                className="shrink-0 rounded border border-line px-1 text-[10px] leading-5 text-fg-subtle"
              >
                {roleLabel}
              </span>
            ) : null}
          </span>
          {sublineParts.length > 0 ? (
            <span className="mt-0.5 block truncate text-xs text-fg-subtle">
              {sublineParts.map((part, index) => (
                // 拆成独立节点而不是拼一个长串：状态词与步骤各自可读，
                // 「运行中」「等待授权」也不会被拼成整句而挑不出来。
                <span key={`${index}-${part}`}>
                  {index > 0 ? " · " : null}
                  {part}
                </span>
              ))}
            </span>
          ) : null}
        </span>
        <span className="flex shrink-0 items-center gap-1 self-start pt-0.5">
          {tokens > 0 && (
            <span className="font-mono text-[11px] tabular-nums text-fg-subtle">{formatCompact(tokens)}</span>
          )}
          {/* 悬停显现；键盘聚焦时也要显现，否则 Tab 过来只有一行没反馈的标题。 */}
          <span
            aria-hidden="true"
            className="text-xs text-fg-faint opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100"
          >
            ›
          </span>
        </span>
      </button>
    </li>
  );
}

/** 空态：一条委派线索都没有时，说明这里会长出什么。 */
function EmptyState() {
  const { t } = useI18n();
  return (
    <div className="flex flex-col items-center justify-center gap-1.5 px-6 py-10 text-center">
      <svg
        aria-hidden="true"
        width="18"
        height="18"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        className="text-fg-faint"
      >
        <path d="M4 2.5v4.2c0 1.1.9 2 2 2h6" />
        <path d="M4 2.5v11" />
        <path d="M9.6 6.6 11.8 8.7 9.6 10.8" />
      </svg>
      <p className="text-sm text-fg-subtle">{t("subagent.rail.empty")}</p>
      <p className="text-xs text-fg-faint">{t("subagent.rail.emptyHint")}</p>
    </div>
  );
}

export function SubagentRail({
  rows,
  onOpen,
  onCollapse,
  selectedTaskId,
  embedded = false,
  headingRef,
  rowRef,
}: {
  rows: SubagentRow[];
  onOpen: (taskId: string) => void;
  onCollapse?: () => void;
  /** The row the user has opened, highlighted so the rail shows the choice. */
  selectedTaskId?: string | null;
  /** 嵌入右栏时不再自带 `aside` 外框与标题栏（面板已提供）。 */
  embedded?: boolean;
  /** 面板的标题节点，返回焦点时用。 */
  headingRef?: Ref<HTMLHeadingElement>;
  /** 每一行自己的节点，离开详情时把焦点还给点开它的那一行。 */
  rowRef?: (taskId: string, node: HTMLButtonElement | null) => void;
}) {
  const { t } = useI18n();
  const [filter, setFilter] = useState<"all" | "active">("all");

  const activeRows = rows.filter((row) => subagentState(row.state).active);
  const activeCount = activeRows.length;

  // 筛选只对「进行中」有意义：活跃数归零时自动退回全部，用户不会对着一个永远
  // 空着的列表——派生而不是 effect 同步，就不会有「先渲染空列表再回退」的一帧。
  const effectiveFilter = activeCount > 0 ? filter : "all";
  const nodes =
    effectiveFilter === "active"
      ? // 按活跃行直接建树：筛掉父节点后缩进与引导线必须跟着重算，否则会留下悬空的竖线。
        buildSubagentTree(activeRows)
      : buildSubagentTree(rows);

  const totalUsage = rows.reduce((sum, row) => sum + rowTokens(row), 0);

  const list = (
    <div
      className="flex min-h-0 flex-1 flex-col"
      {...(embedded ? { "data-embedded": "" } : {})}
    >
      {rows.length > 0 ? (
        <div className="flex items-center justify-between gap-2 px-3 py-1.5 text-xs">
          <div className="flex items-center gap-1">
            <button
              type="button"
              aria-pressed={effectiveFilter === "all"}
              onClick={() => setFilter("all")}
              className={`rounded px-1.5 py-0.5 tabular-nums focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle ${
                effectiveFilter === "all" ? "bg-raised text-fg" : "text-fg-muted hover:text-fg"
              }`}
            >
              {t("subagent.rail.filterAll", { count: rows.length })}
            </button>
            {activeCount > 0 && (
              <button
                type="button"
                aria-pressed={effectiveFilter === "active"}
                onClick={() => setFilter("active")}
                className={`rounded px-1.5 py-0.5 tabular-nums focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle ${
                  effectiveFilter === "active" ? "bg-raised text-fg" : "text-fg-muted hover:text-fg"
                }`}
              >
                {t("subagent.rail.filterActive", { count: activeCount })}
              </button>
            )}
          </div>
          {totalUsage > 0 && (
            <span className="shrink-0 font-mono text-[11px] tabular-nums text-fg-faint">
              {t("subagent.rail.total", { usage: formatCompact(totalUsage) })}
            </span>
          )}
        </div>
      ) : null}

      <div className="min-h-0 flex-1 overflow-y-auto pb-3">
        {rows.length === 0 ? (
          <EmptyState />
        ) : (
          <ul className="min-w-0">
            {nodes.map((node) => (
              <TreeRow
                key={node.row.taskId}
                node={node}
                selected={selectedTaskId === node.row.taskId}
                onOpen={onOpen}
                rowRef={rowRef}
              />
            ))}
          </ul>
        )}
      </div>
    </div>
  );

  if (embedded) return list;

  return (
    <aside
      aria-label={t("subagent.rail.asideAria")}
      className="flex w-72 min-w-0 shrink-0 flex-col border-l border-line bg-raised"
    >
      <div className="flex items-center justify-between gap-2 px-3 py-2">
        <h2 ref={headingRef} tabIndex={-1} className="truncate text-xs font-medium tracking-wide text-fg-muted">
          {t("subagent.rail.heading")}
        </h2>
        {onCollapse && (
          <button
            type="button"
            aria-label={t("subagent.rail.collapseAria")}
            className="shrink-0 text-xs text-fg-subtle hover:text-fg-muted"
            onClick={onCollapse}
          >
            {t("subagent.rail.collapse")}
          </button>
        )}
      </div>
      {list}
    </aside>
  );
}
