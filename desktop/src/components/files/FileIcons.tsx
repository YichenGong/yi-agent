/**
 * 右栏工作区的共享图标：文件树行、标签条、新建标签页启动器共用同一份画法。
 *
 * 约束：
 * - **只用内联 `<svg>`**（全局约束：不引第三方图标库）。全部图标同一套
 *   24×24 网格、`currentColor` 描边、圆头圆角，尺寸由 `className` 决定，
 *   颜色跟随语义色 token（`text-fg-subtle` / `text-accent-fg` 等），
 *   切 `data-theme` 自动换肤。
 * - **永远 `aria-hidden="true"`**。语义由相邻的文字承载（文件名、标签标题、
 *   卡片文案）；读屏把图标再念一遍只会变噪音。
 * - `data-icon-kind` 暴露实际画出的字形，供测试与排查对齐（`file` 标签
 *   按扩展名派生出的具体字形也由此可断言）。
 */
import type { ReactNode } from "react";
import type { SingletonTabKind, WorkspaceTab } from "../../hooks/useWorkspaceTabs";

/**
 * 文件/标签图标的语义种类。
 *
 * - 文件类：`folder` / `markdown` / `code` / `image` / `pdf` / `generic`。
 *   `markdown` / `code` / `image` / `pdf` 与 `lib/threadFs` 的
 *   `classifyFileKind()` 返回值同名，调用方可直接透传。
 * - 标签类：`new_tab` 与 `SingletonTabKind`（`files` / `subagents` /
 *   `processes` / `inference` / `preview` / `side_chat`），`file` 表示按路径派生。
 */
export type FileIconKind =
  | "folder"
  | "markdown"
  | "code"
  | "image"
  | "pdf"
  | "generic"
  | "file"
  | "new_tab"
  | SingletonTabKind;

/** 文档底稿：折角纸张，`markdown` / `pdf` / `generic` 共用。 */
const DOCUMENT = (
  <>
    <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8l-5-5Z" />
    <path d="M14 3v5h5" />
  </>
);

/** 各 `FileIconKind` 的字形（内联 SVG 子节点）。记录类型保证新增 kind 时漏写会编译失败。 */
const GLYPHS: Record<FileIconKind, ReactNode> = {
  folder: (
    <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z" />
  ),
  markdown: (
    <>
      {DOCUMENT}
      <path d="M8 17v-4l1.5 1.9L11 13v4" />
      <path d="M14.5 13v4m0 0-1.4-1.4m1.4 1.4 1.4-1.4" />
    </>
  ),
  code: (
    <>
      <path d="m8 8-4 4 4 4" />
      <path d="m16 8 4 4-4 4" />
      <path d="m13.5 6-3 12" />
    </>
  ),
  image: (
    <>
      <rect x="3" y="3" width="18" height="18" rx="2" />
      <circle cx="8.5" cy="8.5" r="1.5" />
      <path d="m21 15-5-5L5 21" />
    </>
  ),
  pdf: (
    <>
      {DOCUMENT}
      <rect x="8.5" y="12.5" width="7" height="5" rx="1" />
      <path d="M10.5 15h3" />
    </>
  ),
  generic: DOCUMENT,
  file: DOCUMENT,
  new_tab: (
    <>
      <rect x="3.5" y="3.5" width="17" height="17" rx="4" />
      <path d="M12 8.5v7" />
      <path d="M8.5 12h7" />
    </>
  ),
  files: (
    <path d="M6 14 7.45 11.1A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.55 6A2 2 0 0 1 18.45 20H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.93a2 2 0 0 1 1.66.9l.82 1.2a2 2 0 0 0 1.66.9H18a2 2 0 0 1 2 2v2" />
  ),
  subagents: (
    <>
      <rect x="9" y="3" width="6" height="5" rx="1" />
      <rect x="2.5" y="16" width="6" height="5" rx="1" />
      <rect x="15.5" y="16" width="6" height="5" rx="1" />
      <path d="M12 8v3" />
      <path d="M5.5 16v-2.5A1.5 1.5 0 0 1 7 12h10a1.5 1.5 0 0 1 1.5 1.5V16" />
    </>
  ),
  processes: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2" />
      <path d="m7 9.5 3 2.5-3 2.5" />
      <path d="M12.5 15h4" />
    </>
  ),
  inference: <path d="M13 2 4 14h6l-1 8 9-12h-6l1-8Z" />,
  preview: (
    <>
      <rect x="2.5" y="4" width="19" height="13" rx="2" />
      <path d="M8.5 21h7" />
      <path d="M12 17v4" />
      <path d="m10 8.5 4 2-4 2v-4Z" />
    </>
  ),
  side_chat: (
    <>
      <path d="M5 6.5A2.5 2.5 0 0 1 7.5 4h9A2.5 2.5 0 0 1 19 6.5v6A2.5 2.5 0 0 1 16.5 15H11l-4 4v-4H7.5A2.5 2.5 0 0 1 5 12.5v-6Z" />
      <path d="M9 8.5h6" />
      <path d="M9 11.5h4" />
    </>
  ),
};

const MARKDOWN_EXTS = new Set(["md", "markdown", "mdx"]);
// 与 spec §3.2 的图片派发清单逐项对齐（`lib/threadFs.classifyFileKind` 同源）：
// 图标与查看器不能对同一个扩展名给出不同分类，否则 .bmp 会显示图片图标却落到源码视图。
const IMAGE_EXTS = new Set(["png", "jpg", "jpeg", "gif", "webp", "svg"]);

/**
 * 按文件扩展名派生图标种类。
 *
 * 口径与 `lib/threadFs` 的 `classifyFileKind()` 一致：markdown / image / pdf
 * 按扩展名归类，其余一律当代码/文本（`code`）；空路径退回 `generic`。
 * 后端二进制检测是文件内容的兜底，这里只看路径。
 */
export function fileIconKindForPath(path: string): FileIconKind {
  const base = path.split(/[\\/]/).filter((part) => part.length > 0).pop();
  if (!base) return "generic";
  const lower = base.toLowerCase();
  const dot = lower.lastIndexOf(".");
  // 无扩展名（如 `Makefile`）或点文件（`.gitignore`）都按文本/代码处理。
  const ext = dot >= 0 ? lower.slice(dot + 1) : "";
  if (MARKDOWN_EXTS.has(ext)) return "markdown";
  if (IMAGE_EXTS.has(ext)) return "image";
  if (ext === "pdf") return "pdf";
  return "code";
}

export interface FileIconProps {
  kind: FileIconKind;
  /** 尺寸/颜色类名；省略时默认 `h-4 w-4`（16px）。 */
  className?: string;
}

/** 文件树、启动器卡片与标签条共用的单色线性图标（装饰性，`aria-hidden`）。 */
export function FileIcon({ kind, className }: FileIconProps) {
  return (
    <svg
      aria-hidden="true"
      data-icon-kind={kind}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      className={`shrink-0 ${className ?? "h-4 w-4"}`}
    >
      {GLYPHS[kind]}
    </svg>
  );
}

export interface TabIconProps {
  kind: WorkspaceTab["kind"];
  /** 仅 `kind === "file"` 时使用：按扩展名派生具体字形。 */
  path?: string;
  /** 尺寸/颜色类名；省略时默认 `h-3.5 w-3.5`（14px，标签条尺寸）。 */
  className?: string;
}

/** 标签条里的图标：文件标签按路径派生字形，其余标签按种类直接映射。 */
export function TabIcon({ kind, path, className }: TabIconProps) {
  const resolved: FileIconKind =
    kind === "file" ? (path ? fileIconKindForPath(path) : "generic") : kind;
  return <FileIcon kind={resolved} className={className ?? "h-3.5 w-3.5"} />;
}
