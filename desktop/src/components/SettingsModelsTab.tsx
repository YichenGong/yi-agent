import { useEffect, useState } from "react";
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
import { REASONING_EFFORTS, supportedEffortsOf } from "../lib/modelPicker";
import { onModelCapabilitiesChanged } from "../lib/modelCapabilitiesBus";
import { getActiveLocale, t as translate, useI18n } from "../lib/i18n";
import { SettingsModelList } from "./SettingsModelList";
import {
  ALERT_ERROR_CLASS,
  SettingsModelForm,
  UNSET,
  type ModelDraft,
} from "./SettingsModelForm";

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

const SELECT_CLASS =
  "w-full rounded border border-line-strong bg-raised px-2.5 py-1.5 text-xs text-fg outline-none focus:border-fg-subtle disabled:opacity-50";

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
}: {
  call?: ModelsCall;
  isMobile?: boolean;
  /**
   * 非空时表示本页读写的是该服务器上的模型清单（文案见 `TargetServerBanner`）。
   * 缺省（`null`/`undefined`）行为逐字节不变：仍是本机全局清单。
   */
  targetServer?: ModelsTargetServer | null;
}) {
  const { t, locale } = useI18n();
  const rpc = call as ModelRpc | undefined;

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
      const input: ModelUpsertInput = {
        name: draft.name,
        provider: draft.provider,
        api_url: draft.api_url,
        model: draft.model,
        // 三态里的「清空」：空串必须显式发 null，省略会被宿主当成「保留原值」。
        context_length: contextLength,
      };
      // 重命名既有条目时必须带上旧名，否则宿主会把新名字当成一条全新的无 key 条目。
      if (draft.original !== null && draft.original !== draft.name) {
        input.original_name = draft.original;
      }
      if (draft.keyEdited) {
        input.api_key = draft.api_key;
      } else if (draft.original === null && draft.copiedFrom !== null) {
        input.copy_key_from = draft.copiedFrom;
      }
      if (draft.api_style !== UNSET) input.api_style = draft.api_style;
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
      const result = await testModel(rpc, {
        provider: draft.provider,
        model: draft.model,
        api_url: draft.api_url,
        ...(draft.keyEdited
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
        onPatch={patch}
        onToggleAdvanced={() => setAdvancedOpen((v) => !v)}
        onTest={() => void runTest()}
        onSave={() => void saveDraft()}
        onCancel={cancelDraft}
      />
    );
    // 远端目标：表单上方多一条横幅，说明这条配置写在哪台机器上；本机目标原样返回。
    if (targetServer === null) return form;
    return (
      <div className="flex flex-col">
        <div className="px-5 pt-5">
          <TargetServerBanner target={targetServer} />
        </div>
        {form}
      </div>
    );
  }

  return (
    <section className="space-y-6 p-5">
      {/* 顶栏 */}
      <div className="flex items-start justify-between gap-4">
        <div className="min-w-0">
          <h2 className="text-sm font-medium text-fg">{t("settings.models.title")}</h2>
          <p className="mt-1 text-xs text-fg-subtle">
            {targetServer
              ? t("settings.models.subtitle.server", {
                  label: targetServer.label,
                  host: targetServer.host,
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

      {targetServer !== null && <TargetServerBanner target={targetServer} />}

      {/* 全局提示区 */}
      {actionError !== null && (
        <p role="alert" className={ALERT_ERROR_CLASS}>
          {actionError}
        </p>
      )}

      {!rpc ? (
        <p className="text-xs text-fg-subtle">{t("settings.models.notConnected")}</p>
      ) : loading ? (
        <p className="text-xs text-fg-subtle">{t("settings.models.loading")}</p>
      ) : loadError !== null ? (
        <p role="alert" className={ALERT_ERROR_CLASS}>
          {loadError}
        </p>
      ) : (
        <>
          {catalog.models.length > 0 && catalog.default_model === null && (
            <div
              role="status"
              className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-400"
            >
              <span>{t("settings.models.noDefaultWarning")}</span>
              <button
                type="button"
                onClick={() => void changeDefault(catalog.models[0].name)}
                className="shrink-0 underline"
              >
                {t("settings.models.setDefaultAction", { name: catalog.models[0].name })}
              </button>
            </div>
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
                    className={SELECT_CLASS}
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
                    className={SELECT_CLASS}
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
                        className={SELECT_CLASS}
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
        </>
      )}
    </section>
  );
}
