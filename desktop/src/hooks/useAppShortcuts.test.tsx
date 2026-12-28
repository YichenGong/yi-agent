/** @vitest-environment jsdom */
import { act, render } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { useAppShortcuts, type UseAppShortcutsDeps } from "./useAppShortcuts";

function makeDeps(overrides: Partial<UseAppShortcutsDeps> = {}): UseAppShortcutsDeps {
  return {
    isMobile: false,
    blockedByOverlay: false,
    settingsOpen: false,
    currentThreadId: "t1",
    currentWorkspaceCwd: "/proj/a",
    fallbackWorkspaceCwd: "/proj/b",
    turnRunning: false,
    fontScale: "standard",
    onOpenSettings: vi.fn(),
    onNewThread: vi.fn(),
    onOpenWorkspace: vi.fn(),
    onToggleSidebar: vi.fn(),
    onChangeFontScale: vi.fn(),
    onStopTurn: vi.fn(),
    onOpenDetailTab: vi.fn(),
    listenMenuAction: () => () => {},
    ...overrides,
  };
}

function Harness({ deps }: { deps: UseAppShortcutsDeps }) {
  useAppShortcuts(deps);
  return null;
}

describe("useAppShortcuts", () => {
  it("opens settings on Cmd+, and from menu://action", () => {
    let menuEmit: ((payload: unknown) => void) | null = null;
    const deps = makeDeps({
      listenMenuAction: (handler) => {
        menuEmit = handler;
        return () => {
          menuEmit = null;
        };
      },
    });
    render(<Harness deps={deps} />);

    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: ",", metaKey: true, cancelable: true }));
    });
    expect(deps.onOpenSettings).toHaveBeenCalledTimes(1);

    // Same action from the other source within 120ms is deduplicated.
    act(() => {
      menuEmit?.("open-settings");
    });
    expect(deps.onOpenSettings).toHaveBeenCalledTimes(1);
  });

  it("blocks all shortcuts when onboarding or pairing overlay is active", () => {
    const deps = makeDeps({ blockedByOverlay: true });
    render(<Harness deps={deps} />);

    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: ",", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "b", metaKey: true }));
    });
    expect(deps.onOpenSettings).not.toHaveBeenCalled();
    expect(deps.onNewThread).not.toHaveBeenCalled();
    expect(deps.onToggleSidebar).not.toHaveBeenCalled();
  });

  it("resolves workspace cwd for Cmd+N: current -> fallback -> undefined", () => {
    const d1 = makeDeps({ currentWorkspaceCwd: "/active", fallbackWorkspaceCwd: "/recent" });
    const { rerender } = render(<Harness deps={d1} />);
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", metaKey: true }));
    });
    expect(d1.onNewThread).toHaveBeenCalledWith("/active");

    const d2 = makeDeps({ currentWorkspaceCwd: null, fallbackWorkspaceCwd: "/recent" });
    rerender(<Harness deps={d2} />);
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", metaKey: true }));
    });
    expect(d2.onNewThread).toHaveBeenCalledWith("/recent");

    const d3 = makeDeps({ currentWorkspaceCwd: null, fallbackWorkspaceCwd: null });
    rerender(<Harness deps={d3} />);
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", metaKey: true }));
    });
    expect(d3.onNewThread).toHaveBeenCalledWith(undefined);
  });

  it("handles Cmd+Shift+N, Cmd+B, zoom shortcuts, Cmd+., and Cmd+1/2/3", () => {
    const deps = makeDeps({ turnRunning: true, fontScale: "standard" });
    render(<Harness deps={deps} />);

    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "N", metaKey: true, shiftKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "b", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "=", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "-", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: ".", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "1", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "2", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "3", metaKey: true }));
    });

    expect(deps.onOpenWorkspace).toHaveBeenCalledTimes(1);
    expect(deps.onToggleSidebar).toHaveBeenCalledTimes(1);
    expect(deps.onChangeFontScale).toHaveBeenCalledWith("large");
    expect(deps.onChangeFontScale).toHaveBeenCalledWith("small");
    expect(deps.onStopTurn).toHaveBeenCalledTimes(1);
    expect(deps.onOpenDetailTab).toHaveBeenNthCalledWith(1, "subagents");
    expect(deps.onOpenDetailTab).toHaveBeenNthCalledWith(2, "processes");
    expect(deps.onOpenDetailTab).toHaveBeenCalledTimes(2);
  });

  it("resets fontScale on Cmd+0 only when not already at default", () => {
    const deps = makeDeps({ fontScale: "large" });
    render(<Harness deps={deps} />);
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "0", metaKey: true }));
    });
    expect(deps.onChangeFontScale).toHaveBeenCalledWith("standard");
  });

  it("suppresses thread/detail/stop shortcuts while settings dialog is open", () => {
    const deps = makeDeps({ settingsOpen: true, turnRunning: true });
    render(<Harness deps={deps} />);
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: ".", metaKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "2", metaKey: true }));
    });
    expect(deps.onNewThread).not.toHaveBeenCalled();
    expect(deps.onStopTurn).not.toHaveBeenCalled();
    expect(deps.onOpenDetailTab).not.toHaveBeenCalled();
  });

  it("handles Ctrl shortcuts the same way as Cmd (Windows/Linux)", () => {
    const deps = makeDeps({ turnRunning: true, fontScale: "standard" });
    render(<Harness deps={deps} />);

    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: ",", ctrlKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "n", ctrlKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "N", ctrlKey: true, shiftKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "b", ctrlKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "=", ctrlKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "-", ctrlKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: ".", ctrlKey: true }));
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "2", ctrlKey: true }));
    });

    expect(deps.onOpenSettings).toHaveBeenCalledTimes(1);
    expect(deps.onNewThread).toHaveBeenCalledWith("/proj/a");
    expect(deps.onOpenWorkspace).toHaveBeenCalledTimes(1);
    expect(deps.onToggleSidebar).toHaveBeenCalledTimes(1);
    expect(deps.onChangeFontScale).toHaveBeenCalledWith("large");
    expect(deps.onChangeFontScale).toHaveBeenCalledWith("small");
    expect(deps.onStopTurn).toHaveBeenCalledTimes(1);
    expect(deps.onOpenDetailTab).toHaveBeenCalledTimes(1);
    expect(deps.onOpenDetailTab).toHaveBeenCalledWith("processes");
  });
});
