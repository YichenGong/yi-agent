import { describe, expect, it } from "vitest";
import {
  katexWoff2OnlyPlugin,
  stripLegacyKatexFonts,
} from "./vite-katex-woff2-only";

describe("stripLegacyKatexFonts", () => {
  it("removes woff and ttf fallbacks while preserving woff2 entries", () => {
    const sample =
      '@font-face{font-display:block;font-family:KaTeX_AMS;font-style:normal;font-weight:400;src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2"),url(fonts/KaTeX_AMS-Regular.woff) format("woff"),url(fonts/KaTeX_AMS-Regular.ttf) format("truetype")}@font-face{font-family:KaTeX_Main;src:url(fonts/KaTeX_Main-Bold.woff2) format("woff2"),url(fonts/KaTeX_Main-Bold.woff) format("woff"),url(fonts/KaTeX_Main-Bold.ttf) format("truetype")}';

    const out = stripLegacyKatexFonts(sample);

    expect(out).toBe(
      '@font-face{font-display:block;font-family:KaTeX_AMS;font-style:normal;font-weight:400;src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2")}@font-face{font-family:KaTeX_Main;src:url(fonts/KaTeX_Main-Bold.woff2) format("woff2")}',
    );
  });

  it("leaves unrelated CSS untouched", () => {
    const css = ".prose { color: red; }";
    expect(stripLegacyKatexFonts(css)).toBe(css);
  });
});

describe("katexWoff2OnlyPlugin", () => {
  it("transforms only katex.min.css on both POSIX and Windows paths", () => {
    const plugin = katexWoff2OnlyPlugin();
    const transform = plugin.transform as (
      code: string,
      id: string,
    ) => { code: string; map: null } | null;

    const input =
      '@font-face{src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2"),url(fonts/KaTeX_AMS-Regular.woff) format("woff"),url(fonts/KaTeX_AMS-Regular.ttf) format("truetype")}';

    const posixRes = transform(
      input,
      "/repo/desktop/node_modules/katex/dist/katex.min.css?used",
    );
    expect(posixRes?.code).toBe(
      '@font-face{src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2")}',
    );

    const winRes = transform(
      input,
      "C:\\repo\\desktop\\node_modules\\katex\\dist\\katex.min.css",
    );
    expect(winRes?.code).toBe(
      '@font-face{src:url(fonts/KaTeX_AMS-Regular.woff2) format("woff2")}',
    );

    expect(transform(input, "/repo/desktop/src/index.css")).toBeNull();
  });
});
