import { looksMissingV1, type ModelEntryView } from "../lib/models";

/** 「未设置」哨兵值：空串不可能是合法档位 / 通道，故安全。 */
export const UNSET = "";

/** 编辑中的草稿。`original === null` 表示新增，否则是「编辑旧名 original」。 */
export type ModelDraft = {
  original: string | null;
  name: string;
  provider: "anthropic" | "openai";
  api_url: string;
  model: string;
  api_key: string;
  /** 用户是否真的动过 key 框——没动就绝不发送 `api_key`（= 保留宿主里的旧 key）。 */
  keyEdited: boolean;
  /** 「高级」区里的 `api_style`：`""` = 未选择（不发送，保留宿主既有声明）。 */
  api_style: string;
  /** 推理档位：`""` = 未设置（不发送，保留宿主既有声明），否则七档之一。 */
  reasoning_effort: string;
};

export type SettingsModelFormProps = {
  draft: ModelDraft;
  existingEntry?: ModelEntryView;
  effortTiers: readonly string[];
  advancedOpen: boolean;
  busy: boolean;
  testing: boolean;
  disabled: boolean;
  actionError: string | null;
  testResult: { ok: boolean; reason: string | null } | null;
  isMobile: boolean;
  onPatch: (fields: Partial<ModelDraft>) => void;
  onToggleAdvanced: () => void;
  onTest: () => void;
  onSave: () => void;
  onCancel: () => void;
};

const CONTROL_CLASS =
  "w-full rounded border border-line-strong bg-raised px-2.5 py-1.5 text-sm text-fg outline-none focus:border-fg-subtle disabled:opacity-50";

export const ALERT_ERROR_CLASS =
  "rounded-md border border-red-500/40 bg-red-500/10 px-3 py-2 text-xs text-red-400";

/**
 * 新增 / 编辑模型子视图。
 *
 * 与列表页互斥渲染，让表单有充足空间按「基础信息 / 连接配置 / 推理与高级」分组排布，
 * 长 URL 不再被 2 列网格裁短。
 */
export function SettingsModelForm({
  draft,
  existingEntry,
  effortTiers,
  advancedOpen,
  busy,
  testing,
  disabled,
  actionError,
  testResult,
  isMobile,
  onPatch,
  onToggleAdvanced,
  onTest,
  onSave,
  onCancel,
}: SettingsModelFormProps) {
  const showMissingV1Hint = looksMissingV1(draft.provider, draft.api_url);
  const buttonPad = isMobile ? "px-3.5 py-2 text-sm" : "px-3 py-1.5 text-sm";

  return (
    <section className="space-y-5 p-5">
      <div className="flex items-center gap-2 border-b border-line pb-3">
        <button
          type="button"
          onClick={onCancel}
          className="rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised/60 hover:text-fg"
        >
          ← 返回
        </button>
        <h2 className="min-w-0 truncate text-sm font-medium text-fg">
          {draft.original === null ? "新增模型" : `编辑 ${draft.original}`}
        </h2>
      </div>

      {actionError !== null && (
        <p role="alert" className={ALERT_ERROR_CLASS}>
          {actionError}
        </p>
      )}

      {/* 分组 1：基础信息 */}
      <div className="space-y-3">
        <h3 className="text-xs font-medium text-fg-muted">基础信息</h3>
        <div className={`grid gap-3 ${isMobile ? "grid-cols-1" : "grid-cols-2"}`}>
          <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
            名称
            <input
              value={draft.name}
              onChange={(e) => onPatch({ name: e.target.value })}
              disabled={disabled}
              className={CONTROL_CLASS}
            />
          </label>
          <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
            模型标识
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
        <h3 className="text-xs font-medium text-fg-muted">连接配置</h3>
        <div className="space-y-3">
          <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
            API 格式
            <select
              value={draft.provider}
              onChange={(e) => onPatch({ provider: e.target.value as ModelDraft["provider"] })}
              disabled={disabled}
              className={`${CONTROL_CLASS} ${isMobile ? "" : "max-w-[14rem]"}`}
            >
              <option value="anthropic">anthropic</option>
              <option value="openai">openai</option>
            </select>
          </label>

          <div className="flex flex-col gap-1.5">
            <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
              API 地址
              <input
                value={draft.api_url}
                onChange={(e) => onPatch({ api_url: e.target.value })}
                disabled={disabled}
                className={`${CONTROL_CLASS} font-mono`}
              />
            </label>
            {showMissingV1Hint && (
              <p className="text-xs text-amber-400">
                OpenAI 兼容接口地址通常以 /v1 结尾，请确认
              </p>
            )}
          </div>

          <div className="flex flex-col gap-1.5">
            <div className="flex items-center justify-between gap-2 text-xs">
              <label htmlFor="model-form-api-key" className="text-fg-muted">
                API 密钥
              </label>
              {draft.original !== null && existingEntry && (
                <span className="font-mono text-fg-subtle">
                  {existingEntry.has_key
                    ? `已保存 ${existingEntry.api_key_masked}`
                    : "当前未设置"}
                </span>
              )}
            </div>
            <input
              id="model-form-api-key"
              type="password"
              value={draft.api_key}
              placeholder={draft.original === null ? "请输入 API 密钥" : "留空则保留原密钥"}
              onChange={(e) => onPatch({ api_key: e.target.value, keyEdited: true })}
              disabled={disabled}
              className={CONTROL_CLASS}
            />
          </div>
        </div>
      </div>

      {/* 分组 3：推理与高级 */}
      <div className="space-y-3 border-t border-line pt-4">
        <h3 className="text-xs font-medium text-fg-muted">推理与高级</h3>
        <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
          推理档位
          <select
            value={draft.reasoning_effort}
            onChange={(e) => onPatch({ reasoning_effort: e.target.value })}
            disabled={disabled}
            className={`${CONTROL_CLASS} ${isMobile ? "" : "max-w-[14rem]"}`}
          >
            <option value={UNSET}>未设置</option>
            {effortTiers.map((tier) => (
              <option key={tier} value={tier}>
                {tier}
              </option>
            ))}
            {draft.reasoning_effort !== UNSET &&
              !effortTiers.includes(draft.reasoning_effort) && (
                <option value={draft.reasoning_effort}>
                  {draft.reasoning_effort}（该模型不支持）
                </option>
              )}
          </select>
        </label>

        <div>
          <button
            type="button"
            aria-expanded={advancedOpen}
            onClick={onToggleAdvanced}
            className="text-xs text-fg-subtle hover:text-fg-muted"
          >
            {advancedOpen ? "▾" : "▸"} 高级
          </button>
          {advancedOpen && (
            <label className="mt-2 flex flex-col gap-1.5 text-xs text-fg-muted">
              API 通道
              <select
                value={draft.api_style}
                onChange={(e) => onPatch({ api_style: e.target.value })}
                disabled={disabled}
                className={`${CONTROL_CLASS} ${isMobile ? "" : "max-w-[14rem]"}`}
              >
                <option value={UNSET}>自动</option>
                <option value="responses">responses</option>
                <option value="chat">chat</option>
              </select>
            </label>
          )}
        </div>
      </div>

      {testResult !== null && (
        <p
          role="status"
          className={
            testResult.ok
              ? "rounded-md border border-emerald-500/40 bg-emerald-500/10 px-3 py-2 text-xs text-green-400"
              : ALERT_ERROR_CLASS
          }
        >
          {testResult.ok ? "连接成功" : (testResult.reason ?? "连接失败")}
        </p>
      )}

      <div className="flex items-center justify-between gap-2 border-t border-line pt-4">
        <button
          type="button"
          onClick={onTest}
          disabled={testing || disabled}
          className={`rounded-md border border-line-strong text-fg-muted hover:text-fg disabled:opacity-50 ${buttonPad}`}
        >
          {testing ? "测试中…" : "测试"}
        </button>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={onCancel}
            className={`rounded-md text-fg-subtle hover:text-fg ${buttonPad}`}
          >
            取消
          </button>
          <button
            type="button"
            onClick={onSave}
            disabled={busy || disabled}
            className={`rounded-md bg-fg font-medium text-surface hover:opacity-90 disabled:opacity-50 ${buttonPad}`}
          >
            保存
          </button>
        </div>
      </div>
    </section>
  );
}
