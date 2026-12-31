import { useI18n } from "../lib/i18n";
import { AttachmentThumb } from "./AttachmentThumb";
import { fileNameOf } from "../lib/attachmentLimits";
import type { PendingAttachment } from "../lib/attachmentLimits";
import type { ImageReadCall } from "../lib/useImageData";

/**
 * 一个待发送附件的字节数转成人读的大小。
 *
 * 只用于展示：真正的上限判断在 `attachmentProblem`（服务端才是权威）。
 */
function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/**
 * 文档卡片左侧的类型徽标：按扩展名给一段短文案与语义底色类。
 *
 * 底色类对应 `index.css` 里双主题声明的 `--attach-badge-*` token（经 `@theme inline`
 * 暴露成 Tailwind 工具类），白字前景在浅深两套主题下都过了 `themeContrast` 门禁。
 */
function documentBadgeSpec(label: string): { text: string; bgClass: string } {
  const dot = label.lastIndexOf(".");
  const ext = dot < 0 ? "" : label.slice(dot + 1).toLowerCase();
  switch (ext) {
    case "pdf":
      return { text: "PDF", bgClass: "bg-attach-badge-pdf" };
    case "docx":
      return { text: "DOCX", bgClass: "bg-attach-badge-doc" };
    case "csv":
      return { text: "CSV", bgClass: "bg-attach-badge-sheet" };
    case "html":
    case "htm":
      return { text: "HTML", bgClass: "bg-attach-badge-web" };
    default:
      return {
        text: ext ? ext.slice(0, 4).toUpperCase() : "FILE",
        bgClass: "bg-attach-badge-text",
      };
  }
}

/**
 * 未发送的附件行：每个附件一个卡片，可单独移除。
 *
 * 只有本地路径与文件名（服务端元数据要发送后才产生），所以这里显示的就是
 * 用户挑中的那个文件，移除即从待发列表里拿掉——不触碰磁盘。
 *
 * 图片额外带一张缩略图（文档不带）：图片没有可读的"名字"以外的信息，看到图才知道
 * 挑对了没有。字节由 `AttachmentThumb` 经 `image/read` 另取。
 *
 * 已知限制：这一行里的图片都是**待发**的，路径是 OS 文件对话框给的绝对路径，而
 * `image/read` 以会话 cwd 为根（安全边界），因此缩略图在原生预览通路出现前只能是
 * 占位块（`pending` 让 `AttachmentThumb` 画中性占位而非失败标记）。
 */
export function AttachmentChips({
  attachments,
  onRemove,
  call,
  threadId = null,
  pending = true,
}: {
  attachments: PendingAttachment[];
  onRemove: (path: string) => void;
  /**
   * 宿主注入的图片读取接缝（`App` 的 `imageCall`）。**必填**：此前它可选并带一个
   * `NO_READ` 兜底，任何漏注入的嵌入都会静默把每张图渲染成「读取失败」的 chip
   * ——静默降级比编译期报错糟得多。**必须稳定引用**：它进 `useImageData` 的依赖
   * 数组，每次渲染换新身份会让每张缩略图重新分片拉取。
   */
  call: ImageReadCall;
  /** 当前会话 id，透传给缩略图读取；`null`（无会话）时不读取。 */
  threadId?: string | null;
  /**
   * 这些 chip 是否还在待发列表（默认 `true`：本组件当前唯一的用途就是待发行）。
   * 透传给 `AttachmentThumb`，决定读取失败时画中性占位还是失败标记——见那里的限制
   * 说明。
   */
  pending?: boolean;
}) {
  const { t } = useI18n();
  if (attachments.length === 0) return null;
  return (
    <div
      className="flex flex-wrap gap-2.5 border-b border-line px-3.5 pb-2.5 pt-3"
      data-testid="attachment-chips"
    >
      {attachments.map((a) => {
        // `name` 来自文件选择器；理论上可能为空（父级给的路径是唯一真相），
        // 那时退回路径的最后一段，而不是留一个没有标题的 chip。
        const label = a.name || fileNameOf(a.path);
        const badge =
          a.kind === "image"
            ? null
            : a.kind === "directory"
              ? { text: "DIR", bgClass: "bg-attach-badge-doc" }
              : documentBadgeSpec(label);
        return (
          <span
            key={a.path}
            className="relative inline-flex min-w-0 max-w-full items-center gap-2 rounded-xl border border-line bg-panel/70 px-2.5 py-1.5 text-xs text-fg shadow-xs"
          >
            {/* 只有图片有缩略图：文档走 `read_document` 清单，本地不必（也不该）
                去读它的字节，改用类型徽标标识。 */}
            {a.kind === "image" ? (
              <AttachmentThumb
                path={a.path}
                threadId={threadId}
                call={call}
                pending={pending}
              />
            ) : (
              <span
                data-testid="attachment-badge"
                aria-hidden="true"
                className={`inline-flex h-6 min-w-7 shrink-0 items-center justify-center rounded-md px-1.5 text-[10px] font-bold tracking-wide text-white ${badge!.bgClass}`}
              >
                {badge!.text}
              </span>
            )}
            <span className="min-w-0 flex-1 max-w-[11rem] truncate font-medium text-fg" title={a.path}>
              {label}
            </span>
            {/* `size: 0` 意为「未知」（桌面端 dialog 只给路径），不是 0 字节：
                此时整段省略，绝不渲染成 "0 B" 假装知道大小。 */}
            {a.size > 0 ? (
              <span className="shrink-0 text-[11px] text-fg-subtle">{formatSize(a.size)}</span>
            ) : null}
            <button
              type="button"
              // 逐附件定位：多个 chip 时必须说清移除的是哪一个。
              aria-label={t("input.removeAttachment", { name: label })}
              className="absolute -right-1 -top-1 flex h-5 w-5 items-center justify-center rounded-full border border-line-strong bg-surface text-fg-subtle shadow-sm transition-colors hover:border-fg-subtle hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
              onClick={() => onRemove(a.path)}
            >
              <svg
                viewBox="0 0 12 12"
                fill="none"
                stroke="currentColor"
                strokeWidth={1.75}
                strokeLinecap="round"
                aria-hidden="true"
                className="h-2.5 w-2.5"
              >
                <path d="M3 3l6 6M9 3l-6 6" />
              </svg>
            </button>
          </span>
        );
      })}
    </div>
  );
}
