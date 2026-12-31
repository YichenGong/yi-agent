import { useId, useState } from "react";
import type { Workspace } from "../lib/protocol";
import type { EnvironmentServer } from "../hooks/useRemoteEnvironments";
import { pathBasename } from "../lib/pathUtil";
import { shortenPath } from "../lib/shortenPath";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import { remoteWorkspaceKey, type UnifiedWorkspace } from "../lib/unifiedWorkspace";
import { useI18n } from "../lib/i18n";
import { Popover } from "../ui/Popover";

export interface WorkspaceBubbleProps {
  cwd: string | null;
  workspaces: Workspace[];
  onSelect: (path: string, serverId?: string) => void;
  onBrowse: () => void;
  disabled?: boolean;
  /** 远端环境总闸；关闭时菜单与列表里零远端条目。 */
  remoteEnabled?: boolean;
  /** 已配置的远端服务器（用于「从 <label> 选择文件夹…」菜单项）。 */
  remoteServers?: EnvironmentServer[];
  /** 本机 + 远程合并后的统一工作区列表；缺省时只渲染本机 `workspaces`。 */
  unifiedWorkspaces?: UnifiedWorkspace[];
  /** 草稿当前所属槽位（决定选中态与触发按钮的远程徽标）。 */
  activeSlot?: Slot;
  /** 点击某台服务器的「选择文件夹」入口。 */
  onBrowseRemoteServer?: (serverId: string) => void;
  /** 跳转设置 → 远程；`true` 表示自动展开新增服务器表单。 */
  onManageRemoteServers?: (autoOpenAddForm?: boolean) => void;
}

/** 远端工作区合成（旧调用方只传 servers 不带 unifiedWorkspaces 时兜底）。 */
type RemoteUnifiedWorkspace = Extract<UnifiedWorkspace, { kind: "remote" }>;

function synthesizeRemoteWorkspaces(
  servers: EnvironmentServer[],
): RemoteUnifiedWorkspace[] {
  const out: RemoteUnifiedWorkspace[] = [];
  for (const server of servers) {
    const label = server.label?.trim() || server.host;
    for (const path of server.workspaces ?? []) {
      if (typeof path !== "string" || path.length === 0) continue;
      out.push({
        kind: "remote",
        key: remoteWorkspaceKey(server.id, path),
        slot: server.id,
        serverId: server.id,
        serverLabel: label,
        serverHost: server.host,
        path,
        exists: true,
        connectionState: "disconnected",
      });
    }
  }
  return out;
}

/**
 * 草稿首页的工作区气泡（圆角矩形，非胶囊）。
 *
 * 未选工作区时用虚线边框 + 「选择工作区…」提示，已选时显示目录名并带完整路径
 * 的 title；点开从 `Popover` 下拉里列出工作区（不存在目录禁用）与浏览入口。
 */
export function WorkspaceBubble({
  cwd,
  workspaces,
  onSelect,
  onBrowse,
  disabled,
  remoteEnabled = false,
  remoteServers = [],
  unifiedWorkspaces,
  activeSlot,
  onBrowseRemoteServer,
  onManageRemoteServers,
}: WorkspaceBubbleProps) {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const menuId = useId();
  const hasCwd = cwd !== null;

  const close = () => setOpen(false);

  const localItems: UnifiedWorkspace[] = unifiedWorkspaces
    ? unifiedWorkspaces.filter((w): w is Extract<UnifiedWorkspace, { kind: "local" }> => w.kind === "local")
    : workspaces.map((workspace) => ({
        kind: "local" as const,
        key: workspace.path,
        slot: LOCAL_SLOT,
        path: workspace.path,
        exists: workspace.exists,
        linked_to: workspace.linked_to,
      }));
  const remoteItems: RemoteUnifiedWorkspace[] = remoteEnabled
    ? unifiedWorkspaces
      ? unifiedWorkspaces.filter((w): w is Extract<UnifiedWorkspace, { kind: "remote" }> => w.kind === "remote")
      : synthesizeRemoteWorkspaces(remoteServers)
    : [];

  const selectedRemote = hasCwd
    ? remoteItems.find(
        (w) =>
          w.path === cwd &&
          (activeSlot !== undefined
            ? activeSlot === w.slot
            : !localItems.some((l) => l.path === cwd)),
      )
    : undefined;
  const localSelected =
    hasCwd &&
    (activeSlot === undefined || activeSlot === LOCAL_SLOT) &&
    localItems.some((l) => l.path === cwd);

  return (
    <div className="relative inline-flex" data-testid="workspace-bubble">
      <button
        type="button"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        aria-label={t("home.workspace.aria")}
        title={hasCwd ? cwd : undefined}
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        className={`inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-xs font-medium disabled:opacity-50 ${
          hasCwd
            ? "border border-line/80 bg-raised/70 text-fg shadow-xs transition-colors hover:border-line-strong hover:bg-raised"
            : "border border-dashed border-accent-soft-border bg-accent-soft/60 text-fg hover:bg-accent-soft"
        }`}
      >
        {selectedRemote ? (
          <svg
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            strokeWidth={1.5}
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
            data-remote-workspace-icon=""
            className="h-[13px] w-[13px] shrink-0 text-fg-subtle"
          >
            <rect x="2" y="2.5" width="12" height="5" rx="1.2" />
            <rect x="2" y="8.5" width="12" height="5" rx="1.2" />
            <path d="M4.5 5h.01M4.5 11h.01" />
          </svg>
        ) : (
          <svg
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            strokeWidth={1.5}
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
            className="h-[13px] w-[13px] shrink-0 text-fg-subtle"
          >
            <path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.6a1.5 1.5 0 0 1 1.06.44l.9.88h4.44A1.5 1.5 0 0 1 14 5.82v5.68A1.5 1.5 0 0 1 12.5 13h-9A1.5 1.5 0 0 1 2 11.5v-7Z" />
          </svg>
        )}
        <span className="max-w-[240px] truncate">
          {hasCwd ? pathBasename(cwd) : t("home.workspace.pick")}
        </span>
        {selectedRemote && (
          <span
            data-remote-server-badge=""
            aria-label={t("home.workspace.remoteBadgeAria", {
              label: selectedRemote.serverLabel,
            })}
            className="max-w-[120px] shrink-0 truncate rounded bg-raised px-1.5 py-0.5 text-[10px] font-normal text-fg-subtle"
          >
            {selectedRemote.serverLabel}
          </span>
        )}
        <svg
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth={1.5}
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          className={`h-3 w-3 shrink-0 opacity-70 transition-transform ${
            open ? "rotate-180" : ""
          }`}
        >
          <path d="m4 6 4 4 4-4" />
        </svg>
      </button>

      <Popover open={open} onClose={close}>
        <div
          id={menuId}
          role="menu"
          className="absolute top-full left-0 z-20 mt-1.5 max-h-[min(20rem,60vh)] min-w-[240px] max-w-[340px] overflow-y-auto rounded-xl border border-line-strong bg-raised p-1 shadow-xl"
        >
          {localItems.map((workspace) => {
            const selected = localSelected && workspace.path === cwd;
            const isMissing = !workspace.exists;
            return (
              <button
                key={workspace.key}
                type="button"
                role="menuitemradio"
                aria-checked={selected}
                disabled={isMissing}
                title={workspace.path}
                onClick={() => {
                  close();
                  onSelect(workspace.path);
                }}
                className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left transition-colors ${
                  isMissing
                    ? "cursor-not-allowed opacity-50"
                    : "hover:bg-raised/80"
                } ${selected ? "bg-accent-soft/60" : ""}`}
              >
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="truncate text-xs font-medium text-fg">
                    {pathBasename(workspace.path)}
                  </span>
                  <span className="truncate text-[11px] text-fg-faint">
                    {shortenPath(workspace.path)}
                  </span>
                </span>
                {selected && (
                  <svg
                    viewBox="0 0 16 16"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth={1.5}
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    aria-hidden="true"
                    className="h-3 w-3 shrink-0 text-accent-fg"
                  >
                    <path d="m3.5 8.5 3 3 6-7" />
                  </svg>
                )}
              </button>
            );
          })}

          {remoteItems.map((workspace) => {
            const selected = selectedRemote?.key === workspace.key;
            const isMissing = !workspace.exists;
            const label =
              workspace.kind === "remote" ? workspace.serverLabel : workspace.path;
            return (
              <button
                key={workspace.key}
                type="button"
                role="menuitemradio"
                aria-checked={selected}
                disabled={isMissing}
                title={workspace.path}
                onClick={() => {
                  close();
                  if (workspace.kind === "remote") {
                    onSelect(workspace.path, workspace.serverId);
                  } else {
                    onSelect(workspace.path);
                  }
                }}
                className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left transition-colors ${
                  isMissing
                    ? "cursor-not-allowed opacity-50"
                    : "hover:bg-raised/80"
                } ${selected ? "bg-accent-soft/60" : ""}`}
              >
                <svg
                  viewBox="0 0 16 16"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth={1.5}
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                  data-remote-workspace-icon=""
                  className="h-[13px] w-[13px] shrink-0 text-fg-subtle"
                >
                  <rect x="2" y="2.5" width="12" height="5" rx="1.2" />
                  <rect x="2" y="8.5" width="12" height="5" rx="1.2" />
                  <path d="M4.5 5h.01M4.5 11h.01" />
                </svg>
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="flex min-w-0 items-center gap-1.5">
                    <span className="truncate text-xs font-medium text-fg">
                      {pathBasename(workspace.path)}
                    </span>
                    <span
                      data-remote-server-badge=""
                      className="max-w-[110px] shrink-0 truncate rounded bg-raised px-1 py-0.5 text-[10px] font-normal text-fg-subtle"
                    >
                      {label}
                    </span>
                  </span>
                  <span className="truncate text-[11px] text-fg-faint">
                    {label} · {shortenPath(workspace.path)}
                  </span>
                </span>
                {selected && (
                  <svg
                    viewBox="0 0 16 16"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth={1.5}
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    aria-hidden="true"
                    className="h-3 w-3 shrink-0 text-accent-fg"
                  >
                    <path d="m3.5 8.5 3 3 6-7" />
                  </svg>
                )}
              </button>
            );
          })}

          {(localItems.length > 0 || remoteItems.length > 0) && (
            <div className="my-1 border-t border-line/70" />
          )}

          <button
            type="button"
            role="menuitem"
            onClick={() => {
              close();
              onBrowse();
            }}
            className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-fg transition-colors hover:bg-raised/80"
          >
            <svg
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth={1.5}
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
              className="h-[13px] w-[13px] shrink-0 text-fg-subtle"
            >
              <path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.6a1.5 1.5 0 0 1 1.06.44l.9.88h4.44A1.5 1.5 0 0 1 14 5.82v5.68A1.5 1.5 0 0 1 12.5 13h-9A1.5 1.5 0 0 1 2 11.5v-7Z" />
              <path d="M8 7.5v4M6 9.5h4" />
            </svg>
            {t("home.workspace.browse")}
          </button>

          {remoteEnabled && (
            <>
              <div className="my-1 border-t border-line/70" />
              {remoteServers.length === 0 ? (
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    close();
                    onManageRemoteServers?.(true);
                  }}
                  className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-fg transition-colors hover:bg-raised/80"
                >
                  <svg
                    viewBox="0 0 16 16"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth={1.5}
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    aria-hidden="true"
                    className="h-[13px] w-[13px] shrink-0 text-fg-subtle"
                  >
                    <rect x="2" y="2.5" width="12" height="5" rx="1.2" />
                    <rect x="2" y="8.5" width="12" height="5" rx="1.2" />
                  </svg>
                  {t("sidebar.addRemoteWorkspace")}
                </button>
              ) : (
                <>
                  {remoteServers.map((server) => {
                    const label = server.label?.trim() || server.host;
                    return (
                      <button
                        key={server.id}
                        type="button"
                        role="menuitem"
                        data-remote-server-option={server.id}
                        onClick={() => {
                          close();
                          onBrowseRemoteServer?.(server.id);
                        }}
                        className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-fg transition-colors hover:bg-raised/80"
                      >
                        <svg
                          viewBox="0 0 16 16"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth={1.5}
                          strokeLinecap="round"
                          strokeLinejoin="round"
                          aria-hidden="true"
                          className="h-[13px] w-[13px] shrink-0 text-fg-subtle"
                        >
                          <rect x="2" y="2.5" width="12" height="5" rx="1.2" />
                          <rect x="2" y="8.5" width="12" height="5" rx="1.2" />
                        </svg>
                        {t("sidebar.browseRemoteServer", { label })}
                      </button>
                    );
                  })}
                </>
              )}
            </>
          )}

          {remoteEnabled && remoteServers.length > 0 && (
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                close();
                onManageRemoteServers?.(false);
              }}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-fg transition-colors hover:bg-raised/80"
            >
              <svg
                viewBox="0 0 16 16"
                fill="none"
                stroke="currentColor"
                strokeWidth={1.5}
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
                className="h-[13px] w-[13px] shrink-0 text-fg-subtle"
              >
                <path d="M8 10.5a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5Z" />
                <path d="M6.9 1.3a.7.7 0 0 0-.7.6l-.1.9a5.4 5.4 0 0 0-.9.5l-.9-.3a.7.7 0 0 0-.8.3l-.7 1.2a.7.7 0 0 0 .1.9l.7.6a5.5 5.5 0 0 0 0 1l-.7.6a.7.7 0 0 0-.1.9l.7 1.2a.7.7 0 0 0 .8.3l.9-.3c.3.2.6.4.9.5l.1.9a.7.7 0 0 0 .7.6h1.4a.7.7 0 0 0 .7-.6l.1-.9c.3-.1.6-.3.9-.5l.9.3a.7.7 0 0 0 .8-.3l.7-1.2a.7.7 0 0 0-.1-.9l-.7-.6a5.5 5.5 0 0 0 0-1l.7-.6a.7.7 0 0 0 .1-.9l-.7-1.2a.7.7 0 0 0-.8-.3l-.9.3a5.4 5.4 0 0 0-.9-.5l-.1-.9a.7.7 0 0 0-.7-.6H6.9Z" />
              </svg>
              {t("sidebar.manageRemoteServers")}
            </button>
          )}
        </div>
      </Popover>
    </div>
  );
}
