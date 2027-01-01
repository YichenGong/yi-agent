import type { Plugin } from "vite";

const LEGACY_FONT_FALLBACK_RE =
  /,url\([^)]+\.(?:woff|ttf)\)\s*format\(["'](?:woff|truetype)["']\)/g;

/**
 * Strip legacy `.woff` and `.ttf` fallbacks from KaTeX `@font-face` rules,
 * keeping only `.woff2` (natively supported by WKWebView, Chromium, Safari,
 * Firefox, and Edge).
 */
export function stripLegacyKatexFonts(css: string): string {
  return css.replace(LEGACY_FONT_FALLBACK_RE, "");
}

export function katexWoff2OnlyPlugin(): Plugin {
  return {
    name: "katex-woff2-only",
    enforce: "pre",
    transform(code, id) {
      const cleanId = id.split("?", 1)[0];
      if (
        !cleanId.endsWith("/katex/dist/katex.min.css") &&
        !cleanId.endsWith("\\katex\\dist\\katex.min.css")
      ) {
        return null;
      }
      return {
        code: stripLegacyKatexFonts(code),
        map: null,
      };
    },
  };
}
