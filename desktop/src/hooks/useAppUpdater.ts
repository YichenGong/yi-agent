import { useCallback, useEffect, useReducer, useRef } from "react";
import {
  CHECK_INTERVAL_MS,
  INITIAL_CHECK_DELAY_MS,
  reduceUpdaterState,
  type UpdaterState,
} from "../lib/appUpdater";
import { isIos, isTauriRuntime } from "../lib/platform";
import { formatError } from "../lib/errorMessage";

export type DownloadEventLike =
  | { event: "Started"; data: { contentLength?: number } }
  | { event: "Progress"; data: { chunkLength: number } }
  | { event: "Finished" };

export interface UpdateLike {
  version: string;
  body?: string | null;
  downloadAndInstall: (onEvent?: (event: DownloadEventLike) => void) => Promise<void>;
  close: () => Promise<void>;
}

export interface AppUpdaterDeps {
  enabled?: boolean;
  initialDelayMs?: number;
  intervalMs?: number;
  check?: () => Promise<UpdateLike | null>;
  relaunch?: () => Promise<void>;
}

export interface AppUpdaterHandle {
  state: UpdaterState;
  installUpdate: () => Promise<void>;
}

async function defaultCheck(): Promise<UpdateLike | null> {
  const { check } = await import("@tauri-apps/plugin-updater");
  return (await check()) as UpdateLike | null;
}

async function defaultRelaunch(): Promise<void> {
  const { relaunch } = await import("@tauri-apps/plugin-process");
  await relaunch();
}

export function useAppUpdater(deps?: AppUpdaterDeps): AppUpdaterHandle {
  const enabled = deps?.enabled ?? (isTauriRuntime() && !isIos());
  const initialDelayMs = deps?.initialDelayMs ?? INITIAL_CHECK_DELAY_MS;
  const intervalMs = deps?.intervalMs ?? CHECK_INTERVAL_MS;
  const checkFn = deps?.check ?? defaultCheck;
  const relaunchFn = deps?.relaunch ?? defaultRelaunch;

  const [state, dispatch] = useReducer(reduceUpdaterState, { phase: "idle" });
  const stateRef = useRef<UpdaterState>(state);
  stateRef.current = state;

  const updateRef = useRef<UpdateLike | null>(null);
  const mountedRef = useRef(true);
  // Synchronous "install in flight" flag: stateRef only updates after React
  // commits, so rapid installUpdate() calls and late-resolving quiet checks
  // must not rely on reducer state alone.
  const installingRef = useRef(false);
  const checkRef = useRef(checkFn);
  checkRef.current = checkFn;
  const relaunchRef = useRef(relaunchFn);
  relaunchRef.current = relaunchFn;

  const replaceUpdateHandle = useCallback((next: UpdateLike | null) => {
    const prev = updateRef.current;
    updateRef.current = next;
    if (prev && prev !== next) {
      void prev.close().catch(() => {});
    }
  }, []);

  const checkQuietly = useCallback(async () => {
    const cur = stateRef.current;
    if (cur.phase === "downloading" || cur.phase === "installing") return;
    dispatch({ type: "check_start" });
    try {
      const found = await checkRef.current();
      if (
        !mountedRef.current ||
        installingRef.current ||
        stateRef.current.phase === "downloading" ||
        stateRef.current.phase === "installing"
      ) {
        if (found) void found.close().catch(() => {});
        return;
      }
      if (!found) {
        replaceUpdateHandle(null);
        dispatch({ type: "check_none" });
        return;
      }
      replaceUpdateHandle(found);
      dispatch({
        type: "check_available",
        version: found.version,
        notes: found.body ?? null,
      });
    } catch {
      if (!mountedRef.current) return;
      // 静默检查失败不打扰用户；若此前已发现版本则保持不动，否则退回 idle。
      // 用进入检查前捕获的 `cur`，因为 stateRef 要等 React 提交渲染才会更新。
      if (cur.phase !== "available" && cur.phase !== "error") {
        dispatch({ type: "check_none" });
      }
    }
  }, [replaceUpdateHandle]);

  useEffect(() => {
    mountedRef.current = true;
    if (!enabled) {
      return () => {
        mountedRef.current = false;
      };
    }

    let intervalId: ReturnType<typeof setInterval> | null = null;
    const timeoutId = setTimeout(() => {
      void checkQuietly();
      intervalId = setInterval(() => {
        void checkQuietly();
      }, intervalMs);
    }, initialDelayMs);

    return () => {
      mountedRef.current = false;
      clearTimeout(timeoutId);
      if (intervalId !== null) clearInterval(intervalId);
      replaceUpdateHandle(null);
    };
  }, [enabled, initialDelayMs, intervalMs, checkQuietly, replaceUpdateHandle]);

  const installUpdate = useCallback(async () => {
    const cur = stateRef.current;
    if (installingRef.current || cur.phase === "downloading" || cur.phase === "installing") {
      return;
    }
    installingRef.current = true;

    let target = updateRef.current;
    const fallbackVersion =
      cur.phase === "available" || cur.phase === "error" ? cur.version : "";
    let relaunched = false;

    try {
      if (!target) {
        target = await checkRef.current();
        if (!mountedRef.current) {
          if (target) void target.close().catch(() => {});
          return;
        }
        if (!target) {
          dispatch({ type: "check_none" });
          return;
        }
        replaceUpdateHandle(target);
      }

      const version = target.version;
      dispatch({ type: "download_start", version, totalBytes: null });

      await target.downloadAndInstall((ev) => {
        if (!mountedRef.current) return;
        if (ev.event === "Started") {
          dispatch({
            type: "download_start",
            version,
            totalBytes: ev.data.contentLength ?? null,
          });
        } else if (ev.event === "Progress") {
          dispatch({ type: "download_progress", chunkBytes: ev.data.chunkLength });
        } else if (ev.event === "Finished") {
          dispatch({ type: "install_start" });
        }
      });

      if (!mountedRef.current) return;
      dispatch({ type: "install_start" });
      await relaunchRef.current();
      relaunched = true;
    } catch (err) {
      if (!mountedRef.current) return;
      const version = target?.version || fallbackVersion;
      dispatch({
        type: "fail",
        version,
        message: formatError(err),
      });
    } finally {
      // Keep the flag set once relaunch succeeded (the process is about to be
      // replaced); reset on every other path so retry is possible.
      if (!relaunched) installingRef.current = false;
    }
  }, [replaceUpdateHandle]);

  return { state, installUpdate };
}
