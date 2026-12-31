/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, fireEvent, cleanup } from "@testing-library/react";
import { I18nProvider } from "../lib/i18n";
import type { Workspace } from "../lib/protocol";
import type { UnifiedWorkspace } from "../lib/unifiedWorkspace";
import type { EnvironmentServer } from "../hooks/useRemoteEnvironments";
import { WorkspaceBubble } from "./WorkspaceBubble";

afterEach(cleanup);

const workspaces: Workspace[] = [
  { path: "/Users/alice/projects/alpha", exists: true },
  { path: "/Users/alice/projects/beta", exists: false },
];

function renderBubble(props: Partial<Parameters<typeof WorkspaceBubble>[0]> = {}) {
  const onSelect = props.onSelect ?? vi.fn();
  const onBrowse = props.onBrowse ?? vi.fn();
  const utils = render(
    <I18nProvider language="zh-CN">
      <WorkspaceBubble
        cwd={props.cwd === undefined ? "/Users/alice/projects/alpha" : props.cwd}
        workspaces={props.workspaces ?? workspaces}
        onSelect={onSelect}
        onBrowse={onBrowse}
        disabled={props.disabled}
        remoteEnabled={props.remoteEnabled}
        remoteServers={props.remoteServers}
        unifiedWorkspaces={props.unifiedWorkspaces}
        activeSlot={props.activeSlot}
        onBrowseRemoteServer={props.onBrowseRemoteServer}
        onManageRemoteServers={props.onManageRemoteServers}
      />
    </I18nProvider>,
  );
  return { ...utils, onSelect, onBrowse };
}

describe("WorkspaceBubble", () => {
  it("renders a rounded-rectangle trigger showing basename(cwd) with the full path in title", () => {
    renderBubble();
    const trigger = screen.getByRole("button", { name: "选择工作区" });
    const classes = trigger.className.split(/\s+/);
    expect(classes).toContain("rounded-lg");
    expect(classes).not.toContain("rounded-full");

    expect(trigger.getAttribute("title")).toBe("/Users/alice/projects/alpha");
    const name = screen.getByText("alpha");
    expect(name.className).toContain("truncate");
  });

  it("shows the placeholder text and dashed border when cwd is null", () => {
    renderBubble({ cwd: null });
    const trigger = screen.getByRole("button", { name: "选择工作区" });
    expect(trigger.textContent).toContain("选择工作区…");
    expect(trigger.className).toContain("border-dashed");
  });

  it("opens a menu listing all workspaces with name and abbreviated path, marks the active one, and disables missing ones", () => {
    const { onSelect } = renderBubble();
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));

    const menu = screen.getByRole("menu");
    expect(menu).toBeTruthy();

    const active = screen.getByRole("menuitemradio", { name: /alpha/ });
    expect(active.getAttribute("aria-checked")).toBe("true");
    expect(active.textContent).toContain("~/projects/alpha");

    const missing = screen.getByRole("menuitemradio", { name: /beta/ });
    expect(missing.getAttribute("aria-checked")).toBe("false");
    expect((missing as HTMLButtonElement).disabled).toBe(true);
    expect(missing.className).toContain("cursor-not-allowed");

    fireEvent.click(active);
    expect(onSelect).toHaveBeenCalledWith("/Users/alice/projects/alpha");
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("calls onSelect with the clicked workspace path and closes the menu", () => {
    const { onSelect } = renderBubble({ cwd: null });
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));

    const first = screen.getByRole("menuitemradio", { name: /alpha/ });
    expect(first.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(first);

    expect(onSelect).toHaveBeenCalledWith("/Users/alice/projects/alpha");
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("calls onBrowse and closes the menu when the browse action is clicked", () => {
    const { onBrowse } = renderBubble();
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));
    const browse = screen.getByRole("menuitem", { name: "浏览其他文件夹…" });
    fireEvent.click(browse);

    expect(onBrowse).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("renders no divider above browse when there are no workspaces", () => {
    renderBubble({ workspaces: [] });
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));

    const menu = screen.getByRole("menu");
    // 空列表时不出现孤立的顶部分隔线。
    expect(menu.querySelector(".border-t")).toBeNull();
    expect(screen.getByRole("menuitem", { name: "浏览其他文件夹…" })).toBeTruthy();
  });

  it("caps the menu height and scrolls so many workspaces stay in the viewport", () => {
    renderBubble();
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));
    const classes = screen.getByRole("menu").className.split(/\s+/);
    expect(classes).toContain("max-h-[min(20rem,60vh)]");
    expect(classes).toContain("overflow-y-auto");
  });

  it("renders remote workspaces with a server badge and selects them with the server id", () => {
    const servers: EnvironmentServer[] = [
      { id: "gpu-1", label: "GPU 服务器", host: "dev@gpu", workspaces: ["/srv/gpu"] },
    ];
    const unified: UnifiedWorkspace[] = [
      {
        kind: "local",
        key: "/Users/alice/projects/alpha",
        slot: "local",
        path: "/Users/alice/projects/alpha",
        exists: true,
      },
      {
        kind: "remote",
        key: "remote:gpu-1:/srv/gpu",
        slot: "gpu-1",
        serverId: "gpu-1",
        serverLabel: "GPU 服务器",
        serverHost: "dev@gpu",
        path: "/srv/gpu",
        exists: true,
        connectionState: "connected",
      },
    ];
    const onSelect = vi.fn();
    renderBubble({
      remoteEnabled: true,
      remoteServers: servers,
      unifiedWorkspaces: unified,
      onSelect,
    });
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));

    const remoteItem = screen.getByRole("menuitemradio", { name: /gpu/ });
    expect(remoteItem.textContent).toContain("GPU 服务器");
    // Server badge marks the remote item so it cannot be confused with a local path.
    expect(remoteItem.querySelector("[data-remote-server-badge]")?.textContent).toBe(
      "GPU 服务器",
    );

    fireEvent.click(remoteItem);
    expect(onSelect).toHaveBeenCalledWith("/srv/gpu", "gpu-1");
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("shows the remote badge on the trigger when the draft workspace is remote", () => {
    const unified: UnifiedWorkspace[] = [
      {
        kind: "remote",
        key: "remote:gpu-1:/srv/gpu",
        slot: "gpu-1",
        serverId: "gpu-1",
        serverLabel: "GPU 服务器",
        serverHost: "dev@gpu",
        path: "/srv/gpu",
        exists: true,
        connectionState: "connected",
      },
    ];
    renderBubble({
      cwd: "/srv/gpu",
      workspaces: [],
      unifiedWorkspaces: unified,
      activeSlot: "gpu-1",
      remoteEnabled: true,
      remoteServers: [
        { id: "gpu-1", label: "GPU 服务器", host: "dev@gpu", workspaces: ["/srv/gpu"] },
      ],
    });
    const trigger = screen.getByRole("button", { name: "选择工作区" });
    expect(trigger.textContent).toContain("gpu");
    expect(trigger.querySelector("[data-remote-server-badge]")?.textContent).toBe(
      "GPU 服务器",
    );
  });

  it("offers Add remote workspace when remote is enabled with no servers", () => {
    const onManageRemoteServers = vi.fn();
    renderBubble({
      remoteEnabled: true,
      remoteServers: [],
      onManageRemoteServers,
    });
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));
    const item = screen.getByRole("menuitem", { name: "添加远程工作区…" });
    fireEvent.click(item);
    expect(onManageRemoteServers).toHaveBeenCalledWith(true);
  });

  it("lists a folder picker entry per server plus manage servers", () => {
    const onBrowseRemoteServer = vi.fn();
    const onManageRemoteServers = vi.fn();
    renderBubble({
      remoteEnabled: true,
      remoteServers: [
        { id: "gpu-1", label: "GPU 服务器", host: "dev@gpu", workspaces: [] },
        { id: "cpu-2", label: "CPU 服务器", host: "dev@cpu", workspaces: [] },
      ],
      onBrowseRemoteServer,
      onManageRemoteServers,
    });
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));

    fireEvent.click(screen.getByRole("menuitem", { name: "从 GPU 服务器 选择文件夹…" }));
    expect(onBrowseRemoteServer).toHaveBeenCalledWith("gpu-1");

    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "从 CPU 服务器 选择文件夹…" }));
    expect(onBrowseRemoteServer).toHaveBeenCalledWith("cpu-2");

    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "管理远程服务器…" }));
    expect(onManageRemoteServers).toHaveBeenCalledWith(false);
  });

  it("renders no remote options when remote is disabled", () => {
    renderBubble({
      remoteEnabled: false,
      remoteServers: [{ id: "gpu-1", label: "GPU 服务器", host: "dev@gpu", workspaces: [] }],
      onManageRemoteServers: vi.fn(),
      onBrowseRemoteServer: vi.fn(),
    });
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));
    expect(screen.queryByRole("menuitem", { name: /远程/ })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: /GPU 服务器/ })).toBeNull();
  });
});
