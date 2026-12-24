export const LIVE_STAGE_GUIDE_STORAGE_KEY = "yi-agent.liveStage.guide.seen";
export const LIVE_STAGE_GUIDE_VERSION = "v1";

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

function defaultStorage(): StorageLike | null {
  try {
    return typeof globalThis !== "undefined" && "localStorage" in globalThis
      ? globalThis.localStorage
      : null;
  } catch {
    return null;
  }
}

export function hasSeenLiveStageGuide(storage?: StorageLike | null): boolean {
  const s = storage === undefined ? defaultStorage() : storage;
  if (!s) return false;
  try {
    return s.getItem(LIVE_STAGE_GUIDE_STORAGE_KEY) === LIVE_STAGE_GUIDE_VERSION;
  } catch {
    return false;
  }
}

export function markLiveStageGuideSeen(storage?: StorageLike | null): void {
  const s = storage === undefined ? defaultStorage() : storage;
  if (!s) return;
  try {
    s.setItem(LIVE_STAGE_GUIDE_STORAGE_KEY, LIVE_STAGE_GUIDE_VERSION);
  } catch {
    // 隐私模式或配额受限时静默降级，不阻塞引导关闭。
  }
}
