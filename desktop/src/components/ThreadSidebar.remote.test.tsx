/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, fireEvent, cleanup, screen, waitFor } from "@testing-library/react";
import type { ComponentProps } from "react";
import { ThreadSidebar } from "./ThreadSidebar";
import { DEFAULT_TAG_NAMES } from "../lib/threadTags";
import type { ThreadSummary, WorkspaceGroup } from "../lib/protocol";
import type { EnvironmentServer, StatusRow } from "../hooks/useRemoteEnvironments";
import type { UnifiedWorkspace } from "../lib/unifiedWorkspace";
import { saveExpandedWorkspaces } from "../lib/workspaceExpansion";
import { LOCAL_SLOT } from "../lib/slots";

afterEach(() => {
  cleanup();
  localStorage.clear();
});

const SERVER: EnvironmentServer = {
  id: "gpu-1",
  label: "构建机",
  host: "dev@build-box",
  workspaces: ["/srv/remote"],
};

const REMOTE_KEY = "remote:gpu-1:/srv/remote";

function remoteWorkspace(overrides: Partial<UnifiedWorkspace> = {}): UnifiedWorkspace {
  return {
    kind: "remote",
    key: REMOTE_KEY,
    slot: "gpu-1",
    serverId: "gpu-1",
    serverLabel: "构建机",
    serverHost: "dev@build-box",
    path: "/srv/remote",
    exists: true,
    connectionState: "disconnected",
    ...overrides,
  } as UnifiedWorkspace;
}

const remoteThread: ThreadSummary = {
  thread_id: "r1",
  cwd: "/srv/remote",
  model: "m",
  created_at: 0,
  updated_at: 0,
  title: "remote-thread",
};

const remoteGroups: Record<string, WorkspaceGroup[]> = {
  "gpu-1": [
    {
      workspace: "/srv/remote",
      exists: true,
      threads: [remoteThread],
    },
  ],
};

function props(
  overrides: Partial<ComponentProps<typeof ThreadSidebar>> = {},
): ComponentProps<typeof ThreadSidebar> {
  return {
    groups: [],
    workspaces: [],
    currentId: null,
    pinned: [],
    statuses: new Map(),
    unread: new Map(),
    onSelect: vi.fn(),
    onRename: vi.fn(),
    onDelete: vi.fn(),
    onFork: vi.fn(),
    onTogglePin: vi.fn(),
    onReorderPinned: vi.fn(),
    onNew: vi.fn(),
    onRemoveWorkspace: vi.fn(),
    onBrowse: vi.fn(),
    onOpenSettings: vi.fn(),
    onLinkFolder: vi.fn(),
    onUnlinkFolder: vi.fn(),
    tagNames: DEFAULT_TAG_NAMES,
    onSetTag: vi.fn(),
    onCreateGroup: vi.fn().mockResolvedValue(true),
    onUpdateGroup: vi.fn().mockResolvedValue(true),
    onSetGroupMembers: vi.fn().mockResolvedValue(true),
    onDeleteGroup: vi.fn().mockResolvedValue(true),
    onError: vi.fn(),
    ...overrides,
  };
}

function renderSidebar(
  overrides: Partial<ComponentProps<typeof ThreadSidebar>> = {},
  seedExpanded = false,
) {
  const p = props(overrides);
  if (seedExpanded) {
    saveExpandedWorkspaces(new Set([REMOTE_KEY]));
  }
  return render(<ThreadSidebar {...p} />);
}

describe("ThreadSidebar remote workspaces", () => {
  it("renders remote workspaces with server badge and status dot when remoteEnabled", () => {
    const { container } = renderSidebar({
      remoteEnabled: true,
      unifiedWorkspaces: [remoteWorkspace()],
      environmentServers: [SERVER],
      environmentStatuses: { "gpu-1": { status: "disconnected" } },
    });

    const row = container.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`);
    expect(row).not.toBeNull();
    expect(row!.textContent).toContain("remote");
    expect(row!.textContent).toContain("构建机");
    expect(row!.querySelector("[data-remote-server-badge]")).not.toBeNull();
    expect(
      row!.querySelector("[data-remote-status-dot]")?.getAttribute("data-status"),
    ).toBe("disconnected");
  });

  it("renders no remote workspaces when remoteEnabled is false", () => {
    const { container } = renderSidebar({
      remoteEnabled: false,
      unifiedWorkspaces: [remoteWorkspace()],
      environmentServers: [SERVER],
    });
    expect(container.querySelector("[data-remote-workspace]")).toBeNull();
  });

  it("expanding an unconnected remote workspace requests connection and shows inline status", () => {
    const onConnectRemoteWorkspace = vi.fn();
    const { container } = renderSidebar({
      remoteEnabled: true,
      unifiedWorkspaces: [remoteWorkspace()],
      environmentServers: [SERVER],
      onConnectRemoteWorkspace,
    });

    const caret = container.querySelector(
      `[data-remote-workspace="${REMOTE_KEY}"] button`,
    )!;
    fireEvent.click(caret);

    expect(onConnectRemoteWorkspace).toHaveBeenCalledWith("gpu-1");
    expect(
      container.querySelector(`[data-remote-status-row="connecting"]`),
    ).not.toBeNull();
    expect(container.textContent).toContain("正在连接 构建机");
  });

  it("renders an offline row with a connect button for a persisted-expanded disconnected workspace", () => {
    const onConnectRemoteWorkspace = vi.fn();
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [remoteWorkspace({ connectionState: "disconnected" })],
        environmentServers: [SERVER],
        onConnectRemoteWorkspace,
      },
      true,
    );

    const row = container.querySelector(`[data-remote-status-row="disconnected"]`);
    expect(row).not.toBeNull();
    expect(row!.textContent).toContain("未连接到 构建机");
    // 不再卡在「正在连接…」：持久化的展开态在重启后服务器是断开的。
    expect(container.textContent).not.toContain("正在连接 构建机");
    const connect = container.querySelector("[data-remote-connect]")!;
    expect(connect).not.toBeNull();
    fireEvent.click(connect);
    expect(onConnectRemoteWorkspace).toHaveBeenCalledWith("gpu-1");
  });

  it("clears the optimistic connecting row once the workspace leaves disconnected", () => {
    const onConnectRemoteWorkspace = vi.fn();
    saveExpandedWorkspaces(new Set([REMOTE_KEY]));
    const base = props({
      remoteEnabled: true,
      unifiedWorkspaces: [remoteWorkspace({ connectionState: "disconnected" })],
      environmentServers: [SERVER],
      onConnectRemoteWorkspace,
    });
    const { container, rerender } = render(<ThreadSidebar {...base} />);

    fireEvent.click(container.querySelector("[data-remote-connect]")!);
    expect(container.querySelector('[data-remote-status-row="connecting"]')).not.toBeNull();

    rerender(
      <ThreadSidebar
        {...base}
        unifiedWorkspaces={[remoteWorkspace({ connectionState: "connected" })]}
      />,
    );
    rerender(
      <ThreadSidebar
        {...base}
        unifiedWorkspaces={[remoteWorkspace({ connectionState: "disconnected" })]}
      />,
    );

    expect(container.querySelector('[data-remote-status-row="disconnected"]')).not.toBeNull();
    expect(container.querySelector("[data-remote-connect]")).not.toBeNull();
    expect(container.textContent).not.toContain("正在连接 构建机");
  });

  it("clears optimistic connecting state when onConnectRemoteWorkspace resolves to null", async () => {
    let resolveConnect!: (value: unknown) => void;
    const onConnectRemoteWorkspace = vi.fn(
      () =>
        new Promise((resolve) => {
          resolveConnect = resolve;
        }),
    );
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [remoteWorkspace({ connectionState: "disconnected" })],
        environmentServers: [SERVER],
        onConnectRemoteWorkspace,
      },
      // 只有展开态才渲染离线行与「连接」按钮（与上面的持久化展开用例同形）。
      true,
    );

    const connectBtn = container.querySelector("[data-remote-connect]");
    expect(connectBtn).not.toBeNull();
    fireEvent.click(connectBtn!);
    expect(container.querySelector('[data-remote-status-row="connecting"]')).not.toBeNull();

    resolveConnect(null);
    await waitFor(() => {
      expect(container.querySelector('[data-remote-status-row="connecting"]')).toBeNull();
    });
  });

  it("clears optimistic connecting state when onConnectRemoteWorkspace rejects", async () => {
    let rejectConnect!: (reason?: unknown) => void;
    const onConnectRemoteWorkspace = vi.fn(
      () =>
        new Promise((_resolve, reject) => {
          rejectConnect = reject;
        }),
    );
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [remoteWorkspace({ connectionState: "disconnected" })],
        environmentServers: [SERVER],
        onConnectRemoteWorkspace,
      },
      true,
    );

    fireEvent.click(container.querySelector("[data-remote-connect]")!);
    expect(container.querySelector('[data-remote-status-row="connecting"]')).not.toBeNull();

    rejectConnect(new Error("boom"));
    await waitFor(() => {
      expect(container.querySelector('[data-remote-status-row="connecting"]')).toBeNull();
    });
  });

  it("shows installing stage text from status row", () => {
    const statuses: Record<string, StatusRow> = {
      "gpu-1": { status: "installing", stage: "download" },
    };
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [remoteWorkspace({ connectionState: "installing", stage: "download" })],
        environmentServers: [SERVER],
        environmentStatuses: statuses,
      },
      true,
    );
    expect(container.querySelector(`[data-remote-status-row="installing"]`)).not.toBeNull();
    expect(container.textContent).toContain("正在安装远端组件");
  });

  it("renders a compact install progress bar from workspace progress", () => {
    const progress = {
      transferredBytes: 6400000,
      totalBytes: 15200000,
      bytesPerSec: 327680,
      resumed: true,
    };
    const statuses: Record<string, StatusRow> = {
      "gpu-1": { status: "installing", stage: "uploading", progress },
    };
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [
          remoteWorkspace({
            connectionState: "installing",
            stage: "uploading",
            progress,
          }),
        ],
        environmentServers: [SERVER],
        environmentStatuses: statuses,
      },
      true,
    );
    const row = container.querySelector(`[data-remote-status-row="installing"]`);
    expect(row).not.toBeNull();
    const bar = row!.querySelector('[role="progressbar"]');
    expect(bar).not.toBeNull();
    expect(bar!.getAttribute("aria-valuenow")).toBe("42");
    expect(row!.textContent).toContain("42%");
    // Stage is localized (no raw `uploading` suffix), and the pinned percent
    // detail lives outside the truncating label node.
    expect(row!.textContent).toContain("正在上传到远端…");
    expect(row!.textContent).not.toContain("uploading");
    const labelEl = row!.querySelector(".truncate");
    expect(labelEl).not.toBeNull();
    expect(labelEl!.textContent).toContain("正在安装远端组件");
    expect(labelEl!.textContent).not.toContain("42%");
    const detailEl = row!.querySelector(".shrink-0.tabular-nums, .tabular-nums > .shrink-0");
    expect(detailEl?.textContent).toBe("42% · 320 KB/s");
  });

  it("shows the local dev build stage label and live detail in the compact row", () => {
    const progress = {
      transferredBytes: 0,
      mode: "zigbuild",
      detail: "serde (7, 9s)",
    };
    const statuses: Record<string, StatusRow> = {
      "gpu-1": { status: "installing", stage: "building", progress },
    };
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [
          remoteWorkspace({
            connectionState: "installing",
            stage: "building",
            progress,
          }),
        ],
        environmentServers: [SERVER],
        environmentStatuses: statuses,
      },
      true,
    );
    const row = container.querySelector(`[data-remote-status-row="installing"]`);
    expect(row).not.toBeNull();
    // 编译阶段没有总量：仍是不确定态（不能编百分比），并展示实时的编译细节。
    expect(row!.querySelector('[role="progressbar"]')!.getAttribute("aria-valuenow")).toBeNull();
    expect(row!.textContent).toContain("正在本地编译开发版…");
    expect(row!.textContent).toContain("serde (7, 9s)");
    expect(row!.textContent).not.toContain("0 B");
  });

  it("shows error with retry, trust host (only for host_key_untrusted) and settings", () => {
    const onRetryRemoteConnect = vi.fn();
    const onTrustRemoteHost = vi.fn();
    const onOpenRemoteSettings = vi.fn();
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [
          remoteWorkspace({
            connectionState: "error",
            errorCode: "host_key_untrusted",
            lastError: "fingerprint changed",
          }),
        ],
        environmentServers: [SERVER],
        onRetryRemoteConnect,
        onTrustRemoteHost,
        onOpenRemoteSettings,
      },
      true,
    );

    const row = container.querySelector(`[data-remote-status-row="error"]`);
    expect(row).not.toBeNull();
    expect(row!.textContent).toContain("fingerprint changed");

    fireEvent.click(container.querySelector("[data-remote-retry]")!);
    expect(onRetryRemoteConnect).toHaveBeenCalledWith("gpu-1");

    fireEvent.click(container.querySelector("[data-remote-trust-host]")!);
    expect(onTrustRemoteHost).toHaveBeenCalledWith("gpu-1");

    fireEvent.click(container.querySelector("[data-remote-open-settings]")!);
    expect(onOpenRemoteSettings).toHaveBeenCalledWith(false);
  });

  it("hides trust host button when errorCode is not host_key_untrusted", () => {
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [
          remoteWorkspace({ connectionState: "error", errorCode: "auth_failed", lastError: "auth" }),
        ],
        environmentServers: [SERVER],
      },
      true,
    );
    expect(container.querySelector("[data-remote-trust-host]")).toBeNull();
    expect(container.querySelector("[data-remote-retry]")).not.toBeNull();
  });

  it("remote context menu: new thread here, disconnect, remove from list", () => {
    const onNew = vi.fn();
    const onDisconnectRemoteServer = vi.fn();
    const onRemoveRemoteWorkspace = vi.fn();
    const { container } = renderSidebar({
      remoteEnabled: true,
      unifiedWorkspaces: [remoteWorkspace({ connectionState: "connected" })],
      environmentServers: [SERVER],
      onNew,
      onDisconnectRemoteServer,
      onRemoveRemoteWorkspace,
    });

    fireEvent.contextMenu(
      container.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`)!,
    );
    const menu = container.querySelector("[data-remote-menu]")!;
    expect(menu).not.toBeNull();

    fireEvent.click(container.querySelector("[data-remote-menu-new]")!);
    expect(onNew).toHaveBeenCalledWith("/srv/remote", "gpu-1");

    fireEvent.contextMenu(
      container.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`)!,
    );
    fireEvent.click(container.querySelector("[data-remote-menu-disconnect]")!);
    expect(onDisconnectRemoteServer).toHaveBeenCalledWith("gpu-1");

    fireEvent.contextMenu(
      container.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`)!,
    );
    fireEvent.click(container.querySelector("[data-remote-menu-remove]")!);
    expect(onRemoveRemoteWorkspace).toHaveBeenCalledWith("gpu-1", "/srv/remote");
  });

  it("hides disconnect item when server is disconnected", () => {
    const { container } = renderSidebar({
      remoteEnabled: true,
      unifiedWorkspaces: [remoteWorkspace({ connectionState: "disconnected" })],
      environmentServers: [SERVER],
    });
    fireEvent.contextMenu(
      container.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`)!,
    );
    expect(container.querySelector("[data-remote-menu-disconnect]")).toBeNull();
  });

  it("renders remote threads and selects them with their slot", () => {
    const onSelect = vi.fn();
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [remoteWorkspace({ connectionState: "connected" })],
        environmentServers: [SERVER],
        groupsBySlot: remoteGroups,
        onSelect,
        activeSlot: "gpu-1",
      },
      true,
    );
    const row = container.querySelector('[data-thread-row="r1"]')!;
    expect(row).not.toBeNull();
    fireEvent.click(row);
    expect(onSelect).toHaveBeenCalledWith("r1", { slot: "gpu-1" });
  });

  it("routes thread context-menu actions to the thread's own slot", () => {
    const onDelete = vi.fn();
    const onFork = vi.fn();
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [remoteWorkspace({ connectionState: "connected" })],
        environmentServers: [SERVER],
        groupsBySlot: remoteGroups,
        activeSlot: "gpu-1",
        onDelete,
        onFork,
      },
      true,
    );

    const row = container.querySelector('[data-thread-row="r1"]')!;
    fireEvent.contextMenu(row);
    fireEvent.click(container.querySelector("[data-fork-thread]")!);
    expect(onFork).toHaveBeenCalledWith("r1", "gpu-1");

    fireEvent.contextMenu(row);
    fireEvent.click(screen.getByText("删除"));
    expect(onDelete).toHaveBeenCalledWith("r1", "gpu-1");
  });

  it("mix-sorts local and connected remote workspaces by most recent input time and keeps disconnected remotes at the bottom", () => {
    const server2: EnvironmentServer = {
      id: "gpu-2",
      label: "训练机",
      host: "dev@train-box",
      workspaces: ["/srv/offline", "/srv/fresh"],
    };
    const { container } = renderSidebar({
      remoteEnabled: true,
      groups: [
        {
          workspace: "/local/old",
          exists: true,
          threads: [
            {
              thread_id: "l-old",
              cwd: "/local/old",
              model: "m",
              created_at: 100,
              updated_at: 100,
              last_input_at: 100,
              title: "local-old",
            },
          ],
        },
        {
          workspace: "/local/empty",
          exists: true,
          threads: [],
        },
        {
          workspace: "/local/mid",
          exists: true,
          threads: [
            {
              thread_id: "l-mid",
              cwd: "/local/mid",
              model: "m",
              created_at: 300,
              updated_at: 300,
              last_input_at: 300,
              title: "local-mid",
            },
          ],
        },
      ],
      workspaces: [
        { path: "/local/old", exists: true },
        { path: "/local/empty", exists: true },
        { path: "/local/mid", exists: true },
      ],
      unifiedWorkspaces: [
        remoteWorkspace({
          key: "remote:gpu-1:/srv/remote",
          slot: "gpu-1",
          serverId: "gpu-1",
          path: "/srv/remote",
          connectionState: "connected",
        }),
        remoteWorkspace({
          key: "remote:gpu-2:/srv/offline",
          slot: "gpu-2",
          serverId: "gpu-2",
          serverLabel: "训练机",
          serverHost: "dev@train-box",
          path: "/srv/offline",
          connectionState: "disconnected",
        }),
        remoteWorkspace({
          key: "remote:gpu-2:/srv/fresh",
          slot: "gpu-2",
          serverId: "gpu-2",
          serverLabel: "训练机",
          serverHost: "dev@train-box",
          path: "/srv/fresh",
          connectionState: "connected",
        }),
      ],
      groupsBySlot: {
        "gpu-1": [
          {
            workspace: "/srv/remote",
            exists: true,
            threads: [
              {
                thread_id: "r-mid-high",
                cwd: "/srv/remote",
                model: "m",
                created_at: 200,
                updated_at: 200,
                last_input_at: 200,
                title: "remote-200",
              },
            ],
          },
        ],
        "gpu-2": [
          {
            workspace: "/srv/fresh",
            exists: true,
            threads: [
              {
                thread_id: "r-top",
                cwd: "/srv/fresh",
                model: "m",
                created_at: 500,
                updated_at: 500,
                last_input_at: 500,
                title: "remote-500",
              },
            ],
          },
        ],
      },
      environmentServers: [SERVER, server2],
      environmentStatuses: {
        "gpu-1": { status: "connected" },
        "gpu-2": { status: "connected" },
      },
    });

    const headers = Array.from(
      container.querySelectorAll<HTMLElement>("[data-ws-header], [data-remote-workspace]"),
    ).map(
      (el) => el.getAttribute("data-ws-header") ?? el.getAttribute("data-remote-workspace"),
    );

    expect(headers).toEqual([
      "remote:gpu-2:/srv/fresh",
      "/local/mid",
      "remote:gpu-1:/srv/remote",
      "/local/old",
      "/local/empty",
      "remote:gpu-2:/srv/offline",
    ]);
  });
});

describe("ThreadSidebar remote kanban", () => {
  const REMOTE_APP_KEY = "remote:gpu-1:/srv/app";

  function remoteWorkspaceAt(
    path: string,
    overrides: Partial<UnifiedWorkspace> = {},
  ): UnifiedWorkspace {
    return remoteWorkspace({
      key: `remote:gpu-1:${path}`,
      path,
      ...overrides,
    });
  }

  it("hides kanban menu items for a disconnected remote workspace", () => {
    const { container } = renderSidebar({
      remoteEnabled: true,
      unifiedWorkspaces: [remoteWorkspace({ connectionState: "disconnected" })],
      environmentServers: [SERVER],
      kanbanAddedBySlot: { "gpu-1": ["/srv/remote"] },
      onAddKanban: vi.fn(),
      onOpenKanban: vi.fn(),
      onRemoveKanban: vi.fn(),
    });

    fireEvent.contextMenu(
      container.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`)!,
    );
    expect(container.querySelector("[data-remote-menu-add-kanban]")).toBeNull();
    expect(container.querySelector("[data-remote-menu-open-kanban]")).toBeNull();
    expect(container.querySelector("[data-remote-menu-remove-kanban]")).toBeNull();
  });

  it("hides kanban menu items for a missing connected remote workspace", () => {
    const { container } = renderSidebar({
      remoteEnabled: true,
      unifiedWorkspaces: [
        remoteWorkspace({ connectionState: "connected", exists: false }),
      ],
      environmentServers: [SERVER],
      kanbanAddedBySlot: { "gpu-1": ["/srv/remote"] },
      onAddKanban: vi.fn(),
      onOpenKanban: vi.fn(),
      onRemoveKanban: vi.fn(),
    });

    fireEvent.contextMenu(
      container.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`)!,
    );
    expect(container.querySelector("[data-remote-menu-add-kanban]")).toBeNull();
    expect(container.querySelector("[data-remote-menu-open-kanban]")).toBeNull();
    expect(container.querySelector("[data-remote-menu-remove-kanban]")).toBeNull();
  });

  it("adds kanban for a connected existing remote workspace", () => {
    const onAddKanban = vi.fn();
    const { container } = renderSidebar({
      remoteEnabled: true,
      unifiedWorkspaces: [remoteWorkspace({ connectionState: "connected" })],
      environmentServers: [SERVER],
      kanbanAddedBySlot: { "gpu-1": [] },
      onAddKanban,
    });

    fireEvent.contextMenu(
      container.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`)!,
    );
    const addItem = container.querySelector("[data-remote-menu-add-kanban]");
    expect(addItem).not.toBeNull();
    expect(container.querySelector("[data-remote-menu-open-kanban]")).toBeNull();
    expect(container.querySelector("[data-remote-menu-remove-kanban]")).toBeNull();

    fireEvent.click(addItem!);
    expect(onAddKanban).toHaveBeenCalledWith("/srv/remote", "gpu-1");
  });

  it("opens and removes kanban from the remote context menu", () => {
    const onOpenKanban = vi.fn();
    const onRemoveKanban = vi.fn();
    const { container } = renderSidebar({
      remoteEnabled: true,
      unifiedWorkspaces: [remoteWorkspace({ connectionState: "connected" })],
      environmentServers: [SERVER],
      kanbanAddedBySlot: { "gpu-1": ["/srv/remote"] },
      onOpenKanban,
      onRemoveKanban,
    });
    const header = container.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`)!;

    fireEvent.contextMenu(header);
    expect(container.querySelector("[data-remote-menu-add-kanban]")).toBeNull();
    fireEvent.click(container.querySelector("[data-remote-menu-open-kanban]")!);
    expect(onOpenKanban).toHaveBeenCalledWith("/srv/remote", "gpu-1");

    fireEvent.contextMenu(header);
    fireEvent.click(container.querySelector("[data-remote-menu-remove-kanban]")!);
    expect(onRemoveKanban).toHaveBeenCalledWith("/srv/remote", "gpu-1");
  });

  it("renders the persistent kanban row above remote threads and opens it with the remote slot", () => {
    const onOpenKanban = vi.fn();
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [remoteWorkspace({ connectionState: "connected" })],
        environmentServers: [SERVER],
        groupsBySlot: remoteGroups,
        kanbanAddedBySlot: { "gpu-1": ["/srv/remote"] },
        onOpenKanban,
      },
      true,
    );

    const row = container.querySelector(`[data-kanban-row="${REMOTE_KEY}"]`);
    expect(row).not.toBeNull();
    const threadRow = container.querySelector('[data-thread-row="r1"]');
    expect(threadRow).not.toBeNull();
    expect(
      row!.compareDocumentPosition(threadRow!) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    fireEvent.click(row!);
    expect(onOpenKanban).toHaveBeenCalledWith("/srv/remote", "gpu-1");
  });

  it("highlights only the remote kanban row when the same path is added locally and remotely", () => {
    saveExpandedWorkspaces(new Set([REMOTE_APP_KEY, "/srv/app"]));
    const { container } = renderSidebar({
      remoteEnabled: true,
      unifiedWorkspaces: [
        remoteWorkspaceAt("/srv/app", { connectionState: "connected" }),
      ],
      environmentServers: [SERVER],
      groups: [{ workspace: "/srv/app", exists: true, threads: [] }],
      workspaces: [{ path: "/srv/app", exists: true }],
      kanbanAddedBySlot: { local: ["/srv/app"], "gpu-1": ["/srv/app"] },
      activeKanban: { slot: "gpu-1", project: "/srv/app" },
    });

    const remoteRow = container.querySelector(`[data-kanban-row="${REMOTE_APP_KEY}"]`);
    expect(remoteRow).not.toBeNull();
    expect(remoteRow!.getAttribute("aria-current")).toBe("page");

    const localRow = container.querySelector('[data-kanban-row="/srv/app"]');
    expect(localRow).not.toBeNull();
    expect(localRow!.getAttribute("aria-current")).toBeNull();
  });
});

describe("ThreadSidebar add menu", () => {
  it("opens add menu when remoteEnabled and dispatches local/remote/manage actions", () => {
    const onBrowse = vi.fn();
    const onBrowseRemoteServer = vi.fn();
    const onOpenRemoteSettings = vi.fn();
    const { container } = renderSidebar({
      remoteEnabled: true,
      environmentServers: [SERVER],
      onBrowse,
      onBrowseRemoteServer,
      onOpenRemoteSettings,
    });

    const add = container.querySelector("[data-sidebar-add-workspace]")!;
    fireEvent.click(add);
    expect(container.querySelector("[data-sidebar-add-menu]")).not.toBeNull();

    fireEvent.click(container.querySelector("[data-sidebar-add-local]")!);
    expect(onBrowse).toHaveBeenCalledTimes(1);
    expect(onBrowseRemoteServer).not.toHaveBeenCalled();

    fireEvent.click(add);
    fireEvent.click(container.querySelector('[data-sidebar-add-remote="gpu-1"]')!);
    expect(onBrowseRemoteServer).toHaveBeenCalledWith("gpu-1");

    fireEvent.click(add);
    fireEvent.click(container.querySelector("[data-sidebar-manage-remote]")!);
    expect(onOpenRemoteSettings).toHaveBeenCalledWith(false);
  });

  it("keeps direct local browse when remoteEnabled is false", () => {
    const onBrowse = vi.fn();
    const { container } = renderSidebar({ onBrowse });
    fireEvent.click(container.querySelector("[data-sidebar-add-workspace]")!);
    expect(onBrowse).toHaveBeenCalledTimes(1);
    expect(container.querySelector("[data-sidebar-add-menu]")).toBeNull();
  });
});

describe("ThreadSidebar unified sidebar fixes", () => {
  const localThread: ThreadSummary = {
    thread_id: "l1",
    cwd: "/local/proj",
    model: "m",
    created_at: 0,
    updated_at: 0,
    title: "local-thread",
  };
  const localGroups: WorkspaceGroup[] = [
    { workspace: "/local/proj", exists: true, threads: [localThread] },
  ];

  it("shows pending-approval dots on background remote workspace and thread rows", () => {
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [remoteWorkspace({ connectionState: "connected" })],
        groupsBySlot: remoteGroups,
        activeSlot: LOCAL_SLOT,
        environmentServers: [SERVER],
        pendingApprovalsBySlot: {
          "gpu-1": [
            {
              id: "a1",
              params: {
                thread_id: "r1",
                turn_id: "turn-1",
                request_id: 1,
                tool_name: "bash",
                tool_input: { command: "ls" },
                prefix_suggestion: null,
                kind: "Normal",
              },
            },
          ],
        },
      },
      true,
    );

    expect(container.querySelector("[data-remote-approval-dot]")).not.toBeNull();
    expect(container.querySelector("[data-approval-dot]")).not.toBeNull();
  });

  it("hides the pending-approval dot when the remote slot is the active view", () => {
    const { container } = renderSidebar(
      {
        remoteEnabled: true,
        unifiedWorkspaces: [remoteWorkspace({ connectionState: "connected" })],
        groupsBySlot: remoteGroups,
        activeSlot: "gpu-1",
        environmentServers: [SERVER],
        pendingApprovalsBySlot: {
          "gpu-1": [
            {
              id: "a1",
              params: {
                thread_id: "r1",
                turn_id: "turn-1",
                request_id: 1,
                tool_name: "bash",
                tool_input: {},
                prefix_suggestion: null,
                kind: "Normal",
              },
            },
          ],
        },
      },
      true,
    );

    expect(container.querySelector("[data-remote-approval-dot]")).toBeNull();
    expect(container.querySelector("[data-approval-dot]")).toBeNull();
  });

  it("routes local workspace actions to LOCAL_SLOT while a remote slot is active", () => {
    const onNew = vi.fn();
    const onRemoveWorkspace = vi.fn();
    const onLinkFolder = vi.fn();
    const { container } = renderSidebar({
      remoteEnabled: true,
      activeSlot: "gpu-1",
      groups: localGroups,
      workspaces: [{ path: "/local/proj", exists: true }],
      onNew,
      onRemoveWorkspace,
      onLinkFolder,
    });

    const header = container.querySelector('[data-ws-header="/local/proj"]')!;
    fireEvent.contextMenu(header);
    fireEvent.click(screen.getByText("New thread here"));
    expect(onNew).toHaveBeenCalledWith("/local/proj", LOCAL_SLOT);

    fireEvent.contextMenu(header);
    fireEvent.click(screen.getByText("关联文件夹…"));
    expect(onLinkFolder).toHaveBeenCalledWith("/local/proj", LOCAL_SLOT);

    fireEvent.contextMenu(header);
    fireEvent.click(screen.getByText("Remove from list"));
    expect(onRemoveWorkspace).toHaveBeenCalledWith("/local/proj", LOCAL_SLOT);
  });
});
