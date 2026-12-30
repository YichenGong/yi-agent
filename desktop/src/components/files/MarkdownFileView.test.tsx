/** @vitest-environment jsdom */
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { I18nProvider, setActiveLocale } from "../../lib/i18n";
import { WorkspaceFileOpenerProvider } from "../../contexts/WorkspaceFileOpenerContext";
import type { WorkspaceFileStatStore } from "../../lib/workspaceFileStat";
import { MarkdownFileView, type MarkdownFileViewProps } from "./MarkdownFileView";

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn().mockResolvedValue(undefined),
}));

afterEach(() => {
  cleanup();
  setActiveLocale("zh-CN");
});

const baseProps: MarkdownFileViewProps = {
  content: "# Saved",
  draft: "# Saved",
  onDraftChange: () => {},
  mode: "preview",
  onSave: () => {},
  saving: false,
};

function renderView(overrides: Partial<MarkdownFileViewProps> = {}) {
  const props: MarkdownFileViewProps = { ...baseProps, ...overrides };
  const view = render(
    <I18nProvider language="en">
      <MarkdownFileView {...props} />
    </I18nProvider>,
  );
  return view;
}

function textareaOf(container: HTMLElement): HTMLTextAreaElement {
  const el = container.querySelector<HTMLTextAreaElement>("textarea");
  if (!el) throw new Error("textarea not rendered");
  return el;
}

describe("MarkdownFileView", () => {
  it("renders MarkdownText from draft in preview mode so unsaved edits preview live", () => {
    const { container } = renderView({
      content: "# Saved heading",
      draft: "# Unsaved draft",
      mode: "preview",
    });

    expect(screen.getByRole("heading", { level: 1, name: "Unsaved draft" })).toBeTruthy();
    expect(screen.queryByText("Saved heading")).toBeNull();
    expect(container.querySelector("textarea")).toBeNull();

    const root = container.querySelector<HTMLElement>("[data-file-view='markdown']");
    expect(root).not.toBeNull();
    expect(root!.getAttribute("data-mode")).toBe("preview");
    expect(root!.getAttribute("data-dirty")).toBe("true");
    expect(root!.className).toContain("px-5");
    expect(root!.className).toContain("py-4");
    expect(root!.className).toContain("max-w-none");
    expect(root!.className).toContain("overflow-auto");
  });

  it("does not mark the document dirty when draft equals the saved content", () => {
    const { container } = renderView({ content: "same", draft: "same" });
    const root = container.querySelector<HTMLElement>("[data-file-view='markdown']");
    expect(root!.getAttribute("data-dirty")).toBe("false");
  });

  it("renders a monospace textarea bound to draft in source mode", () => {
    const onDraftChange = vi.fn();
    const { container } = renderView({ mode: "source", draft: "hello", onDraftChange });

    const textarea = textareaOf(container);
    expect(textarea.value).toBe("hello");
    expect(textarea.getAttribute("spellcheck")).toBe("false");
    expect(textarea.className).toContain("font-mono");

    const root = container.querySelector<HTMLElement>("[data-file-view='markdown']");
    expect(root!.getAttribute("data-mode")).toBe("source");

    fireEvent.change(textarea, { target: { value: "hello world" } });
    expect(onDraftChange).toHaveBeenCalledWith("hello world");
  });

  it("inserts two spaces on Tab at the caret and prevents focus escape", () => {
    const { container } = renderView({ mode: "source", draft: "hello" });
    const textarea = textareaOf(container);
    textarea.focus();
    textarea.setSelectionRange(2, 2);

    const notCancelled = fireEvent.keyDown(textarea, { key: "Tab" });
    expect(notCancelled).toBe(false);
    expect(textarea.value).toBe("he  llo");
    expect(textarea.selectionStart).toBe(4);
    expect(textarea.selectionEnd).toBe(4);
    expect(document.activeElement).toBe(textarea);
  });

  it("replaces a selected range with two spaces on Tab", () => {
    const onDraftChange = vi.fn();
    const { container } = renderView({ mode: "source", draft: "abcdef", onDraftChange });
    const textarea = textareaOf(container);
    textarea.setSelectionRange(1, 4);

    fireEvent.keyDown(textarea, { key: "Tab" });
    expect(onDraftChange).toHaveBeenCalledWith("a  ef");
  });

  it("calls onSave on Cmd+S and Ctrl+S without inserting a newline or letting the browser handle it", () => {
    const onSave = vi.fn();
    const { container } = renderView({ mode: "source", onSave });
    const textarea = textareaOf(container);

    const metaNotCancelled = fireEvent.keyDown(textarea, { key: "s", metaKey: true });
    expect(metaNotCancelled).toBe(false);
    expect(onSave).toHaveBeenCalledTimes(1);

    const ctrlNotCancelled = fireEvent.keyDown(textarea, { key: "s", ctrlKey: true });
    expect(ctrlNotCancelled).toBe(false);
    expect(onSave).toHaveBeenCalledTimes(2);

    fireEvent.keyDown(textarea, { key: "s" });
    expect(onSave).toHaveBeenCalledTimes(2);
  });

  it("keeps unsaved edits previewable when toggling back from source to preview", () => {
    function Harness() {
      const [draft, setDraft] = useState("# Initial");
      return (
        <I18nProvider language="en">
          <MarkdownFileView
            content="# Initial"
            draft={draft}
            onDraftChange={setDraft}
            mode="source"
            onSave={() => {}}
            saving={false}
          />
          <MarkdownFileView
            content="# Initial"
            draft={draft}
            onDraftChange={setDraft}
            mode="preview"
            onSave={() => {}}
            saving={false}
          />
        </I18nProvider>
      );
    }

    const { container } = render(<Harness />);
    const textarea = textareaOf(container);
    fireEvent.change(textarea, { target: { value: "# Edited in source" } });

    expect(screen.getByRole("heading", { level: 1, name: "Edited in source" })).toBeTruthy();
  });

  it("resolves relative document links against the directory of the opened file path", async () => {
    const relPath = "docs/superpowers/plans/plan.md";
    const verified = { path: relPath, kind: "file" as const };
    const ensureChecked = vi.fn();
    const statStore = {
      subscribe: vi.fn(() => () => {}),
      getSnapshot: vi.fn((_threadId: string, requested: string) =>
        requested === relPath ? verified : null,
      ),
      ensureChecked,
      invalidateMissing: vi.fn(),
      markMissing: vi.fn(),
      dispose: vi.fn(),
    } as unknown as WorkspaceFileStatStore;
    const openFile = vi.fn();
    const opener = {
      threadId: "t1",
      workspaceRoot: null,
      preferredWorktree: null,
      statStore,
      openFile,
    };
    const { container } = render(
      <I18nProvider language="en">
        <WorkspaceFileOpenerProvider value={opener}>
          <MarkdownFileView
            {...baseProps}
            draft="[Plan](../plans/plan.md)"
            path="docs/superpowers/specs/design.md"
          />
        </WorkspaceFileOpenerProvider>
      </I18nProvider>,
    );

    const link = await waitFor(() => {
      const el = container.querySelector<HTMLElement>("[role='link']");
      expect(el).not.toBeNull();
      return el!;
    });
    expect(ensureChecked).toHaveBeenCalledWith("t1", relPath, null);
    fireEvent.click(link);
    expect(openFile).toHaveBeenCalledWith(relPath, { line: undefined });
  });
});
