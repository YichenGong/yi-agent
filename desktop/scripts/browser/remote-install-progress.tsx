/**
 * Browser-only fixture for the remote SSH install progress bar in the settings
 * panel (`RemoteSettings`) and the sidebar (`ThreadSidebar`, compact mode).
 *
 * Renders the **real** components against `src/index.css` so a screenshot proves
 * the shipped styling (track/fill contrast, badge colours, single-line
 * truncation in the narrow sidebar) rather than a lookalike. The `invoke` stub
 * only feeds the two states the components consume (`remote_list` /
 * `remote_status`).
 *
 * `window.remoteProgressProbe.setTheme(theme)` mirrors the app's `applyTheme`;
 * `shot.mjs --theme light|dark` also flips `data-theme` directly.
 */
import "../../src/index.css";
import { createRoot } from "react-dom/client";

import { RemoteSettings, type RemoteInvoke } from "../../src/RemoteSettings";
import { ThreadSidebar } from "../../src/components/ThreadSidebar";
import type { EnvironmentServer, StatusRow } from "../../src/hooks/useRemoteEnvironments";
import type { UnifiedWorkspace } from "../../src/lib/unifiedWorkspace";
import { applyTheme, type Theme } from "../../src/lib/theme";
import { DEFAULT_TAG_NAMES } from "../../src/lib/threadTags";
import { saveExpandedWorkspaces } from "../../src/lib/workspaceExpansion";

const PROGRESS = {
  transferredBytes: 6400000,
  totalBytes: 15200000,
  bytesPerSec: 327680,
  resumed: true,
} as const;

const SERVERS = [
  {
    id: "build-box",
    label: "构建机",
    host: "dev@build-box",
    port: 2222,
    binary_version: "0.1.10",
  },
  {
    id: "gpu-1",
    label: "超长名称的 GPU 训练服务器（用于验证侧边栏截断）",
    host: "dev@gpu-1.internal",
    port: 2222,
  },
];

const STATUS = {
  slots: {
    "build-box": {
      status: "installing",
      stage: "uploading",
      progress: { ...PROGRESS, mode: "zstd" },
    },
    "gpu-1": {
      status: "installing",
      stage: "downloading",
      progress: { ...PROGRESS, mode: "delta-zstd" },
    },
  },
};

const invoke: RemoteInvoke = async <T,>(command: string) => {
  if (command === "remote_enabled") return true as T;
  if (command === "remote_list") return { enabled: true, servers: SERVERS } as T;
  if (command === "remote_status") return STATUS as T;
  return null as T;
};

const ENV_SERVERS: EnvironmentServer[] = [
  { id: "build-box", label: "构建机", host: "dev@build-box", workspaces: ["/srv/remote"] },
  {
    id: "gpu-1",
    label: "超长名称的 GPU 训练服务器（用于验证侧边栏截断）",
    host: "dev@gpu-1.internal",
    workspaces: ["/srv/train"],
  },
];

const ENV_STATUSES: Record<string, StatusRow> = {
  "build-box": {
    status: "installing",
    stage: "uploading",
    progress: { ...PROGRESS },
  },
  "gpu-1": {
    status: "installing",
    stage: "downloading",
    progress: { ...PROGRESS },
  },
};

const UNIFIED: UnifiedWorkspace[] = [
  {
    kind: "remote",
    key: "remote:build-box:/srv/remote",
    slot: "build-box",
    serverId: "build-box",
    serverLabel: "构建机",
    serverHost: "dev@build-box",
    path: "/srv/remote",
    exists: true,
    connectionState: "installing",
    stage: "uploading",
    progress: { ...PROGRESS },
  },
  {
    kind: "remote",
    key: "remote:gpu-1:/srv/train",
    slot: "gpu-1",
    serverId: "gpu-1",
    serverLabel: "超长名称的 GPU 训练服务器（用于验证侧边栏截断）",
    serverHost: "dev@gpu-1.internal",
    path: "/srv/train",
    exists: true,
    connectionState: "installing",
    stage: "downloading",
    progress: { ...PROGRESS },
  },
];

saveExpandedWorkspaces(new Set(UNIFIED.map((ws) => ws.key)));

const noop = () => {};
const noopAsync = async () => true;
const noopGroupId = async () => null;
const noopListen = async () => () => {};

Object.assign(window, {
  remoteProgressProbe: {
    setTheme(theme: Theme) {
      applyTheme(theme);
    },
  },
});

function Fixture() {
  return (
    <div className="mx-auto flex min-h-screen max-w-4xl flex-col gap-6 bg-surface p-6 text-fg">
      <section data-fixture-section="settings" className="flex flex-col gap-2">
        <h2 className="text-xs text-fg-subtle">
          设置页 · 远端服务器安装中（uploading 42% · zstd / downloading 42% · delta-zstd）
        </h2>
        <div className="rounded border border-line bg-panel p-4">
          <RemoteSettings invoke={invoke} listen={noopListen} />
        </div>
      </section>
      <section data-fixture-section="sidebar" className="flex flex-col gap-2">
        <h2 className="text-xs text-fg-subtle">
          侧边栏 · 远端工作区安装中（compact，单行截断）
        </h2>
        <div className="flex h-[480px] overflow-hidden rounded border border-line bg-surface">
          <ThreadSidebar
            groups={[]}
            workspaces={[]}
            currentId={null}
            revealRequest={null}
            pinned={[]}
            statuses={new Map()}
            runningSubagents={0}
            unread={new Map()}
            onSelect={noop}
            onRename={noop}
            onDelete={noop}
            onFork={noop}
            onTogglePin={noop}
            onSetTag={noop}
            onBatchDelete={noop}
            onBatchFork={noop}
            onBatchTogglePin={noop}
            onBatchSetTag={noop}
            onCreateGroup={noopGroupId}
            onUpdateGroup={noopAsync}
            onSetGroupMembers={noopAsync}
            onDeleteGroup={noopAsync}
            onError={noop}
            tagNames={DEFAULT_TAG_NAMES}
            onReorderPinned={noop}
            onNew={noop}
            onRemoveWorkspace={noop}
            onBrowse={noop}
            onOpenKanban={noop}
            kanbanAdded={[]}
            onAddKanban={noop}
            onRemoveKanban={noop}
            activeKanbanProject={null}
            isMobile={false}
            onCollapseSidebar={noop}
            statusStale={false}
            onOpenSettings={noop}
            onLinkFolder={noop}
            onUnlinkFolder={noop}
            leadAgentEnabled={false}
            environmentSwitcher={null}
            remoteEnabled
            unifiedWorkspaces={UNIFIED}
            environmentServers={ENV_SERVERS}
            environmentStatuses={ENV_STATUSES}
          />
          <div className="min-w-0 flex-1 bg-surface" />
        </div>
      </section>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
