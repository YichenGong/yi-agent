/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { createRef, type RefObject } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { FileExplorerPane } from "./FileExplorerPane";
import { I18nProvider, setActiveLocale } from "../../lib/i18n";
import { DragDropProvider } from "../../contexts/DragDropContext";
import type { DragDropPayload, DragDropSubscribe } from "../../hooks/useDragDropPaths";
import { parentDir } from "../../lib/fileTreeDnd";
import type { RpcCall } from "../../lib/rpcCall";
import type { ThreadFsEntry, ThreadFsListResult } from "../../lib/protocol";

afterEach(() => {
  cleanup();
  setActiveLocale("zh-CN");
  localStorage.clear();
});

/** 构造一条目录项；目录的 `size` 按协议恒为 `null`。 */
function entry(
  path: string,
  isDir: boolean,
  size: number | null = isDir ? null : 128,
): ThreadFsEntry {
  return {
    name: path.slice(path.lastIndexOf("/") + 1),
    path,
    isDir,
    size,
    modifiedMs: null,
  };
}

/** 构造 `thread/fs/list` 的一段假响应。 */
function listResult(root: string, path: string, entries: ThreadFsEntry[]): ThreadFsListResult {
  return { root, path, entries };
}

interface CallLog {
  method: string;
  params: Record<string, unknown>;
}

/**
 * 假 `thread/fs/list` 后端：按 `path` 查表，未登记的目录返回空列表。
 *
 * 刻意把 `entries` 以「文件在前、目录在后」的乱序放进表里，测试才能证明组件
 * 自己按「目录优先、名称不区分大小写」排序（而不是碰巧依赖响应顺序）。
 */
function makeBackend(dirs: Record<string, ThreadFsEntry[]>, root = "/Users/me/project") {
  const calls: CallLog[] = [];
  const call: RpcCall = async <T,>(method: string, params: unknown): Promise<T> => {
    const record = params as Record<string, unknown>;
    calls.push({ method, params: record });
    if (method !== "thread/fs/list") {
      throw new Error(`unexpected method ${method}`);
    }
    const path = typeof record.path === "string" ? record.path : "";
    return listResult(root, path, dirs[path] ?? []) as unknown as T;
  };
  return { call, calls };
}

function renderPane(
  call: RpcCall,
  overrides: Partial<{
    threadId: string;
    onOpenFile: (path: string) => void;
    onEntryMoved: (fromPath: string, toPath: string) => void;
    activeFilePath: string | null;
    onPinFile: (path: string) => void;
    compact: boolean;
    onEntryDeleted: (path: string, isDir: boolean) => void;
    onMainSessionDragOverChange: (active: boolean) => void;
    onDropToMainSession: (entry: ThreadFsEntry, rootPath: string) => void;
    mainDropTargetRef: RefObject<HTMLElement | null>;
  }> = {},
) {
  const onOpenFile = overrides.onOpenFile ?? vi.fn();
  const onPinFile = overrides.onPinFile ?? vi.fn();
  const view = render(
    <I18nProvider language="en">
      <FileExplorerPane
        threadId={overrides.threadId ?? "thread-1"}
        call={call}
        onOpenFile={onOpenFile}
        onEntryMoved={overrides.onEntryMoved}
        activeFilePath={overrides.activeFilePath}
        onPinFile={overrides.onPinFile ? onPinFile : undefined}
        compact={overrides.compact}
        onEntryDeleted={overrides.onEntryDeleted}
        mainDropTargetRef={overrides.mainDropTargetRef}
        onMainSessionDragOverChange={overrides.onMainSessionDragOverChange}
        onDropToMainSession={overrides.onDropToMainSession}
      />
    </I18nProvider>,
  );
  return { onOpenFile, onPinFile, container: view.container };
}

/** 树里按可访问名定位行按钮（按钮名含图标、文件名与体积）。 */
function row(container: HTMLElement, name: string): HTMLButtonElement {
  const buttons = within(container).getAllByRole("button");
  const found = buttons.find(
    (button) =>
      button.hasAttribute("data-fs-path") && button.textContent?.includes(name) === true,
  );
  if (!found) throw new Error(`row ${name} not rendered`);
  return found as HTMLButtonElement;
}

describe("FileExplorerPane", () => {
  it("lists the workspace root with path '' and includeHidden true by default, folders before files", async () => {
    const { call, calls } = makeBackend({
      "": [
        entry("README.md", false, 2048),
        entry("src", true),
        entry("zeta.txt", false, 10),
        entry("docs", true),
        entry("Alpha.md", false, 512),
      ],
    });
    const { container } = renderPane(call);

    await waitFor(() => {
      expect(calls.filter((c) => c.method === "thread/fs/list")).toHaveLength(1);
    });
    expect(calls[0].method).toBe("thread/fs/list");
    expect(calls[0].params).toMatchObject({ threadId: "thread-1", path: "", includeHidden: true });

    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(5));
    const paths = Array.from(container.querySelectorAll("[data-fs-path]")).map((node) =>
      node.getAttribute("data-fs-path"),
    );
    // 目录优先、各自不区分大小写升序；顺序与响应里的乱序无关。
    expect(paths).toEqual(["docs", "src", "Alpha.md", "README.md", "zeta.txt"]);

    // 文件行显示体积文本（formatFileSize）。
    expect(row(container, "README.md").textContent).toContain("2.0 KB");
    // 目录行不显示体积。
    expect(row(container, "src").textContent).not.toContain("B");
  });

  it("lazily fetches a folder's children on expand and collapses without refetching", async () => {
    localStorage.setItem("yi-agent.files.showHidden", "false");
    const { call, calls } = makeBackend({
      "": [entry("src", true), entry("README.md", false)],
      src: [entry("src/lib", true), entry("src/main.ts", false, 4096)],
    });
    const { container } = renderPane(call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    const srcRow = row(container, "src");
    expect(srcRow.getAttribute("aria-expanded")).toBe("false");

    fireEvent.click(srcRow);

    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="src/main.ts"]')).not.toBeNull(),
    );
    expect(calls.map((c) => c.params.path)).toEqual(["", "src"]);
    expect(calls[1].params).toMatchObject({
      threadId: "thread-1",
      path: "src",
      includeHidden: false,
    });
    expect(row(container, "src").getAttribute("aria-expanded")).toBe("true");

    // 折叠：子项消失，且不重新请求。
    fireEvent.click(row(container, "src"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="src/main.ts"]')).toBeNull(),
    );
    expect(calls).toHaveLength(2);

    // 再次展开：命中缓存，不重新请求。
    fireEvent.click(row(container, "src"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="src/main.ts"]')).not.toBeNull(),
    );
    expect(calls).toHaveLength(2);

    // 嵌套目录同样懒加载：depth 1 的目录再展开请求 `src/lib`。
    fireEvent.click(row(container, "lib"));
    await waitFor(() => expect(calls).toHaveLength(3));
    expect(calls[2].params.path).toBe("src/lib");
  });

  it("calls onOpenFile with the relative path when a file row is clicked", async () => {
    const { call } = makeBackend({
      "": [entry("README.md", false, 128), entry("src", true)],
    });
    const { container, onOpenFile } = renderPane(call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    fireEvent.click(row(container, "README.md"));
    expect(onOpenFile).toHaveBeenCalledWith("README.md");

    // 点目录不触发 openFile（只展开）。
    fireEvent.click(row(container, "src"));
    expect(onOpenFile).toHaveBeenCalledTimes(1);
  });

  it("filters loaded entries case-insensitively and keeps matching descendants' parents", async () => {
    const { call } = makeBackend({
      "": [entry("README.md", false), entry("src", true), entry("docs", true), entry("notes.txt", false)],
      src: [entry("src/main.rs", false, 1024), entry("src/lib", true)],
      "src/lib": [entry("src/lib/app.ts", false, 64)],
      docs: [entry("docs/guide.md", false, 32)],
    });
    const { container } = renderPane(call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(4));

    fireEvent.click(row(container, "src"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="src/main.rs"]')).not.toBeNull(),
    );
    fireEvent.click(row(container, "lib"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="src/lib/app.ts"]')).not.toBeNull(),
    );
    fireEvent.click(row(container, "docs"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="docs/guide.md"]')).not.toBeNull(),
    );

    const input = screen.getByPlaceholderText("Filter files…");
    fireEvent.change(input, { target: { value: "APP.TS" } });

    // 只有匹配的文件 + 它的祖先目录（src、lib）可见。
    const visiblePaths = Array.from(container.querySelectorAll("[data-fs-path]")).map((node) =>
      node.getAttribute("data-fs-path"),
    );
    expect(visiblePaths).toEqual(["src", "src/lib", "src/lib/app.ts"]);

    // 直接匹配目录名也会保留其已加载的子树。
    fireEvent.change(input, { target: { value: "guide" } });
    const guidePaths = Array.from(container.querySelectorAll("[data-fs-path]")).map((node) =>
      node.getAttribute("data-fs-path"),
    );
    expect(guidePaths).toEqual(["docs", "docs/guide.md"]);

    // 清空过滤恢复全部已加载项（根 4 项 + src 2 项 + src/lib 1 项 + docs 1 项）。
    fireEvent.change(input, { target: { value: "" } });
    expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(8);
  });

  it("toggles hidden files off, persists the preference across remounts, and persists it back on", async () => {
    const { call, calls } = makeBackend({
      "": [entry("src", true), entry("README.md", false)],
    });
    const { container } = renderPane(call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    const toggle = screen.getByRole("button", { name: "Show hidden files" });
    expect(toggle.getAttribute("aria-pressed")).toBe("true");

    fireEvent.click(toggle);
    await waitFor(() => expect(calls).toHaveLength(2));
    expect(calls[1].params).toMatchObject({ path: "", includeHidden: false });
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    expect(localStorage.getItem("yi-agent.files.showHidden")).toBe("false");

    // 重新挂载后沿用持久化的 false。
    cleanup();
    const remounted = renderPane(call);
    await waitFor(() => expect(remounted.container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    expect(calls[calls.length - 1].params).toMatchObject({ path: "", includeHidden: false });
    expect(
      screen.getByRole("button", { name: "Show hidden files" }).getAttribute("aria-pressed"),
    ).toBe("false");

    // 再点一次切回 true 并落盘。
    fireEvent.click(screen.getByRole("button", { name: "Show hidden files" }));
    await waitFor(() => expect(calls.length).toBeGreaterThanOrEqual(4));
    expect(calls[calls.length - 1].params).toMatchObject({ path: "", includeHidden: true });
    expect(localStorage.getItem("yi-agent.files.showHidden")).toBe("true");
  });

  it("falls back to showing hidden files when localStorage is unavailable", async () => {
    const getItem = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("storage unavailable");
    });
    try {
      const { call, calls } = makeBackend({
        "": [entry("src", true), entry("README.md", false)],
      });
      const { container } = renderPane(call);
      await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
      expect(calls[0].params).toMatchObject({ path: "", includeHidden: true });
    } finally {
      getItem.mockRestore();
    }
  });

  it("marks dot-prefixed entries with data-fs-hidden and dims them, leaving normal rows undimmed", async () => {
    const { call } = makeBackend({
      "": [
        entry(".worktrees", true),
        entry("src", true),
        entry(".env", false, 64),
        entry("README.md", false),
      ],
    });
    const { container } = renderPane(call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(4));

    for (const name of [".worktrees", ".env"]) {
      const dotRow = row(container, name);
      expect(dotRow.getAttribute("data-fs-hidden")).toBe("true");
      expect(dotRow.className).toContain("opacity-75");
    }
    for (const name of ["src", "README.md"]) {
      const normalRow = row(container, name);
      expect(normalRow.hasAttribute("data-fs-hidden")).toBe(false);
      expect(normalRow.className).not.toContain("opacity-75");
    }
  });

  it("keeps data-fs-hidden on an active dot-prefixed file without dimming it", async () => {
    const { call } = makeBackend({
      "": [entry(".env", false, 64), entry("src", true)],
    });
    const { container } = renderPane(call, { activeFilePath: ".env" });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    const activeDot = rowByPath(container, ".env");
    expect(activeDot.getAttribute("data-fs-hidden")).toBe("true");
    expect(activeDot.getAttribute("data-fs-active")).toBe("true");
    expect(activeDot.className).toContain("bg-accent-soft");
    expect(activeDot.className).not.toContain("opacity-75");
  });

  it("renders a dragged dot-prefixed row at opacity-50 without also applying opacity-75", async () => {
    const backend = makeDndBackend({
      "": [entry(".env", false, 64), entry("docs", true)],
      docs: [],
    });
    const { container } = renderPane(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    const layout = layoutTree(container);
    beginDrag(layout, ".env", layout.pointOn("docs"));

    const dragged = rowByPath(container, ".env");
    expect(dragged.getAttribute("data-fs-dragging")).toBe("true");
    expect(dragged.className).toContain("opacity-50");
    expect(dragged.className).not.toContain("opacity-75");
    dropDrag();
  });

  it("still toggles hidden files when localStorage.setItem throws", async () => {
    const { call, calls } = makeBackend({
      "": [entry("src", true), entry("README.md", false)],
    });
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("storage unavailable");
    });
    try {
      const { container } = renderPane(call);
      await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

      const toggle = screen.getByRole("button", { name: "Show hidden files" });
      expect(toggle.getAttribute("aria-pressed")).toBe("true");
      fireEvent.click(toggle);

      await waitFor(() => expect(toggle.getAttribute("aria-pressed")).toBe("false"));
      await waitFor(() => expect(calls).toHaveLength(2));
      expect(calls[1].params).toMatchObject({ path: "", includeHidden: false });
    } finally {
      setItem.mockRestore();
    }
  });

  it("reloads from the server when Refresh is pressed", async () => {
    localStorage.setItem("yi-agent.files.showHidden", "false");
    const dirs: Record<string, ThreadFsEntry[]> = {
      "": [entry("src", true), entry("README.md", false)],
    };
    const { call, calls } = makeBackend(dirs);
    const { container } = renderPane(call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    // 后端新增了一个文件：只有刷新才看得到。
    dirs[""] = [entry("src", true), entry("README.md", false), entry("new.txt", false)];
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));

    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="new.txt"]')).not.toBeNull(),
    );
    expect(calls).toHaveLength(2);
    expect(calls[1].params).toMatchObject({ path: "", includeHidden: false });
  });

  it("keeps expanded directories open and reloads them on Refresh", async () => {
    const dirs: Record<string, ThreadFsEntry[]> = {
      "": [entry("src", true)],
      src: [entry("src/main.ts", false)],
    };
    const { call, calls } = makeBackend(dirs);
    const { container } = renderPane(call);
    await waitFor(() => expect(container.querySelector('[data-fs-path="src"]')).not.toBeNull());

    fireEvent.click(row(container, "src"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="src/main.ts"]')).not.toBeNull(),
    );

    dirs.src = [entry("src/main.ts", false), entry("src/added.ts", false)];
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));

    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="src/added.ts"]')).not.toBeNull(),
    );
    // 刷新重拉根目录 + 已展开目录，且不需要用户重新展开。
    expect(calls.map((c) => c.params.path)).toEqual(["", "src", "", "src"]);
    expect(row(container, "src").getAttribute("aria-expanded")).toBe("true");
  });

  it("does not reset the cache when the parent re-renders with a fresh call closure", async () => {
    const dirs: Record<string, ThreadFsEntry[]> = {
      "": [entry("src", true), entry("README.md", false)],
      src: [entry("src/main.ts", false)],
    };
    const backend = makeBackend(dirs);
    const { container, rerender } = render(
      <I18nProvider language="en">
        <FileExplorerPane threadId="thread-1" call={backend.call} onOpenFile={() => {}} />
      </I18nProvider>,
    );
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    fireEvent.click(row(container, "src"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="src/main.ts"]')).not.toBeNull(),
    );

    // 父组件重渲染并传入一个新的 call 闭包：不得重新拉取，也不得丢展开态。
    const nextCall: RpcCall = (method, params) => backend.call(method, params);
    rerender(
      <I18nProvider language="en">
        <FileExplorerPane threadId="thread-1" call={nextCall} onOpenFile={() => {}} />
      </I18nProvider>,
    );
    await new Promise((resolve) => setTimeout(resolve, 20));

    expect(backend.calls).toHaveLength(2);
    expect(container.querySelector('[data-fs-path="src/main.ts"]')).not.toBeNull();
  });

  it("discards in-flight results and reloads when threadId changes", async () => {
    const pending: Array<() => void> = [];
    let thread = "t1";
    const call: RpcCall = async <T,>(_method: string, params: unknown): Promise<T> => {
      const record = params as Record<string, unknown>;
      const threadAtCall = thread;
      await new Promise<void>((resolve) => pending.push(resolve));
      const items =
        threadAtCall === "t1"
          ? [entry("old-thread.md", false)]
          : [entry("new-thread.md", false)];
      return listResult("/r", String(record.path ?? ""), items) as unknown as T;
    };
    const { container, rerender } = render(
      <I18nProvider language="en">
        <FileExplorerPane threadId="t1" call={call} onOpenFile={() => {}} />
      </I18nProvider>,
    );

    // 切线程时，t1 的请求还没回来。
    thread = "t2";
    rerender(
      <I18nProvider language="en">
        <FileExplorerPane threadId="t2" call={call} onOpenFile={() => {}} />
      </I18nProvider>,
    );

    // 旧请求先回来，也不能把旧线程的条目写进当前树。
    pending.shift()?.();
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(container.querySelector('[data-fs-path="old-thread.md"]')).toBeNull();

    pending.shift()?.();
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="new-thread.md"]')).not.toBeNull(),
    );
    expect(container.querySelector('[data-fs-path="old-thread.md"]')).toBeNull();
  });

  it("shows the empty-directory notice when listing returns nothing", async () => {
    const { call } = makeBackend({ "": [] });
    renderPane(call);
    expect(await screen.findByText("This directory is empty")).toBeTruthy();
  });

  it("shows an error with a Retry action when listing fails, and recovers on retry", async () => {
    let fail = true;
    const methods: string[] = [];
    const call: RpcCall = async <T,>(method: string, params: unknown): Promise<T> => {
      methods.push(method);
      const record = params as Record<string, unknown>;
      if (fail) {
        throw new Error("cannot read directory: permission denied");
      }
      return listResult("/Users/me/project", String(record.path ?? ""), [
        entry("README.md", false),
      ]) as unknown as T;
    };
    render(
      <I18nProvider language="en">
        <FileExplorerPane threadId="thread-x" call={call} onOpenFile={() => {}} />
      </I18nProvider>,
    );

    expect(await screen.findByText("Loading failed")).toBeTruthy();
    expect(screen.getByText("cannot read directory: permission denied")).toBeTruthy();
    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("README.md")).toBeTruthy();
    expect(methods).toEqual(["thread/fs/list", "thread/fs/list"]);
  });

  it("explains when the session has no associated workspace directory", async () => {
    const call: RpcCall = async () => {
      throw Object.assign(new Error("unknown thread"), { code: -32602 });
    };
    render(
      <I18nProvider language="en">
        <FileExplorerPane threadId="ghost" call={call} onOpenFile={() => {}} />
      </I18nProvider>,
    );

    expect(
      await screen.findByText("No project directory associated with this session"),
    ).toBeTruthy();
  });

  it("collapses a directory whose listing fails so clicking again retries", async () => {
    let failSrc = true;
    const calls: string[] = [];
    const call: RpcCall = async <T,>(_method: string, params: unknown): Promise<T> => {
      const record = params as Record<string, unknown>;
      const path = String(record.path ?? "");
      calls.push(path);
      if (path === "src" && failSrc) throw new Error("cannot read directory: denied");
      const items =
        path === ""
          ? [entry("src", true)]
          : path === "src"
            ? [entry("src/main.ts", false)]
            : [];
      return listResult("/r", path, items) as unknown as T;
    };
    const { container } = renderPane(call);
    await waitFor(() => expect(container.querySelector('[data-fs-path="src"]')).not.toBeNull());

    fireEvent.click(row(container, "src"));
    await waitFor(() => expect(calls).toEqual(["", "src"]));
    await waitFor(() => expect(row(container, "src").getAttribute("aria-expanded")).toBe("false"));

    failSrc = false;
    fireEvent.click(row(container, "src"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="src/main.ts"]')).not.toBeNull(),
    );
    expect(calls).toEqual(["", "src", "src"]);
  });

  it("does not query the backend when threadId is empty", async () => {
    const call = vi.fn() as unknown as RpcCall;
    render(
      <I18nProvider language="en">
        <FileExplorerPane threadId="" call={call} onOpenFile={() => {}} />
      </I18nProvider>,
    );
    expect(screen.getByText("No project directory associated with this session")).toBeTruthy();
    expect(call).not.toHaveBeenCalled();
  });

  it("shows the workspace basename with the full root path as tooltip", async () => {
    const { call } = makeBackend({ "": [entry("README.md", false)] }, "/Users/me/project");
    renderPane(call);
    const nameNode = await screen.findByText("project");
    expect(nameNode.getAttribute("title")).toBe("/Users/me/project");
  });

  // ---- 高亮当前文件 / 双击固定 / 紧凑顶栏 ----------------------------------

  it("marks only the activeFilePath file row with data-fs-active and aria-current, and pins on double click", async () => {
    const { call } = makeBackend({
      "": [entry("README.md", false), entry("zeta.txt", false), entry("src", true)],
    });
    const onOpenFile = vi.fn();
    const onPinFile = vi.fn();
    const { container } = renderPane(call, {
      activeFilePath: "README.md",
      onOpenFile,
      onPinFile,
    });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(3));

    const active = rowByPath(container, "README.md");
    expect(active.getAttribute("data-fs-active")).toBe("true");
    expect(active.getAttribute("aria-current")).toBe("true");
    expect(active.className).toContain("bg-accent-soft");
    expect(active.className).toContain("font-medium");
    expect(active.className).toContain("text-accent-fg");

    for (const path of ["zeta.txt", "src"]) {
      const other = rowByPath(container, path);
      expect(other.hasAttribute("data-fs-active")).toBe(false);
      expect(other.hasAttribute("aria-current")).toBe(false);
    }

    fireEvent.doubleClick(active);
    expect(onPinFile).toHaveBeenCalledTimes(1);
    expect(onPinFile).toHaveBeenCalledWith("README.md");
  });

  it("does not flag a directory row active even when activeFilePath equals its path, nor pin on double click", async () => {
    const { call } = makeBackend({ "": [entry("docs", true)] });
    const onPinFile = vi.fn();
    const { container } = renderPane(call, { activeFilePath: "docs", onPinFile });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(1));

    const dir = rowByPath(container, "docs");
    expect(dir.hasAttribute("data-fs-active")).toBe(false);
    expect(dir.hasAttribute("aria-current")).toBe(false);

    fireEvent.doubleClick(dir);
    expect(onPinFile).not.toHaveBeenCalled();
  });

  it("swallows a double click right after a drag on the same row", async () => {
    const backend = makeDndBackend({
      "": [entry("a.txt", false), entry("b.txt", false), entry("docs", true)],
      docs: [],
    });
    const onPinFile = vi.fn();
    const { container } = renderPane(backend.call, { onPinFile });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(3));

    // 拖到非法落点（自身所在目录）：越过阈值成拖，但不触发 move。
    const layout = layoutTree(container);
    const offset = layout.pointOn("a.txt");
    dragTo(layout, "a.txt", { x: offset.x + 10, y: offset.y });
    // 被拖行紧跟的 dblclick 被吞。
    fireEvent.doubleClick(rowByPath(container, "a.txt"));
    expect(onPinFile).not.toHaveBeenCalled();

    // 抑制只针对被拖的那一行：另一行双击照常固定。
    fireEvent.doubleClick(rowByPath(container, "b.txt"));
    expect(onPinFile).toHaveBeenCalledTimes(1);
    expect(onPinFile).toHaveBeenCalledWith("b.txt");
  });

  it("hides the root basename label in compact mode but keeps filter, hidden toggle and refresh", async () => {
    const { call } = makeBackend({ "": [entry("README.md", false)] }, "/Users/me/project");
    renderPane(call, { compact: true });
    await waitFor(() => expect(screen.getByText("README.md")).toBeTruthy());
    expect(screen.queryByText("project")).toBeNull();
    expect(screen.getByRole("searchbox")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Show hidden files" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Refresh" })).toBeTruthy();
  });

  // ---- 拖放（Pointer Events 内部拖拽 + 窗口级外部拖入） ----------------------

  it("moves a file into a folder on pointer drag, remaps tabs, expands the target and reloads both dirs", async () => {
    const backend = makeDndBackend({
      "": [entry("a.txt", false), entry("docs", true)],
      docs: [],
    });
    const onEntryMoved = vi.fn();
    const { container } = renderPane(backend.call, { onEntryMoved });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    const layout = layoutTree(container);

    beginDrag(layout, "a.txt", layout.pointOn("docs"));

    // 悬停中的落点目录要有可见高亮，且拖动中有跟手的 ghost。
    expect(rowByPath(container, "docs").getAttribute("data-fs-drop-target")).toBe("true");
    expect(container.querySelector("[data-fs-drag-ghost]")).not.toBeNull();

    dropDrag();

    await waitFor(() => expect(backend.callsOf("thread/fs/move")).toHaveLength(1));
    expect(backend.callsOf("thread/fs/move")[0].params).toEqual({
      threadId: "thread-1",
      sourcePath: "a.txt",
      targetDir: "docs",
      overwrite: false,
    });
    expect(onEntryMoved).toHaveBeenCalledWith("a.txt", "docs/a.txt");

    // 落点目录自动展开、搬进去的条目可见；旧父目录（根）也重拉过。
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="docs/a.txt"]')).not.toBeNull(),
    );
    expect(rowByPath(container, "docs").getAttribute("aria-expanded")).toBe("true");
    const listedPaths = backend.callsOf("thread/fs/list").map((c) => c.params.path);
    expect(listedPaths.filter((p) => p === "").length).toBeGreaterThanOrEqual(2);
    expect(listedPaths).toContain("docs");

    // 拖拽结束后不残留 ghost 与高亮。
    expect(container.querySelector("[data-fs-drag-ghost]")).toBeNull();
    expect(container.querySelector("[data-fs-drop-target]")).toBeNull();
  });

  it("resolves a drop on a file row to its parent directory and a drop on empty tree surface to the root", async () => {
    const backend = makeDndBackend({
      "": [entry("docs", true), entry("README.md", false)],
      docs: [entry("docs/guide.md", false)],
    });
    const { container } = renderPane(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    fireEvent.click(rowByPath(container, "docs"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="docs/guide.md"]')).not.toBeNull(),
    );

    const layout = layoutTree(container);
    dragTo(layout, "README.md", layout.pointOn("docs/guide.md"));
    await waitFor(() => expect(backend.callsOf("thread/fs/move")).toHaveLength(1));
    expect(backend.callsOf("thread/fs/move")[0].params).toMatchObject({
      sourcePath: "README.md",
      targetDir: "docs",
    });

    // 等搬动完成、树刷新后再拖第二件：落到树内空白处 = 根目录。
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="docs/README.md"]')).not.toBeNull(),
    );
    const nextLayout = layoutTree(container);
    beginDrag(nextLayout, "docs/guide.md", nextLayout.emptyPoint);
    // 落点是根目录时，树容器本身给出高亮（数据属性 + 底色）。
    expect(container.querySelector('[data-fs-drop-root="true"]')).not.toBeNull();
    dropDrag();
    await waitFor(() => expect(backend.callsOf("thread/fs/move")).toHaveLength(2));
    expect(backend.callsOf("thread/fs/move")[1].params).toMatchObject({
      sourcePath: "docs/guide.md",
      targetDir: "",
    });
    expect(container.querySelector('[data-fs-drop-root="true"]')).toBeNull();
  });

  it("ignores invalid drop targets: itself, its own subtree, or the directory it already lives in", async () => {
    const backend = makeDndBackend({
      "": [entry("docs", true), entry("a.txt", false)],
      docs: [entry("docs/sub", true), entry("docs/guide.md", false)],
      "docs/sub": [],
    });
    const { container } = renderPane(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    fireEvent.click(rowByPath(container, "docs"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="docs/sub"]')).not.toBeNull(),
    );
    const layout = layoutTree(container);

    // 1) 目录落到自身
    beginDrag(layout, "docs", layout.pointOn("docs"));
    expect(container.querySelector("[data-fs-drop-target]")).toBeNull();
    dropDrag();
    // 2) 目录落到自己的子目录
    beginDrag(layout, "docs", layout.pointOn("docs/sub"));
    expect(container.querySelector("[data-fs-drop-target]")).toBeNull();
    dropDrag();
    // 3) 文件落到它已经所在的目录
    beginDrag(layout, "docs/guide.md", layout.pointOn("docs"));
    expect(container.querySelector("[data-fs-drop-target]")).toBeNull();
    dropDrag();

    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(backend.callsOf("thread/fs/move")).toHaveLength(0);
  });

  it("moves an expanded directory into another folder, remapping its expanded subtree", async () => {
    const backend = makeDndBackend({
      "": [entry("docs", true), entry("src", true)],
      docs: [entry("docs/sub", true), entry("docs/guide.md", false)],
      "docs/sub": [],
      src: [],
    });
    const { container } = renderPane(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    fireEvent.click(rowByPath(container, "docs"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="docs/guide.md"]')).not.toBeNull(),
    );
    fireEvent.click(rowByPath(container, "docs/sub"));
    await waitFor(() =>
      expect(backend.callsOf("thread/fs/list").map((c) => c.params.path)).toContain("docs/sub"),
    );

    const layout = layoutTree(container);
    dragTo(layout, "docs", layout.pointOn("src"));

    await waitFor(() => expect(backend.callsOf("thread/fs/move")).toHaveLength(1));
    expect(backend.callsOf("thread/fs/move")[0].params).toMatchObject({
      sourcePath: "docs",
      targetDir: "src",
      overwrite: false,
    });

    // 搬动后子树按新前缀重新挂出来（展开态跟着搬）。
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="src/docs/guide.md"]')).not.toBeNull(),
    );
    expect(container.querySelector('[data-fs-path="docs/guide.md"]')).toBeNull();
    expect(rowByPath(container, "src").getAttribute("aria-expanded")).toBe("true");

    // 旧父目录（根）与落点目录（src）都各自重拉过，旧条目才会从列表里消失。
    const listPaths = backend.callsOf("thread/fs/list").map((c) => c.params.path);
    expect(listPaths[listPaths.length - 2]).toBe("");
    expect(listPaths[listPaths.length - 1]).toBe("src");
  });

  it("cancels an active drag on Escape so the pointerup does not move anything", async () => {
    const backend = makeDndBackend({
      "": [entry("a.txt", false), entry("docs", true)],
      docs: [],
    });
    const { container } = renderPane(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    const layout = layoutTree(container);

    beginDrag(layout, "a.txt", layout.pointOn("docs"));
    expect(container.querySelector("[data-fs-drag-ghost]")).not.toBeNull();
    expect(rowByPath(container, "docs").getAttribute("data-fs-drop-target")).toBe("true");

    fireEvent.keyDown(window, { key: "Escape" });

    expect(container.querySelector("[data-fs-drag-ghost]")).toBeNull();
    expect(container.querySelector("[data-fs-drop-target]")).toBeNull();

    dropDrag();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(backend.callsOf("thread/fs/move")).toHaveLength(0);
  });

  it("auto-expands a collapsed folder after 600ms of hover", async () => {
    const backend = makeDndBackend({
      "": [entry("a.txt", false), entry("docs", true)],
      docs: [entry("docs/guide.md", false)],
    });
    const { container } = renderPane(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    const layout = layoutTree(container);

    vi.useFakeTimers();
    try {
      beginDrag(layout, "a.txt", layout.pointOn("docs"));
      expect(rowByPath(container, "docs").getAttribute("aria-expanded")).toBe("false");

      await act(async () => {
        await vi.advanceTimersByTimeAsync(599);
      });
      expect(rowByPath(container, "docs").getAttribute("aria-expanded")).toBe("false");
      expect(backend.callsOf("thread/fs/list")).toHaveLength(1);

      await act(async () => {
        await vi.advanceTimersByTimeAsync(1);
      });
      expect(rowByPath(container, "docs").getAttribute("aria-expanded")).toBe("true");
      expect(backend.callsOf("thread/fs/list").map((c) => c.params.path)).toEqual(["", "docs"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("asks before overwriting on already_exists, cancels without retry, and retries with overwrite on Replace", async () => {
    const backend = makeDndBackend(
      { "": [entry("a.txt", false), entry("docs", true)], docs: [entry("docs/a.txt", false)] },
      {
        moveError: (req) =>
          req.overwrite
            ? null
            : {
                code: -32602,
                message: "already exists",
                data: { code: "already_exists", targetPath: "docs/a.txt", isDir: false },
              },
      },
    );
    const { container } = renderPane(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    const dragIntoDocs = async () => {
      const layout = layoutTree(container);
      dragTo(layout, "a.txt", layout.pointOn("docs"));
      return await screen.findByRole("dialog");
    };

    // 取消：关闭弹窗，不重试。
    const firstDialog = await dragIntoDocs();
    expect(within(firstDialog).getByText("Replace existing items?")).toBeTruthy();
    expect(
      within(firstDialog).getByText(
        '"docs/a.txt" already exists at the destination. Replace it?',
      ),
    ).toBeTruthy();
    fireEvent.click(within(firstDialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(backend.callsOf("thread/fs/move")).toHaveLength(1);
    expect(backend.callsOf("thread/fs/move")[0].params).toMatchObject({ overwrite: false });

    // 覆盖：以 overwrite: true 重试同一操作。
    const secondDialog = await dragIntoDocs();
    fireEvent.click(within(secondDialog).getByRole("button", { name: "Replace" }));
    await waitFor(() => expect(backend.callsOf("thread/fs/move")).toHaveLength(3));
    expect(backend.callsOf("thread/fs/move")[2].params).toEqual({
      threadId: "thread-1",
      sourcePath: "a.txt",
      targetDir: "docs",
      overwrite: true,
    });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("shows a dismissible error banner when the move fails for a reason other than a conflict", async () => {
    const backend = makeDndBackend(
      { "": [entry("a.txt", false), entry("docs", true)], docs: [] },
      { moveError: () => new Error("permission denied") },
    );
    const { container } = renderPane(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    const layout = layoutTree(container);

    dragTo(layout, "a.txt", layout.pointOn("docs"));

    const dismiss = await screen.findByRole("button", { name: "Dismiss error" });
    expect(screen.getByText("permission denied")).toBeTruthy();

    fireEvent.click(dismiss);
    expect(screen.queryByText("permission denied")).toBeNull();
    expect(screen.queryByRole("button", { name: "Dismiss error" })).toBeNull();
  });

  it("imports external files dropped on a folder row through the window drag-drop router", async () => {
    const backend = makeDndBackend({ "": [entry("docs", true)], docs: [] });
    const { container, fireDrop } = renderWithDragDrop(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(1));
    const layout = layoutTree(container);

    // 悬停时高亮落点目录；离开后高亮消失。
    act(() => {
      fireDrop({ type: "over", position: layout.pointOn("docs") });
    });
    expect(rowByPath(container, "docs").getAttribute("data-fs-drop-target")).toBe("true");
    act(() => {
      fireDrop({ type: "leave" });
    });
    expect(container.querySelector("[data-fs-drop-target]")).toBeNull();

    act(() => {
      fireDrop({
        type: "drop",
        paths: ["/Users/me/pic.png"],
        position: layout.pointOn("docs"),
      });
    });

    await waitFor(() => expect(backend.callsOf("thread/fs/importExternal")).toHaveLength(1));
    expect(backend.callsOf("thread/fs/importExternal")[0].params).toEqual({
      threadId: "thread-1",
      sourcePaths: ["/Users/me/pic.png"],
      targetDir: "docs",
      overwrite: false,
    });
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="docs/pic.png"]')).not.toBeNull(),
    );
  });

  it("active 为 false 时禁用窗口级外部拖放目标，不触发导入", async () => {
    const backend = makeDndBackend({ "": [entry("docs", true)], docs: [] });
    const { container, fireDrop } = renderWithDragDrop(backend.call, { active: false });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(1));
    const layout = layoutTree(container);

    act(() => {
      fireDrop({
        type: "drop",
        paths: ["/tmp/external.txt"],
        position: layout.pointOn("docs"),
      });
    });
    // 落点落在树表面（根目录）也不应触发导入。
    act(() => {
      fireDrop({
        type: "drop",
        paths: ["/tmp/external.txt"],
        position: layout.emptyPoint,
      });
    });

    // 给潜在的异步导入调用一点时间，确认没有发出 importExternal。
    await act(async () => {
      await Promise.resolve();
    });
    expect(backend.callsOf("thread/fs/importExternal")).toHaveLength(0);
  });

  it("scopes an external drop to a file row's parent folder in the elementsFromPoint path", async () => {
    const backend = makeDndBackend({
      "": [entry("docs", true), entry("README.md", false)],
      docs: [entry("docs/guide.md", false)],
    });
    const { container, fireDrop } = renderWithDragDrop(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    // 展开 docs，让 guide.md 行出现（不依赖矩形扫描）。
    fireEvent.click(rowByPath(container, "docs"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="docs/guide.md"]')).not.toBeNull(),
    );
    const layout = layoutTree(container);
    const guideRow = rowByPath(container, "docs/guide.md");

    // 用真实的绘制层叠路径：命中文件行 → 落点是它的父目录 docs。
    const original = document.elementsFromPoint;
    Object.defineProperty(document, "elementsFromPoint", {
      configurable: true,
      value: (x: number, y: number) => {
        const point = layout.pointOn("docs/guide.md");
        const nearGuide = x === point.x && y === point.y;
        return nearGuide ? [guideRow, container.firstElementChild as Element] : [];
      },
    });
    try {
      act(() => {
        fireDrop({
          type: "drop",
          paths: ["/Users/me/pic.png"],
          position: layout.pointOn("docs/guide.md"),
        });
      });
    } finally {
      if (original === undefined) {
        delete (document as { elementsFromPoint?: unknown }).elementsFromPoint;
      } else {
        document.elementsFromPoint = original;
      }
    }

    await waitFor(() => expect(backend.callsOf("thread/fs/importExternal")).toHaveLength(1));
    expect(backend.callsOf("thread/fs/importExternal")[0].params).toMatchObject({
      targetDir: "docs",
      sourcePaths: ["/Users/me/pic.png"],
    });
  });

  it("lists the first five import conflicts in the modal, counts the rest, and retries with overwrite on Replace", async () => {
    const conflicts = [
      "docs/pic1.png",
      "docs/pic2.png",
      "docs/pic3.png",
      "docs/pic4.png",
      "docs/pic5.png",
      "docs/pic6.png",
      "docs/pic7.png",
    ];
    const backend = makeDndBackend(
      { "": [entry("docs", true)], docs: [] },
      {
        importError: (params) =>
          params.overwrite === true
            ? null
            : { code: -32602, message: "already exists", data: { code: "already_exists", conflicts } },
      },
    );
    const { container, fireDrop } = renderWithDragDrop(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(1));
    const layout = layoutTree(container);

    act(() => {
      fireDrop({
        type: "drop",
        paths: conflicts.map((path) => `/Users/me/${nameOf(path)}`),
        position: layout.pointOn("docs"),
      });
    });

    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByText("7 items already exist at the destination. Replace all?"),
    ).toBeTruthy();
    // 规格：前 5 项逐条列出，其余折成「以及另外 N 项」。
    for (const shown of conflicts.slice(0, 5)) {
      expect(within(dialog).getByText(shown)).toBeTruthy();
    }
    expect(within(dialog).queryByText("docs/pic6.png")).toBeNull();
    expect(within(dialog).getByText("and 2 more")).toBeTruthy();

    fireEvent.click(within(dialog).getByRole("button", { name: "Replace" }));
    await waitFor(() => expect(backend.callsOf("thread/fs/importExternal")).toHaveLength(2));
    expect(backend.callsOf("thread/fs/importExternal")[1].params).toMatchObject({
      overwrite: true,
      targetDir: "docs",
    });
  });

  it("adds select-none to the tree surface only while a drag is active", async () => {
    const backend = makeDndBackend({
      "": [entry("a.txt", false), entry("docs", true)],
      docs: [],
    });
    const { container } = renderPane(backend.call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    const surface = container.querySelector<HTMLElement>("[data-fs-tree-surface]");
    if (surface === null) throw new Error("tree surface is not rendered");
    expect(surface.classList.contains("select-none")).toBe(false);

    const layout = layoutTree(container);
    beginDrag(layout, "a.txt", layout.pointOn("docs"));
    expect(surface.classList.contains("select-none")).toBe(true);

    dropDrag();
    await waitFor(() => expect(surface.classList.contains("select-none")).toBe(false));
  });

  it("scopes post-drag click suppression to the dragged row so another row still opens", async () => {
    const backend = makeDndBackend({
      "": [entry("a.txt", false), entry("b.txt", false), entry("docs", true)],
      docs: [],
    });
    const onOpenFile = vi.fn();
    const { container } = renderPane(backend.call, { onOpenFile });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(3));

    // 拖到非法落点（自身所在目录）：越过阈值成拖，但不触发 move。
    const layout = layoutTree(container);
    const offsetFromA = layout.pointOn("a.txt");
    dragTo(layout, "a.txt", { x: offsetFromA.x + 10, y: offsetFromA.y });
    // 被拖行紧跟的 click 被吞。
    fireEvent.click(rowByPath(container, "a.txt"));
    expect(onOpenFile).not.toHaveBeenCalled();

    // 再拖一次，紧接着点在另一行上：不得被 400ms 窗口误吞。
    const nextLayout = layoutTree(container);
    const nextOffset = nextLayout.pointOn("a.txt");
    dragTo(nextLayout, "a.txt", { x: nextOffset.x + 10, y: nextOffset.y });
    fireEvent.click(rowByPath(container, "b.txt"));
    expect(onOpenFile).toHaveBeenCalledWith("b.txt");
  });

  it("clears the conflict modal, error banner and active drag when threadId changes", async () => {
    const t1 = makeDndBackend(
      { "": [entry("a.txt", false), entry("docs", true)], docs: [entry("docs/a.txt", false)] },
      {
        moveError: () => ({
          code: -32602,
          message: "already exists",
          data: { code: "already_exists", targetPath: "docs/a.txt", isDir: false },
        }),
      },
    );
    const t2 = makeDndBackend(
      { "": [entry("b.txt", false), entry("sub", true)], sub: [] },
      { moveError: () => new Error("permission denied") },
    );
    const t3 = makeDndBackend({ "": [entry("c.txt", false)] });
    const backends: Record<string, ReturnType<typeof makeDndBackend>> = { t1, t2, t3 };
    const call: RpcCall = (method, params) => {
      const thread = String((params as { threadId?: string }).threadId ?? "t1");
      return (backends[thread] ?? t1).call(method, params);
    };

    const view = render(
      <I18nProvider language="en">
        <FileExplorerPane threadId="t1" call={call} onOpenFile={vi.fn()} />
      </I18nProvider>,
    );
    const { container } = view;
    const switchTo = async (thread: string, shown: string) => {
      view.rerender(
        <I18nProvider language="en">
          <FileExplorerPane threadId={thread} call={call} onOpenFile={vi.fn()} />
        </I18nProvider>,
      );
      await waitFor(() =>
        expect(container.querySelector(`[data-fs-path="${shown}"]`)).not.toBeNull(),
      );
    };

    // 1) t1：拖出冲突弹窗。
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    const layout = layoutTree(container);
    dragTo(layout, "a.txt", layout.pointOn("docs"));
    expect(await screen.findByRole("dialog")).toBeTruthy();

    // 切到 t2：弹窗必须立刻关闭，不能把「覆盖」提交到新线程。
    await switchTo("t2", "b.txt");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(container.querySelector('[data-fs-path="a.txt"]')).toBeNull();

    // 2) t2：拖出错误横幅，再起一次未松手的拖拽。
    const t2Layout = layoutTree(container);
    dragTo(t2Layout, "b.txt", t2Layout.pointOn("sub"));
    expect(await screen.findByText("permission denied")).toBeTruthy();

    const dragLayout = layoutTree(container);
    beginDrag(dragLayout, "b.txt", dragLayout.pointOn("sub"));
    expect(container.querySelector("[data-fs-drag-ghost]")).not.toBeNull();
    expect(container.querySelector("[data-fs-drop-target]")).not.toBeNull();

    // 切到 t3：横幅与拖拽态（ghost、高亮、select-none）一并清掉。
    await switchTo("t3", "c.txt");
    await waitFor(() => expect(screen.queryByText("permission denied")).toBeNull());
    expect(container.querySelector("[data-fs-drag-ghost]")).toBeNull();
    expect(container.querySelector("[data-fs-drop-target]")).toBeNull();
    expect(
      container.querySelector("[data-fs-tree-surface]")?.classList.contains("select-none"),
    ).toBe(false);
    // 旧拖拽的 pointerup 不再触发任何 move。
    dropDrag();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(t2.callsOf("thread/fs/move")).toHaveLength(1);
  });

  it("discards a move that resolves after threadId changes instead of mutating the new thread's tree", async () => {
    const releaseMove: Array<() => void> = [];
    const t2 = makeDndBackend({ "": [entry("other.txt", false)] });
    const onEntryMoved = vi.fn();
    const call: RpcCall = async <T,>(method: string, params: unknown): Promise<T> => {
      const record = params as Record<string, unknown>;
      const thread = String(record.threadId ?? "");
      if (method === "thread/fs/move") {
        await new Promise<void>((resolve) => releaseMove.push(resolve));
        return { fromPath: "a.txt", toPath: "docs/a.txt", moved: true } as unknown as T;
      }
      if (thread === "t2") return t2.call(method, params);
      if (method === "thread/fs/list") {
        const path = String(record.path ?? "");
        const items =
          path === "" ? [entry("a.txt", false), entry("docs", true)] : [];
        return listResult("/t1", path, items) as unknown as T;
      }
      throw new Error(`unexpected method ${method}`);
    };

    const view = render(
      <I18nProvider language="en">
        <FileExplorerPane threadId="t1" call={call} onOpenFile={vi.fn()} onEntryMoved={onEntryMoved} />
      </I18nProvider>,
    );
    const { container } = view;
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    const layout = layoutTree(container);
    dragTo(layout, "a.txt", layout.pointOn("docs"));
    await waitFor(() => expect(releaseMove).toHaveLength(1));

    // 移动还在途时切线程。
    view.rerender(
      <I18nProvider language="en">
        <FileExplorerPane threadId="t2" call={call} onOpenFile={vi.fn()} onEntryMoved={onEntryMoved} />
      </I18nProvider>,
    );
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="other.txt"]')).not.toBeNull(),
    );
    const t2CallsBefore = t2.calls.length;

    releaseMove.shift()?.();
    await new Promise((resolve) => setTimeout(resolve, 20));

    // 结果属于旧线程：不通知上层、不改新线程的树、不触发 t2 的列表刷新。
    expect(onEntryMoved).not.toHaveBeenCalled();
    expect(container.querySelector('[data-fs-path="other.txt"]')).not.toBeNull();
    expect(container.querySelector('[data-fs-path="docs/a.txt"]')).toBeNull();
    expect(container.querySelector('[data-fs-path="docs"]')).toBeNull();
    expect(t2.calls.length).toBe(t2CallsBefore);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(container.querySelector("[data-fs-action-error]")).toBeNull();
  });

  it("does not open a conflict modal from a move/import that fails after threadId changes", async () => {
    const release: Array<() => void> = [];
    const t2 = makeDndBackend({ "": [entry("other.txt", false)] });
    const call: RpcCall = async <T,>(method: string, params: unknown): Promise<T> => {
      const record = params as Record<string, unknown>;
      if (method === "thread/fs/move" || method === "thread/fs/importExternal") {
        await new Promise<void>((resolve) => release.push(resolve));
        throw {
          code: -32602,
          message: "already exists",
          data: { code: "already_exists", targetPath: "docs/a.txt", conflicts: ["docs/a.txt"] },
        };
      }
      if (String(record.threadId ?? "") === "t2") return t2.call(method, params);
      const path = String(record.path ?? "");
      const items = path === "" ? [entry("a.txt", false), entry("docs", true)] : [];
      return listResult("/t1", path, items) as unknown as T;
    };

    const view = render(
      <I18nProvider language="en">
        <DragDropProvider subscribe={async () => () => {}} isRemote={false}>
          <FileExplorerPane threadId="t1" call={call} onOpenFile={vi.fn()} />
        </DragDropProvider>
      </I18nProvider>,
    );
    const { container } = view;
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    const layout = layoutTree(container);
    dragTo(layout, "a.txt", layout.pointOn("docs"));
    await waitFor(() => expect(release).toHaveLength(1));

    view.rerender(
      <I18nProvider language="en">
        <DragDropProvider subscribe={async () => () => {}} isRemote={false}>
          <FileExplorerPane threadId="t2" call={call} onOpenFile={vi.fn()} />
        </DragDropProvider>
      </I18nProvider>,
    );
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="other.txt"]')).not.toBeNull(),
    );

    release.shift()?.();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(container.querySelector("[data-fs-action-error]")).toBeNull();
  });

  it("forces a post-move reload even when a 600ms auto-expand list is still in flight for the target dir", async () => {
    const staleList: Array<() => void> = [];
    const dirs: Record<string, ThreadFsEntry[]> = {
      "": [entry("a.txt", false), entry("docs", true)],
      docs: [],
    };
    const listPaths: string[] = [];
    const call: RpcCall = async <T,>(method: string, params: unknown): Promise<T> => {
      const record = params as Record<string, unknown>;
      const path = String(record.path ?? "");
      if (method === "thread/fs/list") {
        listPaths.push(path);
        if (path === "docs" && staleList.length === 0) {
          // 第一次列 docs 故意挂起：模拟自动展开的懒加载尚未返回。
          await new Promise<void>((resolve) => staleList.push(resolve));
        }
        return listResult("/r", path, dirs[path] ?? []) as unknown as T;
      }
      if (method === "thread/fs/move") {
        applyMoveToDirs(dirs, "a.txt", "docs/a.txt");
        return { fromPath: "a.txt", toPath: "docs/a.txt", moved: true } as unknown as T;
      }
      throw new Error(`unexpected method ${method}`);
    };

    const { container } = renderPane(call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    fireEvent.click(rowByPath(container, "docs"));
    await waitFor(() => expect(staleList).toHaveLength(1));

    const layout = layoutTree(container);
    dragTo(layout, "a.txt", layout.pointOn("docs"));

    // 强制重拉 docs：服务端此时已有搬入项，树必须立刻反映，而不是等旧请求。
    await waitFor(() =>
      expect(container.querySelector('[data-fs-path="docs/a.txt"]')).not.toBeNull(),
    );
    expect(listPaths.filter((p) => p === "docs")).toHaveLength(2);

    // 旧的挂起请求最后才回来（里面的列表是过期的空目录）：必须被丢弃。
    staleList.shift()?.();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(container.querySelector('[data-fs-path="docs/a.txt"]')).not.toBeNull();
  });

  it("deletes a file via the right-click menu after confirmation and reloads its parent", async () => {
    const backend = makeDndBackend({ "": [entry("a.txt", false), entry("docs", true)], docs: [] });
    const onEntryDeleted = vi.fn();
    const { container } = renderPane(backend.call, { onEntryDeleted });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    fireEvent.contextMenu(rowByPath(container, "a.txt"), { clientX: 40, clientY: 100 });
    const menu = await screen.findByRole("menu");
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Delete" }));

    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByText('Permanently delete file "a.txt"? This cannot be undone.'),
    ).toBeTruthy();
    expect(backend.callsOf("thread/fs/delete")).toHaveLength(0);
    // 破坏性确认默认焦点在「取消」：连按 Enter 不会误触永久删除。
    await waitFor(() =>
      expect(document.activeElement).toBe(within(dialog).getByRole("button", { name: "Cancel" })),
    );

    fireEvent.click(within(dialog).getByRole("button", { name: "Delete Permanently" }));

    await waitFor(() => expect(onEntryDeleted).toHaveBeenCalledWith("a.txt", false));
    expect(backend.callsOf("thread/fs/delete")).toHaveLength(1);
    expect(backend.callsOf("thread/fs/delete")[0].params).toMatchObject({
      threadId: "thread-1",
      path: "a.txt",
    });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    // 父目录（根）重拉过，并且被删的文件从树上消失。
    await waitFor(() =>
      expect(backend.callsOf("thread/fs/list").filter((c) => c.params.path === "")).toHaveLength(2),
    );
    await waitFor(() => expect(container.querySelector('[data-fs-path="a.txt"]')).toBeNull());
  });

  it("deletes a directory via the right-click menu with a recursive-delete warning", async () => {
    const backend = makeDndBackend({
      "": [entry("a.txt", false), entry("src", true)],
      src: [entry("src/main.ts", false)],
    });
    const onEntryDeleted = vi.fn();
    const { container } = renderPane(backend.call, { onEntryDeleted });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    fireEvent.contextMenu(rowByPath(container, "src"), { clientX: 40, clientY: 120 });
    const menu = await screen.findByRole("menu");
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Delete" }));

    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByText(
        'Permanently delete folder "src" and all its contents? This cannot be undone.',
      ),
    ).toBeTruthy();

    fireEvent.click(within(dialog).getByRole("button", { name: "Delete Permanently" }));
    await waitFor(() => expect(onEntryDeleted).toHaveBeenCalledWith("src", true));
    expect(backend.callsOf("thread/fs/delete")[0].params).toMatchObject({
      threadId: "thread-1",
      path: "src",
    });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("shows a dismissible action-error banner when thread/fs/delete fails", async () => {
    const backend = makeDndBackend(
      { "": [entry("a.txt", false)] },
      { deleteError: () => ({ code: -32603, message: "delete boom" }) },
    );
    const onEntryDeleted = vi.fn();
    const { container } = renderPane(backend.call, { onEntryDeleted });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(1));

    fireEvent.contextMenu(rowByPath(container, "a.txt"), { clientX: 40, clientY: 100 });
    fireEvent.click(within(await screen.findByRole("menu")).getByRole("menuitem", { name: "Delete" }));
    fireEvent.click(
      within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete Permanently" }),
    );

    const banner = await waitFor(() => {
      const found = container.querySelector<HTMLElement>('[data-fs-action-error="true"]');
      if (found === null) throw new Error("action error banner not rendered");
      return found;
    });
    expect(banner.textContent).toContain("delete boom");
    expect(onEntryDeleted).not.toHaveBeenCalled();

    fireEvent.click(within(banner).getByRole("button"));
    await waitFor(() =>
      expect(container.querySelector('[data-fs-action-error="true"]')).toBeNull(),
    );
    // 删除失败不应把行从树上抹掉。
    expect(container.querySelector('[data-fs-path="a.txt"]')).not.toBeNull();
  });

  it("clears stale delete state when Refresh runs while a delete is still in flight", async () => {
    const gates: Array<() => void> = [];
    let deferred = false;
    const backend = makeDndBackend(
      { "": [entry("a.txt", false), entry("b.txt", false)] },
      {
        deferDelete: () => {
          if (deferred) return null;
          deferred = true;
          return new Promise<void>((resolve) => gates.push(resolve));
        },
      },
    );
    const onEntryDeleted = vi.fn();
    const { container } = renderPane(backend.call, { onEntryDeleted });
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    // 发一轮在途删除（挂起），随即按「刷新」作废这一轮的界面状态。
    fireEvent.contextMenu(rowByPath(container, "a.txt"), { clientX: 40, clientY: 100 });
    fireEvent.click(within(await screen.findByRole("menu")).getByRole("menuitem", { name: "Delete" }));
    fireEvent.click(
      within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete Permanently" }),
    );
    await waitFor(() => expect(backend.callsOf("thread/fs/delete")).toHaveLength(1));

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // 旧请求随后才回来：结果被丢弃，且不得把「删除中」旗标 / 弹窗留在前台。
    gates.shift()?.();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onEntryDeleted).not.toHaveBeenCalled();

    // 后续删除必须还能发起：确认按钮不能被 `disabled={deleting}` 永久锁死。
    fireEvent.contextMenu(rowByPath(container, "b.txt"), { clientX: 40, clientY: 100 });
    fireEvent.click(within(await screen.findByRole("menu")).getByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog");
    const confirm = within(dialog).getByRole("button", { name: "Delete Permanently" });
    expect(confirm.hasAttribute("disabled")).toBe(false);
    fireEvent.click(confirm);
    await waitFor(() => expect(onEntryDeleted).toHaveBeenCalledWith("b.txt", false));
  });

  it("drags a file onto the main-session drop target and hands it to onDropToMainSession", async () => {
    const backend = makeDndBackend({
      "": [entry("a.txt", false), entry("docs", true)],
      docs: [],
    });
    const mainRef = createRef<HTMLDivElement>();
    const onMainSessionDragOverChange = vi.fn();
    const onDropToMainSession = vi.fn();
    const view = render(
      <I18nProvider language="en">
        <div>
          <FileExplorerPane
            threadId="thread-1"
            call={backend.call}
            onOpenFile={vi.fn()}
            mainDropTargetRef={mainRef}
            onMainSessionDragOverChange={onMainSessionDragOverChange}
            onDropToMainSession={onDropToMainSession}
          />
          <div ref={mainRef} data-test-main-drop="true" />
        </div>
      </I18nProvider>,
    );
    const { container } = view;
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));
    const mainEl = container.querySelector<HTMLElement>('[data-test-main-drop="true"]');
    if (mainEl === null) throw new Error("main drop target not rendered");
    mainEl.getBoundingClientRect = () => rectOf(800, 80, 400, 300);

    const layout = layoutTree(container);
    beginDrag(layout, "a.txt", { x: 900, y: 120 });

    expect(onMainSessionDragOverChange).toHaveBeenLastCalledWith(true);
    const ghost = container.querySelector<HTMLElement>('[data-fs-drag-ghost="true"]');
    expect(ghost).not.toBeNull();
    expect(ghost?.textContent).toContain("Attach to chat");
    expect(container.querySelector("[data-fs-drop-target]")).toBeNull();

    dropDrag();

    await waitFor(() =>
      expect(onDropToMainSession).toHaveBeenCalledWith(
        expect.objectContaining({ path: "a.txt", isDir: false }),
        "/Users/me/project",
      ),
    );
    expect(onMainSessionDragOverChange).toHaveBeenLastCalledWith(false);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(backend.callsOf("thread/fs/move")).toHaveLength(0);
    expect(container.querySelector('[data-fs-drag-ghost="true"]')).toBeNull();
  });

  it("cancels a drag over the main-session target on Escape without dropping", async () => {
    const backend = makeDndBackend({ "": [entry("a.txt", false)], docs: [] });
    const mainRef = createRef<HTMLDivElement>();
    const onMainSessionDragOverChange = vi.fn();
    const onDropToMainSession = vi.fn();
    const { container } = render(
      <I18nProvider language="en">
        <div>
          <FileExplorerPane
            threadId="thread-1"
            call={backend.call}
            onOpenFile={vi.fn()}
            mainDropTargetRef={mainRef}
            onMainSessionDragOverChange={onMainSessionDragOverChange}
            onDropToMainSession={onDropToMainSession}
          />
          <div ref={mainRef} data-test-main-drop="true" />
        </div>
      </I18nProvider>,
    );
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(1));
    const mainEl = container.querySelector<HTMLElement>('[data-test-main-drop="true"]');
    if (mainEl === null) throw new Error("main drop target not rendered");
    mainEl.getBoundingClientRect = () => rectOf(800, 80, 400, 300);

    const layout = layoutTree(container);
    beginDrag(layout, "a.txt", { x: 900, y: 120 });
    expect(onMainSessionDragOverChange).toHaveBeenLastCalledWith(true);

    fireEvent.keyDown(window, { key: "Escape" });

    expect(onMainSessionDragOverChange).toHaveBeenLastCalledWith(false);
    expect(container.querySelector('[data-fs-drag-ghost="true"]')).toBeNull();

    dropDrag();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(onDropToMainSession).not.toHaveBeenCalled();
    expect(backend.callsOf("thread/fs/move")).toHaveLength(0);
  });
});

// ---- 拖放测试脚手架 --------------------------------------------------------

function nameOf(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1);
}

interface MoveParams {
  threadId: string;
  sourcePath: string;
  targetDir: string;
  overwrite: boolean;
}

/**
 * 假的 `thread/fs/*` 后端：在 `makeBackend` 之上接管 `move` / `importExternal`，
 * 并真的改动内存里的目录表，后续 `list` 才能反映搬动结果（否则「重拉受影响
 * 目录」无从验证）。`moveError` / `importError` 返回非 null 时以该值拒绝本次调用。
 */
function makeDndBackend(
  dirs: Record<string, ThreadFsEntry[]>,
  options: {
    root?: string;
    moveError?: (params: MoveParams) => unknown | null;
    importError?: (params: Record<string, unknown>) => unknown | null;
    deleteError?: (params: Record<string, unknown>) => unknown | null;
    /** 返回非 null 时，`thread/fs/delete` 先挂起，直到调用该 resolve 回调才返回。 */
    deferDelete?: (params: Record<string, unknown>) => Promise<void> | null;
  } = {},
) {
  const root = options.root ?? "/Users/me/project";
  const calls: CallLog[] = [];
  const call: RpcCall = async <T,>(method: string, params: unknown): Promise<T> => {
    const record = params as Record<string, unknown>;
    calls.push({ method, params: record });
    if (method === "thread/fs/list") {
      const path = typeof record.path === "string" ? record.path : "";
      return listResult(root, path, dirs[path] ?? []) as unknown as T;
    }
    if (method === "thread/fs/move") {
      const req = record as unknown as MoveParams;
      const rejection = options.moveError?.(req) ?? null;
      if (rejection !== null) throw rejection;
      const moved = dirs[parentDir(req.sourcePath)]?.some((e) => e.path === req.sourcePath) ?? false;
      const toPath =
        req.targetDir === "" ? nameOf(req.sourcePath) : `${req.targetDir}/${nameOf(req.sourcePath)}`;
      applyMoveToDirs(dirs, req.sourcePath, toPath);
      return { fromPath: req.sourcePath, toPath, moved } as unknown as T;
    }
    if (method === "thread/fs/importExternal") {
      const rejection = options.importError?.(record) ?? null;
      if (rejection !== null) throw rejection;
      const targetDir = String(record.targetDir ?? "");
      const sourcePaths = (record.sourcePaths as string[] | undefined) ?? [];
      const importedPaths: string[] = [];
      for (const absolute of sourcePaths) {
        const name = nameOf(absolute);
        const path = targetDir === "" ? name : `${targetDir}/${name}`;
        dirs[targetDir] = [
          ...(dirs[targetDir] ?? []).filter((e) => e.path !== path),
          { name, path, isDir: false, size: 2048, modifiedMs: null },
        ];
        importedPaths.push(path);
      }
      return { importedPaths, skippedPaths: [] } as unknown as T;
    }
    if (method === "thread/fs/delete") {
      const rejection = options.deleteError?.(record) ?? null;
      if (rejection !== null) throw rejection;
      const gate = options.deferDelete?.(record) ?? null;
      if (gate !== null) await gate;
      const path = String(record.path ?? "");
      const parent = parentDir(path);
      const victim = (dirs[parent] ?? []).find((e) => e.path === path);
      const isDir = victim?.isDir ?? false;
      dirs[parent] = (dirs[parent] ?? []).filter((e) => e.path !== path);
      if (isDir) {
        for (const key of Object.keys(dirs)) {
          if (key === path || key.startsWith(`${path}/`)) delete dirs[key];
        }
      }
      return { deleted: true, path, isDir } as unknown as T;
    }
    throw new Error(`unexpected method ${method}`);
  };
  return {
    call,
    calls,
    callsOf: (method: string): CallLog[] => calls.filter((c) => c.method === method),
  };
}

/** 把一次移动落到假目录表里（覆盖同名项；目录移动时后代一并改前缀）。 */
function applyMoveToDirs(
  dirs: Record<string, ThreadFsEntry[]>,
  sourcePath: string,
  toPath: string,
): void {
  const fromDir = parentDir(sourcePath);
  const toDir = parentDir(toPath);
  const fromList = dirs[fromDir] ?? [];
  const moved = fromList.find((e) => e.path === sourcePath);
  dirs[fromDir] = fromList.filter((e) => e.path !== sourcePath);
  if (moved === undefined) return;
  dirs[toDir] = [
    ...(dirs[toDir] ?? []).filter((e) => e.path !== toPath),
    { ...moved, name: nameOf(toPath), path: toPath },
  ];
  if (!moved.isDir) return;
  for (const key of Object.keys(dirs)) {
    if (key !== sourcePath && !key.startsWith(`${sourcePath}/`)) continue;
    const mappedKey = `${toPath}${key.slice(sourcePath.length)}`;
    if (mappedKey === key) continue;
    dirs[mappedKey] = (dirs[key] ?? []).map((item) => {
      const mappedPath = `${toPath}${item.path.slice(sourcePath.length)}`;
      return { ...item, name: nameOf(mappedPath), path: mappedPath };
    });
    delete dirs[key];
  }
}

const ROW_HEIGHT = 24;
const TREE_LEFT = 12;
const TREE_TOP = 80;
const TREE_WIDTH = 260;

function rectOf(left: number, top: number, width: number, height: number): DOMRect {
  return {
    left,
    top,
    right: left + width,
    bottom: top + height,
    width,
    height,
    x: left,
    y: top,
    toJSON: () => ({}),
  } as DOMRect;
}

interface TreeLayout {
  /** 按 `data-fs-path` 定位行按钮。 */
  row: (path: string) => HTMLElement;
  /** 行中心点（内部拖拽的悬停/落点坐标）。 */
  pointOn: (path: string) => { x: number; y: number };
  /** 树内空白处：不属于任何行，落点是根目录。 */
  emptyPoint: { x: number; y: number };
}

/**
 * 给树容器与每个行按钮铺上合成矩形。
 *
 * jsdom 的 `getBoundingClientRect` 恒为 0，命中检测（无论 `elementsFromPoint`
 * 还是矩形回退扫描）都无从谈起；这里按 DOM 顺序把行自上而下堆叠，并在末尾
 * 留出一行高的空白供「落到根」使用。
 */
function layoutTree(container: HTMLElement): TreeLayout {
  const surface = container.querySelector<HTMLElement>("[data-fs-tree-surface]");
  if (surface === null) throw new Error("tree surface is not rendered");
  const rows = Array.from(container.querySelectorAll<HTMLElement>("[data-fs-path]"));
  surface.getBoundingClientRect = () =>
    rectOf(TREE_LEFT, TREE_TOP, TREE_WIDTH, (rows.length + 1) * ROW_HEIGHT);
  rows.forEach((rowEl, index) => {
    rowEl.getBoundingClientRect = () =>
      rectOf(TREE_LEFT, TREE_TOP + index * ROW_HEIGHT, TREE_WIDTH, ROW_HEIGHT);
  });
  const row = (path: string): HTMLElement => {
    const found = container.querySelector<HTMLElement>(`[data-fs-path="${path}"]`);
    if (found === null) throw new Error(`row ${path} not rendered`);
    return found;
  };
  return {
    row,
    pointOn: (path) => {
      const rect = row(path).getBoundingClientRect();
      return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
    },
    emptyPoint: {
      x: TREE_LEFT + TREE_WIDTH / 2,
      y: TREE_TOP + rows.length * ROW_HEIGHT + ROW_HEIGHT / 2,
    },
  };
}

/** 按下起手行并把指针移到 `target`（越过 4px 阈值，不松手）。 */
function beginDrag(
  layout: TreeLayout,
  sourcePath: string,
  target: { x: number; y: number },
): void {
  const start = layout.pointOn(sourcePath);
  fireEvent.pointerDown(layout.row(sourcePath), {
    clientX: start.x,
    clientY: start.y,
    button: 0,
    pointerId: 1,
  });
  fireEvent.pointerMove(window, { clientX: target.x, clientY: target.y, pointerId: 1 });
}

function dropDrag(): void {
  fireEvent.pointerUp(window, { pointerId: 1 });
}

/** 一次完整的内部拖拽手势：按下 → 移到落点 → 松手。 */
function dragTo(
  layout: TreeLayout,
  sourcePath: string,
  target: { x: number; y: number },
): void {
  beginDrag(layout, sourcePath, target);
  dropDrag();
}

/** 把面板包进 `DragDropProvider`，返回一个可直接派发窗口拖放事件的口子。 */
function renderWithDragDrop(
  call: RpcCall,
  overrides: { onEntryMoved?: (fromPath: string, toPath: string) => void; active?: boolean } = {},
) {
  const handlers: Array<(event: DragDropPayload) => void> = [];
  const subscribe: DragDropSubscribe = async (handler) => {
    handlers.push(handler);
    return () => {};
  };
  const view = render(
    <I18nProvider language="en">
      <DragDropProvider subscribe={subscribe} isRemote={false}>
        <FileExplorerPane
          threadId="thread-1"
          call={call}
          onOpenFile={vi.fn()}
          onEntryMoved={overrides.onEntryMoved}
          active={overrides.active}
        />
      </DragDropProvider>
    </I18nProvider>,
  );
  const fireDrop = (event: DragDropPayload): void => {
    if (handlers.length === 0) throw new Error("drag-drop handler not subscribed");
    for (const handler of handlers) handler(event);
  };
  return { ...view, fireDrop };
}

function rowByPath(container: HTMLElement, path: string): HTMLElement {
  const found = container.querySelector<HTMLElement>(`[data-fs-path="${path}"]`);
  if (found === null) throw new Error(`row ${path} not rendered`);
  return found;
}
