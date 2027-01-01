/**
 * 远端环境清单与连接状态的订阅（原 `App.tsx` 内联的一段逻辑）。
 *
 * 三件事：
 * 1. 挂载时拉一次 `remote_list` + `remote_status`（侧边栏统一工作区要有初始数据）；
 * 2. 订阅每台服务器的 `app-server://status/<id>`，把真实状态（含安装阶段、
 *    SSH 报错）写进 `statuses`——不订阅就只能显示「上次拉取时」的快照，用户
 *    点「连接」之后状态永远停在旧值；
 * 3. 运行环境开关变化时把两者清零/重拉。
 *
 * 行为逐字保留，包括两处「保住引用稳定」的比较——那样写是为了打断 effect 的
 * 自激循环，换实现就会复发。
 */
import { useCallback, useEffect, useState } from "react";

import type { RemoteInstallProgress } from "../lib/formatTransfer";

export type { RemoteInstallProgress };

/**
 * 一条可选环境（远端服务器）。本机不在这个数组里，它由 {@link LOCAL_SLOT} 固定代表。
 */
export interface EnvironmentServer {
  id: string;
  label: string;
  host: string;
  /** SSH 端口；缺省/null 表示用 22（`remote_trust_host` 需要它）。 */
  port?: number | null;
  /** 该服务器已添加的远程工作区绝对路径（`remote.json` 的 `workspaces`）。 */
  workspaces?: string[];
}

/**
 * 宿主推送的槽位状态事件（`app-server://status/<slot>`）载荷。
 *
 * 字段名是 camelCase、可选字段缺失即省略（见 `desktop/src-tauri/src/bridge.rs`
 * 的 `StatusEvent`）。`errorCode` 是「这次断开是因为某类可恢复错误」的标记：
 * 主机指纹变更、认证失败都会带它，而 `state` 只会是 `disconnected`。
 */
export interface StatusEventPayload {
  state?: string;
  stage?: string;
  reason?: string;
  lastError?: string;
  errorCode?: string;
  /** 该槽位本次 ssh 拉起的远端二进制版本；断开/安装中时宿主会省略。 */
  runningVersion?: string | null;
  /** 安装/传输进度；`null`/缺失表示当前没有可画的进度数字。 */
  progress?: RemoteInstallProgress | null;
}

/**
 * 一台服务器的状态行：`remote_status` 与 `app-server://status/<id>` 事件共同
 * 描述的形状（`status` 是连接档，`stage` 仅安装中有意义，`errorCode` 是可机读
 * 的失败分类）。
 *
 * 导出给 `unifiedWorkspace` 等消费方共用。
 */
export interface StatusRow {
  status: string;
  stage?: string | null;
  lastError?: string | null;
  errorCode?: string | null;
  /**
   * 实际运行中的远端二进制版本（`remote_status` / 状态事件里的 `runningVersion`）。
   * 与配置里的目标版本分开：两者不等就说明「改过配置但还没重连」。
   */
  runningVersion?: string | null;
  progress?: RemoteInstallProgress | null;
}

/**
 * 状态点的唯一判据：宿主报告的 `errorCode` 存在时就按「连接失败」画。
 *
 * 为什么不能只看 `status`：主机指纹变更、ssh 认证失败这类错误，宿主会先发
 * `disconnected` 再带一个 `errorCode`（见 `bridge.rs` 的 `status_payload`）。
 * 只读 `status` 的话，一台**连不上**的服务器会被画成「已断开」的灰点，用户
 * 看不出必须去点「信任主机」——这正是验收标准里「不谎报绿灯」的另一面：
 * 也不能把失败画得像正常离线。
 */
function toneOfStatusRow(row: { status: string; errorCode?: string }): string {
  return row.errorCode ? "error" : row.status;
}

/**
 * 把宿主推来的 `progress` 归一化成前端形状：`transferredBytes` 必须是有限数字，
 * 其余可选字段按类型逐个拷贝；形状不对（null/字符串/缺 `transferredBytes`）一律
 * 当「没有进度」返回 `null`。归一化后的新对象让 `sameStatusRow` 可以纯按值比较。
 */
export function normalizeInstallProgress(
  progress: RemoteInstallProgress | null | undefined,
): RemoteInstallProgress | null {
  if (!progress || typeof progress !== "object") return null;
  const transferredBytes = progress.transferredBytes;
  if (
    typeof transferredBytes !== "number" ||
    !Number.isFinite(transferredBytes) ||
    transferredBytes < 0
  ) {
    return null;
  }
  const normalized: RemoteInstallProgress = { transferredBytes };
  if (
    typeof progress.totalBytes === "number" &&
    Number.isFinite(progress.totalBytes)
  ) {
    normalized.totalBytes = progress.totalBytes;
  }
  if (
    typeof progress.bytesPerSec === "number" &&
    Number.isFinite(progress.bytesPerSec)
  ) {
    normalized.bytesPerSec = progress.bytesPerSec;
  }
  if (typeof progress.resumed === "boolean") {
    normalized.resumed = progress.resumed;
  }
  if (typeof progress.mode === "string" && progress.mode.length > 0) {
    normalized.mode = progress.mode;
  }
  if (typeof progress.detail === "string" && progress.detail.trim().length > 0) {
    normalized.detail = progress.detail.trim();
  }
  return normalized;
}

function sameProgress(
  a: RemoteInstallProgress | null | undefined,
  b: RemoteInstallProgress | null | undefined,
): boolean {
  const x = a ?? null;
  const y = b ?? null;
  if (!x || !y) return x === y;
  return (
    x.transferredBytes === y.transferredBytes &&
    (x.totalBytes ?? null) === (y.totalBytes ?? null) &&
    (x.bytesPerSec ?? null) === (y.bytesPerSec ?? null) &&
    (x.resumed ?? null) === (y.resumed ?? null) &&
    (x.mode ?? null) === (y.mode ?? null) &&
    (x.detail ?? null) === (y.detail ?? null)
  );
}

/**
 * 运行版本归一化：非空字符串才保留（trim 后），其余（缺失 / `null` / 空白）
 * 一律 `null`。宿主在 `disconnected` / `installing` 时会省略该字段，归一化后
 * 与显式 `null` 等价，`sameStatusRow` 才能纯按值比较。
 */
function normalizeRunningVersion(raw: string | null | undefined): string | null {
  return typeof raw === "string" && raw.trim() ? raw.trim() : null;
}

function statusRowOf(row: {
  status?: string;
  state?: string;
  stage?: string | null;
  lastError?: string | null;
  reason?: string | null;
  errorCode?: string | null;
  runningVersion?: string | null;
  progress?: RemoteInstallProgress | null;
}): StatusRow {
  const status = row.status ?? row.state ?? "disconnected";
  return {
    status: toneOfStatusRow({ status, errorCode: row.errorCode ?? undefined }),
    stage: row.stage ?? null,
    lastError: row.lastError ?? row.reason ?? null,
    errorCode: row.errorCode ?? null,
    runningVersion: normalizeRunningVersion(row.runningVersion),
    progress: normalizeInstallProgress(row.progress),
  };
}

function sameStatusRow(a: StatusRow | undefined, b: StatusRow): boolean {
  if (!a) return false;
  return (
    a.status === b.status &&
    (a.stage ?? null) === (b.stage ?? null) &&
    (a.lastError ?? null) === (b.lastError ?? null) &&
    (a.errorCode ?? null) === (b.errorCode ?? null) &&
    (a.runningVersion ?? null) === (b.runningVersion ?? null) &&
    sameProgress(a.progress, b.progress)
  );
}

/**
 * 清单/状态的「内容相同」判定：为的是**保住引用稳定**。
 *
 * 两者都是 `useEffect` 的依赖（订阅 effect 依赖 `servers`），而且刷新由挂载时
 * 触发。如果每次刷新都无条件换新对象，effect 会自己把自己重新触发一遍，形成
 * 无限刷新——单看界面还正常，代价是测试里任何「等一个 promise 落定」的断言
 * 永远等不到。比较用业务字段而非 `===`：服务端返回的是新对象。
 */
function sameServers(a: EnvironmentServer[], b: EnvironmentServer[]): boolean {
  if (a.length !== b.length) return false;
  return a.every((x, i) => {
    const y = b[i];
    if (
      x.id !== y.id ||
      x.label !== y.label ||
      x.host !== y.host ||
      (x.port ?? null) !== (y.port ?? null)
    ) {
      return false;
    }
    const xw = x.workspaces ?? [];
    const yw = y.workspaces ?? [];
    if (xw.length !== yw.length) return false;
    return xw.every((path, j) => path === yw[j]);
  });
}

function sameStatuses(
  a: Record<string, StatusRow>,
  b: Record<string, StatusRow>,
): boolean {
  const keys = Object.keys(a);
  if (keys.length !== Object.keys(b).length) return false;
  // key 数量相同但集合不同（服务器被删/改名）也必须判为不等；`b[k]` 缺失时
  // 直接看 `b` 的对应槽位，而不是让 `sameStatusRow` 读到 undefined。
  return keys.every((k) => Object.prototype.hasOwnProperty.call(b, k) && sameStatusRow(a[k], b[k]));
}

export interface RemoteEnvironmentsState {
  /** 运行环境总闸；`null` = 还没读到。 */
  enabled: boolean | null;
  servers: EnvironmentServer[];
  /** 服务器 id → 状态行（`connected` / `disconnected` / `error` / 安装阶段…）。 */
  statuses: Record<string, StatusRow>;
  /** 手动重拉一次清单与状态（设置页开关变化后调用）。 */
  refresh: () => Promise<void>;
  /** 把某个目录加入服务器的远程工作区列表（`remote_workspace_add`）。 */
  addRemoteWorkspace: (serverId: string, path: string) => Promise<void>;
  /** 从服务器的远程工作区列表移除某个目录（`remote_workspace_remove`）。 */
  removeRemoteWorkspace: (serverId: string, path: string) => Promise<void>;
}

export function useRemoteEnvironments(): RemoteEnvironmentsState {
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [servers, setServers] = useState<EnvironmentServer[]>([]);
  const [statuses, setStatuses] = useState<Record<string, StatusRow>>({});

  /**
   * 重新拉一次环境清单与各槽位状态。
   *
   * 两个来源：`remote_list`（配置里的服务器）与 `remote_status`（内存里的真实
   * 连接状态）。**失败一律保留旧值**：设置页短暂读不到不该把侧栏清空，那会
   * 让用户正在看的服务器凭空消失一次。闸门关着时两者都归零。
   */
  const refresh = useCallback(async () => {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const on = await invoke<boolean>("remote_enabled");
      setEnabled(on);
      if (!on) {
        // 同样要保引用：`[]` / `{}` 每次都是新对象，而这个函数会被下面那个以
        // `servers` 为依赖的订阅 effect 调用——无条件换新引用就是
        // 「刷新 → 依赖变 → 再刷新」的自激循环。
        setServers((prev) => (prev.length === 0 ? prev : []));
        setStatuses((prev) => (Object.keys(prev).length === 0 ? prev : {}));
        return;
      }
      const listed = await invoke<{
        enabled: boolean;
        servers: EnvironmentServer[];
      }>("remote_list");
      // **只在内容真的变了才换新数组**。这份清单是下面订阅 effect 的依赖：
      // 每次刷新都 `set([...])` 一个新引用，effect 就会「重跑 → 再刷新 → 再换
      // 引用」无限循环（表现为某个等 promise 的用例永不落定、整个文件超时）。
      // 按 id+label+host+workspaces 比较，语义上「服务器配置没变」就保持引用稳定。
      const nextServers = listed.servers ?? [];
      setServers((prev) =>
        sameServers(prev, nextServers) ? prev : nextServers,
      );
      const state = await invoke<{
        slots: Record<
          string,
          {
            status?: string;
            stage?: string | null;
            lastError?: string | null;
            reason?: string | null;
            errorCode?: string | null;
            runningVersion?: string | null;
            progress?: RemoteInstallProgress | null;
          }
        >;
      }>("remote_status");
      const next: Record<string, StatusRow> = {};
      for (const [id, row] of Object.entries(state.slots ?? {})) {
        next[id] = statusRowOf(row);
      }
      setStatuses((prev) => (sameStatuses(prev, next) ? prev : next));
    } catch {
      // `remote_list` 在闸门关时也返回 `{enabled:false}`，走到这里说明是宿主
      // 层面的失败（IPC 断了）。保留旧值。
    }
  }, []);

  const applyWorkspaceMutation = useCallback(
    async (command: string, serverId: string, path: string) => {
      const { invoke } = await import("@tauri-apps/api/core");
      const res = await invoke<{
        enabled?: boolean;
        servers?: EnvironmentServer[];
      }>(command, { serverId, path });
      if (typeof res?.enabled === "boolean") setEnabled(res.enabled);
      if (Array.isArray(res?.servers)) {
        const nextServers = res.servers;
        setServers((prev) =>
          sameServers(prev, nextServers) ? prev : nextServers,
        );
      }
    },
    [],
  );

  const addRemoteWorkspace = useCallback(
    (serverId: string, path: string) =>
      applyWorkspaceMutation("remote_workspace_add", serverId, path),
    [applyWorkspaceMutation],
  );

  const removeRemoteWorkspace = useCallback(
    (serverId: string, path: string) =>
      applyWorkspaceMutation("remote_workspace_remove", serverId, path),
    [applyWorkspaceMutation],
  );

  /**
   * 环境清单与连接状态的订阅。
   *
   * 监听器只为**当前已配置的服务器**注册：不按 id 建通配监听（Tauri 的事件名
   * 必须逐条 listen），也不为不存在的服务器留监听。
   */
  useEffect(() => {
    let disposed = false;
    let stops: Array<() => void> = [];
    void (async () => {
      await refresh();
      if (disposed) return;
      try {
        const { listen } = await import("@tauri-apps/api/event");
        const registered: Array<() => void> = [];
        for (const server of servers) {
          const stop = await listen<StatusEventPayload>(
            `app-server://status/${server.id}`,
            (event: { payload?: StatusEventPayload }) => {
              const payload = event.payload;
              const state = payload?.state;
              if (typeof state !== "string") return;
              const row = statusRowOf({
                state,
                stage: payload?.stage,
                reason: payload?.reason,
                lastError: payload?.lastError,
                errorCode: payload?.errorCode,
                runningVersion: payload?.runningVersion,
                progress: payload?.progress,
              });
              setStatuses((prev) =>
                sameStatusRow(prev[server.id], row)
                  ? prev
                  : { ...prev, [server.id]: row },
              );
            },
          );
          if (disposed) {
            stop();
            return;
          }
          registered.push(stop);
        }
        stops = registered;
      } catch {
        // 纯 web / vitest 环境没有 Tauri 事件：状态保持上次拉取的快照即可。
      }
    })();
    return () => {
      disposed = true;
      for (const stop of stops) stop();
    };
  }, [refresh, servers]);

  return {
    enabled,
    servers,
    statuses,
    refresh,
    addRemoteWorkspace,
    removeRemoteWorkspace,
  };
}
