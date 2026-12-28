/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { I18nProvider, setActiveLocale } from "../../lib/i18n";
import type { RpcCall } from "../../lib/rpcCall";
import { PdfFileView, type PdfFileViewProps } from "./PdfFileView";

const pdfMock = vi.hoisted(() => ({
  getDocument: vi.fn(),
  GlobalWorkerOptions: { workerSrc: "" },
}));

vi.mock("pdfjs-dist", () => pdfMock);
vi.mock("pdfjs-dist/build/pdf.worker.min.mjs?url", () => ({
  default: "test-pdf-worker-url",
}));

const fsMock = vi.hoisted(() => ({ readThreadBinaryFile: vi.fn() }));

vi.mock("../../lib/threadFs", () => ({
  readThreadBinaryFile: fsMock.readThreadBinaryFile,
}));

const PDF_BYTES = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d]);
const callStub = vi.fn(async () => ({})) as unknown as RpcCall;

interface FakeRenderTask {
  promise: Promise<void>;
  cancel: ReturnType<typeof vi.fn>;
}

interface FakePageHandle {
  page: {
    getViewport: ReturnType<typeof vi.fn>;
    render: ReturnType<typeof vi.fn>;
  };
  renderTasks: FakeRenderTask[];
}

function createFakePage(baseWidth = 600, baseHeight = 800, pendingRender = false): FakePageHandle {
  const renderTasks: FakeRenderTask[] = [];
  const page = {
    getViewport: vi.fn(({ scale }: { scale: number }) => ({
      width: baseWidth * scale,
      height: baseHeight * scale,
      scale,
    })),
    render: vi.fn(() => {
      let rejectPending: ((reason: unknown) => void) | null = null;
      const promise = pendingRender
        ? new Promise<void>((_resolve, reject) => {
            rejectPending = reject;
          })
        : Promise.resolve();
      const task: FakeRenderTask = {
        promise,
        cancel: vi.fn(() => {
          // pdfjs settles a cancelled render asynchronously with a rejection.
          rejectPending?.(new Error("Rendering cancelled"));
        }),
      };
      renderTasks.push(task);
      return task;
    }),
  };
  return { page, renderTasks };
}

function installDocument(
  numPages: number,
  opts: {
    pendingRender?: boolean;
    pageWidth?: number;
    pageHeight?: number;
    widthByPage?: Array<[number, number]>;
  } = {},
) {
  const pageHandles = Array.from({ length: numPages }, (_, idx) => {
    const dims = opts.widthByPage?.[idx] ?? [opts.pageWidth ?? 600, opts.pageHeight ?? 800];
    return createFakePage(dims[0], dims[1], opts.pendingRender);
  });
  const doc = {
    numPages,
    getPage: vi.fn(async (pageNumber: number) => {
      const handle = pageHandles[pageNumber - 1];
      if (!handle) throw new Error(`no page ${pageNumber}`);
      return handle.page;
    }),
  };
  const loadingTask = {
    promise: Promise.resolve(doc),
    destroy: vi.fn(async () => {}),
    destroyed: false,
  };
  pdfMock.getDocument.mockReturnValue(loadingTask);
  return { doc, loadingTask, pageHandles };
}

interface FakeObserverInstance {
  callback: IntersectionObserverCallback;
  options?: IntersectionObserverInit;
  observed: Element[];
  disconnect: ReturnType<typeof vi.fn>;
}

const observerInstances: FakeObserverInstance[] = [];

class FakeIntersectionObserver implements IntersectionObserver {
  readonly root: Element | Document | null;
  readonly rootMargin: string;
  readonly scrollMargin: string;
  readonly thresholds: ReadonlyArray<number>;
  private readonly record: FakeObserverInstance;

  constructor(callback: IntersectionObserverCallback, options?: IntersectionObserverInit) {
    this.record = {
      callback,
      options,
      observed: [],
      disconnect: vi.fn(),
    };
    this.root = options?.root ?? null;
    this.rootMargin = options?.rootMargin ?? "0px";
    this.scrollMargin = "0px";
    this.thresholds = [];
    observerInstances.push(this.record);
  }

  observe(target: Element) {
    this.record.observed.push(target);
  }

  unobserve(target: Element) {
    const idx = this.record.observed.indexOf(target);
    if (idx >= 0) this.record.observed.splice(idx, 1);
  }

  disconnect() {
    this.record.disconnect();
  }

  takeRecords(): IntersectionObserverEntry[] {
    return [];
  }
}

const originalIntersectionObserver = globalThis.IntersectionObserver;
const originalDevicePixelRatioDescriptor = Object.getOwnPropertyDescriptor(
  window,
  "devicePixelRatio",
);
const originalScrollIntoViewDescriptor = Object.getOwnPropertyDescriptor(
  Element.prototype,
  "scrollIntoView",
);

const scrolledElements: Element[] = [];
function scrollIntoViewStub(this: Element) {
  scrolledElements.push(this);
}

beforeEach(() => {
  fsMock.readThreadBinaryFile.mockReset();
  fsMock.readThreadBinaryFile.mockResolvedValue({
    bytes: PDF_BYTES,
    mime: "application/pdf",
    totalBytes: PDF_BYTES.length,
  });
  pdfMock.getDocument.mockReset();
  observerInstances.length = 0;
  scrolledElements.length = 0;

  globalThis.IntersectionObserver = FakeIntersectionObserver as unknown as typeof IntersectionObserver;
  Object.defineProperty(window, "devicePixelRatio", { configurable: true, value: 2 });
  Object.defineProperty(Element.prototype, "scrollIntoView", {
    configurable: true,
    writable: true,
    value: scrollIntoViewStub,
  });
});

afterEach(() => {
  cleanup();
  setActiveLocale("zh-CN");
  globalThis.IntersectionObserver = originalIntersectionObserver;
  if (originalDevicePixelRatioDescriptor) {
    Object.defineProperty(window, "devicePixelRatio", originalDevicePixelRatioDescriptor);
  } else {
    delete (window as unknown as Record<string, unknown>).devicePixelRatio;
  }
  if (originalScrollIntoViewDescriptor) {
    Object.defineProperty(Element.prototype, "scrollIntoView", originalScrollIntoViewDescriptor);
  } else {
    delete (Element.prototype as unknown as Record<string, unknown>).scrollIntoView;
  }
});

function wrap(props: PdfFileViewProps) {
  return (
    <I18nProvider language="en">
      <PdfFileView {...props} />
    </I18nProvider>
  );
}

function renderPdf(overrides: Partial<PdfFileViewProps> = {}) {
  const onPageChange = vi.fn();
  const onTotalPages = vi.fn();
  const props: PdfFileViewProps = {
    threadId: "thread-1",
    path: "docs/spec.pdf",
    call: callStub,
    page: 1,
    zoom: 1,
    onPageChange,
    onTotalPages,
    ...overrides,
  };
  const view = render(wrap(props));
  return {
    ...view,
    props,
    onPageChange,
    onTotalPages,
    rerenderPdf(nextOverrides: Partial<PdfFileViewProps> = {}) {
      view.rerender(wrap({ ...props, ...nextOverrides }));
    },
  };
}

async function triggerIntersections(entries: Array<[Element, boolean]>) {
  const observer = observerInstances[observerInstances.length - 1];
  if (!observer) throw new Error("no IntersectionObserver was created");
  await act(async () => {
    observer.callback(
      entries.map(
        ([target, isIntersecting]) => ({ target, isIntersecting }) as IntersectionObserverEntry,
      ),
      {} as IntersectionObserver,
    );
  });
}

describe("PdfFileView", () => {
  it("loads PDF bytes, reports the page count, and lazily renders intersecting pages", async () => {
    const { loadingTask, pageHandles } = installDocument(3);
    const view = renderPdf({ page: 1, zoom: 1 });

    expect(fsMock.readThreadBinaryFile).toHaveBeenCalledWith(
      callStub,
      "thread-1",
      "docs/spec.pdf",
      expect.any(AbortSignal),
    );

    await waitFor(() => expect(view.onTotalPages).toHaveBeenCalledWith(3));
    const getDocumentArg = pdfMock.getDocument.mock.calls[0]?.[0] as { data?: Uint8Array };
    expect(getDocumentArg.data).toBe(PDF_BYTES);
    expect(pdfMock.GlobalWorkerOptions.workerSrc).toBe("test-pdf-worker-url");

    await waitFor(() =>
      expect(view.container.querySelectorAll("[data-page-number]").length).toBe(3),
    );
    expect(view.container.querySelectorAll("canvas[data-pdf-canvas]").length).toBe(0);

    const observer = observerInstances[observerInstances.length - 1];
    expect(observer.options?.rootMargin).toBe("300px");
    expect(observer.observed).toHaveLength(3);

    const pageEl = (n: number) =>
      view.container.querySelector(`[data-page-number="${n}"]`) as Element;
    await triggerIntersections([
      [pageEl(1), true],
      [pageEl(2), true],
    ]);

    await waitFor(() =>
      expect(view.container.querySelector('canvas[data-pdf-canvas="1"]')).toBeTruthy(),
    );
    await waitFor(() => expect(pageHandles[0].page.render).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(pageHandles[1].page.render).toHaveBeenCalledTimes(1));
    expect(view.container.querySelector('canvas[data-pdf-canvas="2"]')).toBeTruthy();
    expect(view.container.querySelector('canvas[data-pdf-canvas="3"]')).toBeNull();
    expect(pageHandles[2].page.render).not.toHaveBeenCalled();

    const canvas = view.container.querySelector(
      'canvas[data-pdf-canvas="1"]',
    ) as HTMLCanvasElement;
    // 600×800 CSS px at devicePixelRatio 2.
    expect(canvas.width).toBe(1200);
    expect(canvas.height).toBe(1600);
    expect(canvas.style.width).toBe("600px");
    expect(canvas.style.height).toBe("800px");
    expect(pageHandles[0].page.render).toHaveBeenCalledWith(
      expect.objectContaining({
        canvas,
        viewport: expect.objectContaining({ width: 600, height: 800 }),
        transform: [2, 0, 0, 2, 0, 0],
      }),
    );

    view.unmount();
    expect(loadingTask.destroy).toHaveBeenCalled();
  });

  it("navigates pages via prev/next buttons and the page input, and scrolls to the target page", async () => {
    installDocument(3);
    const view = renderPdf({ page: 1 });

    await waitFor(() => expect(view.onTotalPages).toHaveBeenCalledWith(3));
    await waitFor(() =>
      expect(view.container.querySelectorAll("[data-page-number]").length).toBe(3),
    );

    const prev = () => screen.getByRole("button", { name: "Previous" }) as HTMLButtonElement;
    const next = () => screen.getByRole("button", { name: "Next" }) as HTMLButtonElement;
    const input = () => screen.getByRole("spinbutton") as HTMLInputElement;

    expect(input().value).toBe("1");
    expect(prev().disabled).toBe(true);
    expect(next().disabled).toBe(false);

    fireEvent.click(next());
    expect(view.onPageChange).toHaveBeenLastCalledWith(2);
    expect(view.onPageChange).toHaveBeenCalledTimes(1);

    scrolledElements.length = 0;
    view.rerenderPdf({ page: 2 });
    await waitFor(() => expect(input().value).toBe("2"));
    const page2El = view.container.querySelector('[data-page-number="2"]') as Element;
    await waitFor(() => expect(scrolledElements).toContain(page2El));
    expect(prev().disabled).toBe(false);
    expect(next().disabled).toBe(false);

    fireEvent.click(prev());
    expect(view.onPageChange).toHaveBeenLastCalledWith(1);
    expect(view.onPageChange).toHaveBeenCalledTimes(2);

    view.rerenderPdf({ page: 3 });
    await waitFor(() => expect(input().value).toBe("3"));
    expect(next().disabled).toBe(true);
    fireEvent.click(next());
    expect(view.onPageChange).toHaveBeenCalledTimes(2);

    view.rerenderPdf({ page: 1 });
    await waitFor(() => expect(input().value).toBe("1"));
    fireEvent.change(input(), { target: { value: "2" } });
    fireEvent.keyDown(input(), { key: "Enter" });
    expect(view.onPageChange).toHaveBeenLastCalledWith(2);
    expect(view.onPageChange).toHaveBeenCalledTimes(3);

    fireEvent.change(input(), { target: { value: "99" } });
    fireEvent.blur(input());
    expect(view.onPageChange).toHaveBeenLastCalledWith(3);
    expect(view.onPageChange).toHaveBeenCalledTimes(4);
  });

  it("cancels in-flight render tasks on zoom change and on unmount", async () => {
    const { loadingTask, pageHandles } = installDocument(2, { pendingRender: true });
    const view = renderPdf({ page: 1, zoom: 1 });

    await waitFor(() =>
      expect(view.container.querySelectorAll("[data-page-number]").length).toBe(2),
    );
    const page1 = view.container.querySelector('[data-page-number="1"]') as Element;
    await triggerIntersections([[page1, true]]);
    await waitFor(() => expect(pageHandles[0].page.render).toHaveBeenCalledTimes(1));
    const firstTask = pageHandles[0].renderTasks[0];
    expect(firstTask.cancel).not.toHaveBeenCalled();

    view.rerenderPdf({ zoom: 2 });
    await waitFor(() => expect(pageHandles[0].page.render).toHaveBeenCalledTimes(2));
    expect(firstTask.cancel).toHaveBeenCalledTimes(1);
    const secondRenderArg = pageHandles[0].page.render.mock.calls[1]?.[0] as {
      viewport?: { width: number; height: number };
    };
    expect(secondRenderArg.viewport?.width).toBe(1200);
    expect(secondRenderArg.viewport?.height).toBe(1600);

    const secondTask = pageHandles[0].renderTasks[1];
    const observer = observerInstances[observerInstances.length - 1];
    view.unmount();
    expect(secondTask.cancel).toHaveBeenCalledTimes(1);
    expect(observer.disconnect).toHaveBeenCalled();
    expect(loadingTask.destroy).toHaveBeenCalled();
  });

  it("serializes render() on the same canvas across rapid zoom changes", async () => {
    const inUse = new WeakSet<HTMLCanvasElement>();
    const renderTasks: FakeRenderTask[] = [];
    const page = {
      getViewport: vi.fn(({ scale }: { scale: number }) => ({
        width: 600 * scale,
        height: 800 * scale,
        scale,
      })),
      render: vi.fn(({ canvas }: { canvas: HTMLCanvasElement }) => {
        if (inUse.has(canvas)) {
          throw new Error(
            "Cannot use the same canvas during multiple render() operations. " +
              "Use different canvas or ensure previous operations were cancelled or completed.",
          );
        }
        inUse.add(canvas);
        let rejectPromise: (reason: unknown) => void = () => {};
        const promise = new Promise<void>((_resolve, reject) => {
          rejectPromise = reject;
        });
        const task: FakeRenderTask = {
          promise,
          cancel: vi.fn(() => {
            // pdfjs finishes the cancelled task asynchronously.
            setTimeout(() => {
              inUse.delete(canvas);
              rejectPromise(new Error("Rendering cancelled"));
            }, 0);
          }),
        };
        renderTasks.push(task);
        return task;
      }),
    };
    const doc = {
      numPages: 1,
      getPage: vi.fn(async () => page),
    };
    pdfMock.getDocument.mockReturnValue({
      promise: Promise.resolve(doc),
      destroy: vi.fn(async () => {}),
      destroyed: false,
    });

    const view = renderPdf({ page: 1, zoom: 1 });
    await waitFor(() =>
      expect(view.container.querySelectorAll("[data-page-number]").length).toBe(1),
    );
    const page1 = view.container.querySelector('[data-page-number="1"]') as Element;
    await triggerIntersections([[page1, true]]);
    await waitFor(() => expect(page.render).toHaveBeenCalledTimes(1));

    // Rapid zoom changes while the previous render is still in flight.
    view.rerenderPdf({ zoom: 1.5 });
    view.rerenderPdf({ zoom: 2 });
    view.rerenderPdf({ zoom: 3 });

    // No "Cannot use the same canvas" error: only the latest zoom renders, after
    // the cancelled task settles.
    await waitFor(() => expect(page.render.mock.calls.length).toBeGreaterThanOrEqual(2));
    await new Promise((resolve) => setTimeout(resolve, 20));
    const lastCall = page.render.mock.calls[page.render.mock.calls.length - 1]?.[0] as {
      viewport?: { width: number };
    };
    expect(lastCall.viewport?.width).toBe(1800);
    const canvas = view.container.querySelector(
      'canvas[data-pdf-canvas="1"]',
    ) as HTMLCanvasElement;
    expect(canvas.style.width).toBe("1800px");
    expect(renderTasks[0].cancel).toHaveBeenCalledTimes(1);
    expect(inUse.has(canvas)).toBe(true);

    view.rerenderPdf({ zoom: 1 });
    await waitFor(() => expect(canvas.style.width).toBe("600px"));
    view.unmount();
  });

  it("measures fit width minus the page column padding and scrolls without flex-centering", async () => {
    installDocument(1, { pageWidth: 600, pageHeight: 800 });
    const originalClientWidth = Object.getOwnPropertyDescriptor(
      HTMLElement.prototype,
      "clientWidth",
    );
    Object.defineProperty(HTMLElement.prototype, "clientWidth", {
      configurable: true,
      get() {
        return 624;
      },
    });
    try {
      const view = renderPdf({ page: 1, zoom: "fit" });
      await waitFor(() =>
        expect(view.container.querySelectorAll("[data-page-number]").length).toBe(1),
      );
      const page1 = view.container.querySelector('[data-page-number="1"]') as Element;
      await triggerIntersections([[page1, true]]);

      const canvas = (await waitFor(() => {
        const el = view.container.querySelector(
          'canvas[data-pdf-canvas="1"]',
        ) as HTMLCanvasElement | null;
        expect(el).toBeTruthy();
        return el as HTMLCanvasElement;
      })) as HTMLCanvasElement;
      // fitWidth = 624 - 24 = 600 => scale 1 => 600 CSS px.
      await waitFor(() => expect(canvas.style.width).toBe("600px"));
      expect(canvas.style.height).toBe("800px");

      const scrollEl = page1.closest(".overflow-auto") as HTMLElement | null;
      expect(scrollEl).toBeTruthy();
      expect(scrollEl?.className).not.toContain("items-center");
      expect(scrollEl?.className).not.toContain("justify-center");
      expect(page1.className).toContain("mx-auto");
      const column = page1.parentElement;
      expect(column?.className).toContain("w-fit");
      expect(column?.className).toContain("min-w-full");
      view.unmount();
    } finally {
      if (originalClientWidth) {
        Object.defineProperty(HTMLElement.prototype, "clientWidth", originalClientWidth);
      } else {
        delete (HTMLElement.prototype as unknown as Record<string, unknown>).clientWidth;
      }
    }
  });

  it("bounds page placeholder width to the fit container so narrow viewports do not scroll horizontally", async () => {
    installDocument(2, { pageWidth: 600, pageHeight: 800 });
    const originalClientWidth = Object.getOwnPropertyDescriptor(
      HTMLElement.prototype,
      "clientWidth",
    );
    let clientWidth = 624;
    Object.defineProperty(HTMLElement.prototype, "clientWidth", {
      configurable: true,
      get() {
        return clientWidth;
      },
    });
    const placeholderOf = async (container: HTMLElement) =>
      (await waitFor(() => {
        const el = container.querySelector('[data-page-placeholder="1"]') as HTMLElement | null;
        expect(el).toBeTruthy();
        return el as HTMLElement;
      })) as HTMLElement;
    try {
      const view = renderPdf({ page: 1, zoom: "fit" });
      const placeholder = await placeholderOf(view.container);
      // fitWidth = 624 - 24 = 600 => the placeholder follows the measured container width.
      await waitFor(() => expect(placeholder.style.width).toBe("600px"));
      expect(placeholder.style.maxWidth).toBe("");
      const column = view.container.querySelector('[data-page-number="1"]')?.parentElement;
      expect(column?.className).toContain("w-fit");
      view.unmount();

      // Wide viewport: capped at PLACEHOLDER_MAX_WIDTH (640).
      clientWidth = 2000;
      const wideView = renderPdf({ page: 1, zoom: "fit" });
      const widePlaceholder = await placeholderOf(wideView.container);
      await waitFor(() => expect(widePlaceholder.style.width).toBe("640px"));
      wideView.unmount();
    } finally {
      if (originalClientWidth) {
        Object.defineProperty(HTMLElement.prototype, "clientWidth", originalClientWidth);
      } else {
        delete (HTMLElement.prototype as unknown as Record<string, unknown>).clientWidth;
      }
    }
  });

  it("shows an error state on document load failure and recovers on retry", async () => {
    const destroySpy = vi.fn(async () => {});
    pdfMock.getDocument.mockImplementationOnce(() => ({
      promise: Promise.reject(new Error("Invalid PDF structure")),
      destroy: destroySpy,
      destroyed: false,
    }));
    const { loadingTask } = installDocument(2);
    const view = renderPdf();

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Loading failed");
    expect(alert.textContent).toContain("Invalid PDF structure");
    expect(destroySpy).toHaveBeenCalledTimes(1);
    expect(view.container.querySelectorAll("[data-page-number]").length).toBe(0);

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(view.onTotalPages).toHaveBeenCalledWith(2));
    await waitFor(() =>
      expect(view.container.querySelectorAll("[data-page-number]").length).toBe(2),
    );
    expect(pdfMock.getDocument).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).toBeNull();

    view.unmount();
    expect(loadingTask.destroy).toHaveBeenCalled();
  });

  it("shows an error state when the binary read rejects", async () => {
    fsMock.readThreadBinaryFile.mockRejectedValueOnce(new Error("read denied"));
    renderPdf();

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("read denied");
    expect(pdfMock.getDocument).not.toHaveBeenCalled();
  });
});
