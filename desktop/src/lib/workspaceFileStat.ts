/**
 * 工作区文件存在性的批量探测缓存（`MarkdownText` 的链接/行内代码订阅它）。
 *
 * 每个（threadId, preferredWorktree）各自攒 150ms 内的待测路径，统一发一次
 * `thread/fs/statBatch`（每 64 条分片），结果缓存 30s。订阅按具体路径键隔离，
 * 这样只有该路径的节点会在结果到达时重渲染，流式输出期间不会带着整条消息重解析。
 *
 * 外部 store 约定：`getSnapshot` 在两次通知之间返回同一个对象，供
 * `useSyncExternalStore` 做身份比较。
 */
import type { RpcCall } from "./rpcCall";
import type { ThreadFsStatBatchResult } from "./generated/ThreadFsStatBatchResult";
import type { ThreadFsStatEntry } from "./generated/ThreadFsStatEntry";
import { statThreadPaths } from "./threadFs";

/** 同类待测路径攒批的防抖窗口。 */
export const STAT_BATCH_DEBOUNCE_MS = 150;
/** 探测结果的缓存有效期。 */
export const STAT_CACHE_TTL_MS = 30_000;
/** 单次 `thread/fs/statBatch` 请求的路径上限（与后端一致）。 */
export const STAT_BATCH_MAX_PATHS = 64;

/** 键内部的分隔符；threadId / preferredWorktree / relPath 均不含 NUL。 */
const KEY_SEP = "\u0000";

/** `subscribe` / `getSnapshot` 使用的路径键。 */
export function workspaceFileStatKey(
  threadId: string,
  relPath: string,
  preferredWorktree: string | null,
): string {
  return `${threadId}${KEY_SEP}${preferredWorktree ?? ""}${KEY_SEP}${relPath}`;
}

function threadIdOfKey(key: string): string {
  const index = key.indexOf(KEY_SEP);
  return index === -1 ? key : key.slice(0, index);
}

function relPathOfKey(key: string): string {
  const first = key.indexOf(KEY_SEP);
  if (first === -1) return key;
  const second = key.indexOf(KEY_SEP, first + 1);
  return second === -1 ? key : key.slice(second + 1);
}

export interface WorkspaceFileStatStore {
  /** 订阅某一路径键的变化；返回取消订阅函数。 */
  subscribe(key: string, listener: () => void): () => void;
  /** 读取缓存的探测结果；未探测或已失效时为 `null`。同一版本内返回同一对象。 */
  getSnapshot(
    threadId: string,
    relPath: string,
    preferredWorktree: string | null,
  ): ThreadFsStatEntry | null;
  /** 请求探测（已在缓存有效期或请求在途中的路径会被跳过）。 */
  ensureChecked(threadId: string, relPath: string, preferredWorktree: string | null): void;
  /** 清除某会话所有 `missing` 缓存（保留已命中项），并通知对应订阅者。 */
  invalidateMissing(threadId: string): void;
  /** 把某会话下该路径的所有 worktree 变体标记为 `missing`（文件被删后降级链接）。 */
  markMissing(threadId: string, relPath: string): void;
  /** 停止定时器与后续写入/通知。 */
  dispose(): void;
}

interface CachedEntry {
  entry: ThreadFsStatEntry;
  checkedAt: number;
}

interface PendingBatch {
  threadId: string;
  preferredWorktree: string | null;
  paths: Set<string>;
}

interface PendingKey {
  relPath: string;
  key: string;
}

function batchKeyOf(threadId: string, preferredWorktree: string | null): string {
  return `${threadId}${KEY_SEP}${preferredWorktree ?? ""}`;
}

/** 是否为 JSON-RPC「方法不存在」（老宿主没有 `thread/fs/statBatch`）。 */
function isMethodNotFound(error: unknown): boolean {
  if (typeof error !== "object" || error === null) return false;
  const record = error as { code?: unknown; rpcCode?: unknown };
  return record.code === -32601 || record.rpcCode === -32601;
}

class WorkspaceFileStatStoreImpl implements WorkspaceFileStatStore {
  private readonly call: RpcCall;
  private readonly entries = new Map<string, CachedEntry>();
  private readonly listeners = new Map<string, Set<() => void>>();
  private readonly pending = new Map<string, PendingBatch>();
  private readonly timers = new Map<string, ReturnType<typeof setTimeout>>();
  private readonly inFlight = new Set<string>();
  private unsupported = false;
  private disposed = false;

  constructor(call: RpcCall) {
    this.call = call;
  }

  subscribe(key: string, listener: () => void): () => void {
    let set = this.listeners.get(key);
    if (!set) {
      set = new Set();
      this.listeners.set(key, set);
    }
    set.add(listener);
    return () => {
      const current = this.listeners.get(key);
      if (!current) return;
      current.delete(listener);
      if (current.size === 0) this.listeners.delete(key);
    };
  }

  getSnapshot(
    threadId: string,
    relPath: string,
    preferredWorktree: string | null,
  ): ThreadFsStatEntry | null {
    return this.entries.get(workspaceFileStatKey(threadId, relPath, preferredWorktree))?.entry ?? null;
  }

  ensureChecked(threadId: string, relPath: string, preferredWorktree: string | null): void {
    if (this.disposed || this.unsupported) return;
    const key = workspaceFileStatKey(threadId, relPath, preferredWorktree);
    const cached = this.entries.get(key);
    if (cached && Date.now() - cached.checkedAt < STAT_CACHE_TTL_MS) return;
    if (this.inFlight.has(key)) return;

    const batchKey = batchKeyOf(threadId, preferredWorktree);
    let batch = this.pending.get(batchKey);
    if (!batch) {
      batch = { threadId, preferredWorktree, paths: new Set() };
      this.pending.set(batchKey, batch);
    }
    if (batch.paths.has(relPath)) return;
    batch.paths.add(relPath);

    if (!this.timers.has(batchKey)) {
      const timer = setTimeout(() => {
        this.timers.delete(batchKey);
        void this.flush(batchKey);
      }, STAT_BATCH_DEBOUNCE_MS);
      this.timers.set(batchKey, timer);
    }
  }

  invalidateMissing(threadId: string): void {
    const cleared: string[] = [];
    for (const [key, cached] of this.entries) {
      if (cached.entry.kind === "missing" && threadIdOfKey(key) === threadId) {
        cleared.push(key);
      }
    }
    for (const key of cleared) {
      this.entries.delete(key);
      this.notify(key);
    }
  }

  markMissing(threadId: string, relPath: string): void {
    const checkedAt = Date.now();
    const notified: string[] = [];
    for (const [key, cached] of this.entries) {
      if (threadIdOfKey(key) !== threadId) continue;
      // 打开 worktree 重映射链接时，文件标签拿到的是 `resolvedPath`（如
      // `.worktrees/feat-a/docs/spec.md`），而缓存键按解析后的 `relPath` 建；
      // 两者任一命中都要把该缓存降级为 `missing`。
      if (relPathOfKey(key) !== relPath && cached.entry.resolvedPath !== relPath) continue;
      this.entries.set(key, {
        entry: { path: relPathOfKey(key), kind: "missing" },
        checkedAt,
      });
      notified.push(key);
    }
    for (const key of notified) this.notify(key);
  }

  dispose(): void {
    this.disposed = true;
    for (const timer of this.timers.values()) clearTimeout(timer);
    this.timers.clear();
    this.pending.clear();
    this.inFlight.clear();
    this.listeners.clear();
  }

  private async flush(batchKey: string): Promise<void> {
    const batch = this.pending.get(batchKey);
    if (!batch) return;
    this.pending.delete(batchKey);
    if (this.disposed || this.unsupported) return;

    const toCheck: PendingKey[] = [];
    for (const relPath of batch.paths) {
      const key = workspaceFileStatKey(batch.threadId, relPath, batch.preferredWorktree);
      if (!this.inFlight.has(key)) toCheck.push({ relPath, key });
    }
    if (toCheck.length === 0) return;
    for (const { key } of toCheck) this.inFlight.add(key);

    try {
      for (let offset = 0; offset < toCheck.length; offset += STAT_BATCH_MAX_PATHS) {
        const chunk = toCheck.slice(offset, offset + STAT_BATCH_MAX_PATHS);
        let result: ThreadFsStatBatchResult;
        try {
          result = await statThreadPaths(
            this.call,
            batch.threadId,
            chunk.map((item) => item.relPath),
            batch.preferredWorktree,
          );
        } catch (error) {
          if (isMethodNotFound(error)) {
            this.unsupported = true;
            return;
          }
          // 瞬时错误：不写缓存、不弹错，等下一次 ensureChecked 重试。
          continue;
        }
        if (this.disposed || this.unsupported) return;
        this.applyResult(chunk, result);
      }
    } finally {
      for (const { key } of toCheck) this.inFlight.delete(key);
    }
  }

  private applyResult(chunk: PendingKey[], result: ThreadFsStatBatchResult): void {
    const byPath = new Map<string, ThreadFsStatEntry>();
    for (const entry of result.entries) byPath.set(entry.path, entry);
    const checkedAt = Date.now();
    for (const { relPath, key } of chunk) {
      const found = byPath.get(relPath);
      const entry: ThreadFsStatEntry = found
        ? { ...found, path: relPath }
        : { path: relPath, kind: "missing" };
      this.entries.set(key, { entry, checkedAt });
      this.notify(key);
    }
  }

  private notify(key: string): void {
    const set = this.listeners.get(key);
    if (!set) return;
    for (const listener of [...set]) {
      listener();
    }
  }
}

/** 建一个绑定到当前 RPC 连接的存在性缓存。 */
export function createWorkspaceFileStatStore(call: RpcCall): WorkspaceFileStatStore {
  return new WorkspaceFileStatStoreImpl(call);
}
