/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, fireEvent, cleanup } from "@testing-library/react";
import { I18nProvider } from "../lib/i18n";
import type { Workspace } from "../lib/protocol";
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
});
