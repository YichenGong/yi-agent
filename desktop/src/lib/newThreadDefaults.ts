/**
 * 新建会话的默认配置记忆（按环境槽位隔离）。
 *
 * 存储在 `localStorage` 的 `yi-agent.newThreadDefaults:<slot>` 键下：本机槽位是
 * `local`，远端槽位是对应 profile id。存储只是缓存，**从不抛**；坏 JSON 或非法
 * 字段一律丢弃、当作未记住（与 `selectedThread.ts` 同一契约）。
 */
import type { StorageLike } from "./remoteConfig";
import type { ThreadMode } from "./threadPermissionMode";
import type { Slot } from "./slots";
import type { Workspace } from "./protocol";

export interface NewThreadDefaults {
  cwd?: string | null;
  mode?: ThreadMode;
  modelRef?: string | null;
  reasoningEffort?: string | null;
}

const STORAGE_KEY_PREFIX = "yi-agent.newThreadDefaults:";

function storageKey(slot: Slot): string {
  return `${STORAGE_KEY_PREFIX}${slot}`;
}

/**
 * 进程内解析缓存：每个 storage 实例一份（WeakMap），按槽位存已清洗的值。
 *
 * 动机：每次点「新建会话」都会同步读一次 `localStorage.getItem` + `JSON.parse`，
 * 这在 WKWebView 里是主线程同步开销；记忆值只在 `patchNewThreadDefaults` 写入时
 * 变化，读路径完全可以命中内存。
 *
 * 按 storage 实例隔离是为了兼容注入的 `StorageLike`（单测里每个用例一个
 * `memoryStorage()`），避免跨实例污染。测试里绕过 `patchNewThreadDefaults` 直接
 * `localStorage.setItem` 的用例需要调用 `resetNewThreadDefaultsCache()`（见
 * `useDraftThreadLifecycle.test.tsx` / `App.test.tsx` 的 beforeEach）。
 */
let cacheByStorage = new WeakMap<StorageLike, Map<Slot, NewThreadDefaults>>();

/** 清空内存缓存。测试专用：模拟存储被外部改写/清空后的冷读。 */
export function resetNewThreadDefaultsCache(): void {
  cacheByStorage = new WeakMap();
}

// 其它标签页改了记忆值时失效，避免本页一直读到旧缓存（仅浏览器环境有事件）。
if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("storage", (event) => {
    if (event.key === null || event.key.startsWith(STORAGE_KEY_PREFIX)) {
      resetNewThreadDefaultsCache();
    }
  });
}

function defaultStorage(): StorageLike | undefined {
  // 沙箱 iframe / 隐私模式下光是对 `localStorage` 的 getter 就可能抛
  // SecurityError，故这里也吞掉，兑现「从不抛」契约。
  try {
    return globalThis.localStorage as StorageLike | undefined;
  } catch {
    return undefined;
  }
}

function isThreadMode(value: unknown): value is ThreadMode {
  return value === "normal" || value === "yolo";
}

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === "string";
}

/**
 * 读取并清洗一个槽位的记忆值。
 *
 * 非法字段被逐个剔除：`mode` 仅接受 `normal` / `yolo`；`cwd` / `modelRef` /
 * `reasoningEffort` 仅接受字符串或 `null`。因此 `{ mode: "bogus", modelRef: 123 }`
 * 整条读成 `{}`，与测试预期一致。
 */
function parseDefaults(raw: string | null): NewThreadDefaults {
  if (raw === null || raw.length === 0) return {};
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return {};
  }
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) return {};
  const obj = parsed as Record<string, unknown>;
  const out: NewThreadDefaults = {};
  if (isThreadMode(obj.mode)) out.mode = obj.mode;
  if (isNullableString(obj.cwd)) out.cwd = obj.cwd;
  if (isNullableString(obj.modelRef)) out.modelRef = obj.modelRef;
  if (isNullableString(obj.reasoningEffort)) out.reasoningEffort = obj.reasoningEffort;
  return out;
}

/** 读当前槽位的记忆；任何读取/解析失败都退化为空对象。命中内存缓存时不碰存储。 */
export function readNewThreadDefaults(
  slot: Slot,
  storage: StorageLike | undefined = defaultStorage(),
): NewThreadDefaults {
  if (!storage) return {};
  let bySlot = cacheByStorage.get(storage);
  const cached = bySlot?.get(slot);
  if (cached !== undefined) return cached;
  let value: NewThreadDefaults;
  try {
    value = parseDefaults(storage.getItem(storageKey(slot)));
  } catch {
    value = {};
  }
  if (bySlot === undefined) {
    bySlot = new Map();
    cacheByStorage.set(storage, bySlot);
  }
  bySlot.set(slot, value);
  return value;
}

/** 写成功后同步缓存（缓存与存储保持同一份值）。 */
function cacheDefaults(slot: Slot, storage: StorageLike, value: NewThreadDefaults): void {
  let bySlot = cacheByStorage.get(storage);
  if (bySlot === undefined) {
    bySlot = new Map();
    cacheByStorage.set(storage, bySlot);
  }
  bySlot.set(slot, value);
}

/**
 * 合并更新一个槽位的记忆并写回。
 *
 * 只覆盖 patch 中**合法且已提供**的字段，其余保持原值；`undefined` 不参与更新
 * （缺省表示「这一项没变」），显式 `null` 可清空可空字段。写失败吞掉，仍返回
 * 内存中合并后的结果，调用方据此更新草稿而不被打断。
 */
export function patchNewThreadDefaults(
  slot: Slot,
  patch: Partial<NewThreadDefaults>,
  storage: StorageLike | undefined = defaultStorage(),
): NewThreadDefaults {
  const current = readNewThreadDefaults(slot, storage);
  const next: NewThreadDefaults = { ...current };
  if (patch.mode !== undefined && isThreadMode(patch.mode)) next.mode = patch.mode;
  if (patch.cwd !== undefined && isNullableString(patch.cwd)) next.cwd = patch.cwd;
  if (patch.modelRef !== undefined && isNullableString(patch.modelRef)) {
    next.modelRef = patch.modelRef;
  }
  if (patch.reasoningEffort !== undefined && isNullableString(patch.reasoningEffort)) {
    next.reasoningEffort = patch.reasoningEffort;
  }
  if (!storage) return next;
  try {
    storage.setItem(storageKey(slot), JSON.stringify(next));
    cacheDefaults(slot, storage, next);
  } catch {
    // 配额 / 隐私模式：记不住默认值不该打断用户。写失败不更新缓存：
    // 让下一次读仍如实反映存储里的旧值。
  }
  return next;
}

/**
 * 解析草稿态的默认工作区路径。
 *
 * 优先级（与设计 §2.2 一致）：
 * 1. `preferredCwd`：显式指定的目录直接采用（即使还没出现在 `workspaces` 里）；
 *    若它在 `workspaces` 中且 `exists === false`，视为失效。
 * 2. `currentThreadCwd`：必须仍在 `workspaces` 中且 `exists === true`。
 * 3. `rememberedCwd`：必须仍在 `workspaces` 中且 `exists === true`。
 * 4. `workspaces` 里第一个 `exists === true` 的目录。
 * 5. 都没有则为 `null`。
 */
export function resolveDraftCwd(opts: {
  preferredCwd?: string | null;
  currentThreadCwd?: string | null;
  rememberedCwd?: string | null;
  workspaces: Workspace[];
}): string | null {
  const { preferredCwd, currentThreadCwd, rememberedCwd, workspaces } = opts;

  if (preferredCwd) {
    const known = workspaces.find((w) => w.path === preferredCwd);
    if (!known || known.exists !== false) return preferredCwd;
  }

  const inWorkspaces = (candidate: string | null | undefined): candidate is string => {
    if (!candidate) return false;
    return workspaces.some((w) => w.path === candidate && w.exists === true);
  };
  if (inWorkspaces(currentThreadCwd)) return currentThreadCwd;
  if (inWorkspaces(rememberedCwd)) return rememberedCwd;
  return workspaces.find((w) => w.exists)?.path ?? null;
}
