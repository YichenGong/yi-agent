import type { Item } from "./generated/Item";
import type { NoticeItem, ReasoningItem } from "./session";
import type { TurnTiming } from "./turnProcessGroup";

const SERVER_USER_ID_PREFIX = "user-";
const DEFAULT_MAX_PREVIEW_CHARS = 60;

export interface TurnMilestone {
  /** 用户消息的 item.id（服务端为 `user-<turnId>`，本地乐观气泡为 `local-*`） */
  id: string;
  /** 在 `session.items` 中的绝对下标，供窗口聚焦 / `requestFocus` 跳转 */
  index: number;
  /** 1-based 轮次序号（仅按已加载的 `userMessage` 顺序递增） */
  ordinal: number;
  /** 折叠换行并截断后的单行预览；空文本或纯附件/图片消息时为空字符串（组件负责 i18n 回退文案） */
  preview: string;
  /** 派生的后端 turnId；无法关联时为 null */
  turnId: string | null;
  /** 来自 `turnTimings` 的开始时间戳（ms）；缺失时为 null（绝不伪造） */
  startedAt: number | null;
  /** 来自 `turnTimings` 的已完成耗时（ms）；缺失时为 null（绝不伪造） */
  durationMs: number | null;
  /** 是否为当前已加载列表中的最后一条用户消息（上一次交互） */
  isLatest: boolean;
}

export interface ExtractTurnMilestonesOptions {
  turnTimings?: ReadonlyMap<string, TurnTiming>;
  activeTurnId?: string | null;
  maxPreviewChars?: number;
}

function cleanPreview(text: string, maxChars: number): string {
  const collapsed = text.replace(/\s+/g, " ").trim();
  if (collapsed.length === 0) return "";
  if (maxChars <= 0) return "";
  if (collapsed.length <= maxChars) return collapsed;
  return `${collapsed.slice(0, Math.max(1, maxChars - 1))}…`;
}

/**
 * 与 `turnProcessGroup.ts` 的 `serverTurnId` 保持同一规则：
 * - `user-<turnId>` → `<turnId>`（空后缀视为无效）；
 * - 其余（`local-*` 等）仅在最后一条且存在 `activeTurnId` 时回退，否则为 null。
 */
function resolveTurnId(
  id: string,
  isLast: boolean,
  activeTurnId: string | null | undefined,
): string | null {
  if (id.startsWith(SERVER_USER_ID_PREFIX) && id.length > SERVER_USER_ID_PREFIX.length) {
    return id.slice(SERVER_USER_ID_PREFIX.length);
  }
  if (isLast && activeTurnId) {
    return activeTurnId;
  }
  return null;
}

function resolveDurationMs(timing: TurnTiming | null): number | null {
  if (timing === null) return null;
  if (timing.durationMs != null) return timing.durationMs;
  if (timing.startedAt != null && timing.completedAt != null) {
    return Math.max(0, timing.completedAt - timing.startedAt);
  }
  return null;
}

/**
 * 从 `session.items` 派生 Turn Milestone 列表（纯函数）。
 *
 * 严格只读 `turnTimings`，缺失的时间戳 / 耗时保持 `null`，绝不伪造。
 *
 * React 依赖契约（调用方 `useMemo` 必须显式依赖，因 `Session.items` 原地变异）：
 * `[items, items.length, structuralVersion, textVersion, turnTimings, activeTurnId]`。
 */
export function extractTurnMilestones(
  items: ReadonlyArray<Item | NoticeItem | ReasoningItem>,
  options: ExtractTurnMilestonesOptions = {},
): TurnMilestone[] {
  const {
    turnTimings,
    activeTurnId,
    maxPreviewChars = DEFAULT_MAX_PREVIEW_CHARS,
  } = options;

  const userIndices: number[] = [];
  for (let i = 0; i < items.length; i++) {
    if (items[i].type === "userMessage") {
      userIndices.push(i);
    }
  }
  if (userIndices.length === 0) return [];

  const lastPos = userIndices.length - 1;
  return userIndices.map((itemIndex, pos) => {
    const item = items[itemIndex] as Extract<Item, { type: "userMessage" }>;
    const isLatest = pos === lastPos;
    const turnId = resolveTurnId(item.id, isLatest, activeTurnId);
    const timing = turnId !== null ? (turnTimings?.get(turnId) ?? null) : null;

    return {
      id: item.id,
      index: itemIndex,
      ordinal: pos + 1,
      preview: cleanPreview(item.text, maxPreviewChars),
      turnId,
      startedAt: timing?.startedAt ?? null,
      durationMs: resolveDurationMs(timing),
      isLatest,
    };
  });
}

/**
 * 收起态轨道刻度抽样：轮次超过 `maxTicks` 时按等距抽样，并强制保留第 0 项、
 * 当前活跃项（若在有效内部范围内）与最后一项，返回严格递增且长度 <= `maxTicks` 的下标列表。
 */
export function sampleRailIndices(
  total: number,
  maxTicks: number,
  activeOrdinalIndex: number | null,
): number[] {
  if (total <= 0 || maxTicks <= 0) return [];
  if (maxTicks === 1) return [total - 1];
  if (total <= maxTicks) {
    return Array.from({ length: total }, (_, i) => i);
  }
  if (maxTicks === 2) return [0, total - 1];

  const picked = new Set<number>([0, total - 1]);
  if (
    activeOrdinalIndex !== null &&
    Number.isInteger(activeOrdinalIndex) &&
    activeOrdinalIndex > 0 &&
    activeOrdinalIndex < total - 1
  ) {
    picked.add(activeOrdinalIndex);
  }

  const remaining = maxTicks - picked.size;
  for (let k = 1; k <= remaining; k++) {
    const ideal = Math.round((k * (total - 1)) / (remaining + 1));
    let candidate = ideal;
    while (candidate > 0 && candidate < total - 1 && picked.has(candidate)) {
      candidate += 1;
    }
    if (candidate <= 0 || candidate >= total - 1) {
      candidate = ideal;
      while (candidate > 0 && candidate < total - 1 && picked.has(candidate)) {
        candidate -= 1;
      }
    }
    if (candidate > 0 && candidate < total - 1 && !picked.has(candidate)) {
      picked.add(candidate);
    }
  }

  return Array.from(picked).sort((a, b) => a - b);
}
