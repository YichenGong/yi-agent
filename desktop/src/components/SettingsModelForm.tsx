import {
  CONTEXT_LENGTH_MAX,
  CONTEXT_LENGTH_MIN,
  looksMissingV1,
  type ModelEntryView,
  type ModelProvider,
} from "../lib/models";
import { useI18n } from "../lib/i18n";

/** 「未设置」哨兵值：空串不可能是合法档位 / 通道，故安全。 */
export const UNSET = "";

/** 编辑中的草稿。`original === null` 表示新增，否则是「编辑旧名 original」。 */
export type ModelDraft = {
  original: string | null;
  /** 新增模式下「从已有模型复制配置」选中的源条目名；未复制为 `null`。 */
  copiedFrom: string | null;
  name: string;
  /** 与 `ModelEntryView.provider` 同源；`openai_chatgpt` 走订阅账号自动鉴权。 */
  provider: ModelProvider;
  api_url: string;
  model: string;
  api_key: string;
  /** 用户是否真的动过 key 框——没动就绝不发送 `api_key`（= 保留宿主里的旧 key）。 */
  keyEdited: boolean;
  /** 「高级」区里的 `api_style`：`""` = 未选择（不发送，保留宿主既有声明）。 */
  api_style: string;
  /** 推理档位：`""` = 未设置（不发送，保留宿主既有声明），否则七档之一。 */
  reasoning_effort: string;
  /**
   * 模型声明的上下文窗口（tokens）。空串 = 未声明（保存时显式发 `null` 清空），
   * 否则须为 `1000..=10000000` 的整数（保存时发数字）。
   */
  context_length: string;
};

export type SettingsModelFormProps = {
  draft: ModelDraft;
  existingEntry?: ModelEntryView;
  /** 新增模式下可选的复制来源清单；空或缺省时不渲染选择器。 */
  copyableModels?: readonly ModelEntryView[];
  /** 复制来源条目（用于展示密钥沿用提示）。 */
  copySourceEntry?: ModelEntryView;
  /** 切换复制来源；`null` = 不复制（重置为空白新增）。 */
  onCopyFrom?: (sourceName: string | null) => void;
  effortTiers: readonly string[];
  advancedOpen: boolean;
  busy: boolean;
  testing: boolean;
  disabled: boolean;
  actionError: string | null;
  testResult: { ok: boolean; reason: string | null } | null;
  isMobile: boolean;
  /**
   * `chatgpt_subscription_oauth` 开关是否开着（且当前目标是本机槽位）。
   * 关闭时下拉里不出现 `openai_chatgpt`——编辑一条既有的 `openai_chatgpt`
   * 条目例外，见下方 `showChatgptOption`。
   */
  chatgptOAuthEnabled?: boolean;
  onPatch: (fields: Partial<ModelDraft>) => void;
  onToggleAdvanced: () => void;
  onTest: () => void;
  onSave: () => void;
  onCancel: () => void;
};

const CONTROL_CLASS =
  "w-full rounded border border-line-strong bg-raised px-2.5 py-1.5 text-sm text-fg outline-none focus:border-fg-subtle disabled:opacity-50";

export const ALERT_ERROR_CLASS =
  "rounded-md border border-trace-danger/35 bg-trace-danger/10 px-3 py-2 text-xs text-trace-danger";

/**
 * 新增 / 编辑模型子视图。
 *
 * 与列表页互斥渲染，让表单有充足空间按「基础信息 / 连接配置 / 推理与高级」分组排布，
 * 长 URL 不再被 2 列网格裁短。
 */
export function SettingsModelForm({
  draft,
  existingEntry,
  copyableModels,
  copySourceEntry,
  onCopyFrom,
  effortTiers,
  advancedOpen,
  busy,
  testing,
  disabled,
  actionError,
  testResult,
  isMobile,
  chatgptOAuthEnabled = false,
  onPatch,
  onToggleAdvanced,
  onTest,
  onSave,
  onCancel,
}: SettingsModelFormProps) {
  const { t } = useI18n();
  const showMissingV1Hint = looksMissingV1(draft.provider, draft.api_url);
  // `openai_chatgpt` 用订阅账号凭证自动鉴权：地址、密钥、API 通道都由 provider 决定，
  // 三个控件全藏，只留一行说明。
  const isChatgpt = draft.provider === "openai_chatgpt";
  // 开关关着也要能编辑已有条目：否则一条 openai_chatgpt 模型点开编辑就没法保存了。
  const showChatgptOption = chatgptOAuthEnabled || draft.provider === "openai_chatgpt";
  const buttonPad = isMobile ? "px-3.5 py-2 text-sm" : "px-3 py-1.5 text-sm";

  return (
    <section className="space-y-5 p-6">
      <div className="flex items-center gap-2 border-b border-line pb-3">
        <button
          type="button"
          onClick={onCancel}
          className="rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised/60 hover:text-fg"
        >
          {t("settings.models.form.back")}
        </button>
        <h2 className="min-w-0 truncate text-sm font-medium text-fg">
          {draft.original === null
            ? t("settings.models.form.title.add")
            : t("settings.models.form.title.edit", { name: draft.original })}
        </h2>
      </div>

      {actionError !== null && (
        <p role="alert" className={ALERT_ERROR_CLASS}>
          {actionError}
        </p>
      )}

      {draft.original === null && copyableModels && copyableModels.length > 0 && onCopyFrom && (
        <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
          {t("settings.models.form.copyFrom")}
          <select
            value={draft.copiedFrom ?? ""}
            onChange={(e) => onCopyFrom(e.target.value === "" ? null : e.target.value)}
            disabled={disabled}
            className={CONTROL_CLASS}
          >
            <option value="">{t("settings.models.form.copyFromNone")}</option>
            {copyableModels.map((entry) => (
              <option key={entry.name} value={entry.name}>
                {entry.name === entry.model ? entry.name : `${entry.name} (${entry.model})`}
              </option>
            ))}
          </select>
        </label>
      )}

      {/* 分组 1：基础信息 */}
      <div className="space-y-3">
        <h3 className="text-xs font-medium text-fg-muted">{t("settings.models.form.section.basic")}</h3>
        <div className={`grid gap-3 ${isMobile ? "grid-cols-1" : "grid-cols-2"}`}>
          <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
            {t("settings.models.form.name")}
            <input
              value={draft.name}
              onChange={(e) => onPatch({ name: e.target.value })}
              disabled={disabled}
              className={CONTROL_CLASS}
            />
          </label>
          <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
            {t("settings.models.form.modelId")}
            <input
              value={draft.model}
              onChange={(e) => onPatch({ model: e.target.value })}
              disabled={disabled}
              className={`${CONTROL_CLASS} font-mono`}
            />
          </label>
        </div>
      </div>

      {/* 分组 2：连接配置 */}
      <div className="space-y-3 border-t border-line pt-4">
        <h3 className="text-xs font-medium text-fg-muted">{t("settings.models.form.section.connection")}</h3>
        <div className="space-y-3">
          <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
            {t("settings.models.form.apiFormat")}
            <select
              value={draft.provider}
              onChange={(e) => {
                const provider = e.target.value as ModelDraft["provider"];
                // 切到订阅 provider 时把已经填过 / 选过的连接字段清掉：
                // 它们对 openai_chatgpt 无意义，留着会被当作「用户改过」一起写盘。
                onPatch(
                  provider === "openai_chatgpt"
                    ? {
                        provider,
                        api_url: "",
                        api_key: "",
                        keyEdited: false,
                        api_style: UNSET,
                        // 复制源只对同 provider 有意义：留着会让保存时带上 `copy_key_from`。
                        copiedFrom: null,
                      }
                    : { provider },
                );
              }}
              disabled={disabled}
              className={`${CONTROL_CLASS} ${isMobile ? "" : "max-w-[14rem]"}`}
            >
              <option value="anthropic">anthropic</option>
              <option value="openai">openai</option>
              {showChatgptOption && (
                <option value="openai_chatgpt">
                  {t("settings.models.form.providerChatgpt")}
                </option>
              )}
            </select>
          </label>

          {isChatgpt ? (
            <p className="text-xs text-fg-subtle">
              {t("settings.models.form.chatgptAutoAuth")}
            </p>
          ) : (
            <div className="flex flex-col gap-1.5">
              <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
                {t("settings.models.form.apiUrl")}
                <input
                  value={draft.api_url}
                  onChange={(e) => onPatch({ api_url: e.target.value })}
                  disabled={disabled}
                  className={`${CONTROL_CLASS} font-mono`}
                />
              </label>
              {showMissingV1Hint && (
                <p className="text-xs text-trace-warning">
                  {t("settings.models.missingV1Hint")}
                </p>
              )}
            </div>
          )}

          {/* 订阅 provider 不需要条目级密钥：整个密钥块（含「已保存 …」提示）一起藏。 */}
          {!isChatgpt && (
          <div className="flex flex-col gap-1.5">
            <div className="flex items-center justify-between gap-2 text-xs">
              <label htmlFor="model-form-api-key" className="text-fg-muted">
                {t("settings.models.form.apiKey")}
              </label>
              {draft.original !== null && existingEntry ? (
                <span className="font-mono text-fg-subtle">
                  {existingEntry.has_key
                    ? t("settings.models.form.keySaved", { masked: existingEntry.api_key_masked })
                    : t("settings.models.form.keyNotSet")}
                </span>
              ) : draft.original === null &&
                draft.copiedFrom !== null &&
                !draft.keyEdited &&
                copySourceEntry ? (
                <span className="font-mono text-fg-subtle">
                  {copySourceEntry.has_key
                    ? t("settings.models.form.keyCopied", {
                        name: copySourceEntry.name,
                        masked: copySourceEntry.api_key_masked,
                      })
                    : t("settings.models.form.keyCopiedUnset", { name: copySourceEntry.name })}
                </span>
              ) : null}
            </div>
            <input
              id="model-form-api-key"
              type="password"
              value={draft.api_key}
              placeholder={
                draft.original !== null
                  ? t("settings.models.form.keyPlaceholderEdit")
                  : draft.copiedFrom !== null
                    ? t("settings.models.form.keyPlaceholderCopy")
                    : t("settings.models.form.keyPlaceholderAdd")
              }
              onChange={(e) => onPatch({ api_key: e.target.value, keyEdited: true })}
              disabled={disabled}
              className={CONTROL_CLASS}
            />
          </div>
          )}
        </div>
      </div>

      {/* 分组 3：推理与高级 */}
      <div className="space-y-3 border-t border-line pt-4">
        <h3 className="text-xs font-medium text-fg-muted">{t("settings.models.form.section.advanced")}</h3>
        <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
          {t("settings.models.form.reasoningEffort")}
          <select
            value={draft.reasoning_effort}
            onChange={(e) => onPatch({ reasoning_effort: e.target.value })}
            disabled={disabled}
            className={`${CONTROL_CLASS} ${isMobile ? "" : "max-w-[14rem]"}`}
          >
            <option value={UNSET}>{t("settings.models.form.effortUnset")}</option>
            {effortTiers.map((tier) => (
              <option key={tier} value={tier}>
                {tier}
              </option>
            ))}
            {draft.reasoning_effort !== UNSET &&
              !effortTiers.includes(draft.reasoning_effort) && (
                <option value={draft.reasoning_effort}>
                  {t("settings.models.form.effortUnsupported", { tier: draft.reasoning_effort })}
                </option>
              )}
          </select>
        </label>

        <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
          {t("settings.models.form.contextLength")}
          <input
            type="number"
            inputMode="numeric"
            min={CONTEXT_LENGTH_MIN}
            max={CONTEXT_LENGTH_MAX}
            step={1000}
            value={draft.context_length}
            placeholder={t("settings.models.form.contextLengthPlaceholder")}
            onChange={(e) => onPatch({ context_length: e.target.value })}
            disabled={disabled}
            className={`${CONTROL_CLASS} tabular-nums ${isMobile ? "" : "max-w-[14rem]"}`}
          />
        </label>

        {/* `openai_chatgpt` 固定走 Responses 通道，没有可选的 API 通道——整块不渲染。 */}
        {!isChatgpt && (
          <div>
            <button
              type="button"
              aria-expanded={advancedOpen}
              onClick={onToggleAdvanced}
              className="text-xs text-fg-subtle hover:text-fg-muted"
            >
              {`${advancedOpen ? "▾" : "▸"} ${t("settings.models.form.advanced")}`}
            </button>
            {advancedOpen && (
              <label className="mt-2 flex flex-col gap-1.5 text-xs text-fg-muted">
                {t("settings.models.form.apiStyle")}
                <select
                  value={draft.api_style}
                  onChange={(e) => onPatch({ api_style: e.target.value })}
                  disabled={disabled}
                  className={`${CONTROL_CLASS} ${isMobile ? "" : "max-w-[14rem]"}`}
                >
                  <option value={UNSET}>{t("settings.models.form.apiStyleAuto")}</option>
                  <option value="responses">responses</option>
                  <option value="chat">chat</option>
                </select>
              </label>
            )}
          </div>
        )}
      </div>

      {testResult !== null && (
        <p
          role="status"
          className={
            testResult.ok
              ? "rounded-md border border-trace-success/35 bg-trace-success/10 px-3 py-2 text-xs text-trace-success"
              : ALERT_ERROR_CLASS
          }
        >
          {testResult.ok
            ? t("settings.models.form.testOk")
            : (testResult.reason ?? t("settings.models.form.testFail"))}
        </p>
      )}

      <div className="flex items-center justify-between gap-2 border-t border-line pt-4">
        <button
          type="button"
          onClick={onTest}
          disabled={testing || disabled}
          className={`rounded-md border border-line-strong text-fg-muted hover:text-fg disabled:opacity-50 ${buttonPad}`}
        >
          {testing ? t("settings.models.form.testing") : t("settings.models.form.test")}
        </button>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={onCancel}
            className={`rounded-md text-fg-subtle hover:text-fg ${buttonPad}`}
          >
            {t("settings.models.form.cancel")}
          </button>
          <button
            type="button"
            onClick={onSave}
            disabled={busy || disabled}
            className={`rounded-md bg-fg font-medium text-surface hover:opacity-90 disabled:opacity-50 ${buttonPad}`}
          >
            {t("settings.models.form.save")}
          </button>
        </div>
      </div>
    </section>
  );
}
