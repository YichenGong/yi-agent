import { useI18n, type TranslateFn } from "../lib/i18n";

/**
 * `/config` 的输出卡片。
 *
 * `config/read` 的 `redacted_view()` 是一组机器字段：`sandbox` 是 Rust 的 `{:?}`
 * 名、布尔是 `true/false`、密钥是掩码。这里把它们翻译成给人看的一行行键值，
 * 按「模型与服务 / 运行环境 / 限额」三组排进一张卡片——取代此前挤成一段等宽
 * 文本的灰色 notice。
 */

/** 布尔 → 是/否；非布尔（缺字段）落回破折号。 */
function yesNo(v: unknown, t: TranslateFn): string {
  return v === true ? t("card.config.yes") : v === false ? t("card.config.no") : EM_DASH;
}

/**
 * 沙箱模式：Rust `{:?}` 名 → 线协议的 kebab 名。
 *
 * 取值与 `yi-agent-tools::SandboxMode::as_str` 一致；查不到就用原串，未来新增模式
 * 时不丢信息。
 */
const SANDBOX_LABELS: Record<string, string> = {
  ReadOnly: "read-only",
  WorkspaceWrite: "workspace-write",
  DangerFullAccess: "danger-full-access",
};

function sandboxLabel(v: unknown): string {
  if (typeof v === "string" && Object.prototype.hasOwnProperty.call(SANDBOX_LABELS, v)) {
    return SANDBOX_LABELS[v];
  }
  return scalar(v);
}

/**
 * 密钥状态。只说「有没有」——原文从不经过桌面端（服务端已脱敏成 `""` / `"***"`）。
 * 与 `SettingsModelsTab.effectiveKeyLabel` 同精神：这是状态行，不是凭证面板。
 */
function apiKeyLabel(v: unknown, t: TranslateFn): string {
  if (v === undefined || v === null) return EM_DASH;
  return v === "" ? t("card.config.apiKeyUnset") : t("card.config.apiKeySet");
}

/** 缺字段（`undefined` / `null`）显示破折号，其余原样 `String()`。 */
function scalar(v: unknown): string {
  return v === undefined || v === null ? EM_DASH : String(v);
}

const EM_DASH = "—";

type Row = {
  labelKey: keyof typeof rowGroups;
  value: (cfg: Record<string, unknown>, t: TranslateFn) => string;
};
type Group = { titleKey: keyof typeof groupTitles; rows: Row[] };

/**
 * 分组标题的 key。静态表即契约：未知键被忽略，所以配置结构演进时不会把
 * 机器键名摊到界面上。
 */
const groupTitles = {
  models: "card.config.group.models",
  env: "card.config.group.env",
  limits: "card.config.group.limits",
} as const;

const rowGroups = {
  provider: "card.config.field.provider",
  apiUrl: "card.config.field.apiUrl",
  apiKey: "card.config.field.apiKey",
  model: "card.config.field.model",
  workdir: "card.config.field.workdir",
  sandbox: "card.config.field.sandbox",
  sandboxPromotable: "card.config.field.sandboxPromotable",
  yolo: "card.config.field.yolo",
  maxTurns: "card.config.field.maxTurns",
  maxResident: "card.config.field.maxResident",
  maxDirect: "card.config.field.maxDirect",
  compactThreshold: "card.config.field.compactThreshold",
} as const;

/** 卡片呈现的全部字段，顺序即视觉顺序。 */
const GROUPS: Group[] = [
  {
    titleKey: "models",
    rows: [
      { labelKey: "provider", value: (c) => scalar(c.provider) },
      { labelKey: "apiUrl", value: (c) => scalar(c.api_url) },
      { labelKey: "apiKey", value: (c, t) => apiKeyLabel(c.api_key, t) },
      { labelKey: "model", value: (c) => scalar(c.model) },
    ],
  },
  {
    titleKey: "env",
    rows: [
      { labelKey: "workdir", value: (c) => scalar(c.workdir) },
      { labelKey: "sandbox", value: (c) => sandboxLabel(c.sandbox) },
      { labelKey: "sandboxPromotable", value: (c, t) => yesNo(c.sandbox_promotable, t) },
      { labelKey: "yolo", value: (c, t) => yesNo(c.yolo, t) },
    ],
  },
  {
    titleKey: "limits",
    rows: [
      { labelKey: "maxTurns", value: (c) => scalar(c.max_turns) },
      { labelKey: "maxResident", value: (c) => scalar(c.max_resident_subagents) },
      { labelKey: "maxDirect", value: (c) => scalar(c.max_direct_children) },
      { labelKey: "compactThreshold", value: (c) => scalar(c.compact_threshold) },
    ],
  },
];

export function ConfigCard({
  config,
  error,
}: {
  config?: Record<string, unknown> | null;
  error?: string | null;
}) {
  const { t } = useI18n();
  return (
    <div
      data-testid="config-card"
      className="my-2 self-stretch rounded-lg border border-line-strong bg-surface px-3 py-2 text-sm"
    >
      <div className="mb-1 font-medium text-fg">{t("card.config.title")}</div>
      {error != null ? (
        <div className="text-red-300">
          {t("card.config.readFailed", { error })}
        </div>
      ) : (
        <div className="flex flex-col gap-2">
          {GROUPS.map((group) => (
            <div key={group.titleKey} className="flex flex-col gap-0.5">
              <div className="text-xs text-fg-subtle">{t(groupTitles[group.titleKey])}</div>
              {group.rows.map((row) => (
                <div key={row.labelKey} className="flex gap-3">
                  <span className="w-20 shrink-0 text-fg-muted @[480px]/main:w-24">{t(rowGroups[row.labelKey])}</span>
                  <span className="min-w-0 break-all text-fg">
                    {row.value(config ?? {}, t)}
                  </span>
                </div>
              ))}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
