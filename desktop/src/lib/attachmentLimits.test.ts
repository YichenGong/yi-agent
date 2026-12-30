import { describe, expect, it } from "vitest";
import {
  ATTACHMENT_EXTENSIONS,
  attachmentProblem,
  classifyDroppedPaths,
  fileNameOf,
  imageAttachmentProblem,
  joinWorkspacePath,
  MAX_ATTACHMENT_BYTES,
  MAX_IMAGE_BYTES,
  pendingAttachmentFromFsEntry,
  pendingKindFromPath,
} from "./attachmentLimits";
import type { ThreadFsEntry } from "./generated/ThreadFsEntry";

describe("fileNameOf", () => {
  it("takes the last path segment on posix and windows", () => {
    expect(fileNameOf("/Users/me/报告.pdf")).toBe("报告.pdf");
    expect(fileNameOf("C:\\Users\\me\\report.docx")).toBe("report.docx");
  });
});

describe("attachmentProblem", () => {
  it("accepts a supported document under the size limit", () => {
    expect(attachmentProblem("/tmp/报告.pdf", 1024)).toBeNull();
  });

  it("rejects an unsupported extension", () => {
    const problem = attachmentProblem("/tmp/movie.mov", 1024);
    expect(problem).toContain("mov");
  });

  it("rejects a file over the limit and names the limit", () => {
    const problem = attachmentProblem("/tmp/报告.pdf", MAX_ATTACHMENT_BYTES + 1);
    expect(problem).not.toBeNull();
    expect(problem).toContain("50 MB");
  });

  it("is case-insensitive about the extension", () => {
    expect(attachmentProblem("/tmp/REPORT.PDF", 1)).toBeNull();
  });
});

describe("imageAttachmentProblem", () => {
  it("accepts images but rejects a document-only extension for the image picker", () => {
    expect(imageAttachmentProblem("/tmp/a.png", 100)).toBeNull();
    expect(imageAttachmentProblem("/tmp/a.jpg", 100)).toBeNull();
    expect(imageAttachmentProblem("/tmp/a.pdf", 100)).toMatch(/不支持/);
    expect(imageAttachmentProblem("/tmp/a.png", 21 * 1024 * 1024)).toMatch(/20 MB/);
  });
  it("is case-insensitive and names the limit", () => {
    expect(imageAttachmentProblem("/tmp/A.PNG", 1)).toBeNull();
    expect(imageAttachmentProblem("/tmp/a.txt", 1)).toMatch(/不支持/);
    expect(imageAttachmentProblem("/tmp/a.png", 20 * 1024 * 1024)).toBeNull();
  });
});

describe("pendingKindFromPath", () => {
  it("classifies by extension, case-insensitively, over disjoint lists", () => {
    expect(pendingKindFromPath("/tmp/a.PNG")).toBe("image");
    expect(pendingKindFromPath("/tmp/a.jpeg")).toBe("image");
    expect(pendingKindFromPath("/tmp/报告.pdf")).toBe("document");
    expect(pendingKindFromPath("/tmp/notes.md")).toBe("document");
    expect(pendingKindFromPath("/tmp/a.xlsx")).toBe("document");
    expect(pendingKindFromPath("/tmp/a.xls")).toBe("document");
    expect(pendingKindFromPath("/tmp/a.xlsm")).toBe("document");
    expect(pendingKindFromPath("/tmp/a.xlsb")).toBe("document");
    expect(pendingKindFromPath("/tmp/a.ods")).toBe("document");
  });
});

describe("ATTACHMENT_EXTENSIONS", () => {
  it("covers the formats read_document supports", () => {
    for (const ext of [
      "pdf",
      "docx",
      "xlsx",
      "xls",
      "xlsm",
      "xlsb",
      "ods",
      "txt",
      "md",
      "csv",
      "html",
      "htm",
      "rtf",
    ]) {
      expect(ATTACHMENT_EXTENSIONS).toContain(ext);
      expect(attachmentProblem(`/tmp/sample.${ext}`, 1024)).toBeNull();
      expect(pendingKindFromPath(`/tmp/sample.${ext}`)).toBe("document");
    }
  });
});

describe("classifyDroppedPaths", () => {
  it("routes whitelisted documents and images to attachments and others to textPaths", () => {
    const res = classifyDroppedPaths([
      "/tmp/10_ES_2021.PDF",
      "/tmp/photo.png",
      "/Users/me/My Docs",
      "/repo/src/main.rs",
      "/tmp/notes.md",
      "/tmp/diagram.WEBP",
    ]);

    expect(res.attachments).toEqual([
      { path: "/tmp/10_ES_2021.PDF", name: "10_ES_2021.PDF", size: 0, kind: "document" },
      { path: "/tmp/photo.png", name: "photo.png", size: 0, kind: "image" },
      { path: "/tmp/notes.md", name: "notes.md", size: 0, kind: "document" },
      { path: "/tmp/diagram.WEBP", name: "diagram.WEBP", size: 0, kind: "image" },
    ]);
    expect(res.textPaths).toEqual(["/Users/me/My Docs", "/repo/src/main.rs"]);
  });

  it("deduplicates identical attachment paths within a single drop while keeping order", () => {
    const res = classifyDroppedPaths([
      "/tmp/a.pdf",
      "/tmp/a.pdf",
      "/tmp/b.jpg",
      "/tmp/b.jpg",
    ]);
    expect(res.attachments).toEqual([
      { path: "/tmp/a.pdf", name: "a.pdf", size: 0, kind: "document" },
      { path: "/tmp/b.jpg", name: "b.jpg", size: 0, kind: "image" },
    ]);
    expect(res.textPaths).toEqual([]);
  });

  it("handles empty input", () => {
    expect(classifyDroppedPaths([])).toEqual({ attachments: [], textPaths: [] });
  });
});

describe("joinWorkspacePath", () => {
  it("joins posix root and relative paths with a single separator", () => {
    expect(joinWorkspacePath("/repo", "src/a.ts")).toBe("/repo/src/a.ts");
    expect(joinWorkspacePath("/repo/", "src/a.ts")).toBe("/repo/src/a.ts");
    expect(joinWorkspacePath("/repo///", "src/a.ts")).toBe("/repo/src/a.ts");
    expect(joinWorkspacePath("/", "src/a.ts")).toBe("/src/a.ts");
  });

  it("joins windows roots with backslashes and collapses trailing separators", () => {
    expect(joinWorkspacePath("C:\\repo", "src/a.ts")).toBe("C:\\repo\\src\\a.ts");
    expect(joinWorkspacePath("C:\\repo\\", "src/a.ts")).toBe("C:\\repo\\src\\a.ts");
    expect(joinWorkspacePath("C:\\repo", "src\\a.ts")).toBe("C:\\repo\\src\\a.ts");
  });
});

describe("pendingAttachmentFromFsEntry", () => {
  const entry = (over: Partial<ThreadFsEntry>): ThreadFsEntry => ({
    name: "a.ts",
    path: "src/a.ts",
    isDir: false,
    size: 10,
    modifiedMs: 1,
    ...over,
  });

  it("maps an image entry to kind image with its absolute path", () => {
    const res = pendingAttachmentFromFsEntry("/repo", entry({ name: "pic.png", path: "assets/pic.png", size: 2048 }));
    expect(res).toEqual({
      attachment: { path: "/repo/assets/pic.png", name: "pic.png", size: 2048, kind: "image" },
    });
  });

  it("rejects an image over the image size limit", () => {
    const res = pendingAttachmentFromFsEntry(
      "/repo",
      entry({ name: "big.png", path: "big.png", size: MAX_IMAGE_BYTES + 1 }),
    );
    expect(res).toEqual({ error: "图片超过 20 MB 上限" });
  });

  it("maps code files and extensionless files to kind document", () => {
    for (const [name, path] of [
      ["main.rs", "src/main.rs"],
      ["app.tsx", "src/app.tsx"],
      ["Makefile", "Makefile"],
      ["data.json", "data.json"],
    ] as const) {
      expect(pendingAttachmentFromFsEntry("/repo", entry({ name, path, size: 100 }))).toEqual({
        attachment: { path: `/repo/${path}`, name, size: 100, kind: "document" },
      });
    }
  });

  it("rejects a regular file over the attachment size limit", () => {
    const res = pendingAttachmentFromFsEntry(
      "/repo",
      entry({ name: "huge.rs", path: "huge.rs", size: MAX_ATTACHMENT_BYTES + 1 }),
    );
    expect(res).toEqual({ error: "文件超过 50 MB 上限" });
  });

  it("maps a directory to kind directory using its relative path as name and size 0", () => {
    const res = pendingAttachmentFromFsEntry(
      "/repo",
      entry({ name: "components", path: "src/components", isDir: true, size: null }),
    );
    expect(res).toEqual({
      attachment: { path: "/repo/src/components", name: "src/components", size: 0, kind: "directory" },
    });
  });

  it("treats an unknown (null) file size as 0 without tripping size limits", () => {
    const res = pendingAttachmentFromFsEntry(
      "/repo",
      entry({ name: "unknown.bin", path: "unknown.bin", size: null }),
    );
    expect(res).toEqual({
      attachment: { path: "/repo/unknown.bin", name: "unknown.bin", size: 0, kind: "document" },
    });
  });

  it("joins a windows workspace root for directory and file entries", () => {
    expect(
      pendingAttachmentFromFsEntry(
        "C:\\repo\\",
        entry({ name: "src", path: "src", isDir: true, size: null }),
      ),
    ).toEqual({
      attachment: { path: "C:\\repo\\src", name: "src", size: 0, kind: "directory" },
    });
  });
});
