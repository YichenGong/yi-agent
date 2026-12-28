/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { FileExplorerPane } from "./FileExplorerPane";
import { I18nProvider, setActiveLocale } from "../../lib/i18n";
import type { RpcCall } from "../../lib/rpcCall";
import type { ThreadFsEntry, ThreadFsListResult } from "../../lib/protocol";

afterEach(() => {
  cleanup();
  setActiveLocale("zh-CN");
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
  overrides: Partial<{ threadId: string; onOpenFile: (path: string) => void }> = {},
) {
  const onOpenFile = overrides.onOpenFile ?? vi.fn();
  const view = render(
    <I18nProvider language="en">
      <FileExplorerPane
        threadId={overrides.threadId ?? "thread-1"}
        call={call}
        onOpenFile={onOpenFile}
      />
    </I18nProvider>,
  );
  return { onOpenFile, container: view.container };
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
  it("lists the workspace root with path '' and includeHidden false, folders before files", async () => {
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
    expect(calls[0].params).toMatchObject({ threadId: "thread-1", path: "", includeHidden: false });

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

  it("refetches with includeHidden true when the hidden toggle is pressed", async () => {
    const { call, calls } = makeBackend({
      "": [entry("src", true), entry("README.md", false)],
    });
    const { container } = renderPane(call);
    await waitFor(() => expect(container.querySelectorAll("[data-fs-path]")).toHaveLength(2));

    const toggle = screen.getByRole("button", { name: "Show hidden files" });
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(toggle);

    await waitFor(() => expect(calls).toHaveLength(2));
    expect(calls[1].params).toMatchObject({ path: "", includeHidden: true });
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
  });

  it("reloads from the server when Refresh is pressed", async () => {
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
});
