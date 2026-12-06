import { useId, useState } from "react";
import { useI18n } from "../lib/i18n";
import type { Item, ToolStatus } from "../lib/protocol";
import { toolCallSummary } from "../lib/toolSummary";
import { useImageData, type ImageReadCall } from "../lib/useImageData";

type ToolCallItem = Extract<Item, { type: "toolCall" }>;

const statusStyles: Record<ToolStatus, string> = {
  running: "bg-amber-500/15 text-amber-300 border-amber-500/40",
  completed: "bg-emerald-500/15 text-emerald-300 border-emerald-500/40",
  failed: "bg-red-500/15 text-red-300 border-red-500/40",
};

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
      <div className="rounded border border-red-500/40 bg-red-500/10 px-2 py-1 text-xs text-red-300">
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
  const summary = toolCallSummary(item.name, item.input);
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
    <div className="my-2 rounded-md border border-line bg-panel/60">
      <button
        type="button"
        onClick={toggle}
        aria-expanded={open}
        aria-controls={regionId}
        className="flex w-full items-center gap-2 px-3 py-2 text-left text-sm hover:bg-raised/50"
      >
        <span className="text-fg-subtle">{open ? "▾" : "▸"}</span>
        <span className="font-mono font-medium text-fg">
          {item.name || t("tool.unknownName")}
        </span>
        {summary && (
          <span className="min-w-0 truncate font-mono text-fg-muted" title={summary}>
            {summary}
          </span>
        )}
        <span
          className={`ml-auto rounded-full border px-2 py-0.5 text-xs ${statusStyles[item.status]}`}
        >
          {item.status}
        </span>
      </button>
      <div id={regionId} hidden={!open} className="space-y-2 border-t border-line px-3 py-2">
        {truncated && (
          <div className="text-xs text-fg-subtle">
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
        <div>
          <div className="mb-1 text-xs uppercase tracking-wide text-fg-subtle">
            {t("tool.inputLabel")}
          </div>
          <pre className="overflow-x-auto rounded bg-surface p-2 font-mono text-xs whitespace-pre-wrap text-fg-muted">
            {JSON.stringify(item.input, null, 2)}
          </pre>
        </div>
        {item.images && item.images.length > 0 && call && (
          <div className="space-y-2">
            {item.images.map((img) => (
              <ToolImage key={img.path} path={img.path} threadId={threadId} call={call} />
            ))}
          </div>
        )}
        {item.result !== undefined && (
          <div>
            <div className="mb-1 text-xs uppercase tracking-wide text-fg-subtle">
              {t("tool.resultLabel")}
            </div>
            <pre className="max-h-64 overflow-y-auto rounded bg-surface p-2 font-mono text-xs whitespace-pre-wrap text-fg-muted">
              {item.result}
            </pre>
          </div>
        )}
      </div>
    </div>
  );
}
