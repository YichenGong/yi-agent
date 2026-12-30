import { describe, expect, it, vi } from "vitest";
import {
  classifyFileKind,
  deleteThreadFsEntry,
  formatFileSize,
  highlightLanguageForPath,
  importExternalFiles,
  isSvgPath,
  listThreadDir,
  moveThreadFsEntry,
  readThreadBinaryFile,
  readThreadTextFile,
  ThreadFsError,
  writeThreadTextFile,
} from "./threadFs";

/** 与 `readThreadBinaryFile` 默认分片一致的 256 KiB。 */
const BINARY_CHUNK_BYTES = 256 * 1024;

describe("classifyFileKind", () => {
  it("maps markdown, image, pdf, and code extensions", () => {
    expect(classifyFileKind("README.md")).toBe("markdown");
    expect(classifyFileKind("docs/guide.MDX")).toBe("markdown");
    expect(classifyFileKind("assets/logo.png")).toBe("image");
    expect(classifyFileKind("icons/mark.svg")).toBe("image");
    expect(isSvgPath("icons/mark.SVG")).toBe(true);
    expect(classifyFileKind("reports/q4.pdf")).toBe("pdf");
    expect(classifyFileKind("src/main.rs")).toBe("code");
    expect(highlightLanguageForPath("src/main.rs")).toBe("rust");
    expect(highlightLanguageForPath("src/app.tsx")).toBe("typescript");
  });

  it("is case-insensitive and treats unknown / dotfiles / missing ext as code", () => {
    expect(classifyFileKind("docs/NOTES.MARKDOWN")).toBe("markdown");
    expect(classifyFileKind("assets/PHOTO.JPEG")).toBe("image");
    expect(classifyFileKind("assets/ANIM.GIF")).toBe("image");
    expect(classifyFileKind("assets/PIC.WEBP")).toBe("image");
    expect(classifyFileKind("reports/REPORT.PDF")).toBe("pdf");
    expect(classifyFileKind(".gitignore")).toBe("code");
    expect(classifyFileKind("Makefile")).toBe("code");
    expect(classifyFileKind("dir.with.dots/README")).toBe("code");
    expect(isSvgPath("icons/mark.png")).toBe(false);
    expect(isSvgPath("icons/svg")).toBe(false);
  });

  it("maps highlight.js language ids and returns null for unknown files", () => {
    expect(highlightLanguageForPath("src/main.rs")).toBe("rust");
    expect(highlightLanguageForPath("src/APP.TSX")).toBe("typescript");
    expect(highlightLanguageForPath("src/index.ts")).toBe("typescript");
    expect(highlightLanguageForPath("src/index.js")).toBe("javascript");
    expect(highlightLanguageForPath("src/index.jsx")).toBe("javascript");
    expect(highlightLanguageForPath("script.py")).toBe("python");
    expect(highlightLanguageForPath("main.go")).toBe("go");
    expect(highlightLanguageForPath("package.json")).toBe("json");
    expect(highlightLanguageForPath("README.md")).toBe("markdown");
    expect(highlightLanguageForPath("styles.css")).toBe("css");
    expect(highlightLanguageForPath("index.html")).toBe("xml");
    expect(highlightLanguageForPath("config.yml")).toBe("yaml");
    expect(highlightLanguageForPath("config.yaml")).toBe("yaml");
    expect(highlightLanguageForPath("run.sh")).toBe("bash");
    expect(highlightLanguageForPath("Cargo.toml")).toBe("ini");
    expect(highlightLanguageForPath("main.c")).toBe("c");
    expect(highlightLanguageForPath("main.h")).toBe("c");
    expect(highlightLanguageForPath("main.cpp")).toBe("cpp");
    expect(highlightLanguageForPath("Main.java")).toBe("java");
    expect(highlightLanguageForPath("app.rb")).toBe("ruby");
    expect(highlightLanguageForPath("index.php")).toBe("php");
    expect(highlightLanguageForPath("schema.sql")).toBe("sql");
    expect(highlightLanguageForPath("App.swift")).toBe("swift");
    expect(highlightLanguageForPath("Main.kt")).toBe("kotlin");
    expect(highlightLanguageForPath("data.xml")).toBe("xml");
    expect(highlightLanguageForPath("Dockerfile")).toBe("dockerfile");
    expect(highlightLanguageForPath("notes.unknownext")).toBeNull();
    expect(highlightLanguageForPath("Makefile")).toBeNull();
  });
});

describe("formatFileSize", () => {
  it("formats bytes, KB, and MB with one decimal for scaled units", () => {
    expect(formatFileSize(0)).toBe("0 B");
    expect(formatFileSize(512)).toBe("512 B");
    expect(formatFileSize(1023)).toBe("1023 B");
    expect(formatFileSize(1024)).toBe("1.0 KB");
    expect(formatFileSize(Math.round(1.2 * 1024))).toBe("1.2 KB");
    expect(formatFileSize(2 * 1024 * 1024)).toBe("2.0 MB");
    expect(formatFileSize(5 * 1024 * 1024 * 1024)).toBe("5.0 GB");
  });

  it("clamps negative or non-finite input to 0 B", () => {
    expect(formatFileSize(-10)).toBe("0 B");
    expect(formatFileSize(Number.NaN)).toBe("0 B");
    expect(formatFileSize(Number.POSITIVE_INFINITY)).toBe("0 B");
  });
});

describe("listThreadDir", () => {
  it("sends explicit defaults for path and includeHidden", async () => {
    const payload = {
      root: "/repo",
      path: "",
      entries: [
        { name: "src", path: "src", isDir: true, size: null, modifiedMs: null },
        { name: "README.md", path: "README.md", isDir: false, size: 10, modifiedMs: 5 },
      ],
    };
    const call = vi.fn().mockResolvedValue(payload);

    await expect(listThreadDir(call, "t1")).resolves.toEqual(payload);
    expect(call).toHaveBeenCalledWith("thread/fs/list", {
      threadId: "t1",
      path: "",
      includeHidden: false,
    });
  });

  it("forwards explicit path and includeHidden", async () => {
    const call = vi.fn().mockResolvedValue({ root: "/repo", path: "src", entries: [] });

    await listThreadDir(call, "t1", "src", true);
    expect(call).toHaveBeenCalledWith("thread/fs/list", {
      threadId: "t1",
      path: "src",
      includeHidden: true,
    });
  });

  it("wraps rejections into ThreadFsError", async () => {
    const call = vi.fn().mockRejectedValue(new Error("boom"));
    await expect(listThreadDir(call, "t1")).rejects.toBeInstanceOf(ThreadFsError);
  });
});

describe("readThreadTextFile", () => {
  it("calls thread/fs/readText with threadId and path", async () => {
    const payload = { path: "README.md", content: "# hi", size: 4, modifiedMs: 1700000000 };
    const call = vi.fn().mockResolvedValue(payload);

    await expect(readThreadTextFile(call, "t1", "README.md")).resolves.toEqual(payload);
    expect(call).toHaveBeenCalledWith("thread/fs/readText", {
      threadId: "t1",
      path: "README.md",
    });
  });
});

describe("writeThreadTextFile", () => {
  it("includes expectedModifiedMs when provided", async () => {
    const payload = { path: "a.md", size: 2, modifiedMs: 1700000001 };
    const call = vi.fn().mockResolvedValue(payload);

    await expect(writeThreadTextFile(call, "t1", "a.md", "hi", 1700000000)).resolves.toEqual(
      payload,
    );
    expect(call).toHaveBeenCalledWith("thread/fs/writeText", {
      threadId: "t1",
      path: "a.md",
      content: "hi",
      expectedModifiedMs: 1700000000,
    });
  });

  it("omits expectedModifiedMs when undefined (overwrite anyway)", async () => {
    const call = vi.fn().mockResolvedValue({ path: "a.md", size: 2, modifiedMs: 1700000002 });

    await writeThreadTextFile(call, "t1", "a.md", "hi");
    expect(call).toHaveBeenCalledWith("thread/fs/writeText", {
      threadId: "t1",
      path: "a.md",
      content: "hi",
    });
    const params = call.mock.calls[0][1] as Record<string, unknown>;
    expect("expectedModifiedMs" in params).toBe(false);
  });
});

describe("readThreadBinaryFile", () => {
  it("reassembles multi-chunk base64 responses into exact bytes", async () => {
    const call = vi
      .fn()
      .mockResolvedValueOnce({
        path: "doc.pdf",
        mime: "application/pdf",
        totalBytes: 6,
        offset: 0,
        dataBase64: btoa("abc"),
        eof: false,
      })
      .mockResolvedValueOnce({
        path: "doc.pdf",
        mime: "application/pdf",
        totalBytes: 6,
        offset: 3,
        dataBase64: btoa("def"),
        eof: true,
      });

    const result = await readThreadBinaryFile(call, "t1", "doc.pdf");
    expect(result.mime).toBe("application/pdf");
    expect(new TextDecoder().decode(result.bytes)).toBe("abcdef");
    expect(result.totalBytes).toBe(6);
    expect(call).toHaveBeenCalledTimes(2);
    expect(call).toHaveBeenNthCalledWith(1, "thread/fs/readBinary", {
      threadId: "t1",
      path: "doc.pdf",
      offset: 0,
      maxBytes: BINARY_CHUNK_BYTES,
    });
    expect(call).toHaveBeenNthCalledWith(2, "thread/fs/readBinary", {
      threadId: "t1",
      path: "doc.pdf",
      offset: 3,
      maxBytes: BINARY_CHUNK_BYTES,
    });
  });

  it("preserves arbitrary byte values through base64 decoding", async () => {
    const raw = new Uint8Array([0x00, 0xff, 0x80, 0x7f, 0xfe]);
    const base64 = btoa(String.fromCharCode(...raw));
    const call = vi.fn().mockResolvedValueOnce({
      path: "a.png",
      mime: "image/png",
      totalBytes: raw.length,
      offset: 0,
      dataBase64: base64,
      eof: true,
    });

    const result = await readThreadBinaryFile(call, "t1", "a.png");
    expect(Array.from(result.bytes)).toEqual(Array.from(raw));
    expect(result.totalBytes).toBe(raw.length);
    expect(call).toHaveBeenCalledTimes(1);
  });

  it("rejects with AbortError without calling RPC when signal already aborted", async () => {
    const controller = new AbortController();
    controller.abort();
    const call = vi.fn();

    await expect(
      readThreadBinaryFile(call, "t1", "doc.pdf", controller.signal),
    ).rejects.toMatchObject({ name: "AbortError" });
    expect(call).not.toHaveBeenCalled();
  });

  it("stops between chunks when aborted mid-transfer", async () => {
    const controller = new AbortController();
    const call = vi.fn().mockImplementation(async () => {
      controller.abort();
      return {
        path: "doc.pdf",
        mime: "application/pdf",
        totalBytes: 6,
        offset: 0,
        dataBase64: btoa("abc"),
        eof: false,
      };
    });

    await expect(
      readThreadBinaryFile(call, "t1", "doc.pdf", controller.signal),
    ).rejects.toMatchObject({ name: "AbortError" });
    expect(call).toHaveBeenCalledTimes(1);
  });

  it("throws instead of looping forever on an empty non-eof chunk", async () => {
    const call = vi.fn().mockResolvedValue({
      path: "doc.pdf",
      mime: "application/pdf",
      totalBytes: 6,
      offset: 0,
      dataBase64: "",
      eof: false,
    });

    await expect(readThreadBinaryFile(call, "t1", "doc.pdf")).rejects.toBeInstanceOf(
      ThreadFsError,
    );
    expect(call).toHaveBeenCalledTimes(1);
  });

  it("wraps RPC rejection into ThreadFsError", async () => {
    const call = vi.fn().mockRejectedValue({
      code: -32000,
      message: "file too large",
      data: { code: "file_too_large", size: 40000000, maxBytes: 33554432 },
    });

    await expect(readThreadBinaryFile(call, "t1", "big.pdf")).rejects.toMatchObject({
      name: "ThreadFsError",
      code: "file_too_large",
      size: 40000000,
      maxBytes: 33554432,
    });
  });
});

describe("moveThreadFsEntry", () => {
  it("sends thread/fs/move with explicit default overwrite false", async () => {
    const payload = { fromPath: "src/a.ts", toPath: "lib/a.ts", moved: true };
    const call = vi.fn().mockResolvedValue(payload);

    await expect(moveThreadFsEntry(call, "t1", "src/a.ts", "lib")).resolves.toEqual(payload);
    expect(call).toHaveBeenCalledWith("thread/fs/move", {
      threadId: "t1",
      sourcePath: "src/a.ts",
      targetDir: "lib",
      overwrite: false,
    });
  });

  it("forwards overwrite true", async () => {
    const payload = { fromPath: "a.md", toPath: "dst/a.md", moved: true };
    const call = vi.fn().mockResolvedValue(payload);

    await expect(moveThreadFsEntry(call, "t1", "a.md", "dst", true)).resolves.toEqual(payload);
    expect(call).toHaveBeenCalledWith("thread/fs/move", {
      threadId: "t1",
      sourcePath: "a.md",
      targetDir: "dst",
      overwrite: true,
    });
  });

  it("wraps rejections into ThreadFsError", async () => {
    const call = vi.fn().mockRejectedValue(new Error("boom"));
    await expect(moveThreadFsEntry(call, "t1", "a.md", "")).rejects.toBeInstanceOf(ThreadFsError);
  });
});

describe("importExternalFiles", () => {
  it("sends thread/fs/importExternal with explicit default overwrite false", async () => {
    const payload = { importedPaths: ["dst/a.txt"], skippedPaths: [] };
    const call = vi.fn().mockResolvedValue(payload);

    await expect(
      importExternalFiles(call, "t1", ["/tmp/a.txt", "/tmp/b.txt"], "dst"),
    ).resolves.toEqual(payload);
    expect(call).toHaveBeenCalledWith("thread/fs/importExternal", {
      threadId: "t1",
      sourcePaths: ["/tmp/a.txt", "/tmp/b.txt"],
      targetDir: "dst",
      overwrite: false,
    });
  });

  it("forwards overwrite true", async () => {
    const payload = { importedPaths: ["a.txt", "b.txt"], skippedPaths: ["b.txt"] };
    const call = vi.fn().mockResolvedValue(payload);

    await expect(importExternalFiles(call, "t1", ["/tmp/a.txt"], "", true)).resolves.toEqual(
      payload,
    );
    expect(call).toHaveBeenCalledWith("thread/fs/importExternal", {
      threadId: "t1",
      sourcePaths: ["/tmp/a.txt"],
      targetDir: "",
      overwrite: true,
    });
  });

  it("wraps rejections into ThreadFsError", async () => {
    const call = vi.fn().mockRejectedValue(new Error("boom"));
    await expect(importExternalFiles(call, "t1", ["/tmp/a.txt"], "")).rejects.toBeInstanceOf(
      ThreadFsError,
    );
  });
});

describe("ThreadFsError parsing", () => {
  it("extracts conflict currentModifiedMs from RPC error data", async () => {
    const call = vi.fn().mockRejectedValue({
      message: "file modified externally",
      data: { code: "conflict", currentModifiedMs: 1700000000 },
    });

    await expect(writeThreadTextFile(call, "t1", "a.md", "hi", 1600000000)).rejects.toMatchObject({
      code: "conflict",
      currentModifiedMs: 1700000000,
    });
  });

  it("is an Error with ThreadFsError name and server message preserved", async () => {
    const call = vi.fn().mockRejectedValue({
      code: -32000,
      message: "file modified externally",
      data: { code: "conflict", currentModifiedMs: 1700000000 },
    });

    const err = await writeThreadTextFile(call, "t1", "a.md", "hi", 1).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(Error);
    expect(err).toBeInstanceOf(ThreadFsError);
    expect((err as ThreadFsError).name).toBe("ThreadFsError");
    expect((err as ThreadFsError).message).toBe("file modified externally");
  });

  it("parses file_too_large size and maxBytes", async () => {
    const call = vi.fn().mockRejectedValue({
      code: -32000,
      message: "file exceeds 2 MiB text limit",
      data: { code: "file_too_large", size: 3000000, maxBytes: 2097152 },
    });

    await expect(readThreadTextFile(call, "t1", "huge.txt")).rejects.toMatchObject({
      code: "file_too_large",
      size: 3000000,
      maxBytes: 2097152,
      message: "file exceeds 2 MiB text limit",
    });
  });

  it("parses binary_file size", async () => {
    const call = vi.fn().mockRejectedValue({
      code: -32000,
      message: "file is binary",
      data: { code: "binary_file", size: 4096 },
    });

    await expect(readThreadTextFile(call, "t1", "img.png")).rejects.toMatchObject({
      code: "binary_file",
      size: 4096,
    });
  });

  it("parses unsupported_binary size", async () => {
    const call = vi.fn().mockRejectedValue({
      code: -32000,
      message: "unsupported binary type",
      data: { code: "unsupported_binary", size: 2048 },
    });

    await expect(readThreadBinaryFile(call, "t1", "archive.bin")).rejects.toMatchObject({
      code: "unsupported_binary",
      size: 2048,
    });
  });

  it("falls back to code unknown for plain Error and unrecognized data", async () => {
    const plain = vi.fn().mockRejectedValue(new Error("connection lost"));
    const err = await readThreadTextFile(plain, "t1", "a.md").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ThreadFsError);
    expect((err as ThreadFsError).code).toBe("unknown");
    expect((err as ThreadFsError).message).toBe("connection lost");
    expect((err as ThreadFsError).size).toBeUndefined();

    const weird = vi.fn().mockRejectedValue({
      message: "something else",
      data: { code: "not_a_known_code" },
    });
    await expect(readThreadTextFile(weird, "t1", "a.md")).rejects.toMatchObject({
      code: "unknown",
    });

    const noMessage = vi.fn().mockRejectedValue({});
    const err2 = await readThreadTextFile(noMessage, "t1", "a.md").catch((e: unknown) => e);
    expect(err2).toBeInstanceOf(ThreadFsError);
    expect((err2 as ThreadFsError).code).toBe("unknown");
    expect(typeof (err2 as ThreadFsError).message).toBe("string");
    expect((err2 as ThreadFsError).message.length).toBeGreaterThan(0);
  });

  it("parses already_exists single targetPath and isDir", async () => {
    const call = vi.fn().mockRejectedValue({
      code: -32602,
      message: "target already exists: dst/a.txt",
      data: { code: "already_exists", targetPath: "dst/a.txt", isDir: false },
    });

    await expect(moveThreadFsEntry(call, "t1", "a.txt", "dst")).rejects.toMatchObject({
      code: "already_exists",
      targetPath: "dst/a.txt",
      isDir: false,
      message: "target already exists: dst/a.txt",
    });
  });

  it("parses already_exists single isDir true", async () => {
    const call = vi.fn().mockRejectedValue({
      message: "target already exists: dst/pkg",
      data: { code: "already_exists", targetPath: "dst/pkg", isDir: true },
    });

    const err = await moveThreadFsEntry(call, "t1", "pkg", "dst").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ThreadFsError);
    expect((err as ThreadFsError).code).toBe("already_exists");
    expect((err as ThreadFsError).targetPath).toBe("dst/pkg");
    expect((err as ThreadFsError).isDir).toBe(true);
    expect((err as ThreadFsError).conflicts).toBeUndefined();
  });

  it("parses already_exists batch conflicts", async () => {
    const call = vi.fn().mockRejectedValue({
      code: -32602,
      message: "target already exists: a.txt, b/c.txt",
      data: { code: "already_exists", conflicts: ["a.txt", "b/c.txt"] },
    });

    const err = await importExternalFiles(call, "t1", ["/tmp/a.txt"], "").catch(
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(ThreadFsError);
    expect((err as ThreadFsError).code).toBe("already_exists");
    expect((err as ThreadFsError).conflicts).toEqual(["a.txt", "b/c.txt"]);
    expect((err as ThreadFsError).targetPath).toBeUndefined();
    expect((err as ThreadFsError).isDir).toBeUndefined();
  });

  it("ignores malformed already_exists structured fields", async () => {
    const call = vi.fn().mockRejectedValue({
      message: "bad data",
      data: { code: "already_exists", targetPath: 42, isDir: "yes", conflicts: [1, "ok", null] },
    });

    const err = await moveThreadFsEntry(call, "t1", "a.txt", "").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ThreadFsError);
    expect((err as ThreadFsError).code).toBe("already_exists");
    expect((err as ThreadFsError).targetPath).toBeUndefined();
    expect((err as ThreadFsError).isDir).toBeUndefined();
    expect((err as ThreadFsError).conflicts).toBeUndefined();
  });

  it("ignores non-numeric structured fields", async () => {
    const call = vi.fn().mockRejectedValue({
      message: "bad data",
      data: { code: "file_too_large", size: "big", maxBytes: null },
    });

    const err = await readThreadTextFile(call, "t1", "a.md").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ThreadFsError);
    expect((err as ThreadFsError).code).toBe("file_too_large");
    expect((err as ThreadFsError).size).toBeUndefined();
    expect((err as ThreadFsError).maxBytes).toBeUndefined();
  });
});

describe("deleteThreadFsEntry", () => {
  it("sends thread/fs/delete with threadId and path and returns the result", async () => {
    const payload = { deleted: true, path: "src/old.ts", isDir: false };
    const call = vi.fn().mockResolvedValue(payload);

    await expect(deleteThreadFsEntry(call, "t1", "src/old.ts")).resolves.toEqual(payload);
    expect(call).toHaveBeenCalledWith("thread/fs/delete", {
      threadId: "t1",
      path: "src/old.ts",
    });
  });

  it("wraps rejections into ThreadFsError", async () => {
    const call = vi.fn().mockRejectedValue(new Error("boom"));
    await expect(deleteThreadFsEntry(call, "t1", "src/old.ts")).rejects.toBeInstanceOf(
      ThreadFsError,
    );
  });
});
