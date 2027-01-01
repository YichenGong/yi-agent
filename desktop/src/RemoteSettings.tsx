import { useCallback, useEffect, useState } from "react";
import { getActiveLocale, t as translate, useI18n } from "./lib/i18n";
import { InstallProgressBar } from "./components/InstallProgressBar";
import type { RemoteInstallProgress } from "./lib/formatTransfer";
import { normalizeInstallProgress } from "./hooks/useRemoteEnvironments";
import {
  SETTINGS_BTN_DANGER,
  SETTINGS_BTN_GHOST,
  SETTINGS_BTN_PRIMARY,
  SETTINGS_BTN_SECONDARY,
  SETTINGS_INPUT_CLASS,
  SettingsBanner,
  SettingsEmptyState,
  SettingsSection,
} from "./components/settings/SettingsPrimitives";
import { PlusIcon, ServerIcon } from "./components/settings/SettingsIcons";

/**
 * 「远程服务器」设置面板：增删 SSH 服务器、看连接/安装状态、手动连接、管理远程工作区与模型配置入口。
 *
 * 三条设计约束都来自 spec：
 * 1. **闸门关时整个面板不渲染**（§5.3.1）——`remote_enabled` 为 false 就
 *    `return null`，不是渲染一个灰掉的表单。dev-only 功能在 stable 上不该有
 *    任何痕迹。
 * 2. **连接状态是服务器的一种属性，不是配置**（§6.2）——一台服务器可以被多台
 *    项目共用，`remote.json` 里只存 `label`/`host`/`port`/`binary_version`。
 *    v1 的 `local_path`/`remote_path`/`remote_arch` 已随「每项目一个 profile」的
 *    模型一起消失，这里也不再让用户填。
 * 3. **断线要给出可读原因 + 手动重连**（§4.3 第 2 条）——远端 5 次连续失败后
 *    停止自动重试，此时如果只说「已断开」，用户唯一的选项是无意义地等待。
 *
 * 状态一律以 `app-server://status/<id>` 事件为准：宿主才是连接的所有者，轮询
 * `remote_status` 只能看到自己问的那一刻。两者都接（首屏问一次、之后靠事件）。
 */

/** 一条服务器的稳定字段（`remote_list` 的 `servers[]`）。 */
export interface RemoteServerView {
  id: string;
  label: string;
  host: string;
  port?: number | null;
  remote_arch?: string | null;
  binary_version?: string | null;
  /** 该服务器已添加的远程工作区绝对路径（`remote.json` 的 `workspaces`）。 */
  workspaces?: string[];
}

/** 用户可编辑的字段。新增时 `id` 缺省（由宿主生成），编辑时带上原 `id` 以便原位更新。 */
export interface RemoteServerDraft {
  id?: string;
  label: string;
  host: string;
  port: string;
  binary_version: string;
}

/**
 * 一台服务器的运行态。
 *
 * `state` 取自 status 事件的 `state`（小写：`disconnected`/`installing`/
 * `connecting`/`connected`）；`stage` 只在安装过程中有意义；`reason` 是给用户
 * 看的一句话（可能是 ssh 的 stderr 摘要）；`errorCode` 是**可判别**的机器码，
 * 界面据此给出针对性的补救入口（`host_key_untrusted` / `remote_binary_missing`）；
 * `runningVersion` 是宿主**实际拉起**的远端组件版本——它与配置里的目标版本
 * 可以不同（改了配置但还没重连），所以两者分开显示。
 */
export interface RemoteSlotState {
  status: string;
  stage?: string | null;
  reason?: string | null;
  errorCode?: string | null;
  /** 安装期间的字节进度；非安装态或宿主没推进度时为 `null`。 */
  progress?: RemoteInstallProgress | null;
  /** 宿主当前实际运行的远端组件版本；未连接或未知时为 `null`。 */
  runningVersion?: string | null;
}

/** 归一化 IPC 里来的 `runningVersion`：非字符串或空白都当作「没有」。 */
function parseRunningVersion(raw: unknown): string | null {
  return typeof raw === "string" && raw.trim() !== "" ? raw.trim() : null;
}

/**
 * 把 IPC 里来路不明的 `progress` 归一化成 `RemoteInstallProgress | null`。
 * 复用 hooks 里的同一套规则（缺 `transferredBytes` 或类型不对一律当作没有进度），
 * 确保设置页与侧边栏显示的是同一个值。
 */
function parseProgress(raw: unknown): RemoteInstallProgress | null {
  if (raw === null || typeof raw !== "object") return null;
  return normalizeInstallProgress(raw as RemoteInstallProgress);
}

/** 宿主 IPC 接缝。可注入是为了让组件在测试里不碰真实 Tauri。 */
export type RemoteInvoke = <T = unknown>(
  command: string,
  args?: Record<string, unknown>,
) => Promise<T>;

/**
 * 状态事件的订阅接缝。
 *
 * 单独抽出来而不是在组件里直接 `import("@tauri-apps/api/event")`：测试需要一条
 * 「宿主推来一帧」的路径，而 vitest 里没有事件总线。缺省实现懒加载真实模块，
 * 不可用（浏览器/测试）时返回一个空的退订函数——进度只是附加信息，不该让面板崩。
 */
export type RemoteStatusListener = (
  event: string,
  handler: (payload: {
    state?: unknown;
    stage?: unknown;
    reason?: unknown;
    errorCode?: unknown;
    progress?: unknown;
    runningVersion?: unknown;
  }) => void,
) => Promise<() => void>;

export const defaultStatusListener: RemoteStatusListener = async (event, handler) => {
  try {
    const { listen } = await import("@tauri-apps/api/event");
    const off = await listen<{
      state?: unknown;
      stage?: unknown;
      reason?: unknown;
      errorCode?: unknown;
      progress?: unknown;
      runningVersion?: unknown;
    }>(event, (e) => handler(e.payload ?? {}));
    return off;
  } catch {
    return () => {};
  }
};

/**
 * 真实的 Tauri `invoke`，懒加载。
 *
 * 动态 import 而非顶层 import：`@tauri-apps/api` 在非 Tauri 环境（浏览器里跑
 * 前端、vitest 默认 node 环境）会抛，而 `SettingsDialog` 在那种环境下也要能
 * 渲染出其余 Tab。
 */
export const defaultHostInvoke: RemoteInvoke = async <T,>(
  command: string,
  args?: Record<string, unknown>,
) => {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<T>(command, args);
};

/**
 * 选一个本地可执行文件交给后端上传（路径 3）。
 *
 * 用 Tauri 的对话框插件而不是让用户手打路径：远端环境多半在另一台机器上折腾，
 * 打错一个字符得到的是「scp 失败」而不是「路径不存在」。
 *
 * 返回 null 表示用户取消。插件不可用（浏览器里跑测试）时也返回 null——
 * 这个入口是兜底，不该因为它而让整个设置页崩掉。
 */
export async function pickLocalBinary(): Promise<string | null> {
  try {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const picked = await open({ multiple: false, directory: false });
    return typeof picked === "string" ? picked : null;
  } catch {
    return null;
  }
}

const emptyDraft = (): RemoteServerDraft => ({
  label: "",
  host: "",
  port: "",
  binary_version: "",
});

/** 草稿 → `remote_upsert` 的 payload。空串一律省略：宿主按「未设置」处理。 */
function draftPayload(draft: RemoteServerDraft): Record<string, unknown> {
  const payload: Record<string, unknown> = {
    label: draft.label.trim(),
    host: draft.host.trim(),
  };
  if (draft.id && draft.id.trim() !== "") payload.id = draft.id.trim();
  const port = Number.parseInt(draft.port.trim(), 10);
  if (Number.isFinite(port) && port > 0) payload.port = port;
  const version = draft.binary_version.trim();
  if (version !== "") payload.binary_version = version;
  return payload;
}

/** 状态 → 用户能读懂的一句话。未知状态回落到原文，便于排查新加的值。 */
function statusLabel(status: string, locale = getActiveLocale()): string {
  switch (status) {
    case "connected":
      return translate("settings.remoteServer.status.connected", undefined, locale);
    case "connecting":
      return translate("settings.remoteServer.status.connecting", undefined, locale);
    case "installing":
      return translate("settings.remoteServer.status.installing", undefined, locale);
    case "disconnected":
      return translate("settings.remoteServer.status.disconnected", undefined, locale);
    case "error":
      // 宿主也可能把「连接彻底失败」直接报成 `error`（不只是靠 errorCode）。
      return translate("settings.remoteServer.status.error", undefined, locale);
    default:
      return status;
  }
}

/**
 * 安装阶段 → 用户能读懂的一句话。
 *
 * 首次连接要下载十几 MB（spec §8.2）：没有这句话，用户看到的是一个静止的
 * 「连接中」，会以为卡死。
 */
function stageLabel(stage: string, locale = getActiveLocale()): string {
  switch (stage) {
    case "probing":
      return translate("settings.remoteServer.stage.probing", undefined, locale);
    case "downloading":
      return translate("settings.remoteServer.stage.downloading", undefined, locale);
    case "uploading":
      return translate("settings.remoteServer.stage.uploading", undefined, locale);
    case "unpacking":
      return translate("settings.remoteServer.stage.unpacking", undefined, locale);
    case "building":
      return translate("settings.remoteServer.stage.building", undefined, locale);
    default:
      return stage;
  }
}

export function RemoteSettings({
  invoke,
  listen = defaultStatusListener,
  onServerRemoved = () => {},
  autoOpenAddForm = false,
  onAddFolder = () => {},
  onConfigureModels = () => {},
  onRemoveRemoteWorkspace = () => {},
}: {
  invoke: RemoteInvoke;
  /** 状态事件订阅接缝（测试注入）。 */
  listen?: RemoteStatusListener;
  /** 删除服务器成功后通知宿主摘连接并清掉该槽位的数据（spec §7）。 */
  onServerRemoved?: (slot: string) => void;
  /**
   * 从新建会话的「添加远程工作区…」跳入（没有服务器时）：挂载即展开新增表单。
   * 已开着表单时不覆盖用户输入。
   */
  autoOpenAddForm?: boolean;
  /** 该服务器的「添加文件夹」：宿主按需建连后打开绑定该槽位的目录选择器。 */
  onAddFolder?: (serverId: string) => void | Promise<void>;
  /** 该服务器的「配置模型」：宿主把设置页切到「模型」并预选该服务器。 */
  onConfigureModels?: (serverId: string) => void;
  /** 移除该服务器已保存的远程工作区（宿主负责持久化与远端同步并刷新列表）。 */
  onRemoveRemoteWorkspace?: (serverId: string, path: string) => void | Promise<void>;
}) {
  const { t } = useI18n();
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [servers, setServers] = useState<RemoteServerView[]>([]);
  const [slots, setSlots] = useState<Record<string, RemoteSlotState>>({});
  // 本机桌面 App 强绑定的默认远端组件版本（`remote_list` 的 `defaultBinaryVersion`）：
  // 服务器没显式配置 `binary_version` 时的目标版本。取不到就是未知，界面据此
  // 退化成「不显示目标版本」，而不是瞎猜一个。
  const [defaultBinaryVersion, setDefaultBinaryVersion] = useState<string | null>(null);
  const [draft, setDraft] = useState<RemoteServerDraft | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /**
   * 正在停止远端常驻服务的服务器 id。
   *
   * 做成**按行的**局部态（而不是复用全局 `busy`）只为一件事：被点的那一行要自己
   * 换成「停止中…」并禁用，否则用户看不出这次要等的是哪台机器。
   */
  const [stoppingId, setStoppingId] = useState<string | null>(null);
  // 路径 3 的本地文件：按服务器 id 记。只在安装失败后由用户点选填进来，
  // 所以正常情况下这个表是空的——它是兜底，不是配置项。
  const [fromPaths, setFromPaths] = useState<Record<string, string>>({});

  const refresh = useCallback(async () => {
    const on = await invoke<boolean>("remote_enabled");
    setEnabled(on);
    if (!on) return;
    const listed = await invoke<{
      enabled: boolean;
      defaultBinaryVersion?: string | null;
      servers: RemoteServerView[];
    }>("remote_list");
    setServers(listed.servers ?? []);
    setDefaultBinaryVersion(
      typeof listed.defaultBinaryVersion === "string" &&
        listed.defaultBinaryVersion.trim() !== ""
        ? listed.defaultBinaryVersion.trim()
        : null,
    );
    try {
      const state = await invoke<{
        slots: Record<
          string,
          {
            status: string;
            stage?: string;
            lastError?: string;
            errorCode?: string;
            progress?: unknown;
            runningVersion?: unknown;
          }
        >;
      }>("remote_status");
      const next: Record<string, RemoteSlotState> = {};
      for (const [id, row] of Object.entries(state.slots ?? {})) {
        next[id] = {
          status: row.status,
          stage: row.stage ?? null,
          // `lastError` 是 v1 的字段名；宿主在 status 事件里叫 `reason`。
          // 两条读法都认，界面只有一个说法。
          reason: row.lastError ?? null,
          errorCode: row.errorCode ?? null,
          progress: parseProgress(row.progress),
          runningVersion: parseRunningVersion(row.runningVersion),
        };
      }
      setSlots(next);
    } catch {
      // `remote_status` 只在闸门开时可用；取不到就当全部未知，不炸整个面板。
      setSlots({});
    }
  }, [invoke]);

  useEffect(() => {
    void refresh().catch((e) => setError(String(e)));
  }, [refresh]);

  // 从「添加远程工作区…」跳入时自动展开新增表单；已经在编辑时不覆盖草稿。
  useEffect(() => {
    if (autoOpenAddForm) setDraft((current) => current ?? emptyDraft());
  }, [autoOpenAddForm]);

  /**
   * 实时状态订阅（spec §6.2）。
   *
   * 事件名带槽位，而 Tauri 的 `listen` 不支持通配符，所以按服务器逐个注册——
   * 注册表随服务器列表变化重建。`installing` 期间宿主会带 `stage` 推多帧，
   * 全部合并进同一个槽位状态，界面据此显示下载/上传/解包。
   */
  const serversKey = servers.map((s) => s.id).join(",");
  useEffect(() => {
    if (enabled !== true || serversKey === "") return;
    let disposed = false;
    const offs: Array<() => void> = [];
    void (async () => {
      for (const id of serversKey.split(",")) {
        const off = await listen(`app-server://status/${id}`, (payload) => {
          setSlots((prev) => ({
            ...prev,
            [id]: {
              status: typeof payload.state === "string" ? payload.state : prev[id]?.status ?? "disconnected",
              stage: typeof payload.stage === "string" ? payload.stage : null,
              reason: typeof payload.reason === "string" ? payload.reason : null,
              errorCode: typeof payload.errorCode === "string" ? payload.errorCode : null,
              progress: parseProgress(payload.progress),
              runningVersion: parseRunningVersion(payload.runningVersion),
            },
          }));
        });
        // 卸载发生在 await 之间：此刻必须立刻退订，否则每轮 refresh 都会
        // 多留一个监听器。
        if (disposed) off();
        else offs.push(off);
      }
    })();
    return () => {
      disposed = true;
      for (const off of offs) off();
    };
  }, [enabled, serversKey, listen]);

  // 闸门未知（首帧）与关闭都返回 null：多渲染一帧表单再撤掉会造成闪烁。
  if (enabled !== true) return null;

  const act = async (label: string, run: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await run();
      await refresh();
    } catch (e) {
      setError(t("settings.remoteServer.actionFailed", { action: label, message: String(e) }));
    } finally {
      setBusy(false);
    }
  };

  const save = () =>
    act(t("settings.remoteServer.action.save"), async () => {
      if (!draft) return;
      await invoke("remote_upsert", { server: draftPayload(draft) });
      setDraft(null);
    });

  const setFromPath = (id: string, path: string | null) =>
    setFromPaths((prev) => {
      // 取消 = 移除该键，而不是存一个 null：「有没有键」就是「是否走路径 3」。
      const next = { ...prev };
      if (path === null) delete next[id];
      else next[id] = path;
      return next;
    });

  return (
    <SettingsSection
      title={t("settings.remoteServer.title")}
      ariaBusy={busy}
      action={
        draft === null ? (
          <button
            type="button"
            className={SETTINGS_BTN_PRIMARY}
            disabled={busy}
            onClick={() => setDraft(emptyDraft())}
          >
            <PlusIcon />
            {t("settings.remoteServer.add")}
          </button>
        ) : null
      }
    >
      {error !== null ? (
        <div className="p-4">
          <SettingsBanner tone="danger" role="alert">
            {error}
          </SettingsBanner>
        </div>
      ) : null}

      {/* 表单开着时不显示空状态：用户已经在填了，再劝他「新增」是噪音。 */}
      {servers.length === 0 && draft === null ? (
        <SettingsEmptyState
          icon={<ServerIcon />}
          title={t("settings.remoteServer.emptyState")}
        />
      ) : null}

      {servers.length > 0 ? (
        <ul className="divide-y divide-line">
          {servers.map((server) => (
            <ServerRow
              key={server.id}
              server={server}
              slot={slots[server.id]}
              defaultBinaryVersion={defaultBinaryVersion}
              busy={busy}
              stopping={stoppingId === server.id}
              fromPath={fromPaths[server.id] ?? null}
              onPickFrom={(path) => setFromPath(server.id, path)}
              onEdit={() =>
                setDraft({
                  id: server.id,
                  label: server.label,
                  host: server.host,
                  port: server.port == null ? "" : String(server.port),
                  binary_version: server.binary_version ?? "",
                })
              }
              onRemove={() =>
                act(t("settings.remoteServer.action.remove"), async () => {
                  await invoke("remote_remove", { serverId: server.id });
                  onServerRemoved(server.id);
                })
              }
              onConnect={() =>
                act(t("settings.remoteServer.action.connect"), async () => {
                  // fromPath 只在自动安装失败后才有值：路径 3 是兜底，
                  // 不是常规路径（spec §2.4）。连接成功后清掉它，避免下次重连
                  // 仍重复上传。
                  await invoke("remote_connect", {
                    serverId: server.id,
                    fromPath: fromPaths[server.id] ?? null,
                  });
                  setFromPath(server.id, null);
                })
              }
              onDisconnect={() =>
                act(t("settings.remoteServer.action.disconnect"), async () => {
                  await invoke("remote_disconnect", { serverId: server.id });
                })
              }
              onStopServer={() =>
                // 「停止服务」：宿主先做与「断开」相同的本地拆除，再执行一次 ssh 跑
                // `app-server stop` 停掉远端常驻进程（Task 4 的 `remote_stop_server`）。
                // 失败要冒出来——用户以为停了、远端其实还在跑是最坏的结果。
                act(t("settings.remoteServer.action.stopServer"), async () => {
                  setStoppingId(server.id);
                  try {
                    await invoke("remote_stop_server", { serverId: server.id });
                  } finally {
                    setStoppingId(null);
                  }
                })
              }
              onReinstall={() =>
                act(t("settings.remoteServer.action.reinstall"), async () => {
                  // 强制重装：绕过「远端已有目标版本」的短路，从 sidecar / 缓存 /
                  // release 重新装一遍。远端组件被环境污染或版本不符时，普通
                  // 「连接」不会产生任何动作，用户会以为按钮坏了。
                  await invoke("remote_connect", {
                    serverId: server.id,
                    fromPath: null,
                    forceReinstall: true,
                  });
                })
              }
              onTrustAndRetry={() =>
                act(t("settings.remoteServer.action.trust"), async () => {
                  await invoke("remote_trust_host", {
                    host: server.host,
                    port: server.port ?? null,
                  });
                  await invoke("remote_connect", { serverId: server.id });
                })
              }
              onAddFolder={() => {
                void onAddFolder(server.id);
              }}
              onConfigureModels={() => onConfigureModels(server.id)}
              onRemoveWorkspace={(path) =>
                act(t("settings.remoteServer.action.removeWorkspace"), async () => {
                  await onRemoveRemoteWorkspace(server.id, path);
                })
              }
            />
          ))}
        </ul>
      ) : null}

      {draft !== null ? (
        <ServerForm
          draft={draft}
          onChange={setDraft}
          busy={busy}
          // 只有上面真的排了东西（服务器行或错误横幅）才画那条分隔线：空列表里
          // 表单是卡片唯一的孩子，一条 border-t 会把卡片顶边描成双线。
          separated={servers.length > 0 || error !== null}
          onSave={() => void save()}
          onCancel={() => setDraft(null)}
        />
      ) : null}
    </SettingsSection>
  );
}

function ServerRow({
  server,
  slot,
  defaultBinaryVersion,
  busy,
  stopping,
  fromPath,
  onPickFrom,
  onEdit,
  onRemove,
  onConnect,
  onDisconnect,
  onStopServer,
  onReinstall,
  onTrustAndRetry,
  onAddFolder,
  onConfigureModels,
  onRemoveWorkspace,
}: {
  server: RemoteServerView;
  slot: RemoteSlotState | undefined;
  /** 本机 App 强绑定的默认版本：服务器没配 `binary_version` 时的目标版本。 */
  defaultBinaryVersion: string | null;
  busy: boolean;
  /** 这台服务器的「停止远端常驻服务」是否已在途。 */
  stopping: boolean;
  fromPath: string | null;
  onPickFrom: (path: string | null) => void;
  onEdit: () => void;
  onRemove: () => void;
  onConnect: () => void;
  onDisconnect: () => void;
  onStopServer: () => void;
  onReinstall: () => void;
  onTrustAndRetry: () => void;
  onAddFolder: () => void;
  onConfigureModels: () => void;
  onRemoveWorkspace: (path: string) => void;
}) {
  const { t } = useI18n();
  const status = slot?.status ?? "disconnected";
  const reason = slot?.reason ?? null;
  const stage = slot?.stage ?? null;
  const untrustedHostKey = slot?.errorCode === "host_key_untrusted";
  const binaryMissing = slot?.errorCode === "remote_binary_missing";
  const protocolIncompatible = slot?.errorCode === "remote_protocol_incompatible";
  const devBinaryUnavailable =
    slot?.errorCode === "remote_dev_binary_unavailable";
  const runningVersion = slot?.runningVersion ?? null;
  const target = server.port == null ? server.host : `${server.host}:${server.port}`;
  // 「配置的目标版本」与「实际跑着的版本」是两件事：改了配置但还没重连时，
  // 界面必须把差异说出来，否则用户会以为新版本已经生效。
  const targetVersion = server.binary_version?.trim() || defaultBinaryVersion;
  const versionSwitchPending =
    status === "connected" &&
    runningVersion !== null &&
    targetVersion !== null &&
    runningVersion !== targetVersion;
  const pendingHint =
    versionSwitchPending && runningVersion !== null && targetVersion !== null
      ? t("settings.remoteServer.versionPendingHint", {
          running: runningVersion,
          target: targetVersion,
        })
      : null;
  // 副标题：已连接时先说**实际运行**的版本；其余情况沿用配置里的版本（如果有）。
  const versionSuffix =
    status === "connected" && runningVersion !== null
      ? t("settings.remoteServer.runningVersion", { version: runningVersion })
      : server.binary_version
        ? t("settings.remoteServer.version", { version: server.binary_version })
        : "";
  const connectPrimary = status === "disconnected" || status === "error";
  // 安装中或已有动作在跑时，重装按钮没有意义（会跟当前安装抢同一份远端文件）。
  const reinstallDisabled = busy || status === "installing";
  return (
    <li className="p-4">
      <div className="flex items-center gap-2.5">
        <ServerIcon className="h-4 w-4 text-fg-subtle shrink-0" />
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <p className="truncate text-sm font-medium text-fg">
              {server.label || server.id}
            </p>
            <StatusPill status={status} />
          </div>
          <p className="mt-0.5 truncate text-xs font-mono text-fg-subtle">
            {target}
            {versionSuffix}
          </p>
        </div>
      </div>

      {/* 断线时必须给出原因：只说「已断开」用户唯一能做的只有等待。 */}
      {status !== "connected" && reason !== null ? (
        <SettingsBanner tone="danger" role="alert" className="mt-2.5">
          {reason}
        </SettingsBanner>
      ) : null}

      {/*
       * 监督循环自愈（自动重装一次）也失败后宿主给出 `remote_binary_missing`：
       * 此时普通「连接」仍然装不回来，必须给一次强制重装的入口。
       */}
      {binaryMissing ? (
        <RowWarningBanner
          message={t("settings.remoteServer.binaryMissingHint")}
          actionLabel={t("settings.remoteServer.reinstallAndConnect")}
          disabled={busy}
          onAction={onReinstall}
        />
      ) : null}

      {/*
       * 远端那份二进制「版本号对上但 CLI 没长出 `app-server attach`」（同号旧包，
       * 或用户把 `binary_version` 钉在了更老的版本）：再点「连接」会立刻撞同一面
       * 墙，必须给一次强制重装进一个真正支持该协议的构建。
       */}
      {protocolIncompatible ? (
        <RowWarningBanner
          message={t("settings.remoteServer.protocolIncompatibleHint")}
          actionLabel={t("settings.remoteServer.reinstallAndConnect")}
          disabled={busy}
          onAction={onReinstall}
        />
      ) : null}

      {/*
       * 开发版通道未能定位/交叉编译出与远端匹配的二进制（脏工作区、commit 不符、
       * 缺 zig 等）。原因在上方那条断线横幅里；这里给出唯一能立刻走通的出路——
       * 自己选一个本地二进制上传。
       */}
      {devBinaryUnavailable ? (
        <RowWarningBanner
          message={t("settings.remoteServer.devBinaryUnavailableHint")}
          actionLabel={t("settings.remoteServer.chooseLocalBinary")}
          disabled={busy}
          onAction={() => {
            void (async () => {
              const picked = await pickLocalBinary();
              if (picked !== null) onPickFrom(picked);
            })();
          }}
        />
      ) : null}

      {/*
       * 配置的目标版本与实际运行的版本不一致：把话说明白并给一键切换。
       * 只提示、不自动重连——用户可能正在这个槽位上跑长任务。
       */}
      {pendingHint !== null ? (
        <RowWarningBanner
          message={pendingHint}
          actionLabel={t("settings.remoteServer.reconnectToSwitch")}
          disabled={busy}
          onAction={onConnect}
        />
      ) : null}

      {/*
       * 主机指纹第一次见到时 ssh 会直接失败（`StrictHostKeyChecking=yes`）。
       * 这不是「连接坏了」，而是一次需要用户确认的信任决定：把指纹记进
       * known_hosts 之后同一台机器不会再问。所以这里不让他手敲
       * `ssh-keyscan`，而是给一个明确的「信任并重试」。
       */}
      {untrustedHostKey ? (
        <RowWarningBanner
          message={t("settings.remoteServer.trustHint")}
          actionLabel={t("settings.remoteServer.trustAndRetry")}
          disabled={busy}
          onAction={onTrustAndRetry}
        />
      ) : null}

      {/* 路径 3（spec §2.4.2）的入口。只在已经失败过时出现：能自动装成的
          情况下给一个「手动选文件」按钮，只会让用户以为必须自己准备二进制。 */}
      {status !== "connected" && reason !== null && !untrustedHostKey ? (
        <div className="mt-2.5 flex flex-wrap items-center gap-2">
          <button
            type="button"
            className={SETTINGS_BTN_SECONDARY}
            disabled={busy}
            onClick={async () => {
              const picked = await pickLocalBinary();
              if (picked !== null) onPickFrom(picked);
            }}
          >
            {t("settings.remoteServer.manualUpload")}
          </button>
          {fromPath !== null ? (
            <>
              <span className="min-w-0 truncate font-mono text-xs text-fg-subtle">
                {t("settings.remoteServer.willUpload", { path: fromPath })}
              </span>
              <button
                type="button"
                className={SETTINGS_BTN_GHOST}
                disabled={busy}
                onClick={() => onPickFrom(null)}
              >
                {t("settings.remoteServer.cancel")}
              </button>
            </>
          ) : null}
        </div>
      ) : null}

      {status === "installing" ? (
        <div className="mt-2.5">
          <InstallProgressBar
            label={stageLabel(stage ?? "probing")}
            progress={slot?.progress}
          />
        </div>
      ) : status !== "connected" && stage !== null && stage !== "done" ? (
        <p className="mt-2.5 text-xs text-fg-subtle">{stageLabel(stage)}</p>
      ) : null}

      {/*
       * 这台服务器已添加到本机列表的远程工作区（`remote.json` 的 workspaces）：
       * 支持一键移除。移除的真实动作交给宿主（持久化 + 已连接时同步远端
       * `workspace/remove` + 刷新列表），这里只负责展示与触发。
       */}
      {(server.workspaces ?? []).length > 0 ? (
        <div className="mt-3 border-t border-line/60 pt-2.5">
          <p className="text-xs text-fg-subtle">
            {t("settings.remoteServer.workspaces")}
          </p>
          <ul className="mt-1.5 flex flex-col gap-1">
            {(server.workspaces ?? []).map((path) => (
              <li key={path} className="flex items-center justify-between gap-2">
                <span
                  className="min-w-0 flex-1 truncate font-mono text-xs text-fg-muted"
                  title={path}
                >
                  {path}
                </span>
                <button
                  type="button"
                  aria-label={t("settings.remoteServer.removeWorkspaceAria", { path })}
                  className={SETTINGS_BTN_GHOST}
                  disabled={busy}
                  onClick={() => onRemoveWorkspace(path)}
                >
                  {t("settings.remoteServer.removeWorkspace")}
                </button>
              </li>
            ))}
          </ul>
        </div>
      ) : null}

      <div className="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-line/60 pt-2.5">
        <div className="flex flex-wrap items-center gap-2">
          {status === "connected" ? (
            <button
              type="button"
              className={SETTINGS_BTN_SECONDARY}
              disabled={busy}
              // 「断开」只掐本地 SSH 链路：把这句话挂在 tooltip 上，免得用户以为
              // 断开会顺带杀掉远端还在跑的 turn（spec §5.3）。
              title={t("settings.remoteServer.disconnectHint")}
              onClick={onDisconnect}
            >
              {t("settings.remoteServer.disconnect")}
            </button>
          ) : (
            <button
              type="button"
              className={connectPrimary ? SETTINGS_BTN_PRIMARY : SETTINGS_BTN_SECONDARY}
              disabled={busy}
              onClick={onConnect}
            >
              {t("settings.remoteServer.connect")}
            </button>
          )}
          {/*
           * 与「断开」并排的第二个动作：真的停掉远端常驻 app-server。
           * 已配置的服务器**都**给这个入口——本地链路断了以后远端进程照样在跑，
           * 用户恰恰是这时候最需要把它停掉（spec §5.3）。安装中不给点：那会跟
           * 正在上行的安装抢同一份远端文件。
           */}
          <button
            type="button"
            className={SETTINGS_BTN_GHOST}
            disabled={busy || stopping || status === "installing"}
            title={
              stopping
                ? t("settings.remoteServer.stopServerConfirmTitle")
                : t("settings.remoteServer.stopServerTooltip")
            }
            onClick={onStopServer}
          >
            {stopping
              ? t("settings.remoteServer.stoppingServer")
              : t("settings.remoteServer.stopServer")}
          </button>
          <button
            type="button"
            className={SETTINGS_BTN_SECONDARY}
            disabled={busy}
            onClick={onAddFolder}
          >
            {t("settings.remoteServer.addFolder")}
          </button>
          <button
            type="button"
            className={SETTINGS_BTN_SECONDARY}
            disabled={busy}
            onClick={onConfigureModels}
          >
            {t("settings.remoteServer.configureModels")}
          </button>
        </div>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            className={SETTINGS_BTN_GHOST}
            disabled={reinstallDisabled}
            onClick={onReinstall}
          >
            {t("settings.remoteServer.reinstall")}
          </button>
          <button
            type="button"
            className={SETTINGS_BTN_GHOST}
            disabled={busy}
            onClick={onEdit}
          >
            {t("settings.remoteServer.edit")}
          </button>
          <button
            type="button"
            className={SETTINGS_BTN_DANGER}
            disabled={busy}
            onClick={onRemove}
          >
            {t("settings.remoteServer.remove")}
          </button>
        </div>
      </div>
    </li>
  );
}

/**
 * 行内告警横幅：一句解释 + 一个明确动作。
 *
 * 「主机指纹未信任」「远端组件缺失」「版本待切换」共用同一套排版——横幅只该
 * 有一种长相，否则三种提示会各歪各的。
 */
function RowWarningBanner({
  message,
  actionLabel,
  disabled,
  onAction,
}: {
  message: string;
  actionLabel: string;
  disabled: boolean;
  onAction: () => void;
}) {
  return (
    <SettingsBanner tone="warning" className="mt-2.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="min-w-0 flex-1">{message}</p>
        <button
          type="button"
          className={SETTINGS_BTN_SECONDARY}
          disabled={disabled}
          onClick={onAction}
        >
          {actionLabel}
        </button>
      </div>
    </SettingsBanner>
  );
}

/**
 * 状态徽章：颜色一律取语义 token（`trace-*`），亮/暗主题各自换值而不用改代码。
 * 字面色阶（形如 emerald-500 的固定色）在暗色下对比度失控，所以全局禁用。
 */
const STATUS_TONE_NEUTRAL = {
  badge: "border-line bg-raised text-fg-subtle",
  dot: "bg-fg-subtle",
};
const STATUS_TONE_WARNING = {
  badge: "border-trace-warning/30 bg-trace-warning/10 text-trace-warning",
  dot: "bg-trace-warning animate-pulse",
};
const STATUS_TONE: Record<string, { badge: string; dot: string }> = {
  connected: {
    badge: "border-trace-success/30 bg-trace-success/10 text-trace-success",
    dot: "bg-trace-success",
  },
  connecting: STATUS_TONE_WARNING,
  // 安装中同样是「正在进行」的活跃态：跟连接中共用告警色 + 呼吸点。
  installing: STATUS_TONE_WARNING,
  error: {
    badge: "border-trace-danger/30 bg-trace-danger/10 text-trace-danger",
    dot: "bg-trace-danger",
  },
  disconnected: STATUS_TONE_NEUTRAL,
};

function StatusPill({ status }: { status: string }) {
  const { locale } = useI18n();
  const tone = STATUS_TONE[status] ?? STATUS_TONE_NEUTRAL;
  return (
    <span
      className={`inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-xs ${tone.badge}`}
    >
      <span
        aria-hidden="true"
        className={`inline-block size-2 rounded-full ${tone.dot}`}
      />
      {statusLabel(status, locale)}
    </span>
  );
}

function ServerForm({
  draft,
  onChange,
  busy,
  separated,
  onSave,
  onCancel,
}: {
  draft: RemoteServerDraft;
  onChange: (next: RemoteServerDraft) => void;
  busy: boolean;
  /** 上方是否已有内容：有才需要那条与上方隔开的 `border-t`。 */
  separated: boolean;
  onSave: () => void;
  onCancel: () => void;
}) {
  const { t } = useI18n();
  const field = (key: keyof RemoteServerDraft) => ({
    value: draft[key],
    onChange: (event: { target: { value: string } }) =>
      onChange({ ...draft, [key]: event.target.value }),
  });

  return (
    <form
      className={`space-y-3.5 bg-panel/45 p-4 ${separated ? "border-t border-line" : ""}`.trim()}
      onSubmit={(event) => {
        event.preventDefault();
        onSave();
      }}
    >
      {/* 四个字段两两成行：宽屏两列省纵向空间，窄屏回落单列。 */}
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
          <span>{t("settings.remoteServer.form.label")}</span>
          <input className={SETTINGS_INPUT_CLASS} {...field("label")} />
        </label>
        <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
          <span>{t("settings.remoteServer.form.host")}</span>
          <input className={SETTINGS_INPUT_CLASS} {...field("host")} />
        </label>
        <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
          <span>{t("settings.remoteServer.form.port")}</span>
          <input
            className={SETTINGS_INPUT_CLASS}
            inputMode="numeric"
            {...field("port")}
          />
        </label>
        <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
          <span>{t("settings.remoteServer.form.binaryVersion")}</span>
          <input className={SETTINGS_INPUT_CLASS} {...field("binary_version")} />
        </label>
      </div>
      <div className="flex items-center justify-end gap-2">
        <button type="button" className={SETTINGS_BTN_GHOST} onClick={onCancel}>
          {t("settings.remoteServer.cancel")}
        </button>
        <button
          type="submit"
          className={SETTINGS_BTN_PRIMARY}
          disabled={busy}
        >
          {t("settings.remoteServer.action.save")}
        </button>
      </div>
    </form>
  );
}
