/**
 * 统一工作区视图模型（spec §3.3）。
 *
 * 本机工作区（`kind: "local"`）与远端服务器上已添加的目录（`kind: "remote"`）
 * 合并成同一份有序列表，供侧边栏、草稿页 `WorkspaceBubble` 与设置页共用。
 * 纯函数、零副作用——渲染层只消费这里的输出，不自行拼装键或推导连接状态。
 *
 * 键的隔离是硬要求：不同服务器上可能出现同名绝对路径（两台机器都有
 * `/home/dev/project`），本机键保持 `path` 以兼容已有的 `expandedWorkspaces`
 * 持久化，远端键带上服务器 id（`remote:<serverId>:<path>`）。
 */

import type { StatusRow } from "../hooks/useRemoteEnvironments";
import type { RemoteInstallProgress } from "./formatTransfer";
import type { RemoteServerView } from "../RemoteSettings";
import type { Workspace } from "./protocol";
import { LOCAL_SLOT } from "./slots";

export type UnifiedWorkspace =
  | {
      kind: "local";
      /** 侧边栏唯一键：本机直接用 path（兼容已有 expandedWorkspaces 持久化） */
      key: string;
      slot: typeof LOCAL_SLOT;
      path: string;
      exists: boolean;
      linked_to?: string | null;
    }
  | {
      kind: "remote";
      /** 侧边栏唯一键：`remote:${serverId}:${path}`，避免不同服务器同名路径冲突 */
      key: string;
      slot: string;
      serverId: string;
      serverLabel: string;
      serverHost: string;
      path: string;
      exists: boolean;
      connectionState: string;
      stage?: string | null;
      lastError?: string | null;
      errorCode?: string | null;
      progress?: RemoteInstallProgress | null;
    };

export type ParsedWorkspaceKey =
  | { kind: "local"; path: string }
  | { kind: "remote"; serverId: string; path: string };

const REMOTE_KEY_PREFIX = "remote:";

export function remoteWorkspaceKey(serverId: string, path: string): string {
  return `${REMOTE_KEY_PREFIX}${serverId}:${path}`;
}

export function parseWorkspaceKey(key: string): ParsedWorkspaceKey {
  if (key.startsWith(REMOTE_KEY_PREFIX)) {
    const rest = key.slice(REMOTE_KEY_PREFIX.length);
    const separator = rest.indexOf(":");
    // 服务器 id 与路径都必须非空：`remote:gpu:` 这种半截键不是合法远端键，
    // 按本机路径原样处理，免得渲染出一个空路径的远端工作区。
    if (separator > 0 && separator < rest.length - 1) {
      return {
        kind: "remote",
        serverId: rest.slice(0, separator),
        path: rest.slice(separator + 1),
      };
    }
  }
  return { kind: "local", path: key };
}

/**
 * 把一台服务器的状态行折叠成 `UnifiedWorkspace.connectionState`。
 *
 * 与 `useRemoteEnvironments.toneOfStatusRow` 同口径：`errorCode` 存在即按「连接
 * 失败」处理（主机指纹变更、认证失败时宿主先发 `disconnected` 再带 `errorCode`，
 * 只看 `status` 会把它画成普通离线）。没有状态行时按未连接处理，不谎报已连接。
 */
function connectionStateOf(row: StatusRow | undefined): string {
  if (!row) return "disconnected";
  if (row.errorCode) return "error";
  return row.status || "disconnected";
}

function remoteWorkspacesForServer(
  server: RemoteServerView,
  statusRow: StatusRow | undefined,
  live: Workspace[] | undefined,
): UnifiedWorkspace[] {
  const persisted = (server.workspaces ?? []).filter(
    (path): path is string => typeof path === "string" && path.length > 0,
  );
  // 并集：先按 `remote.json` 里保存的顺序，再接上只在远端 `workspace/list`
  // 里出现的目录（远端已有工作区不能因为本机没存过就消失）。
  const ordered: string[] = [];
  const seen = new Set<string>();
  for (const path of persisted) {
    if (seen.has(path)) continue;
    seen.add(path);
    ordered.push(path);
  }
  for (const workspace of live ?? []) {
    const path = workspace.path;
    if (typeof path !== "string" || path.length === 0 || seen.has(path)) continue;
    seen.add(path);
    ordered.push(path);
  }
  if (ordered.length === 0) return [];

  const liveByPath = new Map<string, Workspace>();
  for (const workspace of live ?? []) liveByPath.set(workspace.path, workspace);

  const serverLabel = server.label?.trim() || server.host;
  const connectionState = connectionStateOf(statusRow);
  return ordered.map((path) => {
    const liveEntry = liveByPath.get(path);
    // 已拉到 live 列表时它才是 `exists` 的权威来源：不在其中的持久化路径说明
    // 远端已不存在（spec §7 灰显但保留可移除）；还没拉到列表时按存在展示，
    // 避免启动瞬间把所有远端工作区灰掉。
    const exists = liveEntry ? liveEntry.exists : live === undefined;
    return {
      kind: "remote" as const,
      key: remoteWorkspaceKey(server.id, path),
      slot: server.id,
      serverId: server.id,
      serverLabel,
      serverHost: server.host,
      path,
      exists,
      connectionState,
      stage: statusRow?.stage ?? null,
      lastError: statusRow?.lastError ?? null,
      errorCode: statusRow?.errorCode ?? null,
      progress: statusRow?.progress ?? null,
    };
  });
}

export function mergeUnifiedWorkspaces(
  localWorkspaces: Workspace[],
  remoteEnabled: boolean,
  servers: RemoteServerView[],
  statuses: Record<string, StatusRow>,
  remoteWorkspacesBySlot: Record<string, Workspace[]>,
): UnifiedWorkspace[] {
  const locals: UnifiedWorkspace[] = localWorkspaces.map((workspace) => ({
    kind: "local",
    key: workspace.path,
    slot: LOCAL_SLOT,
    path: workspace.path,
    exists: workspace.exists,
    linked_to: workspace.linked_to,
  }));
  if (!remoteEnabled) return locals;

  const remotes: UnifiedWorkspace[] = [];
  for (const server of servers) {
    remotes.push(
      ...remoteWorkspacesForServer(
        server,
        statuses[server.id],
        remoteWorkspacesBySlot[server.id],
      ),
    );
  }
  return [...locals, ...remotes];
}
