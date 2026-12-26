/**
 * 把扁平对话流投影成「回合块」列表，供可折叠执行过程（`collapsible_turn_process`
 * 实验开关）分组渲染。设计见 spec §3.4。
 *
 * 严格的纯函数：不读 DOM、不读时间、不改输入数组（只产出下标），调用方可以拿
 * `items` 的引用直接做 `useMemo` 依赖，函数内部绝不产生任何副作用。
 *
 * 输出是下标而不是条目对象的副本：`ChatView` 的窗口化、高度账本与搜索都按
 * 「绝对下标」工作（`data-item-index`），分组层必须沿用同一坐标系，否则折叠后
 * 下标会整体错位。
 */
import type { Item } from "./protocol";
import type { NoticeItem, ReasoningItem } from "./session";

/**
 * 单个回合的耗时记录（spec §3.3 的 `Session.turnTimings` 值形状）。
 *
 * 这里重新声明一份，而不是从 `session.ts` 导入：
 * - `session.ts` 由并行任务（Task 4）扩展 `TurnTiming`，而本模块（Task 5）的
 *   归组投影本身并不消费耗时——分组只关心 `item.type` 与 `userMessage.id`；
 * - 若这里 `import type { TurnTiming } from "./session"`，本模块的编译就会反向
 *   依赖 Task 4 的合入进度。结构相同的接口在 TypeScript 里可互换赋值，因此
 *   Task 4 落地后 `Session.turnTimings` 的值可以直接传给消费 `TurnTiming` 的
 *   组件（`TurnProcessFold`），TypeScript 结构类型自动对齐。
 */
export interface TurnTiming {
  turnId: string;
  startedAt: number;
  completedAt?: number;
  durationMs?: number;
}

/**
 * 一个可渲染的顶层块。
 *
 * - `standalone`：不属于任何回合的条目（第一个 `userMessage` 之前的前置条目，
 *   或整段 `items` 里没有任何 `userMessage` 时），渲染层按原样平铺。
 * - `turn`：一个完整回合。`userIndex` 是开启本回合的 `userMessage`；`processIndices`
 *   是紧跟其后的可折叠过程项；`finalReportIndex` 是始终可见的最终报告（若有）；
 *   `trailingIndices` 是报告之后的 notice 等尾项；`toolCallCount` 仅统计
 *   `processIndices` 内的工具调用数（折叠区标题的步数副标签）。
 */
export type TranscriptBlock =
  | { kind: "standalone"; index: number }
  | {
      kind: "turn";
      groupKey: string;
      userIndex: number;
      turnId: string | null;
      processIndices: number[];
      finalReportIndex: number | null;
      trailingIndices: number[];
      isActive: boolean;
      toolCallCount: number;
    };

export type TranscriptItem = Item | NoticeItem | ReasoningItem;

export interface GroupTranscriptOptions {
  /** 当前是否有回合在执行中（`Session.turnActive`）。 */
  turnActive: boolean;
  /** 当前活跃回合的服务端 id（`Session.activeTurnId`），用于绑定本地乐观气泡。 */
  activeTurnId: string | null;
}

/** 后端 `opening_user_item` 用 `format!("user-{turn_id}")` 生成用户消息 id。 */
const SERVER_USER_ID_PREFIX = "user-";
/** 本地乐观用户气泡的 id 前缀（`session.ts` 的 `nextLocalId`）。 */
const LOCAL_USER_ID_PREFIX = "local-";

/**
 * 从 `userMessage.id` 提取服务端回合 id。
 *
 * - `user-t9` -> `"t9"`（与后端 `format!("user-{turn_id}")` 精确对齐）；
 * - `local-*` 或其它非服务端 id -> `null`（本地乐观气泡由调用方回退到
 *   `activeTurnId`，且只对最后一个活跃回合）；
 * - `user-`（空后缀）也判为无效，避免把空串当成真实回合 id。
 */
function serverTurnId(item: TranscriptItem): string | null {
  if (item.type !== "userMessage") return null;
  if (!item.id.startsWith(SERVER_USER_ID_PREFIX)) return null;
  const suffix = item.id.slice(SERVER_USER_ID_PREFIX.length);
  return suffix.length > 0 ? suffix : null;
}

function isLocalUserBubble(item: TranscriptItem): boolean {
  return item.type === "userMessage" && item.id.startsWith(LOCAL_USER_ID_PREFIX);
}

type TurnSegment = {
  userIndex: number;
  /** 回合内 `userMessage` 之后的全部条目下标（升序）。 */
  bodyIndices: number[];
};

/**
 * 扫描 `items` 切分回合。
 *
 * 每条 `userMessage`（包括连续插话）都开启一个新的 `TurnSegment`，因此用户的
 * 每条输入都留在原位、永不被折叠；第一个 `userMessage` 之前的下标作为前导
 * `standalone` 返回。
 */
function segmentTurns(items: readonly TranscriptItem[]): {
  leadingIndices: number[];
  segments: TurnSegment[];
} {
  const leadingIndices: number[] = [];
  const segments: TurnSegment[] = [];

  for (let index = 0; index < items.length; index += 1) {
    const item = items[index];
    if (item.type === "userMessage") {
      segments.push({ userIndex: index, bodyIndices: [] });
      continue;
    }
    const current = segments[segments.length - 1];
    if (current === undefined) {
      leadingIndices.push(index);
    } else {
      current.bodyIndices.push(index);
    }
  }

  return { leadingIndices, segments };
}

/**
 * 已完结回合：从末尾向前找最后一条 `agentMessage`，其后的一切（notice 等）
 * 作为 `trailingIndices`，其前的全部条目作为可折叠过程。
 *
 * 简单一问一答（只有一条 `agentMessage` 且没有任何过程项）仍然满足这个规则：
 * `processIndices = []`、`finalReportIndex` 指向那条消息——渲染层据此不画空
 * 折叠区（spec §3.4.2）。没有 `agentMessage`（中断/失败/只有思考）时
 * `finalReportIndex = null`，所有 body 条目进过程区。
 */
function classifySettledTurn(items: readonly TranscriptItem[], segment: TurnSegment) {
  let finalReportIndex: number | null = null;
  for (let offset = segment.bodyIndices.length - 1; offset >= 0; offset -= 1) {
    const index = segment.bodyIndices[offset];
    if (items[index].type === "agentMessage") {
      finalReportIndex = index;
      break;
    }
  }

  if (finalReportIndex === null) {
    return {
      processIndices: [...segment.bodyIndices],
      finalReportIndex: null,
      trailingIndices: [] as number[],
    };
  }

  return {
    processIndices: segment.bodyIndices.filter((index) => index < finalReportIndex),
    finalReportIndex,
    trailingIndices: segment.bodyIndices.filter((index) => index > finalReportIndex),
  };
}

function countToolCalls(items: readonly TranscriptItem[], indices: readonly number[]): number {
  let count = 0;
  for (const index of indices) {
    if (items[index].type === "toolCall") count += 1;
  }
  return count;
}

/**
 * 按 `userMessage` 把扁平 `items` 切成 `TranscriptBlock[]`。
 *
 * 只有最后一个回合才可能是 `isActive`：`turnActive === true` 时，执行尚未结束，
 * 任何 `agentMessage` 都可能只是中间播报，所以全部 body 条目进 `processIndices`、
 * `finalReportIndex = null`。
 *
 * 本地乐观用户气泡（`local-*`）的 `turnId`：若该回合是最后一个回合且 `turnActive`
 * 为真，回退绑定 `activeTurnId`（服务端 `turn/started` 已在回包里下了回合 id，
 * 但用户消息尚未被服务端替换为 `user-<id>`）；否则为 `null`，渲染层自行降级。
 */
export function groupTranscriptByTurn(
  items: readonly TranscriptItem[],
  options: GroupTranscriptOptions,
): TranscriptBlock[] {
  const { leadingIndices, segments } = segmentTurns(items);
  const blocks: TranscriptBlock[] = leadingIndices.map((index) => ({
    kind: "standalone" as const,
    index,
  }));

  const lastSegmentPosition = segments.length - 1;

  for (let position = 0; position < segments.length; position += 1) {
    const segment = segments[position];
    const userItem = items[segment.userIndex];
    const isLast = position === lastSegmentPosition;
    const isActive = isLast && options.turnActive;

    let turnId = serverTurnId(userItem);
    if (turnId === null && isActive && isLocalUserBubble(userItem)) {
      turnId = options.activeTurnId;
    }

    let processIndices: number[];
    let finalReportIndex: number | null;
    let trailingIndices: number[];

    if (isActive) {
      processIndices = [...segment.bodyIndices];
      finalReportIndex = null;
      trailingIndices = [];
    } else {
      ({ processIndices, finalReportIndex, trailingIndices } = classifySettledTurn(
        items,
        segment,
      ));
    }

    blocks.push({
      kind: "turn",
      groupKey: userItem.id,
      userIndex: segment.userIndex,
      turnId,
      processIndices,
      finalReportIndex,
      trailingIndices,
      isActive,
      toolCallCount: countToolCalls(items, processIndices),
    });
  }

  return blocks;
}
