/**
 * 右栏工作区的图片查看器（PNG / JPEG / GIF / WebP / SVG）。
 *
 * 纯展示组件：
 * - 通过 `image/*` 分片读取封装 `readThreadBinaryFile` 拉完整字节，拼成 `Blob`
 *   后 `URL.createObjectURL` 给 `<img src>`；卸载或切换文件时 `revokeObjectURL`，
 *   不把字节塞进 DOM、不把 SVG 当内联 DOM 注入（避免脚本执行）。
 * - 画布底铺一层棋盘格（透明 PNG / WebP / SVG 的边缘靠它看清），本体是滚动容器。
 * - 缩放由父级 `zoom` 受控：`"fit"` 时按容器自适应（`object-contain`），
 *   数值倍率限制在 0.25–4.0，按原图像素尺寸直接定宽高。
 * - 画布是 `overflow-auto` 滚动容器但不做 flex 居中（`items-center`/`justify-center`
 *   会让溢出部分滚不到左/上边缘），居中交给 `<img>` 的 `m-auto`；数值缩放时
 *   `<img>` 用 `shrink-0 max-w-none`，避免被 flex 收缩裁切。
 * - 图片 `onLoad` 读取 `naturalWidth` / `naturalHeight` 上报 `onNaturalSize`，
 *   供外层工具栏显示 `W × H`。
 */
import { useEffect, useState, type CSSProperties, type SyntheticEvent } from "react";
import { formatError } from "../../lib/errorMessage";
import { useI18n } from "../../lib/i18n";
import type { RpcCall } from "../../lib/rpcCall";
import { readThreadBinaryFile } from "../../lib/threadFs";

/** 缩放模式：自适应容器，或 0.25–4.0 的数值倍率。 */
export type ImageZoom = "fit" | number;

/** 原图像素尺寸（由 `<img onLoad>` 的 `naturalWidth/Height` 派生）。 */
export interface ImageNaturalSize {
  width: number;
  height: number;
}

export interface ImageFileViewProps {
  threadId: string;
  path: string;
  call: RpcCall;
  zoom: ImageZoom;
  onZoomChange: (zoom: ImageZoom) => void;
  onNaturalSize: (size: ImageNaturalSize) => void;
}

const MIN_ZOOM = 0.25;
const MAX_ZOOM = 4;
const ZOOM_STEP = 0.25;

/** 棋盘格底：只用语义 token，两种主题自动成立。 */
const CHECKERBOARD_STYLE: CSSProperties = {
  backgroundColor: "var(--panel)",
  backgroundImage:
    "repeating-conic-gradient(color-mix(in srgb, var(--line-strong) 45%, transparent) 0% 25%, transparent 0% 50%)",
  backgroundSize: "20px 20px",
};

const TOOLBAR_BUTTON =
  "rounded px-1.5 py-0.5 text-fg-muted transition-colors hover:bg-raised hover:text-fg disabled:cursor-not-allowed disabled:opacity-40 motion-reduce:transition-none";

function clampZoom(value: number): number {
  if (!Number.isFinite(value)) return 1;
  return Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, Math.round(value * 100) / 100));
}

function baseName(path: string): string {
  const slash = path.lastIndexOf("/");
  return slash >= 0 ? path.slice(slash + 1) : path;
}

type ImageLoadState =
  | { key: string; status: "loading" }
  | { key: string; status: "ready"; url: string }
  | { key: string; status: "error"; message: string };

export function ImageFileView({
  threadId,
  path,
  call,
  zoom,
  onZoomChange,
  onNaturalSize,
}: ImageFileViewProps) {
  const { t } = useI18n();
  const [attempt, setAttempt] = useState(0);
  const [natural, setNatural] = useState<ImageNaturalSize | null>(null);

  // `attempt` 让「重试」能重新跑同一个读取 effect；`requestKey` 同时充当
  // 状态归属键：请求参数一变，旧状态立刻视为 `loading`，不会闪出上一条路径的图。
  const requestKey = `${threadId}\u0000${path}\u0000${attempt}`;
  const [state, setState] = useState<ImageLoadState>({ key: requestKey, status: "loading" });

  useEffect(() => {
    let active = true;
    let createdUrl: string | null = null;
    const controller = new AbortController();

    setState({ key: requestKey, status: "loading" });
    setNatural(null);

    readThreadBinaryFile(call, threadId, path, controller.signal)
      .then(({ bytes, mime }) => {
        if (!active) return;
        const blob = new Blob([bytes as unknown as BlobPart], { type: mime });
        createdUrl = URL.createObjectURL(blob);
        setState({ key: requestKey, status: "ready", url: createdUrl });
      })
      .catch((error: unknown) => {
        if (!active || controller.signal.aborted) return;
        if (error instanceof Error && error.name === "AbortError") return;
        setState({ key: requestKey, status: "error", message: formatError(error) });
      });

    return () => {
      active = false;
      controller.abort();
      // 对象 URL 的创建与释放成对写在同一 effect 里：StrictMode 的
      // 「挂载 → 清理 → 再挂载」不会漏掉第一次创建的那份。
      if (createdUrl !== null) URL.revokeObjectURL(createdUrl);
    };
  }, [call, threadId, path, requestKey]);

  const view: ImageLoadState =
    state.key === requestKey ? state : { key: requestKey, status: "loading" };

  const numericZoom = zoom === "fit" ? null : clampZoom(zoom);
  const baseZoom = numericZoom ?? 1;
  const zoomAttr = numericZoom === null ? "fit" : String(numericZoom);
  const canZoomIn = baseZoom < MAX_ZOOM;
  const canZoomOut = baseZoom > MIN_ZOOM;

  const imgStyle: CSSProperties | undefined =
    natural && numericZoom !== null
      ? { width: natural.width * numericZoom, height: natural.height * numericZoom }
      : undefined;

  const handleLoad = (event: SyntheticEvent<HTMLImageElement>) => {
    const img = event.currentTarget;
    if (img.naturalWidth > 0 && img.naturalHeight > 0) {
      const size = { width: img.naturalWidth, height: img.naturalHeight };
      setNatural(size);
      onNaturalSize(size);
    }
  };

  return (
    <div
      data-file-view="image"
      data-zoom={zoomAttr}
      className="flex min-h-0 flex-1 flex-col"
    >
      <div
        role="toolbar"
        className="flex shrink-0 items-center gap-1 border-b border-line px-2 py-1 text-xs text-fg-muted"
      >
        <button
          type="button"
          className={TOOLBAR_BUTTON}
          onClick={() => onZoomChange("fit")}
        >
          {t("app.files.zoom.fit")}
        </button>
        <button type="button" className={TOOLBAR_BUTTON} onClick={() => onZoomChange(1)}>
          100%
        </button>
        <button
          type="button"
          aria-label="-"
          className={TOOLBAR_BUTTON}
          disabled={!canZoomOut}
          onClick={() => onZoomChange(clampZoom(baseZoom - ZOOM_STEP))}
        >
          −
        </button>
        <button
          type="button"
          aria-label="+"
          className={TOOLBAR_BUTTON}
          disabled={!canZoomIn}
          onClick={() => onZoomChange(clampZoom(baseZoom + ZOOM_STEP))}
        >
          +
        </button>
        {numericZoom !== null && (
          <span className="min-w-[3rem] text-center font-mono">
            {`${Math.round(numericZoom * 100)}%`}
          </span>
        )}
        {natural && (
          <span className="ml-auto font-mono text-fg-subtle">
            {`${natural.width} × ${natural.height}`}
          </span>
        )}
      </div>

      {view.status === "loading" && (
        <div
          role="status"
          className="flex flex-1 items-center justify-center text-xs text-fg-subtle"
        >
          {t("common.loading")}
        </div>
      )}

      {view.status === "error" && (
        <div
          role="alert"
          className="flex flex-1 flex-col items-start gap-2 overflow-auto p-3 text-xs text-fg-muted"
        >
          <p className="font-medium text-fg">{t("app.loadFailed")}</p>
          <p className="break-words">{view.message}</p>
          <button
            type="button"
            className={TOOLBAR_BUTTON}
            onClick={() => setAttempt((n) => n + 1)}
          >
            {t("common.retry")}
          </button>
        </div>
      )}

      {view.status === "ready" && (
        <div
          data-image-canvas
          className="flex min-h-0 flex-1 overflow-auto p-4"
          style={CHECKERBOARD_STYLE}
        >
          <img
            src={view.url}
            alt={baseName(path)}
            draggable={false}
            onLoad={handleLoad}
            className={
              numericZoom === null
                ? "m-auto max-w-full max-h-full object-contain"
                : "m-auto block shrink-0 max-w-none"
            }
            style={imgStyle}
          />
        </div>
      )}
    </div>
  );
}
