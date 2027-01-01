import { useEffect, useMemo, useRef, useState } from "react";
import {
  CONTEXT_LENGTH_MAX,
  CONTEXT_LENGTH_MIN,
  deleteModel,
  importEnvModel,
  isModelNotFound,
  listModels,
  setDefaultModel,
  setSubagentModel,
  setSubagentRoleModel,
  probeModel,
  suggestCopyName,
  testModel,
  upsertModel,
  type EffectiveModel,
  type ModelEntryView,
  type ModelList,
  type ModelRpc,
  type ModelUpsertInput,
  SUBAGENT_ROLES,
  getSubagentRoleMeta,
  type SubagentRole,
} from "../lib/models";
import { readChatgptOAuthFlag } from "../lib/chatgptAuth";
import { REASONING_EFFORTS, supportedEffortsOf } from "../lib/modelPicker";
import { onModelCapabilitiesChanged } from "../lib/modelCapabilitiesBus";
import { getActiveLocale, t as translate, useI18n } from "../lib/i18n";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { EnvironmentServer } from "../hooks/useRemoteEnvironments";
import type { RpcClient } from "../lib/rpc";
import { ChatgptSubscriptionCard } from "./ChatgptSubscriptionCard";
import { SettingsModelList } from "./SettingsModelList";
import { SettingsModelForm, UNSET, type ModelDraft } from "./SettingsModelForm";
import {
  SETTINGS_SELECT_CLASS,
  SettingsBanner,
  SettingsPageContainer,
} from "./settings/SettingsPrimitives";

/**
 * 宿主注入的模型 RPC 接缝。
 *
 * 非泛型签名（与 SettingsDialog 的 `modelCall` 同形）：宿主传进来的与测试里手写的
 * 普通函数都能直接赋值；运行时形状与 `ModelRpc` 一致，组件内一处断言补回泛型。
 */
export type ModelsCall = (method: string, params: unknown) => Promise<unknown>;

const EMPTY: ModelList = {
  models: [],
  default_model: null,
  subagent_model: null,
  subagent_role_models: {},
  effective: null,
};

/** 「跟随全局默认」哨兵值：模型名不可能是空串（宿主拒绝空名），故 `""` 安全。 */
const FOLLOW_GLOBAL = "";

/** 空白的新增草稿（未选择复制来源）。 */
function emptyAddDraft(): ModelDraft {
  return {
    original: null,
    copiedFrom: null,
    name: "",
    provider: "anthropic",
    api_url: "",
    model: "",
    api_key: "",
    keyEdited: false,
    api_style: UNSET,
    reasoning_effort: UNSET,
    context_length: "",
  };
}

/** 把写失败翻成一句给人看的话；「模型不存在」单列，因为它对应的是「被删了」。 */
function saveErrorText(error: unknown, locale = getActiveLocale()): string {
  if (isModelNotFound(error)) return translate("settings.models.notFoundError", undefined, locale);
  const message = (error as { message?: unknown } | null)?.message;
  if (typeof message === "string" && message.length > 0) return message;
  return error instanceof Error ? error.message : String(error);
}

/** 生效来源的密钥指示：只说「有没有」和掩码，原文从不经过桌面端。 */
function effectiveKeyLabel(effective: EffectiveModel, locale = getActiveLocale()): string {
  return effective.has_key
    ? translate("settings.models.keySet", { masked: effective.api_key_masked }, locale)
    : translate("settings.models.keyUnset", undefined, locale);
}

/**
 * 「这一页的模型清单属于谁」。
 *
 * 非空 = 目标是一台远端服务器：`model/*` 走的是那台机器的 app-server，读写的是它自己的
 * `~/.yi-agent/models.json`。文案必须显式说出来，否则用户会以为在这里改的是本机清单
 * （或以为本机密钥会自动带过去），两种误解都以「莫名 401 / 找不到模型」收场。
 */
export type ModelsTargetServer = { label: string; host: string };

/** 远端目标的横幅：说明写入位置、且不复制本机密钥。 */
function TargetServerBanner({ target }: { target: ModelsTargetServer }) {
  const { t } = useI18n();
  return (
    <div className="rounded-lg border border-line-strong bg-raised px-3 py-2 text-xs text-fg-muted">
      <p>
        {t("settings.models.targetBanner.prefix", { label: target.label, host: target.host })}{" "}
        <code className="rounded bg-surface px-1 py-0.5 text-[11px]">
          ~/.yi-agent/models.json
        </code>
        {t("settings.models.targetBanner.suffix")}
      </p>
      <p className="mt-1 text-fg-subtle">
        {t("settings.models.targetBanner.note")}
      </p>
    </div>
  );
}

/**
 * 桌面「模型」设置页。
 *
 * 机器级模型清单（`~/.yi-agent/models.json`）的增删改，外加两个全局引用
 * （默认模型 / 子代理模型）。所有 RPC 都走注入的 `call` 接缝，组件不碰全局。
 *
 * 两条硬规则：
 * - **写成功后重读**（无乐观更新）：以宿主回包的清单为准，本地草稿一律丢弃；
 *   失败则内联报错并**保留用户输入**，让他改一改再存。
 * - **key 默认不动**：key 框不回填（掩码也不回填），只有用户真的改过才发送
 *   `api_key`；留空即「保留旧 key」。
 */
export function SettingsModelsTab({
  call,
  isMobile = false,
  targetServer = null,
  remoteEnabled = false,
  remoteServers = [],
  initialTargetSlot = null,
  getClientForSlot,
  onConnectServer,
  onTargetChange,
}: {
  call?: ModelsCall;
  isMobile?: boolean;
  /**
   * 非空时表示本页读写的是该服务器上的模型清单（文案见 `TargetServerBanner`）。
   * 仅在目标选择器未激活（没有可用远程服务器）时生效，保持旧调用方逐字节不变：
   * 仍是本机全局清单。
   */
  targetServer?: ModelsTargetServer | null;
  /** 远端环境闸门：关闭时不渲染目标选择器。 */
  remoteEnabled?: boolean;
  /** 已配置的远程服务器；`remoteEnabled && remoteServers.length > 0` 才出选择器。 */
  remoteServers?: EnvironmentServer[];
  /** 打开时预选的目标槽位（`"local"` 或 server id）；来自 `remoteNeedsModels` / RemoteSettings。 */
  initialTargetSlot?: Slot | null;
  /** 按槽位取已连接的客户端（未连接返回 null）。 */
  getClientForSlot?: (slot: Slot) => RpcClient | null;
  /** 目标未连接时的一键连接接缝：成功返回新客户端，失败返回 null。 */
  onConnectServer?: (slot: Slot) => Promise<RpcClient | null>;
  /** 用户切换目标时通知宿主，便于再次进入本页时保持选择。 */
  onTargetChange?: (slot: Slot) => void;
}) {
  const { t, locale } = useI18n();

  /**
   * 目标选择器只在远端环境开着且确实有服务器时出现。否则维持旧行为：整页是
   * 本机清单（或宿主显式指定的 `targetServer`），不渲染任何选择器控件。
   */
  const selectorActive = remoteEnabled && remoteServers.length > 0;
  const [targetSlot, setTargetSlot] = useState<Slot>(
    () => (selectorActive ? (initialTargetSlot ?? LOCAL_SLOT) : LOCAL_SLOT),
  );
  // 一站式连接返回的客户端：注册表可能尚未被宿主同步，直接持有返回值最稳。
  const [connectedClient, setConnectedClient] = useState<{
    slot: Slot;
    client: RpcClient;
  } | null>(null);
  const [connecting, setConnecting] = useState(false);
  const [connectError, setConnectError] = useState<string | null>(null);
  // 连接请求序号：切换目标/重开连接时递增，过期的连接回包一律丢弃，避免
  // A 机的失败结果写到 B 机界面、或过早清掉 B 机的 connecting。
  const connectSeqRef = useRef(0);

  // 宿主请求「跳到某台服务器」（RemoteSettings 配置模型 / remoteNeedsModels 提示）。
  // 传 null 表示本次打开没有预选：回到本机，别沿用上次的远端目标。
  useEffect(() => {
    setTargetSlot(selectorActive ? (initialTargetSlot ?? LOCAL_SLOT) : LOCAL_SLOT);
  }, [initialTargetSlot, selectorActive]);

  // 服务器被删掉后选择器里不再有该目标：回落到本机，别停在虚空目标上。
  useEffect(() => {
    if (!selectorActive) return;
    if (targetSlot !== LOCAL_SLOT && !remoteServers.some((s) => s.id === targetSlot)) {
      setTargetSlot(LOCAL_SLOT);
      onTargetChange?.(LOCAL_SLOT);
    }
  }, [selectorActive, remoteServers, targetSlot, onTargetChange]);

  // 换目标时清掉编辑态与一次性连接态：草稿只能写回它打开时的那台机器。
  useEffect(() => {
    connectSeqRef.current += 1;
    setConnecting(false);
    setCatalog(EMPTY);
    setLoadError(null);
    setActionError(null);
    setDraft(null);
    setTestResult(null);
    setConnectError(null);
    setConnectedClient(null);
    setProbing(new Set());
  }, [targetSlot]);

  /**
   * `chatgpt_subscription_oauth` 实验开关。
   *
   * 只在「目标 = 本机槽位」时问一次 `flags/list`——远端跑的是它自己的二进制，
   * 它的开关描述的是那台机器，而这张卡片读写的 `$YI_AGENT_HOME/chatgpt-oauth.json`
   * 只在本机。
   * `readChatgptOAuthFlag` 对 `-32601`（非 dev 构建 / 老宿主）、缺字段与任何异常
   * 都回 `false`：开关关着时整块区域静默不渲染，这是这个特性该有的表现。
   */
  const [chatgptFlagEnabled, setChatgptFlagEnabled] = useState(false);

  useEffect(() => {
    if (!call || targetSlot !== LOCAL_SLOT) {
      setChatgptFlagEnabled(false);
      return;
    }
    let cancelled = false;
    void readChatgptOAuthFlag(call).then((enabled) => {
      if (!cancelled) setChatgptFlagEnabled(enabled);
    });
    return () => {
      cancelled = true;
    };
  }, [call, targetSlot]);

  /** 卡片的渲染条件，也是表单里 `openai_chatgpt` 选项的开关。 */
  const chatgptOAuthEnabled = chatgptFlagEnabled && targetSlot === LOCAL_SLOT && call !== undefined;

  const selectedRemote =
    selectorActive && targetSlot !== LOCAL_SLOT
      ? (remoteServers.find((s) => s.id === targetSlot) ?? null)
      : null;
  const selectedRemoteInfo: ModelsTargetServer | null = selectedRemote
    ? {
        label: selectedRemote.label?.trim() || selectedRemote.host || selectedRemote.id,
        host: selectedRemote.host,
      }
    : null;

  const activeClient: RpcClient | null = !selectorActive
    ? null
    : targetSlot === LOCAL_SLOT
      ? (getClientForSlot?.(LOCAL_SLOT) ?? null)
      : ((connectedClient && connectedClient.slot === targetSlot ? connectedClient.client : null) ??
        getClientForSlot?.(targetSlot) ??
        null);

  // `ModelsCall` 的稳定包装：只有目标 client（或降级用的 `call`）变化才换身份，
  // 否则下面依赖 `rpc` 的加载 effect 会被每次渲染的新函数反复触发。
  const rpc = useMemo<ModelsCall | undefined>(() => {
    if (!selectorActive) return call;
    if (activeClient) {
      return (method: string, params: unknown) => activeClient.request(method, params);
    }
    return targetSlot === LOCAL_SLOT ? call : undefined;
  }, [selectorActive, activeClient, targetSlot, call]) as ModelRpc | undefined;

  /** 远端横幅只在真的连着、用着那台服务器的 client 时出现；旧调用方沿用 `targetServer`。 */
  const bannerTarget: ModelsTargetServer | null = selectorActive
    ? activeClient !== null
      ? selectedRemoteInfo
      : null
    : targetServer;
  /** 副标题按所选目标说话：选中远端（不论是否已连接）都不是本机清单。 */
  const displayTarget: ModelsTargetServer | null = selectorActive
    ? selectedRemoteInfo
    : targetServer;

  const changeTarget = (slot: Slot) => {
    setTargetSlot(slot);
    onTargetChange?.(slot);
  };

  const connectTarget = async () => {
    if (targetSlot === LOCAL_SLOT || !onConnectServer) return;
    const slot = targetSlot;
    const seq = ++connectSeqRef.current;
    setConnecting(true);
    setConnectError(null);
    try {
      const client = await onConnectServer(slot);
      if (connectSeqRef.current !== seq) return;
      if (client) {
        setConnectedClient({ slot, client });
      } else {
        setConnectError(t("settings.models.remoteConnectFailed"));
      }
    } catch (error) {
      if (connectSeqRef.current !== seq) return;
      const message = (error as { message?: unknown } | null)?.message;
      setConnectError(
        typeof message === "string" && message.length > 0
          ? message
          : t("settings.models.remoteConnectFailed"),
      );
    } finally {
      if (connectSeqRef.current === seq) setConnecting(false);
    }
  };

  const [catalog, setCatalog] = useState<ModelList>(EMPTY);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [draft, setDraft] = useState<ModelDraft | null>(null);
  const [busy, setBusy] = useState(false);
  const [testResult, setTestResult] = useState<
    { ok: boolean; reason: string | null } | null
  >(null);
  const [testing, setTesting] = useState(false);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  // 按角色分配默认折叠：常规用户只需两个全局引用，细粒度覆写是进阶用法。
  const [rolesExpanded, setRolesExpanded] = useState(false);
  const [probing, setProbing] = useState<ReadonlySet<string>>(() => new Set());

  useEffect(() => {
    if (!rpc) {
      setCatalog(EMPTY);
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    void (async () => {
      try {
        const next = await listModels(rpc);
        if (!cancelled) {
          setCatalog(next);
          setLoadError(null);
        }
      } catch {
        if (!cancelled) setLoadError(t("settings.models.loadError"));
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [rpc]);

  const reload = async () => {
    if (!rpc) return;
    try {
      setCatalog(await listModels(rpc));
      setLoadError(null);
    } catch {
      setLoadError(t("settings.models.loadError"));
    }
  };

  useEffect(() => {
    if (!rpc) return;
    let cancelled = false;
    const off = onModelCapabilitiesChanged((change) => {
      setProbing((current) => {
        if (!current.has(change.name)) return current;
        const next = new Set(current);
        next.delete(change.name);
        return next;
      });
      void (async () => {
        try {
          const next = await listModels(rpc);
          if (!cancelled) {
            setCatalog(next);
            setLoadError(null);
          }
        } catch {
          // 读失败保留现状：下一次手动操作还会重读。
        }
      })();
    });
    return () => {
      cancelled = true;
      off();
    };
  }, [rpc]);

  const patch = (fields: Partial<ModelDraft>) =>
    setDraft((current) => (current ? { ...current, ...fields } : current));

  const startAdd = () => {
    setActionError(null);
    setDraft(emptyAddDraft());
    setAdvancedOpen(false);
    setTestResult(null);
  };

  const startEdit = (entry: ModelEntryView) => {
    setActionError(null);
    setDraft({
      original: entry.name,
      copiedFrom: null,
      name: entry.name,
      provider: entry.provider,
      api_url: entry.api_url,
      model: entry.model,
      api_key: "",
      keyEdited: false,
      api_style: entry.api_style ?? UNSET,
      reasoning_effort: entry.reasoning_effort ?? UNSET,
      context_length: entry.context_length != null ? String(entry.context_length) : "",
    });
    setAdvancedOpen(false);
    setTestResult(null);
  };

  const applyCopyFrom = (sourceName: string | null) => {
    setActionError(null);
    setTestResult(null);
    if (sourceName === null) {
      setDraft(emptyAddDraft());
      setAdvancedOpen(false);
      return;
    }
    const source = catalog.models.find((m) => m.name === sourceName);
    if (!source) return;
    setDraft({
      original: null,
      copiedFrom: source.name,
      name: suggestCopyName(
        source.name,
        catalog.models.map((m) => m.name),
      ),
      provider: source.provider,
      api_url: source.api_url,
      model: source.model,
      api_key: "",
      keyEdited: false,
      api_style: source.api_style ?? UNSET,
      reasoning_effort: source.reasoning_effort ?? UNSET,
      context_length: source.context_length != null ? String(source.context_length) : "",
    });
    setAdvancedOpen(false);
  };

  const cancelDraft = () => {
    setDraft(null);
    setActionError(null);
    setTestResult(null);
  };

  const saveDraft = async () => {
    if (!rpc || !draft) return;
    // 新增模式下先在本地拦住与已有条目重名：后端也会拒，但内联提示更快、更清楚。
    if (draft.original === null) {
      const trimmedName = draft.name.trim();
      if (trimmedName !== "" && catalog.models.some((m) => m.name === trimmedName)) {
        setActionError(t("settings.models.form.nameExists", { name: trimmedName }));
        return;
      }
    }
    // 先在本地校验上下文长度：越界或非整数注定会被宿主拒掉，没必要发一次 RPC。
    // 空串是合法值，语义为「明确清空」（发 null），不是「保留」。
    const rawContextLength = draft.context_length.trim();
    let contextLength: number | null = null;
    if (rawContextLength !== "") {
      const parsed = /^\d+$/.test(rawContextLength) ? Number(rawContextLength) : Number.NaN;
      if (
        !Number.isInteger(parsed) ||
        parsed < CONTEXT_LENGTH_MIN ||
        parsed > CONTEXT_LENGTH_MAX
      ) {
        setActionError(t("settings.models.form.contextLengthInvalid"));
        return;
      }
      contextLength = parsed;
    }
    setBusy(true);
    setActionError(null);
    try {
      // `openai_chatgpt` 走订阅账号凭证，条目自身不带密钥也不带地址：显式送空
      // `api_key`（宿主侧语义是「清空」）与空 `api_url`（宿主补默认地址），
      // 绝不沿用旧 key、也不从别的条目 `copy_key_from`——否则编辑/复制改 provider
      // 会把别家的明文 key 留在订阅条目上。
      const isChatgpt = draft.provider === "openai_chatgpt";
      const input: ModelUpsertInput = {
        name: draft.name,
        provider: draft.provider,
        api_url: isChatgpt ? "" : draft.api_url,
        model: draft.model,
        // 三态里的「清空」：空串必须显式发 null，省略会被宿主当成「保留原值」。
        context_length: contextLength,
      };
      // 重命名既有条目时必须带上旧名，否则宿主会把新名字当成一条全新的无 key 条目。
      if (draft.original !== null && draft.original !== draft.name) {
        input.original_name = draft.original;
      }
      if (isChatgpt) {
        input.api_key = "";
      } else if (draft.keyEdited) {
        input.api_key = draft.api_key;
      } else if (draft.original === null && draft.copiedFrom !== null) {
        input.copy_key_from = draft.copiedFrom;
      }
      if (!isChatgpt && draft.api_style !== UNSET) input.api_style = draft.api_style;
      if (draft.reasoning_effort !== UNSET) input.reasoning_effort = draft.reasoning_effort;
      await upsertModel(rpc, input);
      setDraft(null);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error, locale));
    } finally {
      setBusy(false);
    }
  };

  const runTest = async () => {
    if (!rpc || !draft) return;
    setTesting(true);
    setTestResult(null);
    setActionError(null);
    try {
      const isChatgpt = draft.provider === "openai_chatgpt";
      const result = await testModel(rpc, {
        provider: draft.provider,
        model: draft.model,
        api_url: isChatgpt ? "" : draft.api_url,
        ...(isChatgpt
          ? // 订阅 provider 不认条目级密钥：带空串即可，别把复制源的 `name` 送出去。
            { api_key: "" }
          : draft.keyEdited
            ? { api_key: draft.api_key }
            : draft.original !== null
              ? { name: draft.original }
              : draft.copiedFrom !== null
                ? { name: draft.copiedFrom }
                : { api_key: draft.api_key }),
      });
      setTestResult(result);
    } catch (error) {
      setTestResult({ ok: false, reason: saveErrorText(error, locale) });
    } finally {
      setTesting(false);
    }
  };

  const reprobe = async (name: string) => {
    if (!rpc) return;
    setActionError(null);
    setProbing((current) => new Set(current).add(name));
    try {
      await probeModel(rpc, name);
    } catch (error) {
      setProbing((current) => {
        const next = new Set(current);
        next.delete(name);
        return next;
      });
      setActionError(saveErrorText(error, locale));
    }
  };

  const remove = async (name: string) => {
    if (!rpc) return;
    setBusy(true);
    setActionError(null);
    try {
      await deleteModel(rpc, name);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error, locale));
    } finally {
      setBusy(false);
    }
  };

  const changeDefault = async (value: string) => {
    if (!rpc) return;
    setBusy(true);
    setActionError(null);
    try {
      await setDefaultModel(rpc, value === FOLLOW_GLOBAL ? null : value);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error, locale));
    } finally {
      setBusy(false);
    }
  };

  const changeSubagent = async (value: string) => {
    if (!rpc) return;
    setBusy(true);
    setActionError(null);
    try {
      await setSubagentModel(rpc, value === FOLLOW_GLOBAL ? null : value);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error, locale));
    } finally {
      setBusy(false);
    }
  };

  const changeSubagentRole = async (role: SubagentRole, value: string) => {
    if (!rpc) return;
    setBusy(true);
    setActionError(null);
    try {
      await setSubagentRoleModel(rpc, role, value === FOLLOW_GLOBAL ? null : value);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error, locale));
    } finally {
      setBusy(false);
    }
  };

  const importCurrent = async () => {
    if (!rpc) return;
    setBusy(true);
    setActionError(null);
    try {
      await importEnvModel(rpc);
      await reload();
    } catch (error) {
      setActionError(saveErrorText(error, locale));
    } finally {
      setBusy(false);
    }
  };

  // 只数已知角色的非空覆写：未知 key（未来角色 / 坏数据）不参与展示。
  const roleMeta = getSubagentRoleMeta();
  const roleOverrides = catalog.subagent_role_models ?? {};
  const overrideCount = SUBAGENT_ROLES.filter(
    (role) => typeof roleOverrides[role] === "string" && roleOverrides[role] !== "",
  ).length;

  const existingEntry =
    draft && draft.original !== null
      ? catalog.models.find((m) => m.name === draft.original)
      : undefined;

  const copySourceEntry =
    draft && draft.original === null && draft.copiedFrom !== null
      ? catalog.models.find((m) => m.name === draft.copiedFrom)
      : undefined;

  const draftEffortTiers: readonly string[] = (() => {
    if (!draft || !existingEntry) return REASONING_EFFORTS;
    const supported = supportedEffortsOf({
      ...existingEntry,
      provider: draft.provider,
      api_style: draft.api_style === UNSET ? null : draft.api_style,
    });
    return supported ?? REASONING_EFFORTS;
  })();

  if (draft !== null) {
    const form = (
      <SettingsModelForm
        draft={draft}
        existingEntry={existingEntry}
        copyableModels={catalog.models}
        copySourceEntry={copySourceEntry}
        onCopyFrom={applyCopyFrom}
        effortTiers={draftEffortTiers}
        advancedOpen={advancedOpen}
        busy={busy}
        testing={testing}
        disabled={!rpc}
        actionError={actionError}
        testResult={testResult}
        isMobile={isMobile}
        chatgptOAuthEnabled={chatgptOAuthEnabled}
        onPatch={patch}
        onToggleAdvanced={() => setAdvancedOpen((v) => !v)}
        onTest={() => void runTest()}
        onSave={() => void saveDraft()}
        onCancel={cancelDraft}
      />
    );
    // 远端目标：表单上方多一条横幅，说明这条配置写在哪台机器上；本机目标原样返回。
    if (bannerTarget === null) return form;
    return (
      <div className="flex flex-col">
        <div className="px-6 pt-6">
          <TargetServerBanner target={bannerTarget} />
        </div>
        {form}
      </div>
    );
  }

  return (
    <SettingsPageContainer dataPage="models">
      {/* 顶栏 */}
      <div className="flex items-start justify-between gap-4">
        <div className="min-w-0">
          <h2 className="text-sm font-medium text-fg">{t("settings.models.title")}</h2>
          <p className="mt-1 text-xs text-fg-subtle">
            {displayTarget
              ? t("settings.models.subtitle.server", {
                  label: displayTarget.label,
                  host: displayTarget.host,
                })
              : t("settings.models.subtitle.local")}
          </p>
        </div>
        <button
          type="button"
          onClick={startAdd}
          disabled={!rpc}
          className={`shrink-0 rounded-md bg-fg font-medium text-surface hover:opacity-90 disabled:opacity-50 ${
            isMobile ? "px-3.5 py-2 text-sm" : "px-3 py-1.5 text-xs"
          }`}
        >
          {t("settings.models.addModel")}
        </button>
      </div>

      {selectorActive && (
        <div
          role="group"
          aria-label={t("settings.models.target.label")}
          className="flex flex-wrap gap-2"
        >
          <button
            type="button"
            aria-pressed={targetSlot === LOCAL_SLOT}
            onClick={() => changeTarget(LOCAL_SLOT)}
            className={`rounded-md border px-3 py-1.5 text-xs ${
              targetSlot === LOCAL_SLOT
                ? "border-line-strong text-fg"
                : "border-line text-fg-muted hover:text-fg"
            }`}
          >
            {t("settings.models.target.local")}
          </button>
          {remoteServers.map((server) => {
            const label = server.label?.trim() || server.host || server.id;
            return (
              <button
                key={server.id}
                type="button"
                aria-pressed={targetSlot === server.id}
                onClick={() => changeTarget(server.id)}
                className={`rounded-md border px-3 py-1.5 text-xs ${
                  targetSlot === server.id
                    ? "border-line-strong text-fg"
                    : "border-line text-fg-muted hover:text-fg"
                }`}
              >
                {label}
              </button>
            );
          })}
        </div>
      )}

      {bannerTarget !== null && <TargetServerBanner target={bannerTarget} />}

      {/* 全局提示区 */}
      {actionError !== null && (
        <SettingsBanner tone="danger" role="alert">
          {actionError}
        </SettingsBanner>
      )}

      {selectorActive && selectedRemoteInfo !== null && activeClient === null ? (
        // 目标服务器尚未连接：给出引导与一键连接，连上后自动加载它的模型清单。
        <div
          role="status"
          className="flex flex-col gap-3 rounded-md border border-line bg-raised/40 px-3.5 py-3 text-xs"
        >
          <div className="min-w-0">
            <p className="text-sm text-fg">
              {t("settings.models.remoteConnectTitle", {
                label: selectedRemoteInfo.label,
              })}
            </p>
            <p className="mt-1 text-fg-subtle">
              {t("settings.models.remoteConnectBody", {
                label: selectedRemoteInfo.label,
                host: selectedRemoteInfo.host,
              })}
            </p>
            {connectError !== null && (
              <SettingsBanner tone="danger" role="alert" className="mt-2">
                {connectError}
              </SettingsBanner>
            )}
          </div>
          <div>
            <button
              type="button"
              onClick={() => void connectTarget()}
              disabled={connecting || !onConnectServer}
              className="rounded-md border border-line-strong px-3 py-1.5 text-xs text-fg-muted hover:text-fg disabled:opacity-50"
            >
              {t("settings.models.remoteConnectAction")}
            </button>
          </div>
        </div>
      ) : !rpc ? (
        <p className="text-xs text-fg-subtle">{t("settings.models.notConnected")}</p>
      ) : loading ? (
        <p className="text-xs text-fg-subtle">{t("settings.models.loading")}</p>
      ) : loadError !== null ? (
        <SettingsBanner tone="danger" role="alert">
          {loadError}
        </SettingsBanner>
      ) : (
        <>
          {catalog.models.length > 0 && catalog.default_model === null && (
            <SettingsBanner
              tone="warning"
              role="status"
              className="flex flex-wrap items-center justify-between gap-2"
            >
              <span>{t("settings.models.noDefaultWarning")}</span>
              <button
                type="button"
                onClick={() => void changeDefault(catalog.models[0].name)}
                className="shrink-0 underline"
              >
                {t("settings.models.setDefaultAction", { name: catalog.models[0].name })}
              </button>
            </SettingsBanner>
          )}

          {catalog.effective?.source === "env" && (
            <div className="flex flex-wrap items-center justify-between gap-3 rounded-md border border-line bg-raised/40 px-3.5 py-3">
              <div className="min-w-0 flex-1 text-xs">
                <p className="text-fg">
                  {t("settings.models.envInUsePrefix")}{" "}
                  <span className="font-mono">{catalog.effective.model}</span>
                  {t("settings.models.envInUseSuffix")}
                </p>
                <p className="mt-1 truncate text-fg-subtle">
                  {catalog.effective.provider}
                  {" · "}
                  <span className="font-mono">{catalog.effective.api_url}</span>
                  {" · "}
                  {effectiveKeyLabel(catalog.effective, locale)}
                </p>
              </div>
              <button
                type="button"
                onClick={() => void importCurrent()}
                disabled={!rpc || busy}
                className={`shrink-0 rounded-md border border-line-strong text-fg-muted hover:text-fg disabled:opacity-50 ${
                  isMobile ? "px-3 py-2 text-sm" : "px-2.5 py-1 text-xs"
                }`}
              >
                {t("settings.models.importCurrent")}
              </button>
            </div>
          )}

          {/* 区块 1：默认分配 */}
          <div>
            <h3 className="text-xs font-medium text-fg-muted">{t("settings.models.section.defaults")}</h3>
            <div className="@container mt-2 divide-y divide-line rounded-md border border-line">
              <div className="flex flex-col gap-2 px-3.5 py-2.5 @md:flex-row @md:items-center @md:justify-between @md:gap-6">
                <div className="min-w-0">
                  <label htmlFor="models-default-select" className="block text-sm text-fg">
                    {t("settings.models.defaultModel")}
                  </label>
                  <p className="mt-0.5 text-xs text-fg-subtle">{t("settings.models.defaultModelHint")}</p>
                </div>
                <div className="shrink-0 @md:w-52">
                  <select
                    id="models-default-select"
                    value={catalog.default_model ?? FOLLOW_GLOBAL}
                    onChange={(e) => void changeDefault(e.target.value)}
                    disabled={!rpc || busy}
                    className={SETTINGS_SELECT_CLASS}
                  >
                    <option value={FOLLOW_GLOBAL}>{t("settings.models.followGlobal")}</option>
                    {catalog.models.map((entry) => (
                      <option key={entry.name} value={entry.name}>
                        {entry.name}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              <div className="flex flex-col gap-2 px-3.5 py-2.5 @md:flex-row @md:items-center @md:justify-between @md:gap-6">
                <div className="min-w-0">
                  <label htmlFor="models-subagent-select" className="block text-sm text-fg">
                    {t("settings.models.subagentModel")}
                  </label>
                  <p className="mt-0.5 text-xs text-fg-subtle">
                    {t("settings.models.subagentModelHint")}
                  </p>
                </div>
                <div className="shrink-0 @md:w-52">
                  <select
                    id="models-subagent-select"
                    value={catalog.subagent_model ?? FOLLOW_GLOBAL}
                    onChange={(e) => void changeSubagent(e.target.value)}
                    disabled={!rpc || busy}
                    className={SETTINGS_SELECT_CLASS}
                  >
                    <option value={FOLLOW_GLOBAL}>{t("settings.models.followGlobal")}</option>
                    {catalog.models.map((entry) => (
                      <option key={entry.name} value={entry.name}>
                        {entry.name}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              {/* 折叠触发行：左侧标题随展开切换箭头，右侧给覆写计数。 */}
              <button
                type="button"
                aria-expanded={rolesExpanded}
                onClick={() => setRolesExpanded((v) => !v)}
                className="flex w-full items-center justify-between gap-4 px-3.5 py-2.5 text-left"
              >
                <span className="text-sm text-fg">
                  {`${rolesExpanded ? "▾" : "▸"} ${t("settings.models.rolesToggle")}`}
                </span>
                <span className="shrink-0 text-xs text-fg-subtle">
                  {overrideCount === 0
                    ? t("settings.models.rolesDefaultAll")
                    : t("settings.models.rolesOverridden", { count: overrideCount })}
                </span>
              </button>

              {rolesExpanded &&
                roleMeta.map((meta) => (
                  <div
                    key={meta.role}
                    className="flex flex-col gap-2 px-3.5 py-2.5 @md:flex-row @md:items-center @md:justify-between @md:gap-6"
                  >
                    <div className="min-w-0">
                      <label
                        htmlFor={`models-role-${meta.role}-select`}
                        className="block text-sm text-fg"
                      >
                        {meta.label}
                      </label>
                      <p className="mt-0.5 text-xs text-fg-subtle">{meta.description}</p>
                    </div>
                    <div className="shrink-0 @md:w-52">
                      <select
                        id={`models-role-${meta.role}-select`}
                        value={roleOverrides[meta.role] ?? FOLLOW_GLOBAL}
                        onChange={(e) => void changeSubagentRole(meta.role, e.target.value)}
                        disabled={!rpc || busy}
                        className={SETTINGS_SELECT_CLASS}
                      >
                        <option value={FOLLOW_GLOBAL}>{t("settings.models.followSubagent")}</option>
                        {catalog.models.map((entry) => (
                          <option key={entry.name} value={entry.name}>
                            {entry.name}
                          </option>
                        ))}
                      </select>
                    </div>
                  </div>
                ))}
            </div>
          </div>

          {/* 区块 2：模型清单 */}
          <div>
            <h3 className="text-xs font-medium text-fg-muted">
              {catalog.models.length > 0
                ? t("settings.models.listTitleCount", { count: catalog.models.length })
                : t("settings.models.listTitle")}
            </h3>
            {catalog.models.length === 0 ? (
              <p className="mt-2 rounded-md border border-line px-3.5 py-6 text-center text-sm text-fg-muted">
                {catalog.effective?.source === "env"
                  ? t("settings.models.emptyWithEnv")
                  : t("settings.models.empty")}
              </p>
            ) : (
              <SettingsModelList
                models={catalog.models}
                defaultModel={catalog.default_model}
                subagentModel={catalog.subagent_model}
                subagentRoleModels={catalog.subagent_role_models}
                probing={probing}
                isMobile={isMobile}
                onEdit={startEdit}
                onReprobe={(name) => void reprobe(name)}
                onDelete={(name) => void remove(name)}
              />
            )}
          </div>

          {/* 区块 3：ChatGPT 订阅（实验）。开关关着 / 目标是远端时整块不存在。 */}
          {call !== undefined && chatgptOAuthEnabled && (
            <ChatgptSubscriptionCard call={call} onModelAdded={() => void reload()} />
          )}
        </>
      )}
    </SettingsPageContainer>
  );
}
