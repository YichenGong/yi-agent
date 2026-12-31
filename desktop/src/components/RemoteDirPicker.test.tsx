/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import {
  RemoteDirPicker,
  type RemoteDirClient,
  type RemoteDirListing,
} from "./RemoteDirPicker";

afterEach(cleanup);

/** 造一份 `fs/listDir` 回应（形状见 `CONTRACTS.md`）。 */
function listing(
  path: string,
  parent: string | null,
  entries: Array<[string, boolean]>,
): RemoteDirListing {
  return {
    path,
    parent,
    // 目录在前、名字序，与契约里服务端的排序一致：组件不再自己排。
    entries: entries
      .slice()
      .sort((a, b) => (a[1] === b[1] ? 0 : a[1] ? -1 : 1))
      .map(([name, isDir]) => ({ name, path: `${path}/${name}`, isDir })),
  };
}

const HOME = listing("/home/dev", null, [
  ["projects", true],
  ["notes.md", false],
]);

type ListDirParams = { path?: string; includeHidden?: boolean } | undefined;
type CreateDirParams = { parent: string; name: string };

interface FakeOptions {
  tree?: Record<string, RemoteDirListing>;
  home?: RemoteDirListing;
  listDir?: (params: ListDirParams) => Promise<RemoteDirListing> | RemoteDirListing;
  createDir?: (params: CreateDirParams) => Promise<unknown> | unknown;
}

/**
 * 一棵可按 path 派发的假客户端，同时支持 `fs/listDir` 与 `fs/createDir`。
 *
 * 返回类型断言成 `RemoteDirClient["request"]`：组件接缝是泛型方法，而 `vi.fn`
 * 抽出的是具体签名，两者互不赋值。断言只影响类型，`mock` 记录照旧。
 */
function makeClient(opts: FakeOptions = {}) {
  const home = opts.home ?? HOME;
  const request = vi.fn(async (method: string, params?: unknown) => {
    if (method === "fs/listDir") {
      const p = params as ListDirParams;
      if (opts.listDir) return await opts.listDir(p);
      const path = p?.path;
      if (typeof path !== "string" || path === "") return home;
      const hit = opts.tree?.[path] ?? (path === home.path ? home : undefined);
      if (!hit) throw new Error(`no such directory: ${path}`);
      return hit;
    }
    if (method === "fs/createDir") {
      const p = params as CreateDirParams;
      if (opts.createDir) return await opts.createDir(p);
      return { name: p.name, path: `${p.parent}/${p.name}`, isDir: true };
    }
    throw new Error(`unexpected ${method}`);
  });
  return {
    client: { request } as unknown as RemoteDirClient,
    request,
  };
}

function renderPicker(
  client: RemoteDirClient | null,
  overrides: Partial<{
    onSelect: (p: string) => Promise<void>;
    onClose: () => void;
  }> = {},
) {
  const onSelect = overrides.onSelect ?? vi.fn(async () => {});
  const onClose = overrides.onClose ?? vi.fn();
  render(
    <RemoteDirPicker
      open
      serverLabel="dev-box"
      client={client}
      onSelect={onSelect}
      onClose={onClose}
    />,
  );
  return { onSelect, onClose };
}

function row(name: string): HTMLElement {
  return screen.getByRole("treeitem", { name });
}

describe("RemoteDirPicker", () => {
  it("loads $HOME as the tree root, hides files, and selects the root by default", async () => {
    const { client, request } = makeClient();
    const { onSelect, onClose } = renderPicker(client);

    // 省略 path => $HOME（契约）。
    expect(request).toHaveBeenCalledWith("fs/listDir", { includeHidden: false });

    const projects = await screen.findByRole("treeitem", { name: "projects" });
    expect(projects.getAttribute("aria-expanded")).toBe("false");
    expect(projects.getAttribute("aria-selected")).toBe("false");
    expect(screen.getByRole("tree")).toBeTruthy();
    expect(screen.queryByText("notes.md")).toBeNull();
    expect((screen.getByLabelText("路径") as HTMLInputElement).value).toBe("/home/dev");
    expect(screen.getByText("/home/dev")).toBeTruthy();

    // 根目录默认选中：直接点「选择」即可确认。
    fireEvent.click(screen.getByRole("button", { name: "选择此目录" }));
    await waitFor(() => expect(onSelect).toHaveBeenCalledWith("/home/dev"));
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  it("expands lazily from the chevron and collapses without re-fetching", async () => {
    const tree: Record<string, RemoteDirListing> = {
      "/home/dev/projects": listing("/home/dev/projects", "/home/dev", [
        ["demo", true],
        ["readme.md", false],
      ]),
    };
    const { client, request } = makeClient({ tree });
    renderPicker(client);

    await screen.findByRole("treeitem", { name: "projects" });
    const callsBefore = request.mock.calls.length;

    fireEvent.click(screen.getByRole("button", { name: "展开 projects" }));

    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/home/dev/projects",
        includeHidden: false,
      }),
    );
    expect(await screen.findByRole("treeitem", { name: "demo" })).toBeTruthy();
    expect(screen.queryByText("readme.md")).toBeNull();
    expect(row("projects").getAttribute("aria-expanded")).toBe("true");
    const callsAfterExpand = request.mock.calls.length;
    expect(callsAfterExpand).toBe(callsBefore + 1);

    fireEvent.click(screen.getByRole("button", { name: "折叠 projects" }));

    expect(row("projects").getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("treeitem", { name: "demo" })).toBeNull();
    expect(request.mock.calls.length).toBe(callsAfterExpand);
  });

  it("shows a faded empty hint when an expanded folder has no subfolders", async () => {
    const tree: Record<string, RemoteDirListing> = {
      "/home/dev/projects": listing("/home/dev/projects", "/home/dev", [
        ["readme.md", false],
      ]),
    };
    const { client } = makeClient({ tree });
    renderPicker(client);

    await screen.findByRole("treeitem", { name: "projects" });
    fireEvent.click(screen.getByRole("button", { name: "展开 projects" }));

    expect(await screen.findByText("空目录")).toBeTruthy();
  });

  it("selects a row with a single click and submits it directly from Select", async () => {
    const tree: Record<string, RemoteDirListing> = {
      "/home/dev/projects": listing("/home/dev/projects", "/home/dev", [
        ["demo", true],
      ]),
    };
    const { client, request } = makeClient({ tree });
    const { onSelect } = renderPicker(client);

    await screen.findByRole("treeitem", { name: "projects" });
    fireEvent.click(row("projects"));

    expect(row("projects").getAttribute("aria-selected")).toBe("true");

    fireEvent.click(screen.getByRole("button", { name: "选择此目录" }));
    await waitFor(() => expect(onSelect).toHaveBeenCalledWith("/home/dev/projects"));
    // 单击只是选中，不应顺带列出该目录（无需双击进入）。
    expect(request).not.toHaveBeenCalledWith(
      "fs/listDir",
      expect.objectContaining({ path: "/home/dev/projects" }),
    );
  });

  it("toggles expand/collapse on double click", async () => {
    const tree: Record<string, RemoteDirListing> = {
      "/home/dev/projects": listing("/home/dev/projects", "/home/dev", [
        ["demo", true],
      ]),
    };
    const { client, request } = makeClient({ tree });
    renderPicker(client);

    await screen.findByRole("treeitem", { name: "projects" });
    fireEvent.doubleClick(row("projects"));

    expect(await screen.findByRole("treeitem", { name: "demo" })).toBeTruthy();
    expect(row("projects").getAttribute("aria-expanded")).toBe("true");
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/home/dev/projects",
        includeHidden: false,
      }),
    );

    const calls = request.mock.calls.length;
    fireEvent.doubleClick(row("projects"));
    expect(screen.queryByRole("treeitem", { name: "demo" })).toBeNull();
    expect(row("projects").getAttribute("aria-expanded")).toBe("false");
    expect(request.mock.calls.length).toBe(calls);
  });

  it("re-roots on path Enter (including ~ and empty)", async () => {
    const tree: Record<string, RemoteDirListing> = {
      "/srv/app": listing("/srv/app", "/srv", [["src", true]]),
    };
    const { client, request } = makeClient({ tree });
    renderPicker(client);
    await screen.findByRole("treeitem", { name: "projects" });

    const input = screen.getByLabelText("路径") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "/srv/app" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/srv/app",
        includeHidden: false,
      }),
    );
    expect(await screen.findByRole("treeitem", { name: "src" })).toBeTruthy();
    expect(screen.queryByRole("treeitem", { name: "projects" })).toBeNull();
    expect(input.value).toBe("/srv/app");

    // `~` = $HOME（契约）。
    fireEvent.change(input, { target: { value: "~" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(request).toHaveBeenLastCalledWith("fs/listDir", { includeHidden: false }),
    );
    expect(await screen.findByRole("treeitem", { name: "projects" })).toBeTruthy();
    expect(input.value).toBe("/home/dev");

    // 空串同样回 $HOME。
    const beforeEmpty = request.mock.calls.length;
    fireEvent.change(input, { target: { value: "" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(request.mock.calls.length).toBeGreaterThan(beforeEmpty));
    await waitFor(() => expect(input.value).toBe("/home/dev"));
  });

  it("goes up to the root parent", async () => {
    const homeWithParent = listing("/home/dev", "/home", [["projects", true]]);
    const tree: Record<string, RemoteDirListing> = {
      "/home": listing("/home", "/", [["dev", true]]),
      "/": listing("/", null, []),
    };
    const { client, request } = makeClient({ tree, home: homeWithParent });
    renderPicker(client);

    await screen.findByRole("treeitem", { name: "projects" });
    const up = screen.getByRole("button", { name: "返回上级" }) as HTMLButtonElement;
    expect(up.disabled).toBe(false);

    fireEvent.click(up);
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/home",
        includeHidden: false,
      }),
    );
    expect(await screen.findByRole("treeitem", { name: "dev" })).toBeTruthy();
    expect((screen.getByLabelText("路径") as HTMLInputElement).value).toBe("/home");

    fireEvent.click(up);
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/",
        includeHidden: false,
      }),
    );
    // 根没有上级：按钮禁用。
    await waitFor(() =>
      expect((screen.getByRole("button", { name: "返回上级" }) as HTMLButtonElement).disabled).toBe(
        true,
      ),
    );
  });

  it("reloads root and expanded dirs with includeHidden while preserving expansion", async () => {
    const tree: Record<string, RemoteDirListing> = {
      "/home/dev/projects": listing("/home/dev/projects", "/home/dev", [
        ["demo", true],
      ]),
    };
    const { client, request } = makeClient({ tree });
    renderPicker(client);

    await screen.findByRole("treeitem", { name: "projects" });
    fireEvent.click(screen.getByRole("button", { name: "展开 projects" }));
    await screen.findByRole("treeitem", { name: "demo" });

    fireEvent.click(screen.getByLabelText("显示隐藏项"));

    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/home/dev",
        includeHidden: true,
      }),
    );
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/home/dev/projects",
        includeHidden: true,
      }),
    );
    expect(row("projects").getAttribute("aria-expanded")).toBe("true");
    expect(row("demo")).toBeTruthy();
    expect((screen.getByLabelText("显示隐藏项") as HTMLInputElement).checked).toBe(true);
  });

  it("re-fetches a collapsed folder with includeHidden after toggling Show hidden", async () => {
    const request = vi.fn(async (method: string, params?: unknown) => {
      if (method !== "fs/listDir") throw new Error(`unexpected ${method}`);
      const p = params as ListDirParams;
      if (p?.path === "/home/dev/projects") {
        return listing(
          "/home/dev/projects",
          "/home/dev",
          p.includeHidden
            ? [
                ["demo", true],
                [".hidden", true],
              ]
            : [["demo", true]],
        );
      }
      return p?.includeHidden
        ? listing("/home/dev", null, [
            ["projects", true],
            [".ssh", true],
          ])
        : HOME;
    });
    const client = { request } as unknown as RemoteDirClient;
    renderPicker(client);

    await screen.findByRole("treeitem", { name: "projects" });
    fireEvent.click(screen.getByRole("button", { name: "展开 projects" }));
    expect(await screen.findByRole("treeitem", { name: "demo" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "折叠 projects" }));

    fireEvent.click(screen.getByLabelText("显示隐藏项"));
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/home/dev",
        includeHidden: true,
      }),
    );

    // 折叠时缓存的子目录（仅非隐藏项）必须被失效，重新展开要用当前
    // `includeHidden` 重拉，而不是复用旧缓存。
    fireEvent.click(screen.getByRole("button", { name: "展开 projects" }));
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/home/dev/projects",
        includeHidden: true,
      }),
    );
    expect(await screen.findByRole("treeitem", { name: ".hidden" })).toBeTruthy();
    expect(row("projects").getAttribute("aria-expanded")).toBe("true");
  });

  it("does not swallow keyboard activation of the expand chevron", async () => {
    const tree: Record<string, RemoteDirListing> = {
      "/home/dev/projects": listing("/home/dev/projects", "/home/dev", [["demo", true]]),
    };
    const { client, request } = makeClient({ tree });
    renderPicker(client);

    await screen.findByRole("treeitem", { name: "projects" });
    const chevron = screen.getByRole("button", { name: "展开 projects" });
    // 树行上的 Enter/Space 处理不得 preventDefault 冒泡上来的按钮按键事件；
    // 否则真实浏览器里 chevron 按钮的默认激活会被吞掉。
    const notPrevented = fireEvent.keyDown(chevron, { key: "Enter" });
    expect(notPrevented).toBe(true);
    expect(request).not.toHaveBeenCalledWith(
      "fs/listDir",
      expect.objectContaining({ path: "/home/dev/projects" }),
    );
  });

  it("re-enables Select after re-rooting during an in-flight confirmation", async () => {
    const tree: Record<string, RemoteDirListing> = {
      "/srv/app": listing("/srv/app", "/srv", [["src", true]]),
    };
    const { client } = makeClient({ tree });
    const onSelect = vi.fn(() => new Promise<void>(() => {}));
    renderPicker(client, { onSelect });

    await screen.findByRole("treeitem", { name: "projects" });
    fireEvent.click(screen.getByRole("button", { name: "选择此目录" }));

    const selectButton = screen.getByRole("button", {
      name: "选择此目录",
    }) as HTMLButtonElement;
    expect(selectButton.disabled).toBe(true);

    const input = screen.getByLabelText("路径") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "/srv/app" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(await screen.findByRole("treeitem", { name: "src" })).toBeTruthy();
    await waitFor(() => expect(selectButton.disabled).toBe(false));
  });

  it("creates a folder inline under the root and selects it", async () => {
    const rootListing = listing("/home/dev", null, [["projects", true]]);
    const tree: Record<string, RemoteDirListing> = {
      "/home/dev": rootListing,
      "/home/dev/projects": listing("/home/dev/projects", "/home/dev", []),
    };
    const { client, request } = makeClient({
      home: rootListing,
      tree,
      createDir: (p) => {
        const created = { name: p.name, path: `${p.parent}/${p.name}`, isDir: true };
        const parent = tree[p.parent];
        if (parent) tree[p.parent] = { ...parent, entries: [...parent.entries, created] };
        return created;
      },
    });
    const { onSelect } = renderPicker(client);
    await screen.findByRole("treeitem", { name: "projects" });

    fireEvent.click(screen.getByRole("button", { name: "新建文件夹" }));
    const input = await screen.findByLabelText("文件夹名称");
    fireEvent.change(input, { target: { value: "newproj" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/createDir", {
        parent: "/home/dev",
        name: "newproj",
      }),
    );
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/home/dev",
        includeHidden: false,
      }),
    );

    const createdRow = await screen.findByRole("treeitem", { name: "newproj" });
    expect(createdRow.getAttribute("aria-selected")).toBe("true");
    await waitFor(() => expect(screen.queryByLabelText("文件夹名称")).toBeNull());
    expect(screen.getByText("/home/dev/newproj")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "选择此目录" }));
    await waitFor(() => expect(onSelect).toHaveBeenCalledWith("/home/dev/newproj"));
  });

  it("creates under the selected folder, expands it, and selects the new folder", async () => {
    const rootListing = listing("/home/dev", null, [["projects", true]]);
    const tree: Record<string, RemoteDirListing> = {
      "/home/dev": rootListing,
      "/home/dev/projects": listing("/home/dev/projects", "/home/dev", [
        ["demo", true],
      ]),
    };
    const { client, request } = makeClient({
      home: rootListing,
      tree,
      createDir: (p) => {
        const created = { name: p.name, path: `${p.parent}/${p.name}`, isDir: true };
        const parent = tree[p.parent];
        if (parent) tree[p.parent] = { ...parent, entries: [...parent.entries, created] };
        return created;
      },
    });
    renderPicker(client);
    await screen.findByRole("treeitem", { name: "projects" });

    fireEvent.click(row("projects"));
    fireEvent.click(screen.getByRole("button", { name: "新建文件夹" }));

    const input = await screen.findByLabelText("文件夹名称");
    fireEvent.change(input, { target: { value: "sub" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/createDir", {
        parent: "/home/dev/projects",
        name: "sub",
      }),
    );
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith("fs/listDir", {
        path: "/home/dev/projects",
        includeHidden: false,
      }),
    );

    const createdRow = await screen.findByRole("treeitem", { name: "sub" });
    expect(createdRow.getAttribute("aria-selected")).toBe("true");
    expect(row("projects").getAttribute("aria-expanded")).toBe("true");
  });

  it("expands collapsed ancestors when creating under a nested selected folder", async () => {
    const rootListing = listing("/home/dev", null, [["projects", true]]);
    const tree: Record<string, RemoteDirListing> = {
      "/home/dev": rootListing,
      "/home/dev/projects": listing("/home/dev/projects", "/home/dev", [
        ["demo", true],
      ]),
      "/home/dev/projects/demo": listing("/home/dev/projects/demo", "/home/dev/projects", [
        ["sub", true],
      ]),
      "/home/dev/projects/demo/sub": listing(
        "/home/dev/projects/demo/sub",
        "/home/dev/projects/demo",
        [],
      ),
    };
    const { client } = makeClient({ home: rootListing, tree });
    renderPicker(client);
    await screen.findByRole("treeitem", { name: "projects" });

    fireEvent.click(screen.getByRole("button", { name: "展开 projects" }));
    await screen.findByRole("treeitem", { name: "demo" });
    fireEvent.click(screen.getByRole("button", { name: "展开 demo" }));
    await screen.findByRole("treeitem", { name: "sub" });
    fireEvent.click(row("sub"));
    // 选中子目录后把祖先收起。
    fireEvent.click(screen.getByRole("button", { name: "折叠 projects" }));

    fireEvent.click(screen.getByRole("button", { name: "新建文件夹" }));

    // 输入行必须挂在新展开的祖先下可见。
    expect(await screen.findByLabelText("文件夹名称")).toBeTruthy();
    expect(row("projects").getAttribute("aria-expanded")).toBe("true");
    expect(row("sub").getAttribute("aria-selected")).toBe("true");
  });

  it("cancels inline creation with Escape or the cancel button without calling createDir", async () => {
    const { client, request } = makeClient();
    const { onClose } = renderPicker(client);
    await screen.findByRole("treeitem", { name: "projects" });

    fireEvent.click(screen.getByRole("button", { name: "新建文件夹" }));
    const input = await screen.findByLabelText("文件夹名称");
    fireEvent.change(input, { target: { value: "x" } });
    fireEvent.keyDown(input, { key: "Escape" });
    await waitFor(() => expect(screen.queryByLabelText("文件夹名称")).toBeNull());
    expect(request).not.toHaveBeenCalledWith("fs/createDir", expect.anything());
    // Escape 只取消行内新建，不得关掉整个弹窗。
    expect(onClose).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "新建文件夹" }));
    await screen.findByLabelText("文件夹名称");
    fireEvent.click(screen.getByRole("button", { name: "取消新建" }));
    await waitFor(() => expect(screen.queryByLabelText("文件夹名称")).toBeNull());
    expect(request).not.toHaveBeenCalledWith("fs/createDir", expect.anything());
  });

  it("shows an inline upgrade hint when fs/createDir returns -32601", async () => {
    const { client } = makeClient({
      createDir: () => {
        throw { code: -32601, message: "method not found" };
      },
    });
    renderPicker(client);
    await screen.findByRole("treeitem", { name: "projects" });

    fireEvent.click(screen.getByRole("button", { name: "新建文件夹" }));
    const input = await screen.findByLabelText("文件夹名称");
    fireEvent.change(input, { target: { value: "x" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(await screen.findByRole("alert")).toHaveProperty(
      "textContent",
      "当前远端版本不支持新建文件夹，请在设置中更新远端组件",
    );
    // 弹窗与输入行仍在，用户可取消，不崩。
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getByLabelText("文件夹名称")).toBeTruthy();
  });

  it("also recognizes a Method not found message without a numeric code", async () => {
    const { client } = makeClient({
      createDir: () => {
        throw new Error("Method not found: fs/createDir");
      },
    });
    renderPicker(client);
    await screen.findByRole("treeitem", { name: "projects" });

    fireEvent.click(screen.getByRole("button", { name: "新建文件夹" }));
    const input = await screen.findByLabelText("文件夹名称");
    fireEvent.change(input, { target: { value: "x" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(await screen.findByRole("alert")).toHaveProperty(
      "textContent",
      "当前远端版本不支持新建文件夹，请在设置中更新远端组件",
    );
  });

  it("shows other create failures inline", async () => {
    const { client } = makeClient({
      createDir: () => {
        throw new Error("`/home/dev/x` already exists");
      },
    });
    renderPicker(client);
    await screen.findByRole("treeitem", { name: "projects" });

    fireEvent.click(screen.getByRole("button", { name: "新建文件夹" }));
    const input = await screen.findByLabelText("文件夹名称");
    fireEvent.change(input, { target: { value: "x" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(await screen.findByRole("alert")).toHaveProperty(
      "textContent",
      "新建文件夹失败：`/home/dev/x` already exists",
    );
  });

  it("discards stale responses after re-rooting", async () => {
    let resolveHome!: (v: RemoteDirListing) => void;
    let resolveApp!: (v: RemoteDirListing) => void;
    const homePromise = new Promise<RemoteDirListing>((r) => {
      resolveHome = r;
    });
    const appPromise = new Promise<RemoteDirListing>((r) => {
      resolveApp = r;
    });
    const request = vi.fn((method: string, params?: unknown) => {
      if (method !== "fs/listDir") throw new Error(`unexpected ${method}`);
      const p = params as { path?: string } | undefined;
      if (p?.path === "/srv/app") return appPromise;
      return homePromise;
    });
    const client = { request } as unknown as RemoteDirClient;
    renderPicker(client);

    await waitFor(() => expect(request).toHaveBeenCalledTimes(1));
    const input = screen.getByLabelText("路径") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "/srv/app" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(request).toHaveBeenCalledTimes(2));

    resolveApp(listing("/srv/app", "/srv", [["src", true]]));
    expect(await screen.findByRole("treeitem", { name: "src" })).toBeTruthy();

    // 迟到的 $HOME 响应不得把新树根盖回去。
    resolveHome(HOME);
    await new Promise((r) => setTimeout(r, 0));
    expect(screen.queryByRole("treeitem", { name: "projects" })).toBeNull();
    expect(screen.getByRole("treeitem", { name: "src" })).toBeTruthy();
    expect(input.value).toBe("/srv/app");
  });

  it("shows an inline disconnected state when the client is null and disables actions", () => {
    renderPicker(null);

    expect(screen.getByText("未连接")).toBeTruthy();
    expect(
      (screen.getByRole("button", { name: "新建文件夹" }) as HTMLButtonElement).disabled,
    ).toBe(true);
    expect(
      (screen.getByRole("button", { name: "选择此目录" }) as HTMLButtonElement).disabled,
    ).toBe(true);
    expect((screen.getByLabelText("显示隐藏项") as HTMLInputElement).disabled).toBe(true);
  });

  it("reloads $HOME when the client changes", async () => {
    const first = makeClient();
    const second = makeClient();
    const onSelect = async () => {};
    const onClose = () => {};
    const { rerender } = render(
      <RemoteDirPicker
        open
        serverLabel="dev-box"
        client={first.client}
        onSelect={onSelect}
        onClose={onClose}
      />,
    );
    await screen.findByRole("treeitem", { name: "projects" });
    expect(first.request).toHaveBeenCalledTimes(1);

    rerender(
      <RemoteDirPicker
        open
        serverLabel="dev-box"
        client={second.client}
        onSelect={onSelect}
        onClose={onClose}
      />,
    );

    await waitFor(() =>
      expect(second.request).toHaveBeenCalledWith("fs/listDir", { includeHidden: false }),
    );
  });

  it("keeps the dialog open and shows an inline error when onSelect rejects", async () => {
    const { client } = makeClient();
    const onSelect = vi.fn(async () => {
      throw new Error("workspace/add 被拒绝");
    });
    const { onClose } = renderPicker(client, { onSelect });

    await screen.findByRole("treeitem", { name: "projects" });
    fireEvent.click(screen.getByRole("button", { name: "选择此目录" }));

    expect(await screen.findByRole("alert")).toHaveProperty(
      "textContent",
      "workspace/add 被拒绝",
    );
    expect(onClose).not.toHaveBeenCalled();
  });

  it("locks the Select button while confirmation is in flight", async () => {
    const { client } = makeClient();
    let resolveSelect!: () => void;
    const onSelect = vi.fn(
      () =>
        new Promise<void>((r) => {
          resolveSelect = r;
        }),
    );
    const { onClose } = renderPicker(client, { onSelect });

    await screen.findByRole("treeitem", { name: "projects" });
    const selectButton = screen.getByRole("button", {
      name: "选择此目录",
    }) as HTMLButtonElement;
    fireEvent.click(selectButton);

    expect(selectButton.disabled).toBe(true);
    fireEvent.click(selectButton);
    expect(onSelect).toHaveBeenCalledTimes(1);

    resolveSelect();
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  it("renders nothing when closed", () => {
    render(
      <RemoteDirPicker
        open={false}
        serverLabel="dev-box"
        client={makeClient().client}
        onSelect={async () => {}}
        onClose={() => {}}
      />,
    );
    expect(screen.queryByLabelText("路径")).toBeNull();
  });
});
