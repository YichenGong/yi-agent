export const INITIAL_CHECK_DELAY_MS = 5_000;
export const CHECK_INTERVAL_MS = 4 * 60 * 60 * 1000;

export type UpdaterState =
  | { phase: "idle" }
  | { phase: "checking" }
  | { phase: "available"; version: string; notes: string | null }
  | {
      phase: "downloading";
      version: string;
      downloadedBytes: number;
      totalBytes: number | null;
      percent: number | null;
    }
  | { phase: "installing"; version: string }
  | { phase: "error"; version: string; message: string };

export type UpdaterAction =
  | { type: "check_start" }
  | { type: "check_none" }
  | { type: "check_available"; version: string; notes: string | null }
  | { type: "download_start"; version: string; totalBytes: number | null }
  | { type: "download_progress"; chunkBytes: number }
  | { type: "install_start" }
  | { type: "fail"; version: string; message: string };

export function computeDownloadPercent(
  downloadedBytes: number,
  totalBytes: number | null,
): number | null {
  if (totalBytes === null || totalBytes <= 0) return null;
  const raw = Math.floor((Math.max(0, downloadedBytes) / totalBytes) * 100);
  return Math.max(0, Math.min(100, raw));
}

export function reduceUpdaterState(state: UpdaterState, action: UpdaterAction): UpdaterState {
  const busy = state.phase === "downloading" || state.phase === "installing";

  switch (action.type) {
    case "check_start":
      if (busy || state.phase === "available" || state.phase === "error") return state;
      return { phase: "checking" };
    case "check_none":
      if (busy) return state;
      return { phase: "idle" };
    case "check_available":
      if (busy) return state;
      return { phase: "available", version: action.version, notes: action.notes };
    case "download_start":
      return {
        phase: "downloading",
        version: action.version,
        downloadedBytes: 0,
        totalBytes: action.totalBytes,
        percent: computeDownloadPercent(0, action.totalBytes),
      };
    case "download_progress": {
      if (state.phase !== "downloading") return state;
      const downloadedBytes = state.downloadedBytes + Math.max(0, action.chunkBytes);
      return {
        ...state,
        downloadedBytes,
        percent: computeDownloadPercent(downloadedBytes, state.totalBytes),
      };
    }
    case "install_start":
      if (state.phase !== "downloading") return state;
      return { phase: "installing", version: state.version };
    case "fail":
      return { phase: "error", version: action.version, message: action.message };
  }
}

export function summarizeReleaseNotes(notes: string | null, maxLen = 140): string | null {
  if (!notes) return null;
  const compact = notes.replace(/\s+/g, " ").trim();
  if (!compact) return null;
  if (compact.length <= maxLen) return compact;
  return `${compact.slice(0, Math.max(1, maxLen - 1))}…`;
}
