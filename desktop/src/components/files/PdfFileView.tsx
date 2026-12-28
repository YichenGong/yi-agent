/**
 * 右栏工作区的 PDF 查看器（pdfjs-dist，本地 worker）。
 *
 * 要点：
 * - worker 走 Vite 的 `?url` 导入打进本地资源：不依赖外部 CDN，满足 Tauri 的
 *   严格 CSP（`object-src 'none'` / `frame-src localhost`）。
 * - 字节仍从 `thread/fs/readBinary` 分片取（`readThreadBinaryFile`），整份
 *   `Uint8Array` 交给 `pdfjsLib.getDocument({ data })`；卸载/切文件时销毁
 *   loading task（连带 worker）。
 * - 连续纵向滚动 + `IntersectionObserver`（`rootMargin: "300px"`）懒渲染：
 *   没进入视口的页面只留占位盒撑住滚动高度，进入后才挂 `<canvas>` 并按
 *   `window.devicePixelRatio` 放大绘制，Retina 下不发虚。
 * - 每页渲染独立成 `PdfPageCanvas`：缩放变化时该页 effect 重跑，先 `cancel`
 *   在途 `renderTask` 再按新尺寸重画；卸载同样取消。
 * - 工具栏的上一页/下一页与页码输入都只回调 `onPageChange`；`page` 变化时把
 *   对应页容器滚进视口。
 */
import { useEffect, useRef, useState } from "react";
import * as pdfjsLib from "pdfjs-dist";
import type { PDFDocumentLoadingTask, PDFDocumentProxy, RenderTask } from "pdfjs-dist";
import pdfWorkerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";
import { formatError } from "../../lib/errorMessage";
import { useI18n } from "../../lib/i18n";
import type { RpcCall } from "../../lib/rpcCall";
import { readThreadBinaryFile } from "../../lib/threadFs";

// worker 必须在任何 getDocument 之前指向本地打包出来的 URL。
pdfjsLib.GlobalWorkerOptions.workerSrc = pdfWorkerUrl;

/** PDF 缩放：`"fit"` 按视口宽度自适应，数值为倍率（1 = 100%）。 */
export type PdfZoom = "fit" | number;

export interface PdfFileViewProps {
  threadId: string;
  path: string;
  call: RpcCall;
  page: number;
  onPageChange: (page: number) => void;
  onTotalPages: (total: number) => void;
  zoom: PdfZoom;
}

const MIN_SCALE = 0.25;
const MAX_SCALE = 4;
/** 未渲染页的占位宽高比（A4 近似），只用于撑住滚动高度。 */
const PLACEHOLDER_ASPECT = "1 / 1.414";

const TOOLBAR_BUTTON =
  "rounded px-1.5 py-0.5 text-fg-muted transition-colors hover:bg-raised hover:text-fg disabled:cursor-not-allowed disabled:opacity-40 motion-reduce:transition-none";

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

interface PdfPageCanvasProps {
  doc: PDFDocumentProxy;
  pageNumber: number;
  zoom: PdfZoom;
  containerWidth: number;
}

/**
 * 单页画布：挂载后按当前缩放渲染；缩放变化或卸载时取消在途 `renderTask`。
 */
function PdfPageCanvas({ doc, pageNumber, zoom, containerWidth }: PdfPageCanvasProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  // 只有 `"fit"` 依赖容器宽度：数值缩放时宽度测量不应触发重画。
  const fitWidth = zoom === "fit" ? containerWidth : 0;

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;

    let cancelled = false;
    let task: RenderTask | null = null;

    const draw = async () => {
      const page = await doc.getPage(pageNumber);
      if (cancelled) return;

      let scale: number;
      if (zoom === "fit") {
        const baseViewport = page.getViewport({ scale: 1 });
        const fitScale =
          fitWidth > 0 && baseViewport.width > 0 ? fitWidth / baseViewport.width : 1;
        scale = clamp(Number.isFinite(fitScale) ? fitScale : 1, MIN_SCALE, MAX_SCALE);
      } else {
        scale = clamp(Number.isFinite(zoom) ? zoom : 1, MIN_SCALE, MAX_SCALE);
      }

      const viewport = page.getViewport({ scale });
      const dpr = window.devicePixelRatio || 1;
      canvas.width = Math.round(viewport.width * dpr);
      canvas.height = Math.round(viewport.height * dpr);
      canvas.style.width = `${Math.round(viewport.width)}px`;
      canvas.style.height = `${Math.round(viewport.height)}px`;
      if (cancelled) return;

      task = page.render({
        canvas,
        viewport,
        transform: [dpr, 0, 0, dpr, 0, 0],
      });
      await task.promise;
    };

    draw().catch(() => {
      // 取消渲染（`cancel` 让 promise 拒绝）或单页绘制失败都在这里静默收尾；
      // 整份文档打不开时由上层显示错误态。
    });

    return () => {
      cancelled = true;
      task?.cancel();
      task = null;
    };
  }, [doc, pageNumber, zoom, fitWidth]);

  return <canvas ref={canvasRef} data-pdf-canvas={pageNumber} className="block shadow-sm" />;
}

export function PdfFileView({
  threadId,
  path,
  call,
  page,
  onPageChange,
  onTotalPages,
  zoom,
}: PdfFileViewProps) {
  const { t } = useI18n();
  const [attempt, setAttempt] = useState(0);
  const [doc, setDoc] = useState<PDFDocumentProxy | null>(null);
  const [numPages, setNumPages] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [visiblePages, setVisiblePages] = useState<Set<number>>(() => new Set());
  const [containerWidth, setContainerWidth] = useState(0);
  const [pageDraft, setPageDraft] = useState(() => String(page));

  const scrollRef = useRef<HTMLDivElement | null>(null);
  const pageRefs = useRef<Map<number, HTMLDivElement>>(new Map());
  const onTotalPagesRef = useRef(onTotalPages);

  useEffect(() => {
    onTotalPagesRef.current = onTotalPages;
  }, [onTotalPages]);

  // 1) 读取字节 → 打开文档；卸载/切换/重试时销毁 loading task。
  useEffect(() => {
    let cancelled = false;
    const controller = new AbortController();
    let task: PDFDocumentLoadingTask | null = null;
    let destroyed = false;

    const destroyTask = () => {
      if (destroyed || task === null) return;
      destroyed = true;
      const current = task;
      void current.destroy().catch(() => {});
    };

    setDoc(null);
    setNumPages(0);
    setError(null);
    setVisiblePages(new Set());

    const load = async () => {
      try {
        const { bytes } = await readThreadBinaryFile(call, threadId, path, controller.signal);
        if (cancelled) return;
        const loadingTask = pdfjsLib.getDocument({ data: bytes });
        task = loadingTask;
        const loaded = await loadingTask.promise;
        if (cancelled) {
          // 清理已经跑过（那时 `task` 还没挂上），这里补一次销毁，避免 worker 泄漏。
          destroyTask();
          return;
        }
        setDoc(loaded);
        setNumPages(loaded.numPages);
        onTotalPagesRef.current(loaded.numPages);
      } catch (loadError) {
        if (cancelled) {
          destroyTask();
          return;
        }
        if (loadError instanceof Error && loadError.name === "AbortError") return;
        destroyTask();
        setError(formatError(loadError));
      }
    };
    void load();

    return () => {
      cancelled = true;
      controller.abort();
      destroyTask();
    };
  }, [call, threadId, path, attempt]);

  const hasDocument = doc !== null && numPages > 0;
  const rawPage = Number.isFinite(page) ? Math.round(page) : 1;
  const currentPage = clamp(rawPage, 1, Math.max(1, numPages));

  // 外部 `page` 变化（或页数就绪后夹紧）时，把输入框同步到实际页码。
  useEffect(() => {
    setPageDraft(String(currentPage));
  }, [currentPage]);

  // 量视口宽度，供 `"fit"`（按宽度自适应）使用；无 ResizeObserver 时退化为 1×。
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const measure = () => setContainerWidth(el.clientWidth);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [hasDocument]);

  // 2) 懒渲染：贴近视口（上下各 300px 缓冲）的页面加入可见集合。
  useEffect(() => {
    if (!doc || numPages <= 0) return;
    const root = scrollRef.current;
    if (!root || typeof IntersectionObserver === "undefined") return;

    const targets = Array.from(
      root.querySelectorAll<HTMLElement>("[data-page-number]"),
    );
    const observer = new IntersectionObserver(
      (entries) => {
        const entered: number[] = [];
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          const raw = (entry.target as HTMLElement).dataset.pageNumber;
          const parsed = raw ? Number.parseInt(raw, 10) : Number.NaN;
          if (Number.isInteger(parsed) && parsed > 0) entered.push(parsed);
        }
        if (entered.length === 0) return;
        setVisiblePages((prev) => {
          const next = new Set(prev);
          let changed = false;
          for (const pageNumber of entered) {
            if (!next.has(pageNumber)) {
              next.add(pageNumber);
              changed = true;
            }
          }
          return changed ? next : prev;
        });
      },
      { root, rootMargin: "300px" },
    );
    for (const target of targets) observer.observe(target);
    return () => observer.disconnect();
  }, [doc, numPages]);

  // 3) `page` 变化时滚动到目标页。
  useEffect(() => {
    if (!doc || numPages <= 0) return;
    const target = pageRefs.current.get(currentPage);
    if (target && typeof target.scrollIntoView === "function") {
      target.scrollIntoView({ behavior: "smooth", block: "start" });
    }
  }, [doc, numPages, currentPage]);

  const commitDraft = () => {
    if (numPages <= 0) return;
    const parsed = Number.parseInt(pageDraft, 10);
    if (!Number.isFinite(parsed)) {
      setPageDraft(String(currentPage));
      return;
    }
    const next = clamp(parsed, 1, numPages);
    setPageDraft(String(next));
    if (next !== currentPage) onPageChange(next);
  };

  const handlePrev = () => {
    if (currentPage > 1) onPageChange(currentPage - 1);
  };

  const handleNext = () => {
    if (numPages > 0 && currentPage < numPages) onPageChange(currentPage + 1);
  };

  return (
    <div data-file-view="pdf" className="flex min-h-0 flex-1 flex-col">
      {error !== null ? (
        <div
          role="alert"
          className="flex flex-1 flex-col items-start gap-2 overflow-auto p-3 text-xs text-fg-muted"
        >
          <p className="font-medium text-fg">{t("app.loadFailed")}</p>
          <p className="break-words">{error}</p>
          <button
            type="button"
            className={TOOLBAR_BUTTON}
            onClick={() => setAttempt((n) => n + 1)}
          >
            {t("common.retry")}
          </button>
        </div>
      ) : !hasDocument ? (
        <div
          role="status"
          className="flex flex-1 items-center justify-center text-xs text-fg-subtle"
        >
          {t("common.loading")}
        </div>
      ) : (
        <>
          <div
            role="toolbar"
            className="flex shrink-0 items-center gap-1 border-b border-line px-2 py-1 text-xs text-fg-muted"
          >
            <button
              type="button"
              aria-label={t("search.prev")}
              className={TOOLBAR_BUTTON}
              disabled={currentPage <= 1}
              onClick={handlePrev}
            >
              ‹
            </button>
            <input
              type="number"
              min={1}
              max={numPages}
              value={pageDraft}
              aria-label={t("app.files.pdf.pageOf", {
                page: currentPage,
                total: numPages,
              })}
              onChange={(event) => setPageDraft(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  commitDraft();
                }
              }}
              onBlur={commitDraft}
              className="w-12 rounded border border-line bg-raised px-1 py-0.5 text-center font-mono text-fg outline-none focus:border-accent-border"
            />
            <span aria-hidden="true" className="font-mono text-fg-subtle">
              {`/ ${numPages}`}
            </span>
            <button
              type="button"
              aria-label={t("search.next")}
              className={TOOLBAR_BUTTON}
              disabled={currentPage >= numPages}
              onClick={handleNext}
            >
              ›
            </button>
          </div>

          <div ref={scrollRef} className="min-h-0 flex-1 overflow-auto bg-surface">
            <div className="flex flex-col items-center gap-3 p-3">
              {Array.from({ length: numPages }, (_, index) => index + 1).map(
                (pageNumber) => {
                  const visible = visiblePages.has(pageNumber);
                  return (
                    <div
                      key={pageNumber}
                      data-page-number={pageNumber}
                      ref={(element) => {
                        if (element) pageRefs.current.set(pageNumber, element);
                        else pageRefs.current.delete(pageNumber);
                      }}
                      className="flex w-full items-center justify-center"
                    >
                      {visible && doc ? (
                        <PdfPageCanvas
                          doc={doc}
                          pageNumber={pageNumber}
                          zoom={zoom}
                          containerWidth={containerWidth}
                        />
                      ) : (
                        <div
                          data-page-placeholder={pageNumber}
                          aria-hidden="true"
                          className="w-full max-w-[640px] rounded border border-line bg-raised/40"
                          style={{ aspectRatio: PLACEHOLDER_ASPECT }}
                        />
                      )}
                    </div>
                  );
                },
              )}
            </div>
          </div>
        </>
      )}
    </div>
  );
}
