import { useId, useState } from "react";
import { useI18n } from "../lib/i18n";
import type { Item, ToolStatus } from "../lib/protocol";
import { toolCallSummaryDisplay } from "../lib/toolSummary";
import { useImageData, type ImageReadCall } from "../lib/useImageData";

type ToolCallItem = Extract<Item, { type: "toolCall" }>;

const statusTone: Record<ToolStatus, string> = {
  running: "text-trace-warning",
  completed: "text-inference-accent",
  failed: "text-trace-danger",
};

/**
 * Tool-kind glyph for the collapsed header. Pure and module-level so the
 * memoized card never sees a fresh component identity across renders.
 */
function ToolKindIcon({ name }: { name: string }) {
  const shared = {
    viewBox: "0 0 14 14",
    width: 14,
    height: 14,
    fill: "none",
    stroke: "currentColor",
    strokeWidth: 1.25,
    strokeLinecap: "round" as const,
    strokeLinejoin: "round" as const,
    "aria-hidden": true,
    className: "size-3.5 shrink-0 text-fg-subtle",
  };

  if (name === "bash" || name.startsWith("process_")) {
    return (
      <svg {...shared}>
        <polyline points="2.5,3.5 5.5,7 2.5,10.5" />
        <line x1="7" y1="10.5" x2="11.5" y2="10.5" />
      </svg>
    );
  }
  if (name === "write" || name === "edit") {
    return (
      <svg {...shared}>
        <path d="M8 1.5H3.5a1 1 0 0 0-1 1v9a1 1 0 0 0 1 1h7a1 1 0 0 0 1-1V6" />
        <path d="M10.5 1.5l2 2L7 9l-2.5.5.5-2.5 5.5-5.5z" />
      </svg>
    );
  }
  if (name === "read" || name === "grep" || name === "glob") {
    return (
      <svg {...shared}>
        <path d="M8 1.5H3.5a1 1 0 0 0-1 1v9a1 1 0 0 0 1 1h7a1 1 0 0 0 1-1V6" />
        <circle cx="9.5" cy="5.5" r="2" />
        <line x1="11" y1="7" x2="12.5" y2="8.5" />
      </svg>
    );
  }
  if (name === "view_image") {
    return (
      <svg {...shared}>
        <rect x="1.5" y="2.5" width="11" height="9" rx="1" />
        <circle cx="4.5" cy="5.5" r="1" />
        <polyline points="2,10.5 6,6.5 9,9.5 11,7.5 12.5,9" />
      </svg>
    );
  }
  return (
    <svg {...shared}>
      <path d="M12 3.5a3 3 0 0 1-4 4L3 12.5a1.4 1.4 0 0 1-2-2L5.5 6a3 3 0 0 1 4-4l-1.8 1.8 2.5 2.5L12 3.5z" />
    </svg>
  );
}

/**
 * 流式生成工具入参时的估算 token 数格式：四位数起折成 `1.5k`，否则原样。
 */
function formatGeneratingTokens(tokens: number): string {
  if (tokens >= 1000) {
    return `${(tokens / 1000).toFixed(1)}k`;
  }
  return String(tokens);
}

/**
 * Borderless status label + glyph. Pure and module-level; the visible text
 * comes from i18n (`tool.status.*`) and `data-status` exposes the raw value.
 */
function StatusIndicator({ status }: { status: ToolStatus }) {
  const { t } = useI18n();
  const tone = statusTone[status];
  return (
    <span
      data-status={status}
      className={`ml-auto inline-flex shrink-0 items-center gap-1 text-xs font-medium ${tone}`}
    >
      {status === "completed" && (
        <svg
          viewBox="0 0 12 12"
          width={12}
          height={12}
          fill="none"
          stroke="currentColor"
          strokeWidth={1.5}
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          className="size-3 shrink-0"
        >
          <polyline points="2.5,6.5 5,9 9.5,3.5" />
        </svg>
      )}
      {status === "running" && (
        <svg
          viewBox="0 0 12 12"
          width={12}
          height={12}
          fill="none"
          stroke="currentColor"
          strokeWidth={1.5}
          strokeLinecap="round"
          aria-hidden="true"
          className="size-3 shrink-0 animate-spin"
        >
          <circle cx="6" cy="6" r="4.5" opacity="0.3" />
          <path d="M6 1.5a4.5 4.5 0 0 1 4.5 4.5" />
        </svg>
      )}
      {status === "failed" && (
        <svg
          viewBox="0 0 12 12"
          width={12}
          height={12}
          fill="none"
          stroke="currentColor"
          strokeWidth={1.5}
          strokeLinecap="round"
          aria-hidden="true"
          className="size-3 shrink-0"
        >
          <line x1="2.5" y1="2.5" x2="9.5" y2="9.5" />
          <line x1="9.5" y1="2.5" x2="2.5" y2="9.5" />
        </svg>
      )}
      <span>{t(`tool.status.${status}`)}</span>
    </span>
  );
}

/** 一张工具产出的图片：`path` 经 `useImageData` 分片取回，画成有界大小的 `<img>`。 */
function ToolImage({
  path,
  threadId,
  call,
}: {
  path: string;
  threadId: string | null;
  call: ImageReadCall;
}) {
  const { t } = useI18n();
  const { url, error } = useImageData(path, { threadId, call });
  if (error) {
    return (
      <div className="rounded border border-red-500/40 bg-red-500/10 px-2 py-1 text-xs break-words [overflow-wrap:anywhere] text-red-300">
        {t("tool.image.readFailed", { error })}
      </div>
    );
  }
  // 对象 URL 就绪前不占位：空 <img> 在窄栏里会闪一下 0×0 的边框。
  return url ? (
    <img
      src={url}
      alt={t("tool.image.alt")}
      data-testid="tool-image"
      className="max-h-64 max-w-full rounded border border-line"
    />
  ) : null;
}

/**
 * 一张工具调用卡片。
 *
 * `threadId` / `call` 只为读取工具产出的图片（`item.images`），是宿主注入的**稳定**
 * 引用（`App` 里的 `imageCall`，空依赖 `useCallback`）。调用方（`ChatView` 的
 * `ToolCallRow`）把它们原样透传，**不要**在这里或那里现造内联箭头/对象，否则 memo
 * 的浅比较每次都不等，settled 的卡片会随每个流式 delta 重渲染。
 */
export function ToolCallCard({
  item,
  threadId = null,
  call,
  onLoadFullItem,
}: {
  item: ToolCallItem;
  threadId?: string | null;
  call?: ImageReadCall;
  /**
   * 按需取回这一条的**完整**内容（`thread/readItem`）。
   *
   * 手机端首屏的 `thread/readItems` 带 `compactToolCalls`，大 `input`/`result`
   * 只回来一段摘要并标记 `truncated`。展开时才用这个回调把全文换进来——否则
   * 每条 50 KB 的 `write` 都要跟着首屏过一遍跨境中继。
   *
   * **必须是稳定引用**：它会被透传到 memo 化的 `ToolCallRow`，内联箭头会让
   * 每张卡片在每次流式 delta 时重渲染。
   */
  onLoadFullItem?: (itemId: string) => Promise<void>;
}) {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const [loadingFull, setLoadingFull] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const regionId = useId();
  const summary = toolCallSummaryDisplay(item.name, item.input);
  const truncated = item.truncated === true;

  /**
   * 取全文。成功后父组件会用完整条目替换 `item`（`truncated` 变 false），
   * 本组件随之退回到普通渲染。
   *
   * `loadingFull` 兼作重入闸门：快速连点展开/收起不会并发打出多条 `readItem`。
   */
  const triggerLoadFull = async () => {
    if (!truncated || !onLoadFullItem || loadingFull) return;
    setLoadingFull(true);
    setLoadError(null);
    try {
      await onLoadFullItem(item.id);
    } catch (err) {
      setLoadError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoadingFull(false);
    }
  };

  const toggle = () => {
    const next = !open;
    setOpen(next);
    // 只在**展开**时取：收起的摘要视图本来就不需要全文。
    if (next) void triggerLoadFull();
  };

  return (
    <div className="my-1.5 min-w-0 max-w-full overflow-hidden rounded-lg border border-line/80 bg-panel/45 transition-colors hover:border-line-strong/80">
      <button
        type="button"
        onClick={toggle}
        aria-expanded={open}
        aria-controls={regionId}
        className="flex w-full min-w-0 items-center gap-2 px-2.5 py-1.5 text-left text-xs hover:bg-raised/40"
      >
        <svg
          viewBox="0 0 12 12"
          width={12}
          height={12}
          fill="none"
          stroke="currentColor"
          strokeWidth={1.5}
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          className={`size-3 shrink-0 text-fg-faint transition-transform ${open ? "rotate-90" : ""}`}
        >
          <polyline points="4.5,2.5 8,6 4.5,9.5" />
        </svg>
        <ToolKindIcon name={item.name} />
        <span
          className={`min-w-0 truncate font-mono font-medium text-fg ${summary ? "max-w-[55%] shrink" : "flex-1"}`}
          title={item.name || t("tool.unknownName")}
        >
          {item.name || t("tool.unknownName")}
        </span>
        {summary && (
          <span
            className="min-w-0 flex-1 truncate font-mono text-fg-muted"
            title={summary.full}
          >
            {summary.display}
          </span>
        )}
        {item.status === "running" &&
          typeof item.generating_tokens === "number" &&
          item.generating_tokens > 0 && (
            <span
              data-testid="tool-generating-tokens"
              className={`${summary ? "" : "flex-1 text-right "}shrink-0 font-mono text-fg-subtle tabular-nums`}
            >
              {t("tool.generatingTokens", {
                count: formatGeneratingTokens(item.generating_tokens),
              })}
            </span>
          )}
        <StatusIndicator status={item.status} />
      </button>
      <div id={regionId} hidden={!open} className="min-w-0 space-y-2 border-t border-line px-3 py-2">
        {truncated && (
          <div className="min-w-0 break-words [overflow-wrap:anywhere] text-xs text-fg-subtle">
            {loadingFull && <span>{t("tool.loadingFull")}</span>}
            {!loadingFull && loadError !== null && (
              <span className="text-red-300">
                {t("tool.loadFullFailed", { error: loadError })}{" "}
                <button
                  type="button"
                  onClick={() => void triggerLoadFull()}
                  className="underline hover:text-fg"
                >
                  {t("common.retry")}
                </button>
              </span>
            )}
            {!loadingFull && loadError === null && (
              <span>
                {t("tool.truncated")}{" "}
                <button
                  type="button"
                  onClick={() => void triggerLoadFull()}
                  className="underline hover:text-fg"
                >
                  {t("tool.loadFull")}
                </button>
              </span>
            )}
          </div>
        )}
        <div className="min-w-0">
          <div className="mb-1 text-xs uppercase tracking-wide text-fg-subtle">
            {t("tool.inputLabel")}
          </div>
          <pre className="max-h-64 max-w-full overflow-x-auto overflow-y-auto break-words [overflow-wrap:anywhere] rounded bg-surface p-2 font-mono text-xs whitespace-pre-wrap text-fg-muted">
            {JSON.stringify(item.input, null, 2)}
          </pre>
        </div>
        {item.images && item.images.length > 0 && call && (
          <div className="min-w-0 space-y-2">
            {item.images.map((img) => (
              <ToolImage key={img.path} path={img.path} threadId={threadId} call={call} />
            ))}
          </div>
        )}
        {item.result !== undefined && (
          <div className="min-w-0">
            <div className="mb-1 text-xs uppercase tracking-wide text-fg-subtle">
              {t("tool.resultLabel")}
            </div>
            <pre className="max-h-64 max-w-full overflow-x-auto overflow-y-auto break-words [overflow-wrap:anywhere] rounded bg-surface p-2 font-mono text-xs whitespace-pre-wrap text-fg-muted">
              {item.result}
            </pre>
          </div>
        )}
      </div>
    </div>
  );
}
