/**
 * `/context` 的输出卡片（spec §5.1）。
 *
 * 与 `/usage` 的分工：`/usage` 讲「累计花了多少」，本卡片讲「此刻上下文被谁占着」。
 * 外壳与 `UsageCard` / `ConfigCard` 同一套视觉语言，多行命令的输出因此长得一致。
 *
 * 所有百分比都以两个分母之一计算，且**每一处除法都先判分母 > 0**：
 * - 窗口占比：`used_tokens / context_window`（`context_window` 可为 0 的兜底值）；
 * - 分桶占比：`bucket.tokens / estimated_total_tokens`（空会话时它是 0，spec §3.3）。
 * 漏掉任何一个守卫都会把 `NaN%` 直接送进 DOM。
 */
import { useI18n, type TranslateFn } from "../lib/i18n";
import type { ThreadContextStatus } from "../lib/protocol";

/** 千分位。与 `UsageCard` 同一实现：卡片里数字要能一眼扫读。 */
function thousands(n: number): string {
  return Number.isFinite(n) ? n.toLocaleString("en-US") : "0";
}

/** 分子/分母百分比；分母 <= 0 时归 0，绝不产出 NaN。 */
function percentOf(numerator: number, denominator: number): number {
  if (!(denominator > 0) || !Number.isFinite(numerator)) return 0;
  return (numerator / denominator) * 100;
}

/** 每桶的数量文案 key；System Prompt 没有数量概念，用 `null`。 */
type CountKey =
  | "card.context.count.tools"
  | "card.context.count.messages"
  | "card.context.count.calls"
  | "card.context.count.images";

/** 一行的组成桶。`count === null` 表示该桶没有「数量」概念（System Prompt）。 */
type BucketRow = {
  key: string;
  label: string;
  color: string;
  tokens: number;
  count: number | null;
  countKey: CountKey | null;
  note?: string;
};

/** 七个色段，顺序即明细行顺序，深/浅主题下都用固定 Tailwind 色（彼此可分辨）。 */
function bucketRows(data: ThreadContextStatus, t: TranslateFn): BucketRow[] {
  const b = data.breakdown;
  const assistant = b.assistant_messages;
  return [
    {
      key: "system",
      label: t("card.context.systemPrompt"),
      color: "bg-sky-500",
      tokens: b.system_prompt_tokens,
      count: null,
      countKey: null,
    },
    {
      key: "builtin",
      label: t("card.context.builtinTools"),
      color: "bg-emerald-500",
      tokens: b.builtin_tools.tokens,
      count: b.builtin_tools.count,
      countKey: "card.context.count.tools",
    },
    {
      key: "mcp",
      label: t("card.context.mcpTools"),
      color: "bg-violet-500",
      tokens: b.mcp_tools.tokens,
      count: b.mcp_tools.count,
      countKey: "card.context.count.tools",
    },
    {
      key: "user",
      label: t("card.context.userMessages"),
      color: "bg-amber-500",
      tokens: b.user_messages.tokens,
      count: b.user_messages.count,
      countKey: "card.context.count.messages",
    },
    {
      key: "assistant",
      label: t("card.context.assistantMessages"),
      color: "bg-rose-500",
      tokens: assistant.tokens,
      count: assistant.count,
      countKey: "card.context.count.messages",
      note:
        assistant.thinking_tokens > 0
          ? t("card.context.thinkingNote", {
              count: thousands(assistant.thinking_tokens),
            })
          : undefined,
    },
    {
      key: "tool",
      label: t("card.context.toolActivity"),
      color: "bg-teal-500",
      tokens: b.tool_activity.tokens,
      count: b.tool_activity.count,
      countKey: "card.context.count.calls",
    },
    {
      key: "images",
      label: t("card.context.images"),
      color: "bg-fuchsia-500",
      tokens: b.images.tokens,
      count: b.images.count,
      countKey: "card.context.count.images",
    },
  ];
}

/** 数量列文案：System Prompt 没有条数概念，用破折号而不是「0 个」。 */
function countText(row: BucketRow, t: TranslateFn): string {
  if (row.count === null || row.countKey === null) return "—";
  return t(row.countKey, { count: row.count });
}

function Badge({ children, tone = "muted" }: { children: string; tone?: "muted" | "cold" }) {
  return (
    <span
      className={
        tone === "cold"
          ? "rounded bg-sky-500/15 px-1.5 py-0.5 text-xs text-trace-info"
          : "rounded bg-raised px-1.5 py-0.5 text-xs text-fg-subtle"
      }
    >
      {children}
    </span>
  );
}

/** 政策摘要的一行（模型 / 阈值 / 图片上限 / 保留思考 / 消息数）。 */
function PolicyRow({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex gap-3">
      <span className="w-20 shrink-0 text-fg-muted @[480px]/main:w-24">{label}</span>
      <span className="min-w-0 break-all text-fg">{value}</span>
    </div>
  );
}

/**
 * 一行组成的明细。
 *
 * 用固定列宽而不是 `grid` 的自动列：数值右对齐，七行才能上下对齐扫读。
 */
function BreakdownRow({
  row,
  estimatedTotal,
  t,
}: {
  row: BucketRow;
  estimatedTotal: number;
  t: TranslateFn;
}) {
  const share = percentOf(row.tokens, estimatedTotal);
  return (
    <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 @[460px]/main:flex-nowrap @[460px]/main:gap-3">
      <span className="flex min-w-[7rem] flex-1 items-center gap-1.5">
        <span
          aria-hidden="true"
          className={`h-2 w-2 shrink-0 rounded-full ${row.color}`}
        />
        <span className="truncate text-fg">{row.label}</span>
        {row.note !== undefined && (
          <span className="shrink-0 text-xs text-fg-subtle">{row.note}</span>
        )}
      </span>
      <div className="ml-auto flex shrink-0 items-baseline gap-2 @[460px]/main:gap-3">
        <span className="w-12 text-right tabular-nums text-fg-subtle @[460px]/main:w-14">{countText(row, t)}</span>
        <span className="w-16 text-right tabular-nums text-fg @[460px]/main:w-20">{thousands(row.tokens)}</span>
        <span className="w-11 text-right tabular-nums text-fg-subtle @[460px]/main:w-12">{`${share.toFixed(1)}%`}</span>
      </div>
    </div>
  );
}

export function ContextCard({
  data,
  error,
}: {
  data?: ThreadContextStatus | null;
  error?: string | null;
}) {
  const { t } = useI18n();
  return (
    <div
      data-testid="context-card"
      className="my-2 self-stretch rounded-lg border border-line-strong bg-surface px-3 py-2 text-sm"
    >
      <div className="mb-1 flex flex-wrap items-center gap-2">
        <span className="font-medium text-fg">{t("card.context.title")}</span>
        {error == null && data != null && (
          <>
            <Badge>
              {data.used_source === "measured"
                ? t("card.context.measured")
                : t("card.context.estimated")}
            </Badge>
            {data.is_cold && <Badge tone="cold">{t("card.context.cold")}</Badge>}
          </>
        )}
      </div>
      {error != null ? (
        <div className="text-trace-danger">
          {t("card.context.readFailed", { error })}
        </div>
      ) : data != null ? (
        <ContextBody data={data} t={t} />
      ) : null}
    </div>
  );
}

function ContextBody({ data, t }: { data: ThreadContextStatus; t: TranslateFn }) {
  const rows = bucketRows(data, t);
  const estimatedTotal = data.estimated_total_tokens;
  const windowPct = percentOf(data.used_tokens, data.context_window);
  const over = windowPct >= 100;

  // 进度条整体填充宽度按「已用/窗口」缩放并封顶 100%；段内再按各桶占估算总和的
  // 比例分配（分母与明细一致，spec §3.3）。
  const fillPct = Math.min(percentOf(data.used_tokens, data.context_window), 100);

  // 自动压缩阈值：`None` 或 `0` 视为关闭（spec §3.2 已归一到 `undefined`，这里再挡
  // 一次脏值与旧服务端可能发出的 `null`）。刻度只在 `0 < threshold < context_window` 时画。
  const threshold =
    data.compact_threshold != null && data.compact_threshold > 0
      ? data.compact_threshold
      : null;
  const showTick =
    threshold !== null && data.context_window > 0 && threshold < data.context_window;
  const tickPct = showTick ? percentOf(threshold, data.context_window) : 0;

  // 余量提示行。阈值为「已超过」时不再报负余量，改成明确的即将压缩提示。
  const headroom = (() => {
    if (threshold === null) {
      return t("card.context.compactOff", {
        remaining: thousands(data.remaining_to_window),
      });
    }
    if (data.used_tokens >= threshold) {
      return t("card.context.overThreshold");
    }
    const toCompact = data.remaining_to_compact ?? Math.max(threshold - data.used_tokens, 0);
    return t("card.context.headroom", {
      compact: thousands(toCompact),
      window: thousands(data.remaining_to_window),
    });
  })();

  // 政策摘要。
  const thresholdText =
    threshold === null
      ? t("card.context.thresholdOff")
      : data.compact_ratio != null
        ? `${thousands(threshold)} (${data.compact_ratio}%)`
        : thousands(threshold);
  const imageCount = data.breakdown.images.count;
  const imageText =
    data.request_max_images != null
      ? t("card.context.imagesWithLimit", {
          current: imageCount,
          max: data.request_max_images,
        })
      : t("card.context.imagesOnly", { current: imageCount });

  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-col gap-1">
        <div className="flex items-baseline gap-1">
          <span
            className={
              over ? "text-[var(--trace-danger)]" : "tabular-nums text-fg"
            }
          >
            {`${thousands(data.used_tokens)} / ${thousands(data.context_window)} (${windowPct.toFixed(1)}%)`}
          </span>
          {data.context_window_is_default && (
            <span className="text-xs text-fg-subtle">{t("card.context.defaultWindow")}</span>
          )}
        </div>

        <div
          data-testid="context-bar"
          className="relative h-2 overflow-hidden rounded-full bg-raised"
        >
          <div className="flex h-full" style={{ width: `${fillPct}%` }}>
            {rows.map((row) => {
              const share = percentOf(row.tokens, estimatedTotal);
              if (share <= 0) return null;
              return (
                <div
                  key={row.key}
                  className={`h-full ${row.color}`}
                  style={{ width: `${share}%` }}
                />
              );
            })}
          </div>
          {showTick && (
            <div
              data-testid="context-threshold-tick"
              className="absolute inset-y-0 w-0.5 bg-fg"
              style={{ left: `${tickPct}%` }}
            />
          )}
        </div>

        <div className="text-xs text-fg-subtle">{headroom}</div>
      </div>

      <div className="flex flex-col gap-0.5 text-xs">
        {rows.map((row) => (
          <BreakdownRow key={row.key} row={row} estimatedTotal={estimatedTotal} t={t} />
        ))}
      </div>

      <div className="flex flex-col gap-0.5">
        <PolicyRow label={t("card.field.model")} value={data.model} />
        <PolicyRow label={t("card.context.field.compactThreshold")} value={thresholdText} />
        <PolicyRow label={t("card.context.field.imageLimit")} value={imageText} />
        <PolicyRow
          label={t("card.context.field.preserveThinking")}
          value={data.preserve_thinking ? t("card.context.on") : t("card.context.off")}
        />
        <PolicyRow
          label={t("card.context.field.messageTotal")}
          value={t("card.context.messageTotalValue", { count: data.message_count })}
        />
      </div>
    </div>
  );
}
