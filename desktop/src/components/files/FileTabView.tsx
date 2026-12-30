/**
 * 右栏工作区文件标签的统一外壳（`FileTabView`）。
 *
 * 职责：
 * - 按扩展名分发到具体查看器：Markdown → `MarkdownFileView`（默认预览，可切源码）、
 *   SVG → `ImageFileView` + 可编辑源码、代码/文本 → `CodeFileView`（Edit / Save /
 *   Revert / Wrap）、图片 → `ImageFileView`（自带缩放工具栏）、PDF → `PdfFileView`
 *   （页面工具栏 + 外壳补缩放控件）。
 * - 文本文件（Markdown / 代码 / SVG）统一经 `readThreadTextFile` 拉取，维护
 *   `content`（已保存）/ `draft`（编辑缓冲）/ `modifiedMs` / `dirty` / `saving` / `error`。
 * - 保存走 `writeThreadTextFile(..., expectedModifiedMs)` 乐观锁；`conflict` 时展示
 *   内联冲突横幅（Reload latest / Overwrite anyway），后者不带 `expectedModifiedMs`
 *   强制覆盖。
 * - `binary_file` / `file_too_large`（`ThreadFsError`）回退为兜底卡片，而不是崩溃：
 *   文件名、相对路径、格式化体积、原因，以及（本地 Tauri 桌面且给了
 *   `workspaceRoot` 时）"在文件管理器中显示"。
 * - 通过 `registerSaveHandler` 暴露命令式保存回调，供标签条「保存并关闭」调用。
 */
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { formatError } from "../../lib/errorMessage";
import { useI18n } from "../../lib/i18n";
import { isTauriRuntime } from "../../lib/platform";
import type { RpcCall } from "../../lib/rpcCall";
import {
  ThreadFsError,
  classifyFileKind,
  formatFileSize,
  isSvgPath,
  readThreadTextFile,
  writeThreadTextFile,
  type FileViewerKind,
} from "../../lib/threadFs";
import { useOptionalWorkspaceFileOpener } from "../../contexts/WorkspaceFileOpenerContext";
import { CodeFileView } from "./CodeFileView";
import { ImageFileView, type ImageZoom } from "./ImageFileView";
import { MarkdownFileView, type MarkdownFileMode } from "./MarkdownFileView";
import { PdfFileView, type PdfZoom } from "./PdfFileView";

/**
 * 外壳暴露给标签条的命令式保存回调。
 *
 * 返回值：`true` 表示已保存成功（或本来就没有未保存改动）；`false` 表示保存失败
 * （冲突、写入出错或被 `saving` 挡住）——调用方据此决定「保存并关闭」是否继续关闭。
 */
export type FileSaveHandler = () => Promise<boolean>;

export interface FileTabViewProps {
  /** 当前会话 id（`thread/fs/*` 以它的 cwd 为根）。 */
  threadId: string;
  /** 相对线程 cwd、以 `/` 分隔的文件路径。 */
  path: string;
  /** 线程工作区根（绝对路径）；仅影响兜底卡片的「在文件管理器中显示」。 */
  workspaceRoot?: string;
  /** 与 App 其余部分共用的 RPC 调用签名。 */
  call: RpcCall;
  /** 未保存状态变化时回调；父级用它给标签打 dirty 点。 */
  onDirtyChange?: (dirty: boolean) => void;
  /**
   * 注册/注销命令式保存回调：挂载后传入 `save()`，卸载时传 `null`。
   * 标签条的「保存并关闭」先 `await` 它返回 `true` 再真正关闭标签。
   */
  registerSaveHandler?: (handler: FileSaveHandler | null) => void;
  /** 分栏模式下右侧文件目录是否展开；仅影响工具栏切换按钮的按下态。 */
  fileTreeOpen?: boolean;
  /** 传入时在工具栏最右侧渲染文件目录切换按钮，点击时回调。 */
  onToggleFileTree?: () => void;
  /** 递增时触发一次静默的后台刷新（不清空正文、不闪 loading）。 */
  reloadNonce?: number;
  /** 文档内跳转：滚动到并临时高亮目标行（只读代码视图）。 */
  jumpLine?: { line: number; nonce: number };
}

const TOOLBAR_BUTTON =
  "rounded px-1.5 py-0.5 text-fg-muted transition-colors hover:bg-raised hover:text-fg disabled:cursor-not-allowed disabled:opacity-40 motion-reduce:transition-none";

const PRESSED_BUTTON =
  "rounded px-1.5 py-0.5 bg-raised text-fg transition-colors hover:bg-raised/80 disabled:cursor-not-allowed disabled:opacity-40 motion-reduce:transition-none";

/** 图片查看器自带工具栏显示 `W × H`，外壳不需要再记一份。 */
const ignoreNaturalSize = () => {};

const MIN_ZOOM = 0.25;
const MAX_ZOOM = 4;
const ZOOM_STEP = 0.25;

function clampZoom(value: number): number {
  if (!Number.isFinite(value)) return 1;
  return Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, Math.round(value * 100) / 100));
}

/** 路径末段的文件名（兼容 `/` 与 `\\`）。 */
function baseName(path: string): string {
  const parts = path.split(/[\\/]/).filter((part) => part.length > 0);
  return parts.length > 0 ? parts[parts.length - 1] : path;
}

/** 把工作区根与相对路径拼成绝对路径（去掉根末尾与相对路径开头的分隔符）。 */
function joinWorkspacePath(root: string, relative: string): string {
  const trimmedRoot = root.replace(/[\\/]+$/, "");
  const trimmedRelative = relative.replace(/^[\\/]+/, "");
  if (!trimmedRelative) return trimmedRoot || root;
  return `${trimmedRoot}/${trimmedRelative}`;
}

/** 兜底卡片的原因：超限（带上限体积）或二进制。 */
type FallbackCode = "binary_file" | "file_too_large" | "unsupported_binary";

interface FallbackInfo {
  code: FallbackCode;
  size?: number;
  maxBytes?: number;
}

type TextLoad =
  | { status: "idle" }
  | { status: "loading" }
  | { status: "ready" }
  | { status: "error"; message: string };

function isFallbackError(error: ThreadFsError): error is ThreadFsError & {
  code: FallbackCode;
} {
  return (
    error.code === "binary_file" ||
    error.code === "file_too_large" ||
    error.code === "unsupported_binary"
  );
}

interface FallbackCardProps {
  path: string;
  fallback: FallbackInfo;
  workspaceRoot?: string;
}

/** 二进制 / 超大文件的兜底卡片（不崩溃，给出定位入口）。 */
function FallbackCard({ path, fallback, workspaceRoot }: FallbackCardProps) {
  const { t } = useI18n();
  const name = baseName(path);
  const canReveal =
    typeof workspaceRoot === "string" &&
    workspaceRoot.trim().length > 0 &&
    isTauriRuntime();

  const reason =
    fallback.code === "file_too_large"
      ? t("app.files.fallback.tooLarge", {
          size: formatFileSize(fallback.maxBytes ?? fallback.size ?? 0),
        })
      : t("app.files.fallback.binary");

  const reveal = () => {
    if (!workspaceRoot) return;
    void revealItemInDir(joinWorkspacePath(workspaceRoot, path)).catch(() => {});
  };

  return (
    <div
      data-file-fallback={fallback.code}
      role="note"
      className="flex min-h-0 flex-1 flex-col items-start gap-2 overflow-auto px-4 py-5 text-xs text-fg-muted"
    >
      <p data-fallback-name className="font-medium text-fg">
        {name}
      </p>
      <p data-fallback-path className="break-all font-mono text-fg-subtle">
        {path}
      </p>
      {fallback.size !== undefined && (
        <p data-fallback-size className="font-mono text-fg-subtle">
          {formatFileSize(fallback.size)}
        </p>
      )}
      <p data-fallback-reason className="text-fg-muted">
        {reason}
      </p>
      {canReveal && (
        <button type="button" className={TOOLBAR_BUTTON} onClick={reveal}>
          {t("app.files.action.reveal")}
        </button>
      )}
    </div>
  );
}

interface ToolbarProps {
  path: string;
  fileSize: number | null;
  children?: ReactNode;
}

/** 顶部文件工具栏：路径面包屑 + 体积 + 按类型分派的控制按钮。 */
function FileToolbar({ path, fileSize, children }: ToolbarProps) {
  return (
    <div
      role="toolbar"
      data-file-toolbar=""
      className="flex shrink-0 items-center gap-1 border-b border-line px-2 py-1 text-xs text-fg-muted"
    >
      <span
        data-file-path=""
        title={path}
        className="min-w-0 flex-1 truncate font-mono text-fg-subtle"
      >
        {path}
      </span>
      {fileSize !== null && (
        <span data-file-size="" className="shrink-0 font-mono text-fg-subtle">
          {formatFileSize(fileSize)}
        </span>
      )}
      {children}
    </div>
  );
}

export function FileTabView({
  threadId,
  path,
  workspaceRoot,
  call,
  onDirtyChange,
  registerSaveHandler,
  fileTreeOpen,
  onToggleFileTree,
  reloadNonce,
  jumpLine,
}: FileTabViewProps) {
  const { t } = useI18n();
  const kind: FileViewerKind = classifyFileKind(path);
  const svg = isSvgPath(path);
  const needsText = kind === "markdown" || kind === "code" || svg;

  // 父级常传每次渲染都新建的闭包：把 `call` / `onDirtyChange` 放 ref，避免它们
  // 成为 effect 依赖触发重复读取或重复上报。
  const callRef = useRef(call);
  useEffect(() => {
    callRef.current = call;
  });
  const onDirtyChangeRef = useRef(onDirtyChange);
  useEffect(() => {
    onDirtyChangeRef.current = onDirtyChange;
  });
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // 工作区 opener 只用于读盘失败时把该路径在存在性缓存里标成 missing（降级链接）。
  // 放 ref 里，避免 opener 对象换身份时重新触发主读取 effect。
  const opener = useOptionalWorkspaceFileOpener();
  const openerRef = useRef(opener);
  useEffect(() => {
    openerRef.current = opener;
  });

  // ---- 文本加载与编辑缓冲 ----
  const [textLoad, setTextLoad] = useState<TextLoad>({ status: "idle" });
  const [fallback, setFallback] = useState<FallbackInfo | null>(null);
  const [content, setContent] = useState("");
  const [draft, setDraft] = useState("");
  const [modifiedMs, setModifiedMs] = useState(0);
  const [fileSize, setFileSize] = useState<number | null>(null);
  const [saving, setSaving] = useState(false);
  const [conflict, setConflict] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  /** 工具栏 Reload 在 dirty 时的确认条：一旦确认就丢弃草稿重新读盘。 */
  const [confirmReload, setConfirmReload] = useState(false);
  const [reloadToken, setReloadToken] = useState(0);

  // ---- 按类型的视图模式 ----
  const [markdownMode, setMarkdownMode] = useState<MarkdownFileMode>("preview");
  const [svgMode, setSvgMode] = useState<MarkdownFileMode>("preview");
  const [codeEditing, setCodeEditing] = useState(false);
  const [wordWrap, setWordWrap] = useState(false);
  const [imageZoom, setImageZoom] = useState<ImageZoom>("fit");
  const [pdfPage, setPdfPage] = useState(1);
  const [pdfTotalPages, setPdfTotalPages] = useState(0);
  const [pdfZoom, setPdfZoom] = useState<PdfZoom>("fit");

  const ready = textLoad.status === "ready" && fallback === null;
  const dirty = ready && draft !== content;

  /** 最新 dirty 值（供路径重映射时判断是否有未保存草稿）。 */
  const dirtyRef = useRef(dirty);
  useEffect(() => {
    dirtyRef.current = dirty;
  }, [dirty]);
  /** 最新 content / modifiedMs（静默刷新回调用，避免闭包读到过期值）。 */
  const contentRef = useRef(content);
  useEffect(() => {
    contentRef.current = content;
  }, [content]);
  const modifiedMsRef = useRef(modifiedMs);
  useEffect(() => {
    modifiedMsRef.current = modifiedMs;
  }, [modifiedMs]);
  /**
   * 本地数据版本号：保存成功或手动 Reload 时自增。静默刷新发起时记录版本号，
   * 结果返回后若版本已变（期间用户保存/重载过），丢弃这次过期读盘，避免旧内容
   * 覆盖刚保存的状态。
   */
  const dataVersionRef = useRef(0);

  /**
   * 上一次渲染的 (threadId, path)。同一会话内 `path` 变化（文件移动后
   * `remapFileTabPaths` 原地改写同一标签实例的 `path`）且仍有未保存草稿时，
   * 跳过模式归零与重新读盘，保留 `draft` / 编辑模式 / `content`，后续保存
   * 自动写到新的 `path`。换会话、非 dirty 或主动 Reload（仅 `reloadToken` 变）
   * 都按原行为处理。
   */
  const lastThreadIdRef = useRef(threadId);
  const lastPathRef = useRef(path);
  /**
   * 本 effect 内判断：同一会话内 `path` 是否相对上一次已提交的 (threadId, path)
   * 发生了变化。必须在 effect 体内调用（而不是渲染时读 ref）：渲染时读 ref 属于
   * 渲染期副作用，且在 ref 更新后可能读到中间态。ref 的更新放在所有消费该判断
   * 的 effect 之后声明的 `useEffect([threadId, path])` 里。
   */
  const isSameThreadPathRemap = () =>
    lastThreadIdRef.current === threadId && lastPathRef.current !== path;

  // 切线程 / 切文件时把模式与冲突状态归零（dirty 状态下的原地路径重映射除外）。
  useEffect(() => {
    if (isSameThreadPathRemap() && dirtyRef.current) return;
    setMarkdownMode("preview");
    setSvgMode("preview");
    setCodeEditing(false);
    setWordWrap(false);
    setConflict(false);
    setConfirmReload(false);
    setSaveError(null);
    setImageZoom("fit");
    setPdfPage(1);
    setPdfTotalPages(0);
    setPdfZoom("fit");
  }, [threadId, path]);

  // 文本文件（Markdown / 代码 / SVG）读取。
  useEffect(() => {
    // 同一会话内路径被重映射且用户有未保存草稿：不重新读盘，保留草稿。
    if (isSameThreadPathRemap() && dirtyRef.current) return;
    if (!needsText) {
      setTextLoad({ status: "idle" });
      setFallback(null);
      setFileSize(null);
      return;
    }

    let active = true;
    setTextLoad({ status: "loading" });
    setFallback(null);
    setConflict(false);
    setSaveError(null);
    setContent("");
    setDraft("");
    setModifiedMs(0);
    setFileSize(null);

    readThreadTextFile(callRef.current, threadId, path)
      .then((result) => {
        if (!active) return;
        setContent(result.content);
        setDraft(result.content);
        setModifiedMs(result.modifiedMs);
        setFileSize(result.size);
        setTextLoad({ status: "ready" });
      })
      .catch((thrown: unknown) => {
        if (!active) return;
        const fsError = ThreadFsError.from(thrown);
        if (isFallbackError(fsError)) {
          setFallback({ code: fsError.code, size: fsError.size, maxBytes: fsError.maxBytes });
          setTextLoad({ status: "ready" });
          return;
        }
        // 文件打不开（如已被删除）：把该路径在存在性缓存里标成 missing，让
        // 引用它的文档链接降级为惰性文本（下次回合结束失效后会重新探测）。
        const currentOpener = openerRef.current;
        if (currentOpener && currentOpener.threadId === threadId) {
          currentOpener.statStore.markMissing(threadId, path);
        }
        setTextLoad({ status: "error", message: formatError(thrown) });
      });

    return () => {
      active = false;
    };
  }, [threadId, path, needsText, reloadToken]);

  // 静默刷新：父级递增 `reloadNonce` 时后台重读磁盘，不闪 loading、不清正文。
  // 干净时原地替换内容；有未保存草稿时不覆盖草稿，只在磁盘 mtime 变化时拉起
  // 既有的冲突横幅（Reload latest / Overwrite anyway）。
  const prevRefreshRef = useRef({ threadId, path, reloadNonce });
  useEffect(() => {
    const prev = prevRefreshRef.current;
    prevRefreshRef.current = { threadId, path, reloadNonce };
    if (reloadNonce === undefined || reloadNonce === prev.reloadNonce) return;
    if (prev.threadId !== threadId || prev.path !== path) return;
    if (!needsText || fallback !== null || textLoad.status !== "ready") return;

    let active = true;
    const generation = dataVersionRef.current;
    void readThreadTextFile(callRef.current, threadId, path)
      .then((result) => {
        if (!active || !mountedRef.current) return;
        if (dataVersionRef.current !== generation) return;
        if (dirtyRef.current) {
          if (result.modifiedMs !== modifiedMsRef.current) setConflict(true);
          return;
        }
        if (
          result.modifiedMs !== modifiedMsRef.current ||
          result.content !== contentRef.current
        ) {
          setContent(result.content);
          setDraft(result.content);
          setModifiedMs(result.modifiedMs);
          setFileSize(result.size);
        }
      })
      .catch(() => {
        // 静默刷新失败不打断当前视图，保留已显示内容。
      });

    return () => {
      active = false;
    };
  }, [reloadNonce, threadId, path, needsText, fallback, textLoad.status]);

  // 记录本次已提交的 (threadId, path)。必须声明在两个消费方 effect 之后，
  // 这样它们体内读到的是「上一次」的值。
  useEffect(() => {
    lastThreadIdRef.current = threadId;
    lastPathRef.current = path;
  }, [threadId, path]);

  useEffect(() => {
    onDirtyChangeRef.current?.(dirty);
  }, [dirty]);

  /** 强制重新读取磁盘内容（冲突横幅的 Reload latest、错误态重试直接走这里）。 */
  const reload = useCallback(() => {
    dataVersionRef.current += 1;
    setConflict(false);
    setSaveError(null);
    setConfirmReload(false);
    setReloadToken((n) => n + 1);
  }, []);

  // ---- 保存 ----
  const savingRef = useRef(false);
  const saveRef = useRef<(overwrite?: boolean) => Promise<boolean>>(async () => false);

  const save = async (overwrite = false): Promise<boolean> => {
    if (textLoad.status !== "ready" || fallback !== null || savingRef.current) return false;
    const value = draft;
    if (!overwrite && value === content) return true;

    savingRef.current = true;
    setSaving(true);
    setSaveError(null);
    try {
      const result = await writeThreadTextFile(
        callRef.current,
        threadId,
        path,
        value,
        overwrite ? undefined : modifiedMs,
      );
      dataVersionRef.current += 1;
      if (mountedRef.current) {
        setContent(value);
        // 保存期间用户又敲的字不能被这一次保存的旧值覆盖：只有缓冲仍等于
        // 写出去的值时才同步回填；否则保留更晚的草稿（仍为 dirty）。
        setDraft((current) => (current === value ? value : current));
        setModifiedMs(result.modifiedMs);
        setFileSize(result.size);
        setConflict(false);
      }
      return true;
    } catch (thrown) {
      if (mountedRef.current) {
        const fsError = ThreadFsError.from(thrown);
        if (fsError.code === "conflict") {
          setConflict(true);
        } else {
          setSaveError(formatError(thrown));
        }
      }
      return false;
    } finally {
      savingRef.current = false;
      if (mountedRef.current) setSaving(false);
    }
  };

  useEffect(() => {
    saveRef.current = save;
  });

  const imperativeSave = useCallback<FileSaveHandler>(() => saveRef.current(false), []);
  useEffect(() => {
    if (!registerSaveHandler) return;
    registerSaveHandler(imperativeSave);
    return () => {
      registerSaveHandler(null);
    };
  }, [registerSaveHandler, imperativeSave]);

  const onRequestSave = () => {
    void save(false);
  };
  const onOverwrite = () => {
    void save(true);
  };
  const onRevert = () => {
    setDraft(content);
  };

  // ---- 兜底卡片（二进制 / 超大） ----
  // 注意：文本类（含 SVG 源码）的兜底卡片渲染在正文区，**不**提前 return——工具栏
  // 必须保持挂载，否则 >2 MiB 的 SVG 点 Source 后会丢掉 Preview | Source 切换、卡死。
  const showTextFallback =
    fallback !== null &&
    (kind === "markdown" || kind === "code" || (svg && svgMode === "source"));

  // ---- 顶部工具栏按钮按类型组装 ----
  const modeToggle = (mode: MarkdownFileMode, onChange: (next: MarkdownFileMode) => void) => (
    <>
      <button
        type="button"
        aria-pressed={mode === "preview"}
        className={mode === "preview" ? PRESSED_BUTTON : TOOLBAR_BUTTON}
        onClick={() => onChange("preview")}
      >
        {t("app.files.mode.preview")}
      </button>
      <button
        type="button"
        aria-pressed={mode === "source"}
        className={mode === "source" ? PRESSED_BUTTON : TOOLBAR_BUTTON}
        onClick={() => onChange("source")}
      >
        {t("app.files.mode.source")}
      </button>
    </>
  );

  const saveButton = (
    <button
      type="button"
      className={TOOLBAR_BUTTON}
      disabled={saving || !dirty}
      onClick={onRequestSave}
    >
      {saving ? t("app.files.action.saving") : t("app.files.action.save")}
    </button>
  );

  const revertButton = (
    <button
      type="button"
      className={TOOLBAR_BUTTON}
      disabled={saving || !dirty}
      onClick={onRevert}
    >
      {t("app.files.action.revert")}
    </button>
  );

  /** 工具栏 Reload：有未保存改动时先弹确认条，避免一键丢草稿。 */
  const requestReload = () => {
    if (dirty) {
      setConfirmReload(true);
      return;
    }
    reload();
  };

  const reloadButton = (
    <button type="button" className={TOOLBAR_BUTTON} onClick={requestReload}>
      {t("app.files.action.reload")}
    </button>
  );

  let toolbarControls: ReactNode = null;
  if (kind === "markdown") {
    toolbarControls = (
      <>
        {modeToggle(markdownMode, setMarkdownMode)}
        {saveButton}
        {revertButton}
        {reloadButton}
      </>
    );
  } else if (kind === "code") {
    toolbarControls = (
      <>
        {!codeEditing && (
          <button
            type="button"
            className={TOOLBAR_BUTTON}
            onClick={() => setCodeEditing(true)}
          >
            {t("app.files.action.edit")}
          </button>
        )}
        <button
          type="button"
          aria-pressed={wordWrap}
          className={wordWrap ? PRESSED_BUTTON : TOOLBAR_BUTTON}
          onClick={() => setWordWrap((value) => !value)}
        >
          {t("app.files.action.wrap")}
        </button>
        {saveButton}
        {revertButton}
        {reloadButton}
      </>
    );
  } else if (kind === "image" && svg) {
    toolbarControls = (
      <>
        {modeToggle(svgMode, setSvgMode)}
        {saveButton}
        {revertButton}
        {reloadButton}
      </>
    );
  } else if (kind === "image") {
    // 非 SVG 图片没有文本草稿，工具栏只需 Reload（查看器自带缩放工具栏）。
    toolbarControls = reloadButton;
  } else if (kind === "pdf") {
    const numericZoom = pdfZoom === "fit" ? null : clampZoom(pdfZoom);
    const baseZoom = numericZoom ?? 1;
    toolbarControls = (
      <>
        <button type="button" className={TOOLBAR_BUTTON} onClick={() => setPdfZoom("fit")}>
          {t("app.files.zoom.fit")}
        </button>
        <button type="button" className={TOOLBAR_BUTTON} onClick={() => setPdfZoom(1)}>
          100%
        </button>
        <button
          type="button"
          aria-label="-"
          className={TOOLBAR_BUTTON}
          disabled={baseZoom <= MIN_ZOOM}
          onClick={() => setPdfZoom(clampZoom(baseZoom - ZOOM_STEP))}
        >
          −
        </button>
        <button
          type="button"
          aria-label="+"
          className={TOOLBAR_BUTTON}
          disabled={baseZoom >= MAX_ZOOM}
          onClick={() => setPdfZoom(clampZoom(baseZoom + ZOOM_STEP))}
        >
          +
        </button>
        {numericZoom !== null && (
          <span className="min-w-[3rem] text-center font-mono">
            {`${Math.round(numericZoom * 100)}%`}
          </span>
        )}
        {pdfTotalPages > 0 && (
          <span className="font-mono text-fg-subtle">
            {t("app.files.pdf.pageOf", { page: pdfPage, total: pdfTotalPages })}
          </span>
        )}
        {reloadButton}
      </>
    );
  }

  // ---- 正文 ----
  const loadingBody = (
    <div
      role="status"
      className="flex flex-1 items-center justify-center text-xs text-fg-subtle"
    >
      {t("common.loading")}
    </div>
  );

  const errorBody = (message: string) => (
    <div
      role="alert"
      className="flex flex-1 flex-col items-start gap-2 overflow-auto p-3 text-xs text-fg-muted"
    >
      <p className="font-medium text-fg">{t("app.loadFailed")}</p>
      <p className="break-words">{message}</p>
      <button type="button" className={TOOLBAR_BUTTON} onClick={reload}>
        {t("common.retry")}
      </button>
    </div>
  );

  let body: ReactNode = null;

  if (showTextFallback && fallback !== null) {
    body = <FallbackCard path={path} fallback={fallback} workspaceRoot={workspaceRoot} />;
  } else if (kind === "markdown") {
    if (textLoad.status === "loading" || textLoad.status === "idle") {
      body = loadingBody;
    } else if (textLoad.status === "error") {
      body = errorBody(textLoad.message);
    } else {
      body = (
        <MarkdownFileView
          path={path}
          content={content}
          draft={draft}
          onDraftChange={setDraft}
          mode={markdownMode}
          onSave={onRequestSave}
          saving={saving}
        />
      );
    }
  } else if (kind === "code") {
    if (textLoad.status === "loading" || textLoad.status === "idle") {
      body = loadingBody;
    } else if (textLoad.status === "error") {
      body = errorBody(textLoad.message);
    } else {
      body = (
        <CodeFileView
          path={path}
          content={content}
          draft={draft}
          onDraftChange={setDraft}
          editing={codeEditing}
          onEnterEdit={() => setCodeEditing(true)}
          wordWrap={wordWrap}
          onSave={onRequestSave}
          saving={saving}
          jumpLine={jumpLine}
        />
      );
    }
  } else if (kind === "image" && svg) {
    if (svgMode === "preview") {
      body = (
        <ImageFileView
          key={reloadToken}
          threadId={threadId}
          path={path}
          call={call}
          zoom={imageZoom}
          onZoomChange={setImageZoom}
          onNaturalSize={ignoreNaturalSize}
        />
      );
    } else if (textLoad.status === "loading" || textLoad.status === "idle") {
      body = loadingBody;
    } else if (textLoad.status === "error") {
      body = errorBody(textLoad.message);
    } else {
      body = (
        <CodeFileView
          path={path}
          content={content}
          draft={draft}
          onDraftChange={setDraft}
          editing
          onEnterEdit={() => {}}
          wordWrap={wordWrap}
          onSave={onRequestSave}
          saving={saving}
        />
      );
    }
  } else if (kind === "image") {
    body = (
      <ImageFileView
        key={reloadToken}
        threadId={threadId}
        path={path}
        call={call}
        zoom={imageZoom}
        onZoomChange={setImageZoom}
        onNaturalSize={ignoreNaturalSize}
      />
    );
  } else {
    // kind === "pdf"
    body = (
      <PdfFileView
        key={reloadToken}
        threadId={threadId}
        path={path}
        call={call}
        page={pdfPage}
        onPageChange={setPdfPage}
        onTotalPages={setPdfTotalPages}
        zoom={pdfZoom}
      />
    );
  }

  // 图片 / PDF 的尺寸元数据由各自查看器持有；这里只展示文本文件体积。
  const toolbarFileSize = needsText ? fileSize : null;

  return (
    <div data-file-tab="" data-kind={kind} className="flex min-h-0 flex-1 flex-col">
      <FileToolbar path={path} fileSize={toolbarFileSize}>
        {toolbarControls}
        {onToggleFileTree && (
          <button
            type="button"
            data-toggle-file-tree=""
            aria-pressed={Boolean(fileTreeOpen)}
            aria-label={t(
              fileTreeOpen ? "app.files.toggleTree.hide" : "app.files.toggleTree.show",
            )}
            title={t(
              fileTreeOpen ? "app.files.toggleTree.hide" : "app.files.toggleTree.show",
            )}
            className={
              fileTreeOpen
                ? "rounded px-1.5 py-0.5 bg-accent-soft text-accent-fg transition-colors hover:bg-raised disabled:cursor-not-allowed disabled:opacity-40 motion-reduce:transition-none"
                : TOOLBAR_BUTTON
            }
            onClick={onToggleFileTree}
          >
            <svg
              aria-hidden="true"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.4"
              className="h-3.5 w-3.5"
            >
              <rect x="2" y="2.5" width="12" height="11" rx="1.5" />
              <line x1="10" y1="2.5" x2="10" y2="13.5" />
            </svg>
          </button>
        )}
      </FileToolbar>

      {confirmReload && dirty && (
        <div
          role="alert"
          data-reload-confirm=""
          className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line bg-raised px-3 py-1.5 text-xs text-fg-muted"
        >
          <span className="min-w-0 flex-1">
            {t("app.files.unsaved.prompt", { name: baseName(path) })}
          </span>
          <button type="button" className={TOOLBAR_BUTTON} onClick={reload}>
            {t("app.files.unsaved.discard")}
          </button>
          <button
            type="button"
            className={TOOLBAR_BUTTON}
            onClick={() => setConfirmReload(false)}
          >
            {t("app.files.unsaved.cancel")}
          </button>
        </div>
      )}

      {conflict && (
        <div
          role="alert"
          data-conflict-banner=""
          className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line bg-raised px-3 py-1.5 text-xs text-fg-muted"
        >
          <span className="min-w-0 flex-1">{t("app.files.conflict.banner")}</span>
          <button type="button" className={TOOLBAR_BUTTON} onClick={reload}>
            {t("app.files.conflict.reload")}
          </button>
          <button
            type="button"
            className={TOOLBAR_BUTTON}
            disabled={saving}
            onClick={onOverwrite}
          >
            {t("app.files.conflict.overwrite")}
          </button>
        </div>
      )}

      {saveError !== null && (
        <div
          role="alert"
          data-save-error=""
          className="flex shrink-0 items-start gap-2 border-b border-line bg-raised px-3 py-1.5 text-xs text-fg-muted"
        >
          <span className="break-words">{saveError}</span>
        </div>
      )}

      {body}
    </div>
  );
}
