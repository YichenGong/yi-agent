/**
 * 工作区文件引用的纯路径解析与规范化（不触 DOM，可单测）。
 *
 * 负责三件事：
 * - `parseMarkdownFileHref` / `parseInlineCodeFileRef`：把 Markdown 链接或行内代码
 *   里的路径文本归一成「相对 workspace 根、POSIX `/` 分隔」的 `relPath`，并剥离
 *   可选的 `:line` / `:line:col` 行号；
 * - `markdownUrlTransform`：给 `react-markdown` 的 `urlTransform` 用，保留 `file:`
 *   与 `filename:line`，同时继续拦截 `javascript:` / `data:` / `vbscript:` 等危险协议；
 * - `derivePreferredWorktreeFromItems` / `dirNameOf`：从会话 toolCall 中推断当前偏好
 *   worktree 前缀，以及取路径的目录部分。
 *
 * 解析只做词法归一，真实存在性由后端 `thread/fs/statBatch` 校验。
 */

/** 解析出的工作区文件引用。 */
export interface ParsedWorkspaceFileRef {
  /** 归一化后的相对路径（POSIX `/` 分隔，无前导 `./` 或 `/`）。 */
  relPath: string;
  /** 从 `:line` 或 `:line:col` 提取的 1-based 行号。 */
  line?: number;
}

/** 解析选项。 */
export interface ParseRefOptions {
  workspaceRoot: string | null;
  /** 相对路径的基准目录（例如已打开文档所在目录）。 */
  baseDir?: string;
}

const DANGEROUS_SCHEME = /^(?:javascript|data|vbscript):/i;
const ALLOWED_SCHEMES = new Set(["http", "https", "mailto", "file", "irc", "ircs", "xmpp", "ftp"]);
const ANY_SCHEME = /^([a-zA-Z][a-zA-Z0-9+.-]*):/;
const ANY_URL_SCHEME = /^[a-z][a-z0-9+.-]*:\/\//i;
const FILE_URL = /^file:\/\//i;
const REJECTED_HREF_SCHEME = /^(?:https?|mailto|javascript|data|vbscript):/i;
/** 形如 `CLAUDE.md:42` / `src/App.tsx:10:5`（可带 `#anchor`），需在 urlTransform 中保留。 */
const FILENAME_LINE = /^[^\s:]+:\d+(?::\d+)?(?:#[^\s]*)?$/;
const LINE_SUFFIX = /:(\d+)(?::(\d+))?$/;

const MAX_INLINE_LENGTH = 260;
const INLINE_FORBIDDEN = /[\s|&;$<>*?(){}=[\]"'`]/;
const INLINE_EXTENSIONS = [
  ".md",
  ".mdx",
  ".txt",
  ".ts",
  ".tsx",
  ".js",
  ".jsx",
  ".mjs",
  ".cjs",
  ".rs",
  ".py",
  ".go",
  ".json",
  ".toml",
  ".yaml",
  ".yml",
  ".css",
  ".scss",
  ".html",
  ".svg",
  ".sh",
  ".sql",
  ".pdf",
  ".png",
  ".jpg",
  ".jpeg",
  ".webp",
  ".gif",
];
const INLINE_EXTENSIONLESS = new Set([
  "Cargo.lock",
  "Makefile",
  "Dockerfile",
  "justfile",
  "README",
  "LICENSE",
]);

const DRIVER_WORKTREE_NAMESPACES = new Set(["kanban", "kanban-merge"]);
const TOOL_PATH_KEYS = ["path", "file_path", "filePath"] as const;

function decodePercentSafe(raw: string): string {
  try {
    return decodeURIComponent(raw);
  } catch {
    // 非法百分号序列（如孤立的 `%`）按原文处理，不让解析抛异常。
    return raw;
  }
}

function stripAnchor(input: string): string {
  const idx = input.indexOf("#");
  return idx === -1 ? input : input.slice(0, idx);
}

/** 剥离结尾的 `:line` / `:line:col`（要求 line >= 1）。 */
function stripLineSuffix(input: string): { path: string; line?: number } {
  const match = LINE_SUFFIX.exec(input);
  if (!match) return { path: input };
  const line = Number(match[1]);
  if (!Number.isInteger(line) || line < 1) return { path: input };
  return { path: input.slice(0, match.index), line };
}

function normalizeRoot(workspaceRoot: string | null): string | null {
  if (!workspaceRoot) return null;
  const trimmed = workspaceRoot.trim().replace(/[\\/]+$/, "");
  if (trimmed === "") return "/";
  return trimmed;
}

/** 以 `baseDir` 为基准做词法归一，`..` 越过根即返回 null。 */
function normalizeRelative(raw: string, baseDir: string): string | null {
  const parts: string[] = [];
  const push = (segment: string): boolean => {
    if (segment === "" || segment === ".") return true;
    if (segment === "..") {
      if (parts.length === 0) return false;
      parts.pop();
      return true;
    }
    parts.push(segment);
    return true;
  };
  for (const segment of baseDir.replace(/\\/g, "/").split("/")) {
    if (!push(segment)) return null;
  }
  for (const segment of raw.replace(/\\/g, "/").split("/")) {
    if (!push(segment)) return null;
  }
  return parts.length === 0 ? null : parts.join("/");
}

function relativeFromAbsolute(absPath: string, workspaceRoot: string | null): string | null {
  const root = normalizeRoot(workspaceRoot);
  if (!root) return null;
  if (root === "/") {
    return normalizeRelative(absPath.slice(1), "");
  }
  if (!absPath.startsWith(`${root}/`)) return null;
  return normalizeRelative(absPath.slice(root.length + 1), "");
}

/** 对已去掉协议/锚点的路径文本做解码、行号剥离与根内归一。 */
function parsePathCandidate(rawPath: string, opts: ParseRefOptions): ParsedWorkspaceFileRef | null {
  if (!rawPath) return null;
  const decoded = decodePercentSafe(rawPath);
  if (decoded.includes("\0")) return null;
  const { path: bare, line } = stripLineSuffix(decoded);
  if (!bare) return null;
  const relPath = bare.startsWith("/")
    ? relativeFromAbsolute(bare, opts.workspaceRoot)
    : normalizeRelative(bare, opts.baseDir ?? "");
  if (!relPath) return null;
  return line === undefined ? { relPath } : { relPath, line };
}

function parseFileUrl(url: string, opts: ParseRefOptions): ParsedWorkspaceFileRef | null {
  let rest = url.slice("file://".length);
  if (/^localhost\//i.test(rest)) rest = rest.slice("localhost".length);
  if (!rest.startsWith("/")) return null;
  return parsePathCandidate(rest, opts);
}

/**
 * 解析 Markdown 链接 href。
 *
 * 拒绝 http(s)/mailto/危险协议、纯锚点与空串；支持 `file://`、`workspaceRoot`
 * 内的绝对路径、相对 `baseDir` 的路径（剥 `#anchor` 与 `:line(:col)`）。
 */
export function parseMarkdownFileHref(
  rawHref: string,
  opts: ParseRefOptions,
): ParsedWorkspaceFileRef | null {
  const trimmed = rawHref.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith("#")) return null;

  const withoutAnchor = stripAnchor(trimmed);
  if (!withoutAnchor) return null;

  if (FILE_URL.test(withoutAnchor)) {
    return parseFileUrl(withoutAnchor, opts);
  }
  if (REJECTED_HREF_SCHEME.test(withoutAnchor)) return null;
  if (ANY_URL_SCHEME.test(withoutAnchor)) return null;

  return parsePathCandidate(withoutAnchor, opts);
}

function looksLikeInlineFileRef(path: string): boolean {
  if (path.endsWith("/")) return false;
  if (path.includes("/")) {
    // 同时排除纯日期 `2026/12/30` 与比值 `1/2`：路径至少含一个字母。
    return /[A-Za-z]/.test(path);
  }
  const lower = path.toLowerCase();
  if (INLINE_EXTENSIONS.some((ext) => lower.endsWith(ext) && path.length > ext.length)) {
    return true;
  }
  return INLINE_EXTENSIONLESS.has(path);
}

/**
 * 解析行内代码里的文件路径。
 *
 * 先用快速启发式排除命令、npm scope、日期/比值、URL、目录等噪声，再复用与
 * Markdown 链接相同的根内归一逻辑。
 */
export function parseInlineCodeFileRef(
  rawText: string,
  opts: ParseRefOptions,
): ParsedWorkspaceFileRef | null {
  if (!rawText || rawText.length > MAX_INLINE_LENGTH) return null;
  const trimmed = rawText.trim();
  if (!trimmed || trimmed.length > MAX_INLINE_LENGTH) return null;
  if (trimmed.startsWith("-") || trimmed.startsWith("@")) return null;
  if (INLINE_FORBIDDEN.test(trimmed)) return null;
  if (REJECTED_HREF_SCHEME.test(trimmed) || ANY_URL_SCHEME.test(trimmed)) return null;

  const { path } = stripLineSuffix(trimmed);
  if (!path || !looksLikeInlineFileRef(path)) return null;

  return parsePathCandidate(trimmed, opts);
}

/**
 * 供 `react-markdown` 使用的 `urlTransform`：保留 http(s)/mailto/file、相对路径与
 * `filename:line`，继续将javascript:/data:/vbscript: 等危险协议清空为 `""`。
 */
export function markdownUrlTransform(url: string): string {
  const trimmed = url.trim();
  if (!trimmed) return "";
  // 先剥掉 ASCII 控制字符再判协议，挡住 `java\tscript:` 这类混淆写法。
  const cleaned = trimmed.replace(/[\u0000-\u001f\u007f]/g, "");
  if (DANGEROUS_SCHEME.test(cleaned)) return "";
  if (FILENAME_LINE.test(trimmed)) return trimmed;
  if (
    trimmed.startsWith("#") ||
    trimmed.startsWith("/") ||
    trimmed.startsWith("./") ||
    trimmed.startsWith("../")
  ) {
    return trimmed;
  }
  const scheme = ANY_SCHEME.exec(cleaned);
  if (scheme) {
    return ALLOWED_SCHEMES.has(scheme[1].toLowerCase()) ? trimmed : "";
  }
  return trimmed;
}

function readInputObject(record: Record<string, unknown>): Record<string, unknown> | null {
  for (const key of ["input", "arguments"] as const) {
    const value = record[key];
    if (typeof value === "object" && value !== null && !Array.isArray(value)) {
      return value as Record<string, unknown>;
    }
  }
  return null;
}

function pickString(record: Record<string, unknown>, key: string): string | null {
  const value = record[key];
  return typeof value === "string" && value.trim() !== "" ? value : null;
}

/** 从候选路径中提取 `.worktrees/<wt>` 或 `.worktrees/<ns>/<slug>` 前缀。 */
function extractWorktreePrefix(rawPath: string, workspaceRoot: string | null): string | null {
  let path = rawPath.trim().replace(/\\/g, "/");
  if (!path) return null;
  if (path.startsWith("/")) {
    const root = normalizeRoot(workspaceRoot);
    if (root && root !== "/" && path.startsWith(`${root}/`)) {
      path = path.slice(root.length + 1);
    } else if (root === null) {
      const marker = "/.worktrees/";
      const idx = path.indexOf(marker);
      if (idx === -1) return null;
      path = path.slice(idx + 1);
    } else {
      // workspaceRoot 已知时，根外绝对路径不属于本工作区，不能从别的仓库里推断 worktree。
      return null;
    }
  }
  while (path.startsWith("./")) path = path.slice(2);
  if (!path.startsWith(".worktrees/")) return null;
  const segments = path
    .slice(".worktrees/".length)
    .split("/")
    .filter((segment) => segment.length > 0);
  if (segments.length === 0 || segments.some((segment) => segment === "." || segment === "..")) {
    return null;
  }
  const [first, second] = segments;
  if (DRIVER_WORKTREE_NAMESPACES.has(first)) {
    return second ? `.worktrees/${first}/${second}` : null;
  }
  return `.worktrees/${first}`;
}

/**
 * 从会话 items 逆序查找最近的 write/edit（或 bash 的 cwd/command）所指的
 * `.worktrees/...` 路径，返回其 worktree 前缀；没有则 null。
 */
export function derivePreferredWorktreeFromItems(
  items: ReadonlyArray<unknown>,
  workspaceRoot: string | null,
): string | null {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const item = items[i];
    if (typeof item !== "object" || item === null) continue;
    const record = item as Record<string, unknown>;
    if (record.type !== "toolCall") continue;
    const name = typeof record.name === "string" ? record.name.toLowerCase() : "";
    if (name !== "write" && name !== "edit" && name !== "bash") continue;
    const input = readInputObject(record);
    if (!input) continue;

    const candidates: string[] = [];
    if (name === "bash") {
      for (const key of ["cwd", "workdir"] as const) {
        const cwd = pickString(input, key);
        if (cwd) candidates.push(cwd);
      }
      const command = pickString(input, "command");
      if (command) {
        for (const match of command.matchAll(/(?:^|[\s"'=])(\.worktrees\/[^\s"';&|]+)/g)) {
          if (match[1]) candidates.push(match[1]);
        }
      }
    } else {
      for (const key of TOOL_PATH_KEYS) {
        const value = pickString(input, key);
        if (value) candidates.push(value);
      }
    }

    for (const candidate of candidates) {
      const worktree = extractWorktreePrefix(candidate, workspaceRoot);
      if (worktree) return worktree;
    }
  }
  return null;
}

/** 取相对路径的目录部分；根目录文件返回 `""`。 */
export function dirNameOf(relPath: string): string {
  const normalized = relPath.replace(/\\/g, "/");
  const idx = normalized.lastIndexOf("/");
  if (idx <= 0) return "";
  return normalized.slice(0, idx);
}
