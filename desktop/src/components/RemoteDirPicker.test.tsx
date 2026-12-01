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

const PROJECTS = listing("/home/dev/projects", "/home/dev", [["demo", true]]);

/**
 * 一棵小目录树的假客户端，按请求的 path 派发。
 *
 * 返回类型断言成 `RemoteDirClient["request"]`：组件的接缝是泛型方法，
 * 而 `vi.fn` 抽出的是具体签名，两者互不赋值。断言只影响类型，`mock` 记录照旧。
 */
function treeClient(
  tree: Record<string, RemoteDirListing>,
  fallback: RemoteDirListing = HOME,
): RemoteDirClient & { request: ReturnType<typeof vi.fn> } {
  const request = vi.fn(async (method: string, params?: unknown) => {
    if (method !== "fs/listDir") throw new Error(`unexpected ${method}`);
    const path = (params as { path?: unknown } | undefined)?.path;
    if (typeof path !== "string") return fallback;
    const hit = tree[path];
    if (!hit) throw new Error(`no such directory: ${path}`);
    return hit;
  });
  return { request } as unknown as RemoteDirClient & {
    request: ReturnType<typeof vi.fn>;
  };
}

function renderPicker(
  client: ReturnType<typeof treeClient> | null,
  overrides: Partial<{ onSelect: (p: string) => Promise<void>; onClose: () => void }> = {},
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

describe("RemoteDirPicker", () => {
  it("loads the home directory on open and renders its path and entries", async () => {
    const client = treeClient({});
    renderPicker(client);

    // 省略 path => $HOME（契约）。
    expect(client.request).toHaveBeenCalledWith("fs/listDir", { includeHidden: false });
    expect(await screen.findByText("projects")).toBeTruthy();
    expect(screen.getByText("notes.md")).toBeTruthy();
    expect((screen.getByLabelText("路径") as HTMLInputElement).value).toBe("/home/dev");
  });

  it("descends into a directory on double click", async () => {
    const client = treeClient({ "/home/dev/projects": PROJECTS });
    renderPicker(client);

    fireEvent.doubleClick(await screen.findByText("projects"));

    await waitFor(() =>
      expect(client.request).toHaveBeenLastCalledWith("fs/listDir", {
        includeHidden: false,
        path: "/home/dev/projects",
      }),
    );
    expect(await screen.findByText("demo")).toBeTruthy();
    expect((screen.getByLabelText("路径") as HTMLInputElement).value).toBe(
      "/home/dev/projects",
    );
  });

  it("does not descend when double-clicking a file", async () => {
    const client = treeClient({});
    renderPicker(client);

    fireEvent.doubleClick(await screen.findByText("notes.md"));

    expect(client.request).toHaveBeenCalledTimes(1);
  });

  it("jumps to a typed path on Enter", async () => {
    const client = treeClient({ "/srv/app": listing("/srv/app", "/srv", [["src", true]]) });
    renderPicker(client);
    await screen.findByText("projects");

    const input = screen.getByLabelText("路径") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "/srv/app" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(client.request).toHaveBeenLastCalledWith("fs/listDir", {
        includeHidden: false,
        path: "/srv/app",
      }),
    );
    expect(await screen.findByText("src")).toBeTruthy();
  });

  it("goes to the parent directory", async () => {
    const client = treeClient({ "/home/dev": HOME, "/home/dev/projects": PROJECTS });
    renderPicker(client);

    fireEvent.doubleClick(await screen.findByText("projects"));
    await screen.findByText("demo");

    fireEvent.click(screen.getByRole("button", { name: "返回上级" }));

    await waitFor(() =>
      expect((screen.getByLabelText("路径") as HTMLInputElement).value).toBe("/home/dev"),
    );
  });

  it("re-fetches with includeHidden when the checkbox toggles", async () => {
    const client = treeClient({});
    renderPicker(client);
    await screen.findByText("projects");

    fireEvent.click(screen.getByLabelText("显示隐藏项"));

    await waitFor(() =>
      expect(client.request).toHaveBeenLastCalledWith("fs/listDir", {
        includeHidden: true,
        path: "/home/dev",
      }),
    );
  });

  it("renders a listing failure inline instead of throwing", async () => {
    const client = treeClient({});
    renderPicker(client);
    await screen.findByText("projects");

    const input = screen.getByLabelText("路径") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "/does/not/exist" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(await screen.findByRole("alert")).toHaveProperty(
      "textContent",
      "no such directory: /does/not/exist",
    );
  });

  it("shows an inline message when the client is not connected", () => {
    renderPicker(null);
    expect(screen.getByText("未连接")).toBeTruthy();
  });

  it("confirms with the current path and then closes", async () => {
    const client = treeClient({ "/home/dev/projects": PROJECTS });
    const { onSelect, onClose } = renderPicker(client);

    fireEvent.doubleClick(await screen.findByText("projects"));
    await screen.findByText("demo");

    fireEvent.click(screen.getByRole("button", { name: "选择此目录" }));

    await waitFor(() => expect(onSelect).toHaveBeenCalledWith("/home/dev/projects"));
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  it("keeps the dialog open and shows the error when onSelect rejects", async () => {
    const client = treeClient({});
    const onSelect = vi.fn(async () => {
      throw new Error("workspace/add 被拒绝");
    });
    const { onClose } = renderPicker(client, { onSelect });

    await screen.findByText("projects");
    fireEvent.click(screen.getByRole("button", { name: "选择此目录" }));

    expect(await screen.findByRole("alert")).toHaveProperty(
      "textContent",
      "workspace/add 被拒绝",
    );
    expect(onClose).not.toHaveBeenCalled();
  });

  it("renders nothing when closed", () => {
    render(
      <RemoteDirPicker
        open={false}
        serverLabel="dev-box"
        client={treeClient({})}
        onSelect={async () => {}}
        onClose={() => {}}
      />,
    );
    expect(screen.queryByLabelText("路径")).toBeNull();
  });
});
