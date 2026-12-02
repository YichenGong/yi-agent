import {
  looksMissingV1,
  SUBAGENT_ROLE_META,
  type ModelEntryView,
  type SubagentRole,
} from "../lib/models";
import { supportedEffortsOf } from "../lib/modelPicker";

export type SettingsModelListProps = {
  models: ModelEntryView[];
  defaultModel: string | null;
  subagentModel: string | null;
  /**
   * 角色 → 条目名的覆写表。缺省 = 老后端没发该字段，按「无覆写」渲染。
   */
  subagentRoleModels?: Partial<Record<SubagentRole, string>>;
  probing: ReadonlySet<string>;
  isMobile: boolean;
  onEdit: (entry: ModelEntryView) => void;
  onReprobe: (name: string) => void;
  onDelete: (name: string) => void;
};

function EffortSummary({ entry }: { entry: ModelEntryView }) {
  const supported = supportedEffortsOf(entry);
  if (supported === null) {
    const caps = entry.reasoning_capabilities;
    const attempted = caps
      ? (["chat", "responses", "anthropic"] as const).some((ch) => caps[ch] != null)
      : false;
    return (
      <span className="text-xs text-fg-subtle">
        {attempted ? "未探测成功" : "未探测"}
      </span>
    );
  }
  if (supported.length === 0) {
    return <span className="text-xs text-fg-subtle">不支持显式档位</span>;
  }
  const visible = supported.slice(0, 3);
  const hidden = supported.length - visible.length;
  return (
    <span
      className="inline-flex flex-wrap items-center gap-1"
      title={`支持：${supported.join(" · ")}`}
    >
      {visible.map((tier) => (
        <span
          key={tier}
          className="whitespace-nowrap rounded border border-line bg-raised px-1.5 py-0.5 font-mono text-[0.6875rem] leading-tight text-fg-muted"
        >
          {tier}
        </span>
      ))}
      {hidden > 0 && (
        <span className="whitespace-nowrap px-0.5 font-mono text-[0.6875rem] leading-tight text-fg-subtle">
          +{hidden}
        </span>
      )}
    </span>
  );
}

/**
 * 精简模型列表：桌面与手机共用一套分组圆角容器与两行信息结构。
 *
 * 完整 API URL 与密钥掩码不铺在列表里，收进编辑子视图，保持列表整洁可扫读。
 */
export function SettingsModelList({
  models,
  defaultModel,
  subagentModel,
  subagentRoleModels,
  probing,
  isMobile,
  onEdit,
  onReprobe,
  onDelete,
}: SettingsModelListProps) {
  return (
    <ul className="mt-2 divide-y divide-line rounded-md border border-line">
      {models.map((entry) => {
        const isDefault = defaultModel === entry.name;
        const isSubagent = subagentModel === entry.name;
        // 按规范顺序找出指向本条目的角色；顺序固定，扫读时角标位置才有意义。
        const boundRoles = SUBAGENT_ROLE_META.filter(
          (meta) => subagentRoleModels?.[meta.role] === entry.name,
        );
        const missingV1 = looksMissingV1(entry.provider, entry.api_url);
        const isProbing = probing.has(entry.name);

        return (
          <li
            key={entry.name}
            data-model-row
            data-model-card={isMobile ? "" : undefined}
            className={`px-3.5 py-3 ${
              isMobile
                ? "flex flex-col gap-3"
                : "flex items-start justify-between gap-4"
            }`}
          >
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-1.5">
                <span
                  className={`max-w-full text-sm font-medium text-fg ${
                    isMobile ? "break-all" : "truncate"
                  }`}
                  title={entry.name}
                >
                  {entry.name}
                </span>
                {isDefault && (
                  <span className="rounded border border-line-strong bg-raised px-1.5 py-0.5 text-[0.6875rem] leading-tight text-fg">
                    默认
                  </span>
                )}
                {isSubagent && (
                  <span className="rounded border border-line bg-raised/60 px-1.5 py-0.5 text-[0.6875rem] leading-tight text-fg-muted">
                    子代理
                  </span>
                )}
                {boundRoles.map((meta) => (
                  <span
                    key={meta.role}
                    className="rounded border border-line bg-raised/60 px-1.5 py-0.5 text-[0.6875rem] leading-tight text-fg-muted"
                    title={`${meta.label} 角色使用此模型：${meta.description}`}
                  >
                    {meta.label}
                  </span>
                ))}
                {missingV1 && (
                  <span
                    className="rounded border border-amber-500/40 bg-amber-500/10 px-1.5 py-0.5 text-[0.6875rem] leading-tight text-amber-400"
                    title="OpenAI 兼容接口地址通常以 /v1 结尾，请确认"
                  >
                    缺 /v1?
                  </span>
                )}
                {!entry.has_key && (
                  <span className="rounded border border-amber-500/40 bg-amber-500/10 px-1.5 py-0.5 text-[0.6875rem] leading-tight text-amber-400">
                    未设密钥
                  </span>
                )}
              </div>

              <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-fg-subtle">
                <span
                  className={`font-mono text-fg-muted ${
                    isMobile ? "break-all" : "max-w-[16rem] truncate"
                  }`}
                  title={entry.model}
                >
                  {entry.model}
                </span>
                <span aria-hidden="true">·</span>
                <span>{entry.provider}</span>
                <span aria-hidden="true">·</span>
                <EffortSummary entry={entry} />
              </div>
            </div>

            {isMobile ? (
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => onEdit(entry)}
                  className="rounded border border-line-strong px-3 py-2 text-sm text-fg-muted hover:text-fg"
                >
                  编辑
                </button>
                <button
                  type="button"
                  aria-label={`重新探测 ${entry.name}`}
                  onClick={() => onReprobe(entry.name)}
                  disabled={isProbing}
                  className="rounded border border-line-strong px-3 py-2 text-sm text-fg-muted hover:text-fg disabled:opacity-50"
                >
                  {isProbing ? "探测中…" : "重新探测"}
                </button>
                <button
                  type="button"
                  aria-label={`删除 ${entry.name}`}
                  onClick={() => onDelete(entry.name)}
                  className="rounded border border-line-strong px-3 py-2 text-sm text-fg-muted hover:text-red-400"
                >
                  删除
                </button>
              </div>
            ) : (
              <div className="flex shrink-0 items-center gap-1 whitespace-nowrap">
                <button
                  type="button"
                  onClick={() => onEdit(entry)}
                  className="rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised/60 hover:text-fg"
                >
                  编辑
                </button>
                <button
                  type="button"
                  aria-label={`重新探测 ${entry.name}`}
                  onClick={() => onReprobe(entry.name)}
                  disabled={isProbing}
                  className="rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised/60 hover:text-fg disabled:opacity-50"
                >
                  {isProbing ? "探测中…" : "重测"}
                </button>
                <button
                  type="button"
                  aria-label={`删除 ${entry.name}`}
                  onClick={() => onDelete(entry.name)}
                  className="rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised/60 hover:text-red-400"
                >
                  删除
                </button>
              </div>
            )}
          </li>
        );
      })}
    </ul>
  );
}
