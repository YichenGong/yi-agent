import { describe, expect, it } from "vitest";
import {
  derivePreferredWorktreeFromItems,
  dirNameOf,
  markdownUrlTransform,
  parseInlineCodeFileRef,
  parseMarkdownFileHref,
} from "./workspaceFileLink";

describe("markdownUrlTransform", () => {
  it("preserves http(s), file:, relative paths, and filename:line", () => {
    expect(markdownUrlTransform("https://example.com")).toBe("https://example.com");
    expect(markdownUrlTransform("file:///Users/a/repo/spec.md")).toBe("file:///Users/a/repo/spec.md");
    expect(markdownUrlTransform("docs/spec.md")).toBe("docs/spec.md");
    expect(markdownUrlTransform("CLAUDE.md:42")).toBe("CLAUDE.md:42");
    expect(markdownUrlTransform("src/App.tsx:10:5")).toBe("src/App.tsx:10:5");
  });

  it("preserves root-level and subdirectory filenames with line and anchor", () => {
    expect(markdownUrlTransform("CLAUDE.md:42#heading")).toBe("CLAUDE.md:42#heading");
    expect(markdownUrlTransform("docs/spec.md:42#heading")).toBe("docs/spec.md:42#heading");
  });

  it("blocks dangerous schemes", () => {
    expect(markdownUrlTransform("javascript:alert(1)")).toBe("");
    expect(markdownUrlTransform("data:text/html,hi")).toBe("");
    expect(markdownUrlTransform("vbscript:msgbox(1)")).toBe("");
    expect(markdownUrlTransform("java\tscript:alert(1)")).toBe("");
    expect(markdownUrlTransform("javascript:alert(1)#heading")).toBe("");
  });
});

describe("parseMarkdownFileHref", () => {
  const root = "/Users/dev/yi-agent";

  it("normalizes relative, baseDir, anchor, and line suffix", () => {
    expect(parseMarkdownFileHref("docs/spec.md", { workspaceRoot: root })).toEqual({
      relPath: "docs/spec.md",
    });
    expect(
      parseMarkdownFileHref("./plan.md#section-1", {
        workspaceRoot: root,
        baseDir: "docs/superpowers",
      }),
    ).toEqual({ relPath: "docs/superpowers/plan.md" });
    expect(
      parseMarkdownFileHref("CLAUDE.md:42#heading", { workspaceRoot: root }),
    ).toEqual({ relPath: "CLAUDE.md", line: 42 });
    expect(
      parseMarkdownFileHref("../App.tsx:42:3", {
        workspaceRoot: root,
        baseDir: "desktop/src/components",
      }),
    ).toEqual({ relPath: "desktop/src/App.tsx", line: 42 });
  });

  it("strips file:// and workspaceRoot absolute prefixes", () => {
    expect(
      parseMarkdownFileHref("file:///Users/dev/yi-agent/docs/a%20b.md", { workspaceRoot: root }),
    ).toEqual({ relPath: "docs/a b.md" });
    expect(
      parseMarkdownFileHref("/Users/dev/yi-agent/CLAUDE.md:12", { workspaceRoot: root }),
    ).toEqual({ relPath: "CLAUDE.md", line: 12 });
    expect(
      parseMarkdownFileHref("/Users/dev/other/CLAUDE.md", { workspaceRoot: root }),
    ).toBeNull();
    expect(
      parseMarkdownFileHref("file://localhost/Users/dev/yi-agent/CLAUDE.md", { workspaceRoot: root }),
    ).toEqual({ relPath: "CLAUDE.md" });
    expect(
      parseMarkdownFileHref("/Users/dev/yi-agent/CLAUDE.md", { workspaceRoot: null }),
    ).toBeNull();
    expect(parseMarkdownFileHref("mailto:dev@example.com", { workspaceRoot: root })).toBeNull();
    expect(parseMarkdownFileHref("docs/a%ZZb.md", { workspaceRoot: root })).toEqual({
      relPath: "docs/a%ZZb.md",
    });
  });

  it("rejects http(s), dangerous schemes, and escaping ..", () => {
    expect(parseMarkdownFileHref("https://example.com/a.md", { workspaceRoot: root })).toBeNull();
    expect(parseMarkdownFileHref("javascript:alert(1)", { workspaceRoot: root })).toBeNull();
    expect(parseMarkdownFileHref("../../etc/passwd", { workspaceRoot: root })).toBeNull();
    expect(parseMarkdownFileHref("#only-anchor", { workspaceRoot: root })).toBeNull();
  });
});

describe("parseInlineCodeFileRef", () => {
  const root = "/Users/dev/yi-agent";

  it("accepts workspace file paths and known root filenames", () => {
    expect(parseInlineCodeFileRef("docs/superpowers/specs/foo.md", { workspaceRoot: root })).toEqual({
      relPath: "docs/superpowers/specs/foo.md",
    });
    expect(parseInlineCodeFileRef("CLAUDE.md", { workspaceRoot: root })).toEqual({
      relPath: "CLAUDE.md",
    });
    expect(parseInlineCodeFileRef("src/App.tsx:88", { workspaceRoot: root })).toEqual({
      relPath: "src/App.tsx",
      line: 88,
    });
  });

  it("rejects commands, npm scopes, dates, ratios, and urls", () => {
    expect(parseInlineCodeFileRef("@tauri-apps/plugin-opener", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("2026/12/30", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("1/2", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("git status", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("https://a.com/b.md", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("docs/superpowers/", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("FOO=bar/baz", { workspaceRoot: root })).toBeNull();
    expect(parseInlineCodeFileRef("key=docs/spec.md", { workspaceRoot: root })).toBeNull();
  });
});

describe("derivePreferredWorktreeFromItems & dirNameOf", () => {
  it("extracts latest worktree prefix from write/edit tool calls", () => {
    const items = [
      { type: "toolCall", name: "write", arguments: { path: ".worktrees/feat-a/docs/spec.md" } },
      { type: "toolCall", name: "edit", arguments: { path: "/Users/dev/repo/.worktrees/kanban/c1/a.rs" } },
    ];
    expect(derivePreferredWorktreeFromItems(items, "/Users/dev/repo")).toBe(
      ".worktrees/kanban/c1",
    );
    expect(dirNameOf("docs/superpowers/spec.md")).toBe("docs/superpowers");
    expect(dirNameOf("CLAUDE.md")).toBe("");
  });

  it("accepts real Item shape (input) and bash cwd/worktree command tokens", () => {
    const items = [
      {
        type: "toolCall",
        name: "write",
        input: { path: ".worktrees/feat-a/docs/spec.md" },
      },
      { type: "toolCall", name: "bash", input: { cwd: "/Users/dev/repo/.worktrees/kanban-merge/c2" } },
    ];
    expect(derivePreferredWorktreeFromItems(items, "/Users/dev/repo")).toBe(
      ".worktrees/kanban-merge/c2",
    );
    expect(
      derivePreferredWorktreeFromItems(
        [{ type: "toolCall", name: "bash", input: { command: "cd .worktrees/feat-b && cargo test" } }],
        "/Users/dev/repo",
      ),
    ).toBe(".worktrees/feat-b");
    expect(
      derivePreferredWorktreeFromItems(
        [{ type: "toolCall", name: "write", input: { path: "docs/spec.md" } }],
        "/Users/dev/repo",
      ),
    ).toBeNull();
    // workspaceRoot 已知时，根外仓库的 .worktrees 不应被采纳。
    expect(
      derivePreferredWorktreeFromItems(
        [{ type: "toolCall", name: "write", input: { path: "/Users/dev/other/.worktrees/feat-x/a.md" } }],
        "/Users/dev/repo",
      ),
    ).toBeNull();
  });
});
