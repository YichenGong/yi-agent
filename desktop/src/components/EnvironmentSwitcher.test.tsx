/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { EnvironmentSwitcher } from "./EnvironmentSwitcher";

afterEach(cleanup);

const SERVERS = [
  { id: "build-box", label: "构建机", host: "dev@build-box" },
  { id: "gpu-box", label: "GPU 机", host: "root@gpu" },
];

function switcher(overrides: Partial<Parameters<typeof EnvironmentSwitcher>[0]> = {}) {
  const onSelectSlot = vi.fn();
  const onManageServers = vi.fn();
  render(
    <EnvironmentSwitcher
      servers={SERVERS}
      statuses={{}}
      activeSlot="local"
      pendingApprovalsBySlot={{}}
      onSelectSlot={onSelectSlot}
      onManageServers={onManageServers}
      {...overrides}
    />,
  );
  return { onSelectSlot, onManageServers };
}

describe("EnvironmentSwitcher", () => {
  it("shows 本机 as the collapsed button when the local slot is active", () => {
    switcher();
    const trigger = screen.getByRole("button", { name: "切换环境" });
    expect(trigger.textContent).toContain("本机");
    // 本机没有「连接状态」可言：它不会断线重连，画一个状态点只会让人以为它会掉。
    expect(trigger.querySelector("[data-status-tone]")).toBeNull();
  });

  it("shows the active server's label and status dot when a remote slot is active", () => {
    switcher({ activeSlot: "build-box", statuses: { "build-box": "connected" } });
    const trigger = screen.getByRole("button", { name: "切换环境" });
    expect(trigger.textContent).toContain("构建机");
    expect(trigger.textContent).not.toContain("本机");
    expect(trigger.querySelector("[data-status-tone]")?.getAttribute("data-status-tone")).toBe(
      "connected",
    );
  });

  it("renders one status dot per state in the dropdown", () => {
    switcher({
      statuses: {
        "build-box": "installing",
        "gpu-box": "error",
      },
    });
    fireEvent.click(screen.getByRole("button", { name: "切换环境" }));
    const menu = screen.getByRole("menu");
    // 本机 + 2 台服务器；本机不画点。
    expect(within(menu).getAllByRole("menuitemradio")).toHaveLength(3);
    const dot = (label: string) => {
      const row = within(menu).getByRole("menuitemradio", { name: new RegExp(label) });
      return row.querySelector("[data-status-tone]")?.getAttribute("data-status-tone");
    };
    expect(dot("构建机")).toBe("busy");
    expect(dot("GPU 机")).toBe("error");
    // 本机行没有点（`dot()` 在找不到元素时返回 undefined，不是 null）。
    expect(dot("本机")).toBeUndefined();
  });

  it("treats unknown and disconnected states as offline", () => {
    switcher({ statuses: { "build-box": "disconnected" } });
    fireEvent.click(screen.getByRole("button", { name: "切换环境" }));
    const menu = screen.getByRole("menu");
    const row = (label: string) =>
      within(menu).getByRole("menuitemradio", { name: new RegExp(label) });
    expect(
      row("构建机").querySelector("[data-status-tone]")?.getAttribute("data-status-tone"),
    ).toBe("offline");
    // `gpu-box` 在 statuses 里根本没有键：未知 ≠ 已连接。
    expect(
      row("GPU 机").querySelector("[data-status-tone]")?.getAttribute("data-status-tone"),
    ).toBe("offline");
  });

  it("selects the local slot and closes the dropdown", () => {
    const { onSelectSlot } = switcher({ activeSlot: "build-box" });
    fireEvent.click(screen.getByRole("button", { name: "切换环境" }));
    fireEvent.click(screen.getByRole("menuitemradio", { name: /本机/ }));
    expect(onSelectSlot).toHaveBeenCalledWith("local");
    // 选完必须收起：否则用户切了环境还盯着一份盖住侧栏的菜单。
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("selects a remote slot by its server id", () => {
    const { onSelectSlot } = switcher();
    fireEvent.click(screen.getByRole("button", { name: "切换环境" }));
    fireEvent.click(screen.getByRole("menuitemradio", { name: /GPU 机/ }));
    expect(onSelectSlot).toHaveBeenCalledWith("gpu-box");
  });

  it("shows a badge with the pending approval count only where there are pending items", () => {
    switcher({ pendingApprovalsBySlot: { "gpu-box": 3 } });
    fireEvent.click(screen.getByRole("button", { name: "切换环境" }));
    const menu = screen.getByRole("menu");
    const gpu = within(menu).getByRole("menuitemradio", { name: /GPU 机/ });
    const build = within(menu).getByRole("menuitemradio", { name: /构建机/ });
    expect(gpu.querySelector("[data-pending-badge]")?.getAttribute("data-pending-badge")).toBe("3");
    expect(gpu.textContent).toContain("3");
    expect(build.querySelector("[data-pending-badge]")).toBeNull();
  });

  it("invokes the manage callback from the footer", () => {
    const { onManageServers } = switcher();
    fireEvent.click(screen.getByRole("button", { name: "切换环境" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "管理服务器..." }));
    expect(onManageServers).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("menu")).toBeNull();
  });
});
