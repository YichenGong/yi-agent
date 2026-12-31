/**
 * 线程工作区文件（`thread/fs/*`）的桌面端纯封装。
 *
 * 与 `models.ts` / `preview.ts` 同一层：不碰 React、不碰具体 `RpcClient`，
 * 只把调用意图翻成 `method` + `params`，把宿主的结构化错误翻成可判定的
 * `ThreadFsError`，并提供不依赖后端的文件类型/语言/体积分类。
 */
import type { RpcCall } from "./rpcCall";
import type { ThreadFsDeleteResult } from "./generated/ThreadFsDeleteResult";
import type { ThreadFsImportResult } from "./generated/ThreadFsImportResult";
import type { ThreadFsMoveResult } from "./generated/ThreadFsMoveResult";
import type { ThreadFsStatBatchResult } from "./generated/ThreadFsStatBatchResult";
import type {
  ThreadFsListResult,
  ThreadFsReadBinaryResult,
  ThreadFsReadTextResult,
  ThreadFsWriteTextResult,
} from "./protocol";

/** `thread/fs/readBinary` 的默认分片上限（与后端 max chunk 一致：256 KiB）。 */
const BINARY_CHUNK_BYTES = 256 * 1024;

export type FileViewerKind = "markdown" | "image" | "pdf" | "code";

export type ThreadFsErrorCode =
  | "file_too_large"
  | "binary_file"
  | "conflict"
  | "unsupported_binary"
  | "already_exists"
  | "unknown";

const KNOWN_ERROR_CODES: ReadonlySet<string> = new Set<ThreadFsErrorCode>([
  "file_too_large",
  "binary_file",
  "conflict",
  "unsupported_binary",
  "already_exists",
]);

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null ? (value as Record<string, unknown>) : null;
}

function numberField(record: Record<string, unknown> | null, key: string): number | undefined {
  if (!record) return undefined;
  const value = record[key];
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

function stringField(record: Record<string, unknown> | null, key: string): string | undefined {
  if (!record) return undefined;
  const value = record[key];
  return typeof value === "string" ? value : undefined;
}

function booleanField(record: Record<string, unknown> | null, key: string): boolean | undefined {
  if (!record) return undefined;
  const value = record[key];
  return typeof value === "boolean" ? value : undefined;
}

/** 只有整组都是字符串才采纳，避免把半截脏数据当冲突列表展示。 */
function stringArrayField(
  record: Record<string, unknown> | null,
  key: string,
): string[] | undefined {
  if (!record) return undefined;
  const value = record[key];
  if (!Array.isArray(value)) return undefined;
  if (!value.every((item): item is string => typeof item === "string")) return undefined;
  return value;
}

/**
 * `thread/fs/*` 的可判定错误。
 *
 * 宿主在 JSON-RPC `error.data` 里带结构化字段（camelCase）：
 * `{ code: "file_too_large", size, maxBytes }` / `{ code: "binary_file", size }` /
 * `{ code: "conflict", currentModifiedMs }` / `{ code: "unsupported_binary", size }` /
 * `{ code: "already_exists", targetPath, isDir }`（单条）或
 * `{ code: "already_exists", conflicts }`（批量）。
 * UI 只需读 `code` 和对应字段决定展示与重试动作。
 */
export class ThreadFsError extends Error {
  code: ThreadFsErrorCode;
  /** JSON-RPC 数值错误码（如方法不存在的 `-32601`）；结构化业务错误时缺省。 */
  rpcCode?: number;
  size?: number;
  maxBytes?: number;
  currentModifiedMs?: number;
  /** 单条 `already_exists` 的冲突目标路径。 */
  targetPath?: string;
  /** 单条 `already_exists` 的目标是否为目录。 */
  isDir?: boolean;
  /** 批量 `already_exists`（如 `importExternal`）的冲突路径列表。 */
  conflicts?: string[];

  constructor(
    code: ThreadFsErrorCode,
    message: string,
    fields: {
      rpcCode?: number;
      size?: number;
      maxBytes?: number;
      currentModifiedMs?: number;
      targetPath?: string;
      isDir?: boolean;
      conflicts?: string[];
    } = {},
  ) {
    super(message);
    this.name = "ThreadFsError";
    this.code = code;
    this.rpcCode = fields.rpcCode;
    this.size = fields.size;
    this.maxBytes = fields.maxBytes;
    this.currentModifiedMs = fields.currentModifiedMs;
    this.targetPath = fields.targetPath;
    this.isDir = fields.isDir;
    this.conflicts = fields.conflicts;
  }

  /** 把任意 RPC 拒绝形状（宿主 `RpcError` 对象或普通 `Error`）归一成 `ThreadFsError`。 */
  static from(error: unknown): ThreadFsError {
    if (error instanceof ThreadFsError) return error;
    const record = asRecord(error);
    const data = asRecord(record?.data);
    const rawCode = data?.code;
    const code: ThreadFsErrorCode =
      typeof rawCode === "string" && KNOWN_ERROR_CODES.has(rawCode)
        ? (rawCode as ThreadFsErrorCode)
        : "unknown";
    const rawMessage = record?.message;
    const message =
      typeof rawMessage === "string" && rawMessage.length > 0
        ? rawMessage
        : `thread fs request failed (${code})`;
    return new ThreadFsError(code, message, {
      rpcCode: numberField(record, "code"),
      size: numberField(data, "size"),
      maxBytes: numberField(data, "maxBytes"),
      currentModifiedMs: numberField(data, "currentModifiedMs"),
      targetPath: code === "already_exists" ? stringField(data, "targetPath") : undefined,
      isDir: code === "already_exists" ? booleanField(data, "isDir") : undefined,
      conflicts: code === "already_exists" ? stringArrayField(data, "conflicts") : undefined,
    });
  }
}

async function callThreadFs<T>(call: RpcCall, method: string, params: unknown): Promise<T> {
  try {
    return await call<T>(method, params);
  } catch (error) {
    throw ThreadFsError.from(error);
  }
}

/** 列出线程工作区某目录；`path` 默认根目录，`includeHidden` 默认不含隐藏项。 */
export async function listThreadDir(
  call: RpcCall,
  threadId: string,
  path = "",
  includeHidden = false,
): Promise<ThreadFsListResult> {
  return callThreadFs<ThreadFsListResult>(call, "thread/fs/list", {
    threadId,
    path,
    includeHidden,
  });
}

/** 读取文本文件（含大小上限与二进制检测由宿主判定）。 */
export async function readThreadTextFile(
  call: RpcCall,
  threadId: string,
  path: string,
): Promise<ThreadFsReadTextResult> {
  return callThreadFs<ThreadFsReadTextResult>(call, "thread/fs/readText", { threadId, path });
}

/** 写入文本文件；给了 `expectedModifiedMs` 就做乐观锁，缺省即强制覆盖。 */
export async function writeThreadTextFile(
  call: RpcCall,
  threadId: string,
  path: string,
  content: string,
  expectedModifiedMs?: number,
): Promise<ThreadFsWriteTextResult> {
  const params: Record<string, unknown> = { threadId, path, content };
  if (expectedModifiedMs !== undefined) params.expectedModifiedMs = expectedModifiedMs;
  return callThreadFs<ThreadFsWriteTextResult>(call, "thread/fs/writeText", params);
}

/** 移动/重命名工作区条目；`overwrite` 缺省为 `false`（目标已存在时报 `already_exists`）。 */
export async function moveThreadFsEntry(
  call: RpcCall,
  threadId: string,
  sourcePath: string,
  targetDir: string,
  overwrite = false,
): Promise<ThreadFsMoveResult> {
  return callThreadFs<ThreadFsMoveResult>(call, "thread/fs/move", {
    threadId,
    sourcePath,
    targetDir,
    overwrite,
  });
}

/**
 * 永久删除工作区条目；符号链接只删链接本身，目录递归删除。
 * 无回收站——调用方必须先让用户确认。
 */
export async function deleteThreadFsEntry(
  call: RpcCall,
  threadId: string,
  path: string,
): Promise<ThreadFsDeleteResult> {
  return callThreadFs<ThreadFsDeleteResult>(call, "thread/fs/delete", {
    threadId,
    path,
  });
}

/** 把外部绝对路径复制进工作区目录；`overwrite` 缺省为 `false`（批量冲突报 `already_exists.conflicts`）。 */
export async function importExternalFiles(
  call: RpcCall,
  threadId: string,
  sourcePaths: string[],
  targetDir: string,
  overwrite = false,
): Promise<ThreadFsImportResult> {
  return callThreadFs<ThreadFsImportResult>(call, "thread/fs/importExternal", {
    threadId,
    sourcePaths,
    targetDir,
    overwrite,
  });
}

/** 批量探测路径存在性（`thread/fs/statBatch`）；空列表直接返回空结果、不发 RPC。 */
export async function statThreadPaths(
  call: RpcCall,
  threadId: string,
  paths: string[],
  preferredWorktree?: string | null,
): Promise<ThreadFsStatBatchResult> {
  if (paths.length === 0) return { entries: [] };
  const params: Record<string, unknown> = { threadId, paths };
  if (preferredWorktree) params.preferredWorktree = preferredWorktree;
  return callThreadFs<ThreadFsStatBatchResult>(call, "thread/fs/statBatch", params);
}

function abortError(): Error {
  const error = new Error("thread fs binary read aborted");
  error.name = "AbortError";
  return error;
}

function decodeBase64(base64: string): Uint8Array {
  if (base64.length === 0) return new Uint8Array(0);
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

/**
 * 分片读取二进制文件并拼成完整字节。
 *
 * 循环调用 `thread/fs/readBinary`（每次 256 KiB），按响应 `offset` + 已解码长度推进，
 * 直到 `eof`；`signal` 在每个请求前后检查，中止时抛 `name === "AbortError"` 的 `Error`。
 */
export async function readThreadBinaryFile(
  call: RpcCall,
  threadId: string,
  path: string,
  signal?: AbortSignal,
): Promise<{ bytes: Uint8Array; mime: string; totalBytes: number }> {
  const chunks: Uint8Array[] = [];
  let mime = "";
  let totalBytes = 0;
  let offset = 0;

  for (;;) {
    if (signal?.aborted) throw abortError();
    let result: ThreadFsReadBinaryResult;
    try {
      result = await callThreadFs<ThreadFsReadBinaryResult>(call, "thread/fs/readBinary", {
        threadId,
        path,
        offset,
        maxBytes: BINARY_CHUNK_BYTES,
      });
    } catch (error) {
      if (signal?.aborted) throw abortError();
      throw error;
    }
    if (signal?.aborted) throw abortError();

    mime = result.mime;
    totalBytes = result.totalBytes;
    let chunk: Uint8Array;
    try {
      chunk = decodeBase64(result.dataBase64);
    } catch {
      throw new ThreadFsError("unknown", `invalid base64 payload for ${path}`);
    }
    if (chunk.length > 0) chunks.push(chunk);
    if (result.eof) break;
    if (chunk.length === 0) {
      throw new ThreadFsError(
        "unknown",
        `binary read for ${path} returned an empty chunk at offset ${result.offset}`,
      );
    }
    offset = result.offset + chunk.length;
  }

  const length = chunks.reduce((sum, chunk) => sum + chunk.length, 0);
  const bytes = new Uint8Array(length);
  let cursor = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, cursor);
    cursor += chunk.length;
  }
  return { bytes, mime, totalBytes };
}

/** 路径末段的扩展名（小写、不含点）；无扩展名或纯 dotfile 返回空串。 */
function extensionOf(path: string): string {
  const base = path.slice(path.lastIndexOf("/") + 1);
  const dot = base.lastIndexOf(".");
  if (dot <= 0) return "";
  return base.slice(dot + 1).toLowerCase();
}

function baseNameOf(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1).toLowerCase();
}

const MARKDOWN_EXTENSIONS: ReadonlySet<string> = new Set(["md", "markdown", "mdx"]);
const IMAGE_EXTENSIONS: ReadonlySet<string> = new Set(["png", "jpg", "jpeg", "gif", "webp", "svg"]);
const PDF_EXTENSIONS: ReadonlySet<string> = new Set(["pdf"]);

export function isSvgPath(path: string): boolean {
  return extensionOf(path) === "svg";
}

/** 按扩展名决定用哪种查看器渲染；未知类型一律按代码/纯文本处理。 */
export function classifyFileKind(path: string): FileViewerKind {
  const ext = extensionOf(path);
  if (MARKDOWN_EXTENSIONS.has(ext)) return "markdown";
  if (IMAGE_EXTENSIONS.has(ext)) return "image";
  if (PDF_EXTENSIONS.has(ext)) return "pdf";
  return "code";
}

/** 扩展名 → highlight.js 语言 id（未注册的 id 由调用方回退纯文本）。 */
const HIGHLIGHT_LANGUAGES: Readonly<Record<string, string>> = {
  ts: "typescript",
  tsx: "typescript",
  mts: "typescript",
  cts: "typescript",
  js: "javascript",
  jsx: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  rs: "rust",
  py: "python",
  pyi: "python",
  go: "go",
  json: "json",
  jsonc: "json",
  md: "markdown",
  markdown: "markdown",
  mdx: "markdown",
  css: "css",
  scss: "scss",
  less: "less",
  html: "xml",
  htm: "xml",
  xml: "xml",
  yml: "yaml",
  yaml: "yaml",
  sh: "bash",
  bash: "bash",
  zsh: "bash",
  toml: "ini",
  ini: "ini",
  c: "c",
  h: "c",
  cpp: "cpp",
  cc: "cpp",
  cxx: "cpp",
  hpp: "cpp",
  java: "java",
  rb: "ruby",
  php: "php",
  sql: "sql",
  swift: "swift",
  kt: "kotlin",
  kts: "kotlin",
  dockerfile: "dockerfile",
  lua: "lua",
  scala: "scala",
  dart: "dart",
  ex: "elixir",
  exs: "elixir",
  hs: "haskell",
  pl: "perl",
  ps1: "powershell",
};

/** 没有扩展名但可判定的文件名（小写）。 */
const HIGHLIGHT_FILENAMES: Readonly<Record<string, string>> = {
  dockerfile: "dockerfile",
  containerfile: "dockerfile",
};

/** 给代码查看器选 highlight.js 语言；无法判定时返回 `null`（调用方渲染纯文本）。 */
export function highlightLanguageForPath(path: string): string | null {
  const ext = extensionOf(path);
  if (ext.length > 0) {
    const byExt = HIGHLIGHT_LANGUAGES[ext];
    if (byExt) return byExt;
  }
  const byName = HIGHLIGHT_FILENAMES[baseNameOf(path)];
  return byName ?? null;
}

const SIZE_UNITS = ["B", "KB", "MB", "GB", "TB"] as const;

/** 文件体积的人类可读文本（`0 B` / `1.2 KB` / `2.0 MB`）；非法或负值按 `0 B`。 */
export function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  let value = bytes;
  let unitIndex = 0;
  while (value >= 1024 && unitIndex < SIZE_UNITS.length - 1) {
    value /= 1024;
    unitIndex += 1;
  }
  if (unitIndex === 0) return `${Math.round(value)} B`;
  return `${value.toFixed(1)} ${SIZE_UNITS[unitIndex]}`;
}
