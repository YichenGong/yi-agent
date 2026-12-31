/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { I18nProvider, setActiveLocale } from "../../lib/i18n";
import type { RpcCall } from "../../lib/rpcCall";
import type { ThreadFsReadTextResult } from "../../lib/protocol";
import { WorkspaceFileOpenerProvider } from "../../contexts/WorkspaceFileOpenerContext";
import type { WorkspaceFileStatStore } from "../../lib/workspaceFileStat";
import { restoreTauriHost, stubTauriHost } from "../../test/tauriHost";
import { FileTabView, type FileSaveHandler, type FileTabViewProps } from "./FileTabView";

/**
 * 在文件管理器中显示走 Tauri 原生 opener；MarkdownText 还会用到 `openUrl`。
 * 静态 import 在模块顶层被 mock，用例按调用参数断言。
 */
const { revealSpy } = vi.hoisted(() => ({ revealSpy: vi.fn(async () => {}) }));
vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(async () => {}),
  revealItemInDir: revealSpy,
}));

// `PdfFileView` 静态导入 pdfjs-dist 与其 `?url` worker；本用例集不测 PDF 渲染，
// 但模块加载需要这两条解析成功（与 PdfFileView.test.tsx 同一口径）。
const pdfMock = vi.hoisted(() => ({
  getDocument: vi.fn(),
  GlobalWorkerOptions: { workerSrc: "" },
}));
vi.mock("pdfjs-dist", () => pdfMock);
vi.mock("pdfjs-dist/build/pdf.worker.min.mjs?url", () => ({
  default: "test-pdf-worker-url",
}));

const originalCreateObjectURL = URL.createObjectURL;
const originalRevokeObjectURL = URL.revokeObjectURL;

beforeEach(() => {
  URL.createObjectURL = vi.fn((_blob: Blob) => "blob:file-tab-view");
  URL.revokeObjectURL = vi.fn();
  // PDF 用例只断言 `readBinary` 调用次数，不测渲染：给 `getDocument` 一个合法的
  // loading task 桩，避免真实 `PdfFileView` 在加载后因 `doc` 为 undefined 抛错。
  pdfMock.getDocument.mockReturnValue({
    promise: Promise.resolve({
      numPages: 1,
      getPage: vi.fn(async () => ({
        getViewport: () => ({ width: 100, height: 100, scale: 1 }),
        render: vi.fn(() => ({ promise: Promise.resolve(), cancel: vi.fn() })),
      })),
    }),
    destroy: vi.fn(async () => {}),
  });
});

afterEach(() => {
  cleanup();
  setActiveLocale("zh-CN");
  restoreTauriHost();
  revealSpy.mockClear();
  pdfMock.getDocument.mockReset();
  URL.createObjectURL = originalCreateObjectURL;
  URL.revokeObjectURL = originalRevokeObjectURL;
});

interface CallLog {
  method: string;
  params: Record<string, unknown>;
}

type Handler = (params: Record<string, unknown>) => unknown | Promise<unknown>;

/**
 * 假 `thread/fs/*` 后端：走真实的 `lib/threadFs` 封装（不 mock 模块），
 * 错误按宿主的 JSON-RPC 形状抛（`{ message, data: { code, ... } }`），
 * 由 `ThreadFsError.from` 归一。
 */
function makeBackend(handlers: {
  readText?: Handler;
  writeText?: Handler;
  readBinary?: Handler;
}): { call: RpcCall; calls: CallLog[] } {
  const calls: CallLog[] = [];
  const call = (async <T,>(method: string, params: unknown): Promise<T> => {
    const record = (params ?? {}) as Record<string, unknown>;
    calls.push({ method, params: record });
    let handler: Handler | undefined;
    if (method === "thread/fs/readText") handler = handlers.readText;
    else if (method === "thread/fs/writeText") handler = handlers.writeText;
    else if (method === "thread/fs/readBinary") handler = handlers.readBinary;
    if (!handler) throw new Error(`unexpected method ${method}`);
    return (await handler(record)) as T;
  }) as RpcCall;
  return { call, calls };
}

function callsOf(calls: CallLog[], method: string): CallLog[] {
  return calls.filter((entry) => entry.method === method);
}

function readResult(path: string, content: string, modifiedMs: number): ThreadFsReadTextResult {
  return {
    path,
    content,
    size: new TextEncoder().encode(content).length,
    modifiedMs,
  };
}

function fsRpcError(data: Record<string, unknown>, message = "thread fs error"): Error {
  return Object.assign(new Error(message), { data });
}

function renderTab(props: Partial<FileTabViewProps> & { call: RpcCall }) {
  const onDirtyChange = props.onDirtyChange ?? vi.fn();
  const registerSaveHandler = props.registerSaveHandler ?? vi.fn();
  const view = render(
    <I18nProvider language="en">
      <FileTabView
        threadId={props.threadId ?? "thread-1"}
        path={props.path ?? "docs/guide.md"}
        workspaceRoot={props.workspaceRoot}
        call={props.call}
        onDirtyChange={onDirtyChange}
        registerSaveHandler={registerSaveHandler}
        fileTreeOpen={props.fileTreeOpen}
        onToggleFileTree={props.onToggleFileTree}
        reloadNonce={props.reloadNonce}
        jumpLine={props.jumpLine}
      />
    </I18nProvider>,
  );
  return { ...view, onDirtyChange, registerSaveHandler };
}

describe("FileTabView", () => {
  it("preserves the unsaved draft across a path remap on the same thread and saves to the new path", async () => {
    const { call, calls } = makeBackend({
      readText: (params) =>
        readResult(String(params.path), `disk:${String(params.path)}`, 1000),
      writeText: (params) => ({ path: params.path, size: 12, modifiedMs: 2000 }),
    });
    const onDirtyChange = vi.fn();
    const registerSaveHandler = vi.fn();
    const view = render(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="src/a.txt"
          call={call}
          onDirtyChange={onDirtyChange}
          registerSaveHandler={registerSaveHandler}
        />
      </I18nProvider>,
    );

    await waitFor(() => expect(document.querySelector("[data-file-view='code']")).not.toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "unsaved edit" } });
    await waitFor(() => expect(onDirtyChange).toHaveBeenCalledWith(true));
    expect(callsOf(calls, "thread/fs/readText")).toHaveLength(1);

    // Same tab instance (stable React key), same threadId, path remapped after a move.
    view.rerender(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="dst/a.txt"
          call={call}
          onDirtyChange={onDirtyChange}
          registerSaveHandler={registerSaveHandler}
        />
      </I18nProvider>,
    );

    // Draft and edit mode are preserved; disk content is not re-read.
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("unsaved edit");
    expect(callsOf(calls, "thread/fs/readText")).toHaveLength(1);
    expect(document.querySelector("[data-file-path='']")?.textContent ?? "").toBe("dst/a.txt");

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(callsOf(calls, "thread/fs/writeText")).toHaveLength(1));
    expect(callsOf(calls, "thread/fs/writeText")[0].params).toEqual({
      threadId: "thread-1",
      path: "dst/a.txt",
      content: "unsaved edit",
      expectedModifiedMs: 1000,
    });
  });

  it("reloads disk content when a clean tab is remapped to a new path on the same thread", async () => {
    let readAttempts = 0;
    const { call, calls } = makeBackend({
      readText: (params) => {
        readAttempts += 1;
        return readResult(
          String(params.path),
          params.path === "src/a.txt" ? "const x = 1;" : "const x = 2;",
          1000,
        );
      },
    });
    const view = render(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="src/a.txt"
          call={call}
          onDirtyChange={vi.fn()}
          registerSaveHandler={vi.fn()}
        />
      </I18nProvider>,
    );

    await waitFor(() => expect(document.querySelector("[data-file-view='code']")).not.toBeNull());
    expect(screen.getByText("const x = 1;")).toBeTruthy();
    await waitFor(() => expect(callsOf(calls, "thread/fs/readText")).toHaveLength(1));
    expect(callsOf(calls, "thread/fs/readText")[0].params.path).toBe("src/a.txt");

    // Same tab instance, same thread, path remapped while NOT dirty.
    view.rerender(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="dst/a.txt"
          call={call}
          onDirtyChange={vi.fn()}
          registerSaveHandler={vi.fn()}
        />
      </I18nProvider>,
    );

    // Disk content of the new path is loaded and the toolbar shows the new path.
    await waitFor(() => expect(callsOf(calls, "thread/fs/readText")).toHaveLength(2));
    expect(callsOf(calls, "thread/fs/readText")[1].params.path).toBe("dst/a.txt");
    await waitFor(() => expect(screen.getByText("const x = 2;")).toBeTruthy());
    expect(document.querySelector("[data-file-path='']")?.textContent ?? "").toBe("dst/a.txt");
  });

  it("post-remap toolbar Reload while dirty discards the kept draft and reads the new path", async () => {
    const { call, calls } = makeBackend({
      readText: (params) => readResult(String(params.path), `disk:${String(params.path)}`, 1000),
    });
    const view = render(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="src/a.txt"
          call={call}
          onDirtyChange={vi.fn()}
          registerSaveHandler={vi.fn()}
        />
      </I18nProvider>,
    );

    await waitFor(() => expect(document.querySelector("[data-file-view='code']")).not.toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "unsaved edit" } });
    await waitFor(() => expect(callsOf(calls, "thread/fs/readText")).toHaveLength(1));

    // Remap while dirty: draft is kept, no reload.
    view.rerender(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="dst/a.txt"
          call={call}
          onDirtyChange={vi.fn()}
          registerSaveHandler={vi.fn()}
        />
      </I18nProvider>,
    );
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("unsaved edit");
    expect(callsOf(calls, "thread/fs/readText")).toHaveLength(1);

    // Toolbar Reload after the remap still guards dirty edits with a confirmation.
    fireEvent.click(screen.getByRole("button", { name: "Reload" }));
    expect(screen.getByText("You have unsaved changes in a.txt.")).toBeTruthy();
    expect(callsOf(calls, "thread/fs/readText")).toHaveLength(1);

    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await waitFor(() => expect(callsOf(calls, "thread/fs/readText")).toHaveLength(2));
    expect(callsOf(calls, "thread/fs/readText")[1].params.path).toBe("dst/a.txt");
    await waitFor(() =>
      expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe(
        "disk:dst/a.txt",
      ),
    );
  });

  it("opens markdown in preview, toggles to editable source, marks dirty, and saves with expectedModifiedMs", async () => {
    const { call, calls } = makeBackend({
      readText: () => readResult("docs/guide.md", "# Hello\n\nBody text", 1000),
      writeText: (params) => ({
        path: params.path,
        size: new TextEncoder().encode(String(params.content)).length,
        modifiedMs: 2000,
      }),
    });
    const { onDirtyChange } = renderTab({ call, path: "docs/guide.md" });

    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Hello" })).toBeTruthy(),
    );
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.getByRole("button", { name: "Preview" }).getAttribute("aria-pressed")).toBe(
      "true",
    );
    expect(screen.getByRole("button", { name: "Source" }).getAttribute("aria-pressed")).toBe(
      "false",
    );

    fireEvent.click(screen.getByRole("button", { name: "Source" }));
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(textarea.value).toBe("# Hello\n\nBody text");
    expect(screen.getByRole("button", { name: "Source" }).getAttribute("aria-pressed")).toBe(
      "true",
    );

    fireEvent.change(textarea, { target: { value: "# Hello\n\nEdited" } });
    await waitFor(() => expect(onDirtyChange).toHaveBeenCalledWith(true));

    const saveButton = screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
    expect(saveButton.disabled).toBe(false);
    fireEvent.click(saveButton);

    await waitFor(() => expect(callsOf(calls, "thread/fs/writeText")).toHaveLength(1));
    expect(callsOf(calls, "thread/fs/writeText")[0].params).toEqual({
      threadId: "thread-1",
      path: "docs/guide.md",
      content: "# Hello\n\nEdited",
      expectedModifiedMs: 1000,
    });
    await waitFor(() => expect(onDirtyChange).toHaveBeenLastCalledWith(false));
    await waitFor(() => {
      const save = screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
      expect(save.disabled).toBe(true);
    });
  });

  it("shows a conflict banner on conflict and retries without expectedModifiedMs on Overwrite anyway", async () => {
    let writeAttempts = 0;
    const { call, calls } = makeBackend({
      readText: () => readResult("docs/guide.md", "# Original", 1000),
      writeText: (params) => {
        writeAttempts += 1;
        if (writeAttempts === 1) {
          throw fsRpcError({ code: "conflict", currentModifiedMs: 1500 }, "file changed");
        }
        return { path: params.path, size: 6, modifiedMs: 2500 };
      },
    });
    const { onDirtyChange } = renderTab({ call, path: "docs/guide.md" });

    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Original" })).toBeTruthy(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Source" }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "# Mine" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() =>
      expect(
        screen.getByText("This file was modified externally since you opened it."),
      ).toBeTruthy(),
    );
    expect(screen.getByRole("button", { name: "Reload latest" })).toBeTruthy();
    const overwrite = screen.getByRole("button", {
      name: "Overwrite anyway",
    }) as HTMLButtonElement;
    fireEvent.click(overwrite);

    await waitFor(() => expect(callsOf(calls, "thread/fs/writeText")).toHaveLength(2));
    const writes = callsOf(calls, "thread/fs/writeText");
    expect(writes[0].params.expectedModifiedMs).toBe(1000);
    expect("expectedModifiedMs" in writes[1].params).toBe(false);
    expect(writes[1].params.content).toBe("# Mine");

    await waitFor(() =>
      expect(
        screen.queryByText("This file was modified externally since you opened it."),
      ).toBeNull(),
    );
    await waitFor(() => expect(onDirtyChange).toHaveBeenLastCalledWith(false));
  });

  it("Reload latest re-reads the file, clears dirty, and removes the conflict banner", async () => {
    let readAttempts = 0;
    const { call } = makeBackend({
      readText: () => {
        readAttempts += 1;
        return readAttempts === 1
          ? readResult("docs/guide.md", "# Original", 1000)
          : readResult("docs/guide.md", "# Latest from disk", 1600);
      },
      writeText: () => {
        throw fsRpcError({ code: "conflict", currentModifiedMs: 1600 }, "file changed");
      },
    });
    const { onDirtyChange } = renderTab({ call, path: "docs/guide.md" });

    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Original" })).toBeTruthy(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Source" }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "# Local edit" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Reload latest" })).toBeTruthy(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Reload latest" }));

    await waitFor(() =>
      expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe(
        "# Latest from disk",
      ),
    );
    expect(screen.queryByRole("button", { name: "Reload latest" })).toBeNull();
    await waitFor(() => expect(onDirtyChange).toHaveBeenLastCalledWith(false));
  });

  it("renders a fallback card when readText rejects with binary_file", async () => {
    const { call } = makeBackend({
      readText: () => {
        throw fsRpcError({ code: "binary_file", size: 2048 }, "binary");
      },
    });
    renderTab({ call, path: "assets/blob.bin" });

    const card = await waitFor(() => {
      const el = document.querySelector<HTMLElement>("[data-file-fallback='binary_file']");
      expect(el).not.toBeNull();
      return el!;
    });
    expect(within(card).getByText("blob.bin")).toBeTruthy();
    expect(within(card).getByText("assets/blob.bin")).toBeTruthy();
    expect(within(card).getByText("2.0 KB")).toBeTruthy();
    expect(within(card).getByText("Binary file cannot be previewed as text.")).toBeTruthy();
    expect(document.querySelector("textarea")).toBeNull();
  });

  it("renders a fallback card when readText rejects with file_too_large", async () => {
    const { call } = makeBackend({
      readText: () => {
        throw fsRpcError(
          { code: "file_too_large", size: 3 * 1024 * 1024, maxBytes: 2 * 1024 * 1024 },
          "too large",
        );
      },
    });
    renderTab({ call, path: "logs/huge.log" });

    const card = await waitFor(() => {
      const el = document.querySelector<HTMLElement>("[data-file-fallback='file_too_large']");
      expect(el).not.toBeNull();
      return el!;
    });
    expect(within(card).getByText("huge.log")).toBeTruthy();
    expect(within(card).getByText("3.0 MB")).toBeTruthy();
    expect(
      within(card).getByText("File exceeds the inline preview size limit (2.0 MB)."),
    ).toBeTruthy();
    expect(document.querySelector("textarea")).toBeNull();
  });

  it("opens SVG in image preview with a Preview | Source toggle and editable source", async () => {
    const svg =
      '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>';
    const { call, calls } = makeBackend({
      readText: () => readResult("assets/icon.svg", svg, 500),
      readBinary: (params) => ({
        path: params.path,
        mime: "image/svg+xml",
        totalBytes: svg.length,
        offset: 0,
        dataBase64: btoa(svg),
        eof: true,
      }),
      writeText: (params) => ({ path: params.path, size: svg.length, modifiedMs: 900 }),
    });
    const { onDirtyChange } = renderTab({ call, path: "assets/icon.svg" });

    await waitFor(() =>
      expect(document.querySelector("[data-file-view='image']")).not.toBeNull(),
    );
    expect(document.querySelector("textarea")).toBeNull();
    expect(screen.getByRole("button", { name: "Preview" }).getAttribute("aria-pressed")).toBe(
      "true",
    );
    expect(screen.getByRole("button", { name: "Source" }).getAttribute("aria-pressed")).toBe(
      "false",
    );

    await waitFor(() => expect(callsOf(calls, "thread/fs/readText")).toHaveLength(1));
    fireEvent.click(screen.getByRole("button", { name: "Source" }));

    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(textarea.value).toBe(svg);
    expect(document.querySelector("[data-file-view='image']")).toBeNull();
    expect(screen.getByRole("button", { name: "Source" }).getAttribute("aria-pressed")).toBe(
      "true",
    );

    fireEvent.change(textarea, { target: { value: svg.replace('width="10"', 'width="20"') } });
    await waitFor(() => expect(onDirtyChange).toHaveBeenCalledWith(true));

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(callsOf(calls, "thread/fs/writeText")).toHaveLength(1));
    expect(callsOf(calls, "thread/fs/writeText")[0].params.expectedModifiedMs).toBe(500);
    await waitFor(() => expect(onDirtyChange).toHaveBeenLastCalledWith(false));
  });

  it("renders code files read-only with Edit, Wrap, Save, and Revert controls", async () => {
    const { call, calls } = makeBackend({
      readText: () => readResult("src/main.ts", "const x = 1;", 777),
      writeText: (params) => ({ path: params.path, size: 12, modifiedMs: 888 }),
    });
    const { onDirtyChange } = renderTab({ call, path: "src/main.ts" });

    await waitFor(() => expect(document.querySelector("[data-file-view='code']")).not.toBeNull());
    expect(document.querySelector("textarea")).toBeNull();

    const wrap = screen.getByRole("button", { name: "Wrap" });
    expect(wrap.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(wrap);
    expect(screen.getByRole("button", { name: "Wrap" }).getAttribute("aria-pressed")).toBe(
      "true",
    );

    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(textarea.value).toBe("const x = 1;");

    fireEvent.change(textarea, { target: { value: "const x = 2;" } });
    await waitFor(() => expect(onDirtyChange).toHaveBeenCalledWith(true));

    fireEvent.click(screen.getByRole("button", { name: "Revert" }));
    await waitFor(() =>
      expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe(
        "const x = 1;",
      ),
    );
    await waitFor(() => expect(onDirtyChange).toHaveBeenLastCalledWith(false));
    expect(callsOf(calls, "thread/fs/writeText")).toHaveLength(0);
  });

  it("asks for confirmation before the toolbar Reload discards unsaved edits", async () => {
    let readAttempts = 0;
    const { call } = makeBackend({
      readText: () => {
        readAttempts += 1;
        return readResult("src/main.ts", "const a = 1;", 1000);
      },
    });
    renderTab({ call, path: "src/main.ts" });

    await waitFor(() => expect(document.querySelector("[data-file-view='code']")).not.toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "const a = 2;" } });

    fireEvent.click(screen.getByRole("button", { name: "Reload" }));
    expect(screen.getByText("You have unsaved changes in main.ts.")).toBeTruthy();
    expect(readAttempts).toBe(1);

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByText("You have unsaved changes in main.ts.")).toBeNull();
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("const a = 2;");

    fireEvent.click(screen.getByRole("button", { name: "Reload" }));
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await waitFor(() => expect(readAttempts).toBe(2));
    await waitFor(() =>
      expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("const a = 1;"),
    );
  });

  it("keeps text typed while a save is in flight instead of clobbering it with the saved value", async () => {
    let releaseWrite: ((value: unknown) => void) | null = null;
    const { call, calls } = makeBackend({
      readText: () => readResult("docs/guide.md", "# Original", 1000),
      writeText: (params) =>
        new Promise((resolve) => {
          releaseWrite = () => resolve({ path: params.path, size: 9, modifiedMs: 2000 });
        }),
    });
    renderTab({ call, path: "docs/guide.md" });

    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Original" })).toBeTruthy(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Source" }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "# First" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(callsOf(calls, "thread/fs/writeText")).toHaveLength(1));
    // 保存还在途，用户继续敲字。
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "# Second" } });
    await act(async () => {
      releaseWrite?.(undefined);
    });

    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Save" }) as HTMLButtonElement).toBeTruthy();
    });
    // 已保存的内容是 "# First"，更晚的 "# Second" 仍是 dirty 草稿。
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("# Second");
    const save = screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
    expect(save.disabled).toBe(false);
  });

  it("registers an imperative save handler that saves and clears it on unmount", async () => {
    const { call, calls } = makeBackend({
      readText: () => readResult("docs/guide.md", "# Original", 1000),
      writeText: (params) => ({ path: params.path, size: 10, modifiedMs: 2000 }),
    });
    let handler: FileSaveHandler | null = null;
    const registerSaveHandler = vi.fn((next: FileSaveHandler | null) => {
      handler = next;
    });
    const { unmount, onDirtyChange } = renderTab({
      call,
      path: "docs/guide.md",
      registerSaveHandler,
    });

    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Original" })).toBeTruthy(),
    );
    expect(handler).not.toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Source" }));
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "# Changed via handler" },
    });

    let saved = false;
    await act(async () => {
      saved = await handler!();
    });
    expect(saved).toBe(true);
    expect(callsOf(calls, "thread/fs/writeText")).toHaveLength(1);
    expect(callsOf(calls, "thread/fs/writeText")[0].params.content).toBe("# Changed via handler");
    await waitFor(() => expect(onDirtyChange).toHaveBeenLastCalledWith(false));

    unmount();
    expect(handler).toBeNull();
    expect(registerSaveHandler).toHaveBeenLastCalledWith(null);
  });

  it("shows Reload for non-SVG images and re-fetches the bytes on Reload", async () => {
    const png = btoa("not-a-real-png");
    const { call, calls } = makeBackend({
      readBinary: (params) => ({
        path: params.path,
        mime: "image/png",
        totalBytes: png.length,
        offset: 0,
        dataBase64: png,
        eof: true,
      }),
    });
    renderTab({ call, path: "assets/photo.png" });

    await waitFor(() =>
      expect(document.querySelector("[data-file-view='image']")).not.toBeNull(),
    );
    await waitFor(() => expect(callsOf(calls, "thread/fs/readBinary")).toHaveLength(1));

    fireEvent.click(screen.getByRole("button", { name: "Reload" }));

    await waitFor(() => expect(callsOf(calls, "thread/fs/readBinary")).toHaveLength(2));
  });

  it("re-fetches both the rendered bytes and the text buffer on Reload in SVG preview", async () => {
    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>';
    const { call, calls } = makeBackend({
      readText: () => readResult("assets/icon.svg", svg, 500),
      readBinary: (params) => ({
        path: params.path,
        mime: "image/svg+xml",
        totalBytes: svg.length,
        offset: 0,
        dataBase64: btoa(svg),
        eof: true,
      }),
    });
    renderTab({ call, path: "assets/icon.svg" });

    await waitFor(() =>
      expect(document.querySelector("[data-file-view='image']")).not.toBeNull(),
    );
    await waitFor(() => expect(callsOf(calls, "thread/fs/readBinary")).toHaveLength(1));
    await waitFor(() => expect(callsOf(calls, "thread/fs/readText")).toHaveLength(1));

    fireEvent.click(screen.getByRole("button", { name: "Reload" }));

    await waitFor(() => expect(callsOf(calls, "thread/fs/readBinary")).toHaveLength(2));
    await waitFor(() => expect(callsOf(calls, "thread/fs/readText")).toHaveLength(2));
  });

  it("shows Reload for PDF tabs and re-fetches the bytes on Reload", async () => {
    const pdf = btoa("%PDF-1.4");
    const { call, calls } = makeBackend({
      readBinary: (params) => ({
        path: params.path,
        mime: "application/pdf",
        totalBytes: pdf.length,
        offset: 0,
        dataBase64: pdf,
        eof: true,
      }),
    });
    renderTab({ call, path: "docs/report.pdf" });

    await waitFor(() => expect(document.querySelector("[data-file-view='pdf']")).not.toBeNull());
    await waitFor(() => expect(callsOf(calls, "thread/fs/readBinary")).toHaveLength(1));

    fireEvent.click(screen.getByRole("button", { name: "Reload" }));

    await waitFor(() => expect(callsOf(calls, "thread/fs/readBinary")).toHaveLength(2));
  });

  it("keeps Preview | Source available when an oversized SVG source falls back", async () => {
    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>';
    const { call } = makeBackend({
      readText: () => {
        throw fsRpcError(
          { code: "file_too_large", size: 3 * 1024 * 1024, maxBytes: 2 * 1024 * 1024 },
          "too large",
        );
      },
      readBinary: (params) => ({
        path: params.path,
        mime: "image/svg+xml",
        totalBytes: svg.length,
        offset: 0,
        dataBase64: btoa(svg),
        eof: true,
      }),
    });
    renderTab({ call, path: "assets/big.svg" });

    await waitFor(() =>
      expect(document.querySelector("[data-file-view='image']")).not.toBeNull(),
    );

    fireEvent.click(screen.getByRole("button", { name: "Source" }));
    await waitFor(() =>
      expect(document.querySelector("[data-file-fallback='file_too_large']")).not.toBeNull(),
    );

    // 工具栏仍挂着 Preview | Source：用户可以切回预览，不会被卡在兜底卡片里。
    fireEvent.click(screen.getByRole("button", { name: "Preview" }));
    await waitFor(() =>
      expect(document.querySelector("[data-file-view='image']")).not.toBeNull(),
    );
  });

  describe("fallback card Reveal in file manager gating", () => {
    const binaryBackend = () =>
      makeBackend({
        readText: () => {
          throw fsRpcError({ code: "binary_file", size: 128 }, "binary");
        },
      });

    const fallbackRendered = () =>
      waitFor(() => {
        const el = document.querySelector<HTMLElement>("[data-file-fallback='binary_file']");
        expect(el).not.toBeNull();
        return el!;
      });

    it("hides Reveal outside the Tauri desktop host", async () => {
      restoreTauriHost();
      const { call } = binaryBackend();
      renderTab({ call, path: "assets/blob.bin", workspaceRoot: "/Users/me/project" });
      await fallbackRendered();
      expect(screen.queryByRole("button", { name: "Reveal in file manager" })).toBeNull();
    });

    it("hides Reveal in the Tauri host when workspaceRoot is missing", async () => {
      stubTauriHost();
      const { call } = binaryBackend();
      renderTab({ call, path: "assets/blob.bin" });
      await fallbackRendered();
      expect(screen.queryByRole("button", { name: "Reveal in file manager" })).toBeNull();
    });

    it("reveals the joined absolute path in the Tauri desktop host", async () => {
      stubTauriHost();
      const { call } = binaryBackend();
      renderTab({ call, path: "assets/blob.bin", workspaceRoot: "/Users/me/project/" });
      const reveal = await waitFor(() =>
        screen.getByRole("button", { name: "Reveal in file manager" }),
      );
      fireEvent.click(reveal);
      expect(revealSpy).toHaveBeenCalledWith("/Users/me/project/assets/blob.bin");
    });
  });

  describe("file tree toggle button", () => {
    it("is not rendered when onToggleFileTree is omitted", async () => {
      const { call } = makeBackend({
        readText: (params) => readResult(String(params.path), "content", 1000),
      });
      renderTab({ call, path: "src/a.txt" });
      await waitFor(() => expect(document.querySelector("[data-file-view='code']")).not.toBeNull());
      expect(document.querySelector("[data-toggle-file-tree]")).toBeNull();
    });

    it("renders pressed/hide state when fileTreeOpen and toggles on click", async () => {
      const { call } = makeBackend({
        readText: (params) => readResult(String(params.path), "content", 1000),
      });
      const onToggleFileTree = vi.fn();
      renderTab({ call, path: "src/a.txt", fileTreeOpen: true, onToggleFileTree });
      await waitFor(() => expect(document.querySelector("[data-file-view='code']")).not.toBeNull());

      const btn = screen.getByRole("button", { name: "Hide file tree" });
      expect(btn.getAttribute("data-toggle-file-tree")).toBe("");
      expect(btn.getAttribute("aria-pressed")).toBe("true");
      expect(btn.getAttribute("title")).toBe("Hide file tree");
      fireEvent.click(btn);
      expect(onToggleFileTree).toHaveBeenCalledTimes(1);
    });

    it("renders unpressed/show state when fileTreeOpen is false", async () => {
      const { call } = makeBackend({
        readText: (params) => readResult(String(params.path), "content", 1000),
      });
      const onToggleFileTree = vi.fn();
      const { rerender } = renderTab({
        call,
        path: "src/a.txt",
        fileTreeOpen: true,
        onToggleFileTree,
      });
      await waitFor(() => expect(document.querySelector("[data-file-view='code']")).not.toBeNull());

      rerender(
        <I18nProvider language="en">
          <FileTabView
            threadId="thread-1"
            path="src/a.txt"
            call={call}
            fileTreeOpen={false}
            onToggleFileTree={onToggleFileTree}
          />
        </I18nProvider>,
      );
      const btn = screen.getByRole("button", { name: "Show file tree" });
      expect(btn.getAttribute("aria-pressed")).toBe("false");
      expect(btn.getAttribute("title")).toBe("Show file tree");
    });
  });

  it("silently reloads a clean tab when reloadNonce increments without flashing loading", async () => {
    let readAttempts = 0;
    let resolveSecond: ((value: ThreadFsReadTextResult) => void) | null = null;
    const { call, calls } = makeBackend({
      readText: (params) => {
        readAttempts += 1;
        if (readAttempts === 1) return readResult(String(params.path), "# Original", 1000);
        return new Promise<ThreadFsReadTextResult>((resolve) => {
          resolveSecond = resolve;
        });
      },
    });
    const view = render(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="docs/guide.md"
          call={call}
          reloadNonce={0}
          onDirtyChange={vi.fn()}
          registerSaveHandler={vi.fn()}
        />
      </I18nProvider>,
    );

    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Original" })).toBeTruthy(),
    );

    view.rerender(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="docs/guide.md"
          call={call}
          reloadNonce={1}
          onDirtyChange={vi.fn()}
          registerSaveHandler={vi.fn()}
        />
      </I18nProvider>,
    );

    await waitFor(() => expect(resolveSecond).not.toBeNull());
    // Still showing the old content, with no loading placeholder.
    expect(screen.getByRole("heading", { level: 1, name: "Original" })).toBeTruthy();
    expect(screen.queryByRole("status")).toBeNull();

    resolveSecond!(readResult("docs/guide.md", "# Updated", 2000));
    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Updated" })).toBeTruthy(),
    );
    expect(callsOf(calls, "thread/fs/readText")).toHaveLength(2);
  });

  it("keeps a dirty draft and raises the conflict banner when reloadNonce sees a newer disk version", async () => {
    let readAttempts = 0;
    const onDirtyChange = vi.fn();
    const { call } = makeBackend({
      readText: () => {
        readAttempts += 1;
        return readAttempts === 1
          ? readResult("docs/guide.md", "# Original", 1000)
          : readResult("docs/guide.md", "# Disk changed", 3000);
      },
    });
    const view = render(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="docs/guide.md"
          call={call}
          reloadNonce={0}
          onDirtyChange={onDirtyChange}
          registerSaveHandler={vi.fn()}
        />
      </I18nProvider>,
    );

    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Original" })).toBeTruthy(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Source" }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "# My draft" } });
    await waitFor(() => expect(onDirtyChange).toHaveBeenCalledWith(true));

    view.rerender(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="docs/guide.md"
          call={call}
          reloadNonce={1}
          onDirtyChange={onDirtyChange}
          registerSaveHandler={vi.fn()}
        />
      </I18nProvider>,
    );

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Reload latest" })).toBeTruthy(),
    );
    expect(document.querySelector("[data-conflict-banner]")).not.toBeNull();
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("# My draft");
  });

  it("marks the path missing in the stat store when the file read fails inside an opener context", async () => {
    const markMissing = vi.fn();
    const statStore = {
      subscribe: vi.fn(() => () => {}),
      getSnapshot: vi.fn(() => null),
      ensureChecked: vi.fn(),
      invalidateMissing: vi.fn(),
      markMissing,
      dispose: vi.fn(),
    } as unknown as WorkspaceFileStatStore;
    const opener = {
      threadId: "thread-1",
      workspaceRoot: null,
      preferredWorktree: null,
      statStore,
      openFile: vi.fn(),
    };
    const { call } = makeBackend({
      readText: () => {
        throw new Error("cannot access `docs/gone.md`: No such file or directory");
      },
    });
    render(
      <I18nProvider language="en">
        <WorkspaceFileOpenerProvider value={opener}>
          <FileTabView
            threadId="thread-1"
            path="docs/gone.md"
            call={call}
            onDirtyChange={vi.fn()}
            registerSaveHandler={vi.fn()}
          />
        </WorkspaceFileOpenerProvider>
      </I18nProvider>,
    );
    await waitFor(() => expect(screen.getByRole("alert")).toBeTruthy());
    expect(markMissing).toHaveBeenCalledWith("thread-1", "docs/gone.md");
  });

  it("forwards jumpLine to CodeFileView and highlights the target line", async () => {
    const { call } = makeBackend({
      readText: () => readResult("src/a.ts", "line1\nline2\nline3\nline4", 1000),
    });
    renderTab({ call, path: "src/a.ts", jumpLine: { line: 3, nonce: 1 } });
    await waitFor(() =>
      expect(
        document.querySelector("[data-line-num='3']")?.getAttribute("data-highlighted-line"),
      ).toBe("true"),
    );
  });

  it("drops a stale silent refresh that resolves after a save completes", async () => {
    let readAttempts = 0;
    let resolveStale: ((value: ThreadFsReadTextResult) => void) | null = null;
    const onDirtyChange = vi.fn();
    const { call, calls } = makeBackend({
      readText: () => {
        readAttempts += 1;
        if (readAttempts === 1) return readResult("docs/guide.md", "# Original", 1000);
        return new Promise<ThreadFsReadTextResult>((resolve) => {
          resolveStale = resolve;
        });
      },
      writeText: (params) => ({
        path: String(params.path),
        size: 12,
        modifiedMs: 2500,
      }),
    });
    const view = render(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="docs/guide.md"
          call={call}
          reloadNonce={0}
          onDirtyChange={onDirtyChange}
          registerSaveHandler={vi.fn()}
        />
      </I18nProvider>,
    );

    await waitFor(() =>
      expect(screen.getByRole("heading", { level: 1, name: "Original" })).toBeTruthy(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Source" }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "# Saved edit" } });
    await waitFor(() => expect(onDirtyChange).toHaveBeenCalledWith(true));

    view.rerender(
      <I18nProvider language="en">
        <FileTabView
          threadId="thread-1"
          path="docs/guide.md"
          call={call}
          reloadNonce={1}
          onDirtyChange={onDirtyChange}
          registerSaveHandler={vi.fn()}
        />
      </I18nProvider>,
    );
    await waitFor(() => expect(resolveStale).not.toBeNull());

    // Save completes while the silent refresh is still in flight.
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(callsOf(calls, "thread/fs/writeText")).toHaveLength(1));
    await waitFor(() => expect(onDirtyChange).toHaveBeenCalledWith(false));

    // The stale pre-save read resolves afterwards and must be ignored.
    resolveStale!(readResult("docs/guide.md", "# Stale pre-save disk", 1200));
    await act(async () => {
      await Promise.resolve();
    });
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("# Saved edit");
    expect(document.querySelector("[data-conflict-banner]")).toBeNull();
  });
});
