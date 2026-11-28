/**
 * 内容缓存元数据的**同步**镜像（`localStorage`）。
 *
 * 为什么需要它：`resumeHints` 必须在首次 `initialize` 的同一拍就带上完整清单，
 * 而 `cacheMetaRef` 是挂载后异步遍历 IndexedDB 才填满的内存镜像。建连稍快，
 * `buildResumeHints()` 就返回空数组，服务端于是回空 `syncPlan`，客户端退化为
 * 全量 `thread/resume`，缓存快路径（`none` + 静默补尾）失效。
 *
 * 体积：最多 20 条、每条约 120B，整体约 2.4KB，同步读写 < 0.5ms。
 *
 * 容错：任何损坏 / 私密模式异常都静默降级为空数组——索引丢了只是退回异步 IDB
 * 扫描，绝不能因为一份缓存元数据把启动挡住。
 */
import type { ContentEntry } from "./contentStore";
import type { StorageLike } from "./remoteConfig";

export const CONTENT_META_INDEX_KEY = "yi-agent.contentMetaIndex";
export const DESKTOP_CONTENT_META_INDEX_KEY = "yi-agent.desktop.contentMetaIndex";
export const CONTENT_META_INDEX_VERSION = 1;
export const CONTENT_META_INDEX_MAX_ENTRIES = 20;

export interface ContentMetaItem {
  threadId: string;
  savedAt: number;
  lastServerItemId: string | null;
  trimmed: boolean;
  contentEpoch: number | null;
}

interface StoredMetaIndex {
  version: number;
  entries: ContentMetaItem[];
}

/**
 * 手机/远端缓存与桌面本地缓存用两个键。
 *
 * 内容缓存本身就是两套（`createIndexedDbStore({desktop})` 用两个库），元数据
 * 镜像必须同口径：混在一个键里，桌面端与远端会互相覆盖对方的 hints。
 */
export function contentMetaKeyFor(desktop: boolean): string {
  return desktop ? DESKTOP_CONTENT_META_INDEX_KEY : CONTENT_META_INDEX_KEY;
}

/** 只投影 hints 真正需要的字段：`items`/`bytes` 不进 `localStorage`。 */
export function toContentMetaItem(
  entry: Pick<ContentEntry, "threadId" | "savedAt" | "lastServerItemId" | "trimmed" | "contentEpoch">,
): ContentMetaItem {
  return {
    threadId: entry.threadId,
    savedAt: entry.savedAt,
    lastServerItemId: entry.lastServerItemId ?? null,
    trimmed: entry.trimmed === true,
    contentEpoch:
      typeof entry.contentEpoch === "number" && Number.isFinite(entry.contentEpoch)
        ? entry.contentEpoch
        : null,
  };
}

function defaultStorage(): StorageLike | undefined {
  return globalThis.localStorage as StorageLike | undefined;
}

/**
 * 严格校验并归一化。逐条丢弃非法项而不是整份作废：一条坏记录不该让另外 19 条
 * 有效缓存一起失效。
 */
export function parseContentMetaIndex(raw: string | null): ContentMetaItem[] {
  if (!raw) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return [];
  }
  if (typeof parsed !== "object" || parsed === null) return [];
  // 读进来的是**不可信**数据：按未知形状校验，校验通过才收。
  const obj = parsed as { version?: unknown; entries?: unknown };
  if (obj.version !== CONTENT_META_INDEX_VERSION || !Array.isArray(obj.entries)) return [];
  const out: ContentMetaItem[] = [];
  for (const item of obj.entries as unknown[]) {
    if (typeof item !== "object" || item === null) continue;
    const rec = item as Record<string, unknown>;
    if (typeof rec.threadId !== "string" || rec.threadId.length === 0) continue;
    if (typeof rec.savedAt !== "number" || !Number.isFinite(rec.savedAt)) continue;
    out.push({
      threadId: rec.threadId,
      savedAt: rec.savedAt,
      lastServerItemId: typeof rec.lastServerItemId === "string" ? rec.lastServerItemId : null,
      trimmed: rec.trimmed === true,
      contentEpoch:
        typeof rec.contentEpoch === "number" && Number.isFinite(rec.contentEpoch)
          ? rec.contentEpoch
          : null,
    });
  }
  return out
    .sort((a, b) => b.savedAt - a.savedAt)
    .slice(0, CONTENT_META_INDEX_MAX_ENTRIES);
}

export function readContentMetaIndex(
  storage: StorageLike | undefined = defaultStorage(),
  key: string = CONTENT_META_INDEX_KEY,
): ContentMetaItem[] {
  if (!storage) return [];
  try {
    return parseContentMetaIndex(storage.getItem(key));
  } catch {
    return [];
  }
}

export function writeContentMetaIndex(
  storage: StorageLike | undefined,
  entries: Iterable<ContentMetaItem>,
  key: string = CONTENT_META_INDEX_KEY,
): void {
  if (!storage) return;
  const normalized = [...entries]
    .sort((a, b) => b.savedAt - a.savedAt)
    .slice(0, CONTENT_META_INDEX_MAX_ENTRIES);
  const payload: StoredMetaIndex = {
    version: CONTENT_META_INDEX_VERSION,
    entries: normalized,
  };
  try {
    storage.setItem(key, JSON.stringify(payload));
  } catch {
    // Quota / private mode: losing the index only degrades to async IDB scan.
  }
}

export function removeContentMetaIndex(
  storage: StorageLike | undefined = defaultStorage(),
  key: string = CONTENT_META_INDEX_KEY,
): void {
  if (!storage) return;
  try {
    storage.removeItem(key);
  } catch {
    // Ignore storage errors.
  }
}
