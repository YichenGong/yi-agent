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
  download: (onEvent?: (event: DownloadEventLike) => void) => Promise<void>;
  install: () => Promise<void>;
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

/**
 * 更新前清理宿主的子进程（sidecar 与 remote ssh 槽位）。
 *
 * Windows 上更新器退出应用时会跳过 Rust 侧的清理路径，遗留的 `yi-agent.exe` /
 * `ssh.exe` 会占着旧文件、让安装器替换失败或留下孤儿进程；由前端先请宿主
 * 有序收尾（命令自身带 2s 上限）。**尽力而为**：命令缺失（开发构建/浏览器）
 * 或超时都不阻断更新——一个装不上的更新比一个晚退出的进程更糟。
 */
async function prepareForUpdate(): Promise<void> {
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("prepare_for_update");
  } catch {
    // 见上：清理失败/超时不得阻断安装。
  }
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

      // 必须严格按 download（含验签）→ prepare_for_update → install 的顺序执行：
      // - 先下载并验签：若在下载前就停掉 sidecar，网络中断或验签失败会让
      //   sidecar 处于永久 shutting_down 状态、桌面端彻底失联且无法恢复；
      // - 下载就绪后再让宿主停掉 sidecar / ssh 槽位，随后再调用 install()：
      //   Windows 上旧进程若仍占用可执行文件，安装器替换会直接失败。
      await target.download((ev) => {
        if (!mountedRef.current) return;
        if (ev.event === "Started") {
          dispatch({
            type: "download_start",
            version,
            totalBytes: ev.data.contentLength ?? null,
          });
        } else if (ev.event === "Progress") {
          dispatch({ type: "download_progress", chunkBytes: ev.data.chunkLength });
        }
      });

      if (!mountedRef.current) return;
      await prepareForUpdate();
      if (!mountedRef.current) return;
      dispatch({ type: "install_start" });
      await target.install();

      if (!mountedRef.current) return;
      await relaunchRef.current();
      relaunched = true;
    } catch (err) {
      if (!mountedRef.current) return;
      const version = target?.version || fallbackVersion;
      const message = formatError(err);
      // 诊断日志：验签失败/文件被占用这类错误在界面上只剩一行标题栏，原始
      // 报错要能从日志里捞出来，否则「再试一次还是红」就没法排查。
      console.error("[updater] install failed:", err);
      dispatch({
        type: "fail",
        version,
        message,
      });
    } finally {
      // Keep the flag set once relaunch succeeded (the process is about to be
      // replaced); reset on every other path so retry is possible.
      if (!relaunched) installingRef.current = false;
    }
  }, [replaceUpdateHandle]);

  return { state, installUpdate };
}
