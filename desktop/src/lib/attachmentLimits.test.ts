import { describe, expect, it } from "vitest";
import {
  ATTACHMENT_EXTENSIONS,
  attachmentProblem,
  classifyDroppedPaths,
  fileNameOf,
  imageAttachmentProblem,
  MAX_ATTACHMENT_BYTES,
  pendingKindFromPath,
} from "./attachmentLimits";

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
