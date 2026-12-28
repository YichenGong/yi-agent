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
 * - 每页渲染独立成 `PdfPageCanvas`：同一个 `<canvas>` 上不能并发 `render()`（pdfjs
 *   在旧任务未收尾时会抛 `Cannot use the same canvas during multiple render() operations.`）。
 *   在途 `RenderTask` 存在跨 effect 的 ref 里：清理时 `cancel()`，下一次渲染先
 *   `await` 旧任务 `promise` 落地（并再次确认未被取消）再启动新的 `render()`。
 * - 滚动容器 `overflow-auto` 内不做 flex 居中（`items-center`/`justify-center` 会
 *   把溢出内容推到滚动原点左侧、滚不到）；内层列 `w-fit min-w-full`、每页 `w-fit mx-auto`，
 *   窄页居中、宽页左右都能滚到。
 * - `"fit"` 宽度测量要扣掉内层列的 `p-3` 水平内边距（24px），否则会出现永久横向滚动条。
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
/** 内层页面列的 `p-3` 水平内边距合计（左右各 12px），`"fit"` 测宽时需扣除。 */
const PAGE_COLUMN_H_PADDING = 24;
/** 占位盒的最大宽度（px），窄视口下按列宽收缩。 */
const PLACEHOLDER_MAX_WIDTH = 640;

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

/** 跨 effect 持有在途渲染任务，保证同一 `<canvas>` 上同一时刻只有一次 `render()`。 */
interface InFlightRender {
  task: RenderTask;
  cancelled: boolean;
}

/**
 * 单页画布：挂载后按当前缩放渲染；缩放变化或卸载时取消在途 `renderTask`，
 * 并在再次绘制前等待旧任务真正收尾。
 */
function PdfPageCanvas({ doc, pageNumber, zoom, containerWidth }: PdfPageCanvasProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const inFlightRef = useRef<InFlightRender | null>(null);
  // 只有 `"fit"` 依赖容器宽度：数值缩放时宽度测量不应触发重画。
  const fitWidth = zoom === "fit" ? containerWidth : 0;

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;

    let cancelled = false;

    const draw = async () => {
      // 上一次（已被清理取消的）渲染必须先落地，pdfjs 才允许复用同一 canvas。
      const previous = inFlightRef.current;
      if (previous) {
        if (!previous.cancelled) {
          previous.cancelled = true;
          previous.task.cancel();
        }
        await previous.task.promise.catch(() => {});
        if (inFlightRef.current === previous) inFlightRef.current = null;
      }
      if (cancelled) return;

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

      const task = page.render({
        canvas,
        viewport,
        transform: [dpr, 0, 0, dpr, 0, 0],
      });
      const inFlight: InFlightRender = { task, cancelled: false };
      inFlightRef.current = inFlight;
      try {
        await task.promise;
      } finally {
        if (inFlightRef.current === inFlight) inFlightRef.current = null;
      }
    };

    draw().catch(() => {
      // 取消渲染（`cancel` 让 promise 拒绝）或单页绘制失败都在这里静默收尾；
      // 整份文档打不开时由上层显示错误态。
    });

    return () => {
      cancelled = true;
      const current = inFlightRef.current;
      if (current && !current.cancelled) {
        current.cancelled = true;
        current.task.cancel();
      }
      // 不清空 ref：下一次 effect 运行要 `await` 这个任务的 promise 落地后再画。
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
    const measure = () => setContainerWidth(Math.max(0, el.clientWidth - PAGE_COLUMN_H_PADDING));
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
            <div className="flex w-fit min-w-full flex-col gap-3 p-3">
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
                      className="mx-auto w-fit"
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
                          className="rounded border border-line bg-raised/40"
                          style={{
                            aspectRatio: PLACEHOLDER_ASPECT,
                            // 用实测列宽约束占位盒：`maxWidth: "100%"` 在 `w-fit` 祖先
                            // 下是循环依赖，会把内层列撑到 640px 触发永久横向滚动条。
                            width: Math.min(PLACEHOLDER_MAX_WIDTH, containerWidth || PLACEHOLDER_MAX_WIDTH),
                          }}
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
