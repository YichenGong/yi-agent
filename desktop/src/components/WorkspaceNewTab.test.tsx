/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { WorkspaceNewTab, type WorkspaceNewTabProps } from "./WorkspaceNewTab";
import { FileIcon, TabIcon, fileIconKindForPath } from "./files/FileIcons";
import { I18nProvider, setActiveLocale } from "../lib/i18n";
import type { FileIconKind } from "./files/FileIcons";

afterEach(() => {
  cleanup();
  setActiveLocale("zh-CN");
});

const baseProps: WorkspaceNewTabProps = {
  onSelect: () => {},
  showDiff: false,
  showInference: false,
  showPreview: false,
};

function renderLauncher(overrides: Partial<WorkspaceNewTabProps> = {}) {
  const onSelect = vi.fn();
  const props: WorkspaceNewTabProps = { ...baseProps, ...overrides, onSelect };
  const view = render(
    <I18nProvider language="en">
      <WorkspaceNewTab {...props} />
    </I18nProvider>,
  );
  return { onSelect, view };
}

/** 按 `data-workspace-card` 定位卡片按钮（卡片可访问名里含标题 + 描述 + 计数）。 */
function card(kind: string): HTMLButtonElement {
  const node = document.querySelector<HTMLButtonElement>(`[data-workspace-card="${kind}"]`);
  if (!node) throw new Error(`card ${kind} not rendered`);
  return node;
}

function queryCard(kind: string): HTMLButtonElement | null {
  return document.querySelector<HTMLButtonElement>(`[data-workspace-card="${kind}"]`);
}

describe("WorkspaceNewTab", () => {
  it("renders the Workspace heading and Files, Subagents, Processes cards by default", () => {
    renderLauncher();
    expect(screen.getByRole("heading", { name: "Workspace" })).toBeTruthy();
    expect(screen.getByText("Choose a view to open in a new tab")).toBeTruthy();

    expect(card("files")).toBeTruthy();
    expect(card("subagents")).toBeTruthy();
    expect(card("processes")).toBeTruthy();

    expect(within(card("files")).getByText("Files")).toBeTruthy();
    expect(within(card("subagents")).getByText("Subagents")).toBeTruthy();
    expect(within(card("processes")).getByText("Background processes")).toBeTruthy();

    expect(within(card("files")).getByText("Browse, preview, and edit project files")).toBeTruthy();
    expect(within(card("subagents")).getByText("Inspect subagent tasks and traces")).toBeTruthy();
    expect(
      within(card("processes")).getByText("Monitor managed background processes"),
    ).toBeTruthy();
  });

  it("hides gated cards when their flags are off", () => {
    renderLauncher({ showDiff: false, showInference: false, showPreview: false });
    expect(queryCard("diff")).toBeNull();
    expect(queryCard("inference")).toBeNull();
    expect(queryCard("preview")).toBeNull();
  });

  it("shows each gated card only when its flag is on", () => {
    renderLauncher({ showDiff: true, showInference: false, showPreview: false });
    expect(within(card("diff")).getByText("Git Diff")).toBeTruthy();
    expect(within(card("diff")).getByText("Review git changes in this session")).toBeTruthy();
    expect(queryCard("inference")).toBeNull();
    expect(queryCard("preview")).toBeNull();
    cleanup();

    renderLauncher({ showDiff: false, showInference: true, showPreview: false });
    expect(queryCard("diff")).toBeNull();
    expect(within(card("inference")).getByText("Inference speed")).toBeTruthy();
    expect(within(card("inference")).getByText("Live token throughput and telemetry")).toBeTruthy();
    expect(queryCard("preview")).toBeNull();
    cleanup();

    renderLauncher({ showDiff: false, showInference: false, showPreview: true });
    expect(queryCard("diff")).toBeNull();
    expect(queryCard("inference")).toBeNull();
    expect(within(card("preview")).getByText("Live Stage")).toBeTruthy();
    expect(
      within(card("preview")).getByText("Interactive local dev preview stage"),
    ).toBeTruthy();
  });

  it("calls onSelect with the matching kind for every clickable card", () => {
    const { onSelect } = renderLauncher({
      showDiff: true,
      showInference: true,
      showPreview: true,
    });

    for (const kind of ["files", "subagents", "processes", "diff", "inference", "preview"]) {
      fireEvent.click(card(kind));
    }

    expect(onSelect.mock.calls.map(([kind]) => kind)).toEqual([
      "files",
      "subagents",
      "processes",
      "diff",
      "inference",
      "preview",
    ]);
  });

  it("shows live count pills only for non-zero counts", () => {
    renderLauncher({ activeSubagentCount: 2, activeProcessCount: 0 });
    expect(within(card("subagents")).getByText("2")).toBeTruthy();
    expect(within(card("processes")).queryByText("0")).toBeNull();

    cleanup();
    renderLauncher({ activeSubagentCount: 0, activeProcessCount: 3 });
    expect(within(card("processes")).getByText("3")).toBeTruthy();
    expect(within(card("subagents")).queryByText("0")).toBeNull();
  });

  it("localizes the launcher copy from the active locale", () => {
    render(
      <I18nProvider language="zh-CN">
        <WorkspaceNewTab {...baseProps} />
      </I18nProvider>,
    );
    expect(screen.getByRole("heading", { name: "工作区" })).toBeTruthy();
    expect(within(card("files")).getByText("文件")).toBeTruthy();
    expect(within(card("subagents")).getByText("子 agent")).toBeTruthy();
    expect(within(card("processes")).getByText("后台进程")).toBeTruthy();
  });
});

describe("FileIcons", () => {
  const ALL_KINDS: FileIconKind[] = [
    "folder",
    "markdown",
    "code",
    "image",
    "pdf",
    "generic",
    "new_tab",
    "files",
    "subagents",
    "processes",
    "diff",
    "inference",
    "preview",
    "file",
  ];

  it("renders an inline, decorative svg for every icon kind", () => {
    const { container } = render(
      <div>
        {ALL_KINDS.map((kind) => (
          <FileIcon key={kind} kind={kind} />
        ))}
      </div>,
    );
    const svgs = container.querySelectorAll("svg");
    expect(svgs).toHaveLength(ALL_KINDS.length);
    for (const svg of svgs) {
      expect(svg.getAttribute("aria-hidden")).toBe("true");
      expect(svg.getAttribute("viewBox")).toBe("0 0 24 24");
      expect(svg.getAttribute("stroke")).toBe("currentColor");
    }
  });

  it("derives the file icon kind from the file extension", () => {
    expect(fileIconKindForPath("README.md")).toBe("markdown");
    expect(fileIconKindForPath("docs/guide.MDX")).toBe("markdown");
    expect(fileIconKindForPath("assets/logo.png")).toBe("image");
    expect(fileIconKindForPath("icons/mark.svg")).toBe("image");
    expect(fileIconKindForPath("reports/q4.pdf")).toBe("pdf");
    expect(fileIconKindForPath("src/main.rs")).toBe("code");
    expect(fileIconKindForPath("Makefile")).toBe("code");
  });

  it("TabIcon maps tab kinds and file paths to the right glyph", () => {
    const { container: fileTab } = render(<TabIcon kind="file" path="notes/todo.md" />);
    expect(fileTab.querySelector("svg")?.getAttribute("data-icon-kind")).toBe("markdown");

    const { container: singleton } = render(<TabIcon kind="diff" />);
    expect(singleton.querySelector("svg")?.getAttribute("data-icon-kind")).toBe("diff");

    const { container: launcher } = render(<TabIcon kind="new_tab" />);
    expect(launcher.querySelector("svg")?.getAttribute("data-icon-kind")).toBe("new_tab");
  });
});
