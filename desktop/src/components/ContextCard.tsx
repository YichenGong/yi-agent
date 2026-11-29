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

/** 一行的组成桶。`count === null` 表示该桶没有「数量」概念（System Prompt）。 */
type BucketRow = {
  key: string;
  label: string;
  color: string;
  tokens: number;
  count: number | null;
  countSuffix: string;
  note?: string;
};

/** 七个色段，顺序即明细行顺序，深/浅主题下都用固定 Tailwind 色（彼此可分辨）。 */
function bucketRows(data: ThreadContextStatus): BucketRow[] {
  const b = data.breakdown;
  const assistant = b.assistant_messages;
  return [
    {
      key: "system",
      label: "System Prompt",
      color: "bg-sky-500",
      tokens: b.system_prompt_tokens,
      count: null,
      countSuffix: "",
    },
    {
      key: "builtin",
      label: "内置工具",
      color: "bg-emerald-500",
      tokens: b.builtin_tools.tokens,
      count: b.builtin_tools.count,
      countSuffix: "个",
    },
    {
      key: "mcp",
      label: "MCP 工具",
      color: "bg-violet-500",
      tokens: b.mcp_tools.tokens,
      count: b.mcp_tools.count,
      countSuffix: "个",
    },
    {
      key: "user",
      label: "用户消息",
      color: "bg-amber-500",
      tokens: b.user_messages.tokens,
      count: b.user_messages.count,
      countSuffix: "条",
    },
    {
      key: "assistant",
      label: "助手消息",
      color: "bg-rose-500",
      tokens: assistant.tokens,
      count: assistant.count,
      countSuffix: "条",
      note:
        assistant.thinking_tokens > 0
          ? `含 thinking ${thousands(assistant.thinking_tokens)}`
          : undefined,
    },
    {
      key: "tool",
      label: "工具调用与结果",
      color: "bg-teal-500",
      tokens: b.tool_activity.tokens,
      count: b.tool_activity.count,
      countSuffix: "次",
    },
    {
      key: "images",
      label: "图片",
      color: "bg-fuchsia-500",
      tokens: b.images.tokens,
      count: b.images.count,
      countSuffix: "张",
    },
  ];
}

/** 数量列文案：System Prompt 没有条数概念，用破折号而不是「0 个」。 */
function countText(row: BucketRow): string {
  return row.count === null ? "—" : `${row.count} ${row.countSuffix}`;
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
      <span className="w-24 shrink-0 text-fg-muted">{label}</span>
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
}: {
  row: BucketRow;
  estimatedTotal: number;
}) {
  const share = percentOf(row.tokens, estimatedTotal);
  return (
    <div className="flex items-baseline gap-3">
      <span className="flex min-w-0 flex-1 items-center gap-1.5">
        <span
          aria-hidden="true"
          className={`h-2 w-2 shrink-0 rounded-full ${row.color}`}
        />
        <span className="truncate text-fg">{row.label}</span>
        {row.note !== undefined && (
          <span className="shrink-0 text-xs text-fg-subtle">{row.note}</span>
        )}
      </span>
      <span className="w-14 shrink-0 text-right tabular-nums text-fg-subtle">
        {countText(row)}
      </span>
      <span className="w-20 shrink-0 text-right tabular-nums text-fg">
        {thousands(row.tokens)}
      </span>
      <span className="w-12 shrink-0 text-right tabular-nums text-fg-subtle">
        {`${share.toFixed(1)}%`}
      </span>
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
  return (
    <div
      data-testid="context-card"
      className="my-2 self-stretch rounded-lg border border-line-strong bg-surface px-3 py-2 text-sm"
    >
      <div className="mb-1 flex items-center gap-2">
        <span className="font-medium text-fg">上下文状态</span>
        {error == null && data != null && (
          <>
            <Badge>{data.used_source === "measured" ? "实测" : "估算"}</Badge>
            {data.is_cold && <Badge tone="cold">历史快照</Badge>}
          </>
        )}
      </div>
      {error != null ? (
        <div className="text-trace-danger">{`读取上下文状态失败: ${error}`}</div>
      ) : data != null ? (
        <ContextBody data={data} />
      ) : null}
    </div>
  );
}

function ContextBody({ data }: { data: ThreadContextStatus }) {
  const rows = bucketRows(data);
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
      return `自动压缩已关闭 · 距窗口上限余量 ${thousands(data.remaining_to_window)} tokens`;
    }
    if (data.used_tokens >= threshold) {
      return "已超过自动压缩阈值，将在下一轮前自动压缩";
    }
    const toCompact = data.remaining_to_compact ?? Math.max(threshold - data.used_tokens, 0);
    return `距自动压缩余量 ${thousands(toCompact)} tokens · 距窗口上限余量 ${thousands(
      data.remaining_to_window,
    )} tokens`;
  })();

  // 政策摘要。
  const thresholdText =
    threshold === null
      ? "已关闭"
      : data.compact_ratio != null
        ? `${thousands(threshold)} (${data.compact_ratio}%)`
        : thousands(threshold);
  const imageCount = data.breakdown.images.count;
  const imageText =
    data.request_max_images != null
      ? `当前 ${imageCount} / 上限 ${data.request_max_images} 张`
      : `当前 ${imageCount} 张`;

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
            <span className="text-xs text-fg-subtle">默认窗口</span>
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
          <BreakdownRow key={row.key} row={row} estimatedTotal={estimatedTotal} />
        ))}
      </div>

      <div className="flex flex-col gap-0.5">
        <PolicyRow label="模型" value={data.model} />
        <PolicyRow label="自动压缩阈值" value={thresholdText} />
        <PolicyRow label="图片上限" value={imageText} />
        <PolicyRow label="保留思考" value={data.preserve_thinking ? "开" : "关"} />
        <PolicyRow label="消息总数" value={`${data.message_count} 条`} />
      </div>
    </div>
  );
}
