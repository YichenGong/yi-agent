/**
 * 附件的前端预检。
 *
 * 服务端是权威（它会拒绝并给出错误），这里只做**发送前**的就地提示，省掉一次
 * 注定失败的往返。上限与服务端的 `MAX_ATTACHMENT_BYTES` 保持一致
 * （`yi-agent-app-server/src/attachments.rs`）。
 */

import { t } from "./i18n";
import type { ThreadFsEntry } from "./generated/ThreadFsEntry";

export const MAX_ATTACHMENT_BYTES = 50 * 1024 * 1024;

/** 与 `read_document` 支持的格式一致。 */
export const ATTACHMENT_EXTENSIONS = [
  "pdf",
  "docx",
  "xlsx",
  "xls",
  "xlsm",
  "xlsb",
  "ods",
  "txt",
  "md",
  "csv",
  "html",
  "htm",
  "rtf",
] as const;

/**
 * 与 `view_image` 支持的格式一致。
 *
 * 与 `ATTACHMENT_EXTENSIONS` **不重叠**：两个白名单互斥，故路径的扩展名足以
 * 判定这份文件是文档还是图片。
 */
export const IMAGE_EXTENSIONS = ["png", "jpg", "jpeg", "gif", "webp"] as const;

/** 与服务端的 `MAX_IMAGE_BYTES` 保持一致（`yi-agent-tools/src/image_prep.rs`）。 */
export const MAX_IMAGE_BYTES = 20 * 1024 * 1024;

/** 尚未发送的附件：只有本地路径与文件名，服务端元数据要发送后才产生。 */
export interface PendingAttachment {
  path: string;
  name: string;
  size: number;
  /**
   * 这份待发附件是文档还是图片。发送时二者的协议形态不同：文档走清单
   * （`{type:"attachment", path}`，agent 用 `read_document` 按需读），图片走
   * 内容块（`{type:"image", path}`，服务端摄取成模型直接可见的图片）。
   * 目录是路径引用附件：服务端不复制内容，只把路径记进清单（`inode/directory`）。
   */
  kind: "document" | "image" | "directory";
  /**
   * 已上传完成、落在服务端工作区里的图片句柄（远端/iOS 路径）。
   *
   * 有无它决定发送时的协议形态：有则送 `{type:"uploaded_image", uploadId}`（字节
   * 早已在服务端落盘，句柄是唯一引用，此时 `path` 只供本地渲染）；无则送
   * `{type:"image", path}`（桌面端：服务端自己按路径读盘）。
   */
  uploadId?: string;
}

/** 路径的最后一段（兼容 `/` 与 `\`）。 */
export function fileNameOf(path: string): string {
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

function extensionOf(path: string): string {
  const name = fileNameOf(path);
  const dot = name.lastIndexOf(".");
  return dot < 0 ? "" : name.slice(dot + 1).toLowerCase();
}

/** 返回不可发送的原因；可发送返回 null。 */
export function attachmentProblem(path: string, size: number): string | null {
  const ext = extensionOf(path);
  if (!(ATTACHMENT_EXTENSIONS as readonly string[]).includes(ext)) {
    return ext
      ? t("common.attach.unsupportedType", { ext })
      : t("common.attach.unsupportedTypeNoExt");
  }
  if (size > MAX_ATTACHMENT_BYTES) {
    return t("common.attach.tooLargeFile");
  }
  return null;
}

/**
 * 图片的**大小**预检（不看扩展名）。
 *
 * 远端上传路径单独用它：HEIC/HEIF 必须放行到 `uploadImage` 的转码那一步（扩展名
 * 白名单会把它当「不支持的图片类型」拦下），但 20 MB 上限对所有图片一律先查。
 */
export function imageSizeProblem(size: number): string | null {
  return size > MAX_IMAGE_BYTES ? t("common.attach.tooLargeImage") : null;
}

/**
 * 图片的预检：返回不可发送的原因；可发送返回 null。
 *
 * 与 `attachmentProblem` 分开：图片不进 `read_document` 的清单，走的是内容块，
 * 类型白名单与上限都不同（20 MB vs 50 MB）。
 */
export function imageAttachmentProblem(path: string, size: number): string | null {
  const ext = extensionOf(path);
  if (!(IMAGE_EXTENSIONS as readonly string[]).includes(ext)) {
    return ext
      ? t("common.attach.unsupportedImageType", { ext })
      : t("common.attach.unsupportedImageTypeNoExt");
  }
  return imageSizeProblem(size);
}

/**
 * 由路径的扩展名判定待发附件的类别（两个白名单不重叠）。
 *
 * 额外白名单（文档或图片）一律归为 `"document"`：随后的预检会就地报错并丢弃，
 * 它进不了待发列表，故这里的归类只需在**能通过预检**的路径上是准确的。
 */
export function pendingKindFromPath(path: string): "document" | "image" {
  return (IMAGE_EXTENSIONS as readonly string[]).includes(extensionOf(path))
    ? "image"
    : "document";
}

/**
 * 把工作区根的绝对路径与 `thread/fs/*` 的相对路径拼成一个绝对路径。
 *
 * 分隔符跟随 `rootPath` 的风格（含 `\\` 且不含 `/` 时用 `\\`，否则 `/`）：Windows
 * 根不会混进正斜杠。
 */
export function joinWorkspacePath(rootPath: string, relPath: string): string {
  const sep = rootPath.includes("\\") && !rootPath.includes("/") ? "\\" : "/";
  const rel = relPath.replace(/^[\\/]+/, "").replace(/[\\/]+/g, sep);
  if (rel.length === 0) return rootPath.replace(/[\\/]+$/, "") || sep;
  const root = rootPath.replace(/[\\/]+$/, "");
  if (root.length === 0) {
    return rootPath.length === 0 ? rel : `${sep}${rel}`;
  }
  return `${root}${sep}${rel}`;
}

export type PendingAttachmentFromEntry =
  | { attachment: PendingAttachment }
  | { error: string };

/**
 * 把文件树里的一个条目映射成待发附件。
 *
 * 与原生文件选择器不同，文件树里的路径没有任何扩展名白名单：拖动任意代码文件、
 * 无扩展名文件、目录都应成为附件（agent 用 file 工具按路径读），只按类别做体积
 * 预检。目录作为路径引用（不读字节），`name` 直接用相对路径，chip 上就能看出
 * 是哪个目录。
 */
export function pendingAttachmentFromFsEntry(
  rootPath: string,
  entry: ThreadFsEntry,
): PendingAttachmentFromEntry {
  const absPath = joinWorkspacePath(rootPath, entry.path);
  if (entry.isDir) {
    return {
      attachment: { path: absPath, name: entry.path, size: 0, kind: "directory" },
    };
  }
  const size = entry.size ?? 0;
  const isImage = (IMAGE_EXTENSIONS as readonly string[]).includes(extensionOf(entry.path));
  if (isImage) {
    if (entry.size !== null && entry.size > MAX_IMAGE_BYTES) {
      return { error: t("common.attach.tooLargeImage") };
    }
    return { attachment: { path: absPath, name: entry.name, size, kind: "image" } };
  }
  if (entry.size !== null && entry.size > MAX_ATTACHMENT_BYTES) {
    return { error: t("common.attach.tooLargeFile") };
  }
  return { attachment: { path: absPath, name: entry.name, size, kind: "document" } };
}

export interface ClassifiedDrop {
  attachments: PendingAttachment[];
  textPaths: string[];
}

/**
 * 把拖入输入框的本地路径分流为「可作为附件发送的文件」与「保留插入草稿的路径」。
 *
 * 白名单内的图片与文档直接入待发附件列表；目录、无扩展名路径、以及代码等非白名单
 * 文件保持原有行为，按纯文本路径插进光标处。单次拖入内相同的附件路径自动去重。
 */
export function classifyDroppedPaths(paths: readonly string[]): ClassifiedDrop {
  const attachments: PendingAttachment[] = [];
  const textPaths: string[] = [];
  const seenAttachmentPaths = new Set<string>();

  for (const path of paths) {
    const ext = extensionOf(path);
    const isImage = (IMAGE_EXTENSIONS as readonly string[]).includes(ext);
    const isDocument = !isImage && (ATTACHMENT_EXTENSIONS as readonly string[]).includes(ext);
    if (isImage || isDocument) {
      if (seenAttachmentPaths.has(path)) continue;
      seenAttachmentPaths.add(path);
      attachments.push({
        path,
        name: fileNameOf(path),
        size: 0,
        kind: isImage ? "image" : "document",
      });
    } else {
      textPaths.push(path);
    }
  }

  return { attachments, textPaths };
}
