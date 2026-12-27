import { afterEach, describe, expect, it, vi } from "vitest";
import { shortenPath } from "./shortenPath";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("shortenPath", () => {
  it("normalizes macOS and Linux home directories to ~", () => {
    expect(shortenPath("/Users/alice")).toBe("~");
    expect(shortenPath("/home/alice")).toBe("~");
    expect(shortenPath("/Users/alice/proj")).toBe("~/proj");
  });

  it("abbreviates long home paths keeping first and last segments", () => {
    expect(
      shortenPath("/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/scratch-proj"),
    ).toBe("~/Documents/…/scratch-proj");
  });

  it("abbreviates long non-home absolute paths keeping first and last segments", () => {
    expect(shortenPath("/var/lib/docker/volumes/production/app-data")).toBe("/var/…/app-data");
  });

  it("keeps short absolute and relative paths untouched", () => {
    expect(shortenPath("/w")).toBe("/w");
    expect(shortenPath("src/App.tsx")).toBe("src/App.tsx");
    expect(shortenPath("~/Documents/app")).toBe("~/Documents/app");
  });

  it("normalizes Windows home paths, keeping short ones intact", () => {
    // Short Windows home path: normalizes to `~` but stays untouched (<= maxLength).
    expect(shortenPath("C:\\Users\\alice\\proj")).toBe("~/proj");
    // Long enough to exceed maxLength: first and last segments kept.
    expect(
      shortenPath("C:\\Users\\alice\\Documents\\TechnicalStuff\\projects\\personalProjects\\scratch-proj"),
    ).toBe("~/Documents/…/scratch-proj");
  });

  it("keeps the native backslash separators when asked (Windows rendering)", () => {
    // Windows 资源管理器里复制出来的路径是反斜杠；状态栏原样展示，用户一眼能
    // 对上自己刚敲过的命令，也不会把 `D:/work/...` 当成另一条路径。
    expect(
      shortenPath("D:\\work\\project\\src", { keepNativeSeparators: true }),
    ).toBe("D:\\work\\project\\src");
    expect(
      shortenPath("D:\\Users\\alice\\proj", { keepNativeSeparators: true }),
    ).toBe("~\\proj");
    expect(
      shortenPath(
        "C:\\Users\\alice\\Documents\\TechnicalStuff\\projects\\personalProjects\\scratch-proj",
        { keepNativeSeparators: true },
      ),
    ).toBe("~\\Documents\\…\\scratch-proj");
    // 非 home 的 Windows 绝对路径同样保留原生分隔符。
    expect(
      shortenPath("D:\\work\\project\\src\\very\\deep\\nested\\module", {
        keepNativeSeparators: true,
      }),
    ).toBe("D:\\…\\module");
  });

  it("does not rewrite POSIX paths to backslashes on Windows rendering", () => {
    // 只有原本就用反斜杠的路径才换回 `\`；`/Users/...` 在 Windows 前端上
    // （例如远端 SSH 槽位）仍保持 `/`。
    expect(
      shortenPath("/Users/alice/proj", { keepNativeSeparators: true }),
    ).toBe("~/proj");
  });

  it("preserves Windows drive roots instead of degrading them to bare drive letters", () => {
    // `C:`（无分隔符）是 drive-relative 路径，和根目录 `C:\` 语义不同。
    expect(shortenPath("C:\\")).toBe("C:\\");
    expect(shortenPath("C:/", { keepNativeSeparators: false })).toBe("C:/");
    expect(shortenPath("C:\\", { keepNativeSeparators: true })).toBe("C:\\");
    expect(shortenPath("C:/", { keepNativeSeparators: true })).toBe("C:/");
  });

  it("strips the Windows verbatim prefix before shortening", () => {
    expect(
      shortenPath("\\\\?\\C:\\Users\\alice\\projects\\repo", {
        maxLength: 24,
        keepNativeSeparators: true,
      }),
    ).toBe("~\\projects\\repo");
    // `\\?\UNC\` 还原成普通 UNC，再按 UNC 规则缩写。
    expect(
      shortenPath("\\\\?\\UNC\\server\\share\\a\\b\\c\\file.txt", {
        maxLength: 24,
        keepNativeSeparators: true,
      }),
    ).toBe("\\\\server\\share\\…\\file.txt");
  });

  it("preserves the UNC server/share prefix when abbreviating", () => {
    expect(
      shortenPath("\\\\server\\share\\a\\b\\c\\file.txt", {
        maxLength: 24,
        keepNativeSeparators: true,
      }),
    ).toBe("\\\\server\\share\\…\\file.txt");
  });

  it("normalizes mixed separators in Windows paths and abbreviates long ones", () => {
    // `C:/Users\alice\...` 归一后先走 home 归一，剩余 15 字符无需省略。
    expect(
      shortenPath("C:/Users\\alice\\a\\b\\c\\file.ts", {
        maxLength: 24,
        keepNativeSeparators: true,
      }),
    ).toBe("~\\a\\b\\c\\file.ts");
    // 非 home 的混合分隔符长路径：归一化后中段省略，仍用原生 `\` 输出。
    expect(
      shortenPath("C:/work\\project\\src\\very\\deep\\nested\\module", {
        maxLength: 24,
        keepNativeSeparators: true,
      }),
    ).toBe("C:\\…\\module");
  });

  it("abbreviates relative backslash paths on Windows rendering", () => {
    expect(
      shortenPath("src\\components\\deep\\nested\\File.tsx", {
        maxLength: 24,
        keepNativeSeparators: true,
      }),
    ).toBe("src\\…\\File.tsx");
  });

  it("leaves separator-only roots and non-Windows backslash literals alone", () => {
    expect(shortenPath("\\\\")).toBe("\\\\");
    expect(shortenPath("//")).toBe("//");
    // keepNativeSeparators=false：盘符路径仍归一成 `/`，但不改写成本机反斜杠。
    expect(
      shortenPath("C:\\work\\project\\src\\very\\deep\\nested\\module", {
        keepNativeSeparators: false,
      }),
    ).toBe("C:/…/module");
    // 非 Windows 渲染下，含反斜杠的非盘符字符串不当作 Windows 路径折叠。
    expect(shortenPath("a\\b\\c\\d\\e", { keepNativeSeparators: false })).toBe("a\\b\\c\\d\\e");
  });

  it("keeps the native separators by default on a Windows platform", () => {
    vi.stubGlobal("navigator", {
      userAgent:
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Edg/120.0",
    });
    try {
      expect(shortenPath("D:\\work\\project\\src")).toBe("D:\\work\\project\\src");
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
