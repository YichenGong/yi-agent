/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { I18nProvider, setActiveLocale } from "../../lib/i18n";
import type { RpcCall } from "../../lib/rpcCall";
import { ImageFileView, type ImageFileViewProps } from "./ImageFileView";

const fsMock = vi.hoisted(() => ({ readThreadBinaryFile: vi.fn() }));

vi.mock("../../lib/threadFs", () => ({
  readThreadBinaryFile: fsMock.readThreadBinaryFile,
}));

const PNG_BYTES = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const callStub = vi.fn(async () => ({})) as unknown as RpcCall;

const originalCreateObjectURL = URL.createObjectURL;
const originalRevokeObjectURL = URL.revokeObjectURL;

let urlSeq = 0;
const createdBlobs: Blob[] = [];

function installObjectUrlStubs() {
  urlSeq = 0;
  createdBlobs.length = 0;
  URL.createObjectURL = vi.fn((blob: Blob) => {
    createdBlobs.push(blob);
    urlSeq += 1;
    return `blob:image-${urlSeq}`;
  });
  URL.revokeObjectURL = vi.fn();
}

beforeEach(() => {
  fsMock.readThreadBinaryFile.mockReset();
  fsMock.readThreadBinaryFile.mockResolvedValue({
    bytes: PNG_BYTES,
    mime: "image/png",
    totalBytes: PNG_BYTES.length,
  });
  installObjectUrlStubs();
});

afterEach(() => {
  cleanup();
  setActiveLocale("zh-CN");
  URL.createObjectURL = originalCreateObjectURL;
  URL.revokeObjectURL = originalRevokeObjectURL;
});

function wrap(props: ImageFileViewProps) {
  return (
    <I18nProvider language="en">
      <ImageFileView {...props} />
    </I18nProvider>
  );
}

function renderImage(overrides: Partial<ImageFileViewProps> = {}) {
  const onZoomChange = vi.fn();
  const onNaturalSize = vi.fn();
  const props: ImageFileViewProps = {
    threadId: "thread-1",
    path: "assets/pic.png",
    call: callStub,
    zoom: "fit",
    onZoomChange,
    onNaturalSize,
    ...overrides,
  };
  const view = render(wrap(props));
  return {
    ...view,
    props,
    onZoomChange,
    onNaturalSize,
    rerenderImage(nextOverrides: Partial<ImageFileViewProps> = {}) {
      view.rerender(wrap({ ...props, ...nextOverrides }));
    },
  };
}

describe("ImageFileView", () => {
  it("loads image bytes and renders a blob URL on a checkerboard backdrop", async () => {
    const view = renderImage();
    const img = (await screen.findByRole("img")) as HTMLImageElement;

    expect(fsMock.readThreadBinaryFile).toHaveBeenCalledTimes(1);
    expect(fsMock.readThreadBinaryFile).toHaveBeenCalledWith(
      callStub,
      "thread-1",
      "assets/pic.png",
      expect.any(AbortSignal),
    );
    expect(img.getAttribute("src")).toBe("blob:image-1");
    expect(img.getAttribute("alt")).toBe("pic.png");
    expect(createdBlobs).toHaveLength(1);
    expect(createdBlobs[0].type).toBe("image/png");

    const canvas = view.container.querySelector("[data-image-canvas]") as HTMLElement | null;
    expect(canvas).toBeTruthy();
    expect(canvas?.style.backgroundImage ?? "").toContain("repeating-conic-gradient");
    // overflow-auto canvas must not flex-center, otherwise top/left overflow is unreachable.
    expect(canvas?.className).not.toContain("items-center");
    expect(canvas?.className).not.toContain("justify-center");
    expect(img.className).toContain("m-auto");
    expect(view.container.querySelector('[data-file-view="image"]')?.getAttribute("data-zoom")).toBe(
      "fit",
    );
  });

  it("revokes the object URL on unmount", async () => {
    const view = renderImage();
    await screen.findByRole("img");
    expect(URL.revokeObjectURL).not.toHaveBeenCalled();

    view.unmount();
    expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:image-1");
  });

  it("uses object-contain fit styling, scales numeric zoom, and reports natural dimensions", async () => {
    const view = renderImage({ zoom: "fit" });
    const img = (await screen.findByRole("img")) as HTMLImageElement;

    expect(img.className).toContain("max-w-full");
    expect(img.className).toContain("max-h-full");
    expect(img.className).toContain("object-contain");

    Object.defineProperty(img, "naturalWidth", { configurable: true, value: 400 });
    Object.defineProperty(img, "naturalHeight", { configurable: true, value: 200 });
    fireEvent.load(img);
    expect(view.onNaturalSize).toHaveBeenCalledWith({ width: 400, height: 200 });
    expect(screen.getByText("400 × 200")).toBeTruthy();

    view.rerenderImage({ zoom: 2 });
    const scaled = screen.getByRole("img") as HTMLImageElement;
    expect(scaled.style.width).toBe("800px");
    expect(scaled.style.height).toBe("400px");
    expect(scaled.className).not.toContain("object-contain");
    expect(scaled.className).toContain("shrink-0");
    expect(scaled.className).toContain("max-w-none");
    expect(scaled.className).toContain("m-auto");
    expect(view.container.querySelector('[data-file-view="image"]')?.getAttribute("data-zoom")).toBe(
      "2",
    );
    expect(screen.getByText("200%")).toBeTruthy();

    // Numeric zoom is clamped to the documented 0.25–4.0 range.
    view.rerenderImage({ zoom: 10 });
    expect((screen.getByRole("img") as HTMLImageElement).style.width).toBe("1600px");
    expect(view.container.querySelector('[data-file-view="image"]')?.getAttribute("data-zoom")).toBe(
      "4",
    );
  });

  it("emits zoom changes from Fit, 100%, and +/- controls within bounds", async () => {
    const view = renderImage({ zoom: "fit" });
    await screen.findByRole("img");

    fireEvent.click(screen.getByRole("button", { name: "Fit" }));
    expect(view.onZoomChange).toHaveBeenLastCalledWith("fit");

    fireEvent.click(screen.getByRole("button", { name: "100%" }));
    expect(view.onZoomChange).toHaveBeenLastCalledWith(1);

    fireEvent.click(screen.getByRole("button", { name: "+" }));
    expect(view.onZoomChange).toHaveBeenLastCalledWith(1.25);

    fireEvent.click(screen.getByRole("button", { name: "-" }));
    expect(view.onZoomChange).toHaveBeenLastCalledWith(0.75);

    view.rerenderImage({ zoom: 4 });
    expect((screen.getByRole("button", { name: "+" }) as HTMLButtonElement).disabled).toBe(true);

    view.rerenderImage({ zoom: 0.25 });
    expect((screen.getByRole("button", { name: "-" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("shows an error state when reading fails and retries on demand", async () => {
    fsMock.readThreadBinaryFile.mockRejectedValueOnce(new Error("permission denied"));
    const view = renderImage();

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Loading failed");
    expect(alert.textContent).toContain("permission denied");
    expect(view.container.querySelector("[data-image-canvas]")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    const img = await screen.findByRole("img");
    expect(img.getAttribute("src")).toBe("blob:image-1");
    expect(fsMock.readThreadBinaryFile).toHaveBeenCalledTimes(2);
  });
});
