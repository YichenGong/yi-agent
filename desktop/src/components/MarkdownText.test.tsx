/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach, beforeEach } from "vitest";
import { act, render, cleanup, fireEvent } from "@testing-library/react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { AgentMessage, MarkdownText } from "./MarkdownText";
import {
  WorkspaceFileOpenerProvider,
  type OpenWorkspaceFileOptions,
  type WorkspaceFileOpener,
} from "../contexts/WorkspaceFileOpenerContext";
import type { ThreadFsStatEntry } from "../lib/generated/ThreadFsStatEntry";
import { workspaceFileStatKey, type WorkspaceFileStatStore } from "../lib/workspaceFileStat";
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { readFileSync } from "node:fs";
// @ts-ignore -- @tailwindcss/typography 以未类型化的 CJS 发布其样式表
import typography from "@tailwindcss/typography/src/styles.js";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn().mockResolvedValue(undefined),
}));

afterEach(() => {
  cleanup();
  restoreTauriHost();
});
/** 这组用例模拟 Tauri 桌面壳：外链走原生 opener，而不是浏览器的 `window.open`。 */
beforeEach(stubTauriHost);

describe("MarkdownText", () => {
  it("renders a fenced code block with highlight classes", () => {
    const { container } = render(<MarkdownText text={"```js\nconst x = 1;\n```"} />);
    const code = container.querySelector("pre code");
    expect(code).not.toBeNull();
    expect(code!.className).toContain("hljs");
  });

  it("renders a GFM table", () => {
    const { container } = render(<MarkdownText text={"| a | b |\n| - | - |\n| 1 | 2 |"} />);
    expect(container.querySelector("table")).not.toBeNull();
  });

  it("lets wide fenced code scroll inside the bubble instead of widening it", () => {
    // 长命令/长 URL 的代码块宽达数百像素（实测 579px vs 390pt 视口）。收口靠两层：
    // typography 基准自带的 `pre { overflow-x: auto }`（代码块自己滚动），以及
    // `ChatView` 容器上的 `overflow-x-hidden`（见 ChatView.test.tsx）。这里断言
    // markdown 容器不允许内容把它撑破。
    const { container } = render(<MarkdownText text={"```bash\n" + "x".repeat(400) + "\n```"} />);
    const wrap = container.querySelector(".prose") as HTMLElement;
    expect(wrap.className).toContain("break-words");
    // 宽图必须被约束：容器是 `overflow-x-hidden`，不设 max-width 的图片会被永久裁掉。
    expect(wrap.className).toContain("prose-img:max-w-full");
  });

  it("scrolls a wide table inside its own box instead of widening the column", () => {
    // markdown 表格实测 615px（视口 390pt）。表格必须在自己的框内横向滚动，
    // 否则会把会话列撑宽——手机端整页可横向拖动、右移后右侧全是空白。
    const wide = "| a | b |\n| - | - |\n| " + "x".repeat(300) + " | 2 |";
    const { container } = render(<MarkdownText text={wide} />);
    const table = container.querySelector("table")!;
    expect(table).not.toBeNull();
    const box = table.parentElement as HTMLElement;
    expect(box.className).toContain("overflow-x-auto");
  });

  it("does not leak react-markdown's AST node onto the table element", () => {
    // `{...props}` 会把 react-markdown 注入的 `node`（passNode: true）展开到 DOM 上，
    // 渲染成 `node="[object Object]"`。TableBlock 必须把它剔除。
    const { container } = render(<MarkdownText text={"| a |\n| - |\n| 1 |"} />);
    const table = container.querySelector("table")!;
    expect(table.hasAttribute("node")).toBe(false);
    expect(table.outerHTML).not.toContain("[object Object]");
  });

  it("does not render raw HTML (XSS guard)", () => {
    const { container } = render(
      <MarkdownText text={"before <script>window.__x = 1</script> after"} />,
    );
    expect(container.querySelector("script")).toBeNull();
  });

  it("opens http(s) links via the opener and prevents default", () => {
    const { container } = render(<MarkdownText text={"[x](https://example.com)"} />);
    const a = container.querySelector("a");
    expect(a).not.toBeNull();
    const ev = new MouseEvent("click", { bubbles: true, cancelable: true });
    a!.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(true);
    expect(openUrl).toHaveBeenCalledWith("https://example.com");
  });

  it("does not render a clickable anchor for non-http(s) links", () => {
    const { container } = render(<MarkdownText text={"[x](javascript:alert(1))"} />);
    expect(container.querySelector("a")).toBeNull();
  });

  it("AgentMessage spans the full transcript column width to align with the composer", () => {
    const { container } = render(<AgentMessage text={"hello world"} />);
    const wrapper = container.firstElementChild as HTMLElement;
    expect(wrapper.className).toContain("w-full");
    expect(wrapper.className).not.toContain("max-w-[90%]");
  });
});

/**
 * 浅色主题下的正文可读性。
 *
 * `prose-invert` 会把每个 `--tw-prose-*` 变量无条件重指到 invert(浅字)值；
 * 这里在 jsdom 里注入【真实】的 `@tailwindcss/typography` 样式表（直接读插件源，
 * 与 `index.css` 的 `@plugin` 同源）+【真实】的 `src/index.css`，让 jsdom 自己跑
 * 级联，再把元素上解析后的 `--tw-prose-*` 解析成实际 sRGB、按 WCAG 算对比度。
 * 因此它不是「断言一个自己写在测试里的常量」，而是断言真实级联的产物：
 * 移除修复后 `[data-theme="light"] .prose` 覆盖，`--tw-prose-body` 会落回
 * `var(--tw-prose-invert-body)`（invert 的 near-white），测试即失败。
 */

const plugin = typography as {
  DEFAULT: { css: unknown };
  invert: { css: unknown };
};

function readIndexCss(): string {
  return readFileSync(String((import.meta as unknown as { dirname: string }).dirname) + "/../index.css", "utf8");
}

/** 从插件的 `{ '--tw-prose-x': value }` 对象里挑出 `--tw-prose-*` 声明。 */
function twDecls(css: unknown): string {
  const merged = Array.isArray(css) ? Object.assign({}, ...(css as object[])) : (css as object);
  return Object.entries(merged)
    .filter(([k]) => k.startsWith("--tw-prose-"))
    .map(([k, v]) => `${k}:${v}`)
    .join(";");
}

const TYPOGRAPHY_CSS = `.prose{${twDecls(plugin.DEFAULT.css)}}\n.prose-invert{${twDecls(plugin.invert.css)}}`;

function oklchToRgb(L: number, C: number, hDeg: number): [number, number, number] {
  const h = (hDeg * Math.PI) / 180;
  const a = C * Math.cos(h);
  const b = C * Math.sin(h);
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  const lin = [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ];
  const encode = (v: number) => {
    const c = Math.min(1, Math.max(0, v));
    return c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055;
  };
  return lin.map(encode) as [number, number, number];
}

const clamp255 = (v: number) => Math.min(255, Math.max(0, Math.round(v * 255)));

/** 把 getComputedStyle 返回的颜色串解析成 sRGB（0-255）。 */
function toRgb(value: string): [number, number, number] | null {
  const s = value.trim().toLowerCase();
  const hex = /^#([0-9a-f]{3}|[0-9a-f]{6})$/.exec(s);
  if (hex) {
    const h = hex[1].length === 3 ? hex[1].replace(/./g, (c) => c + c) : hex[1];
    const n = parseInt(h, 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
  }
  const rgb = /^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)/.exec(s);
  if (rgb) return [Number(rgb[1]), Number(rgb[2]), Number(rgb[3])];
  const oklch = /^oklch\(\s*([\d.]+)%\s+([\d.]+)\s+([\d.]+)/.exec(s);
  if (oklch) {
    const [r, g, b] = oklchToRgb(Number(oklch[1]) / 100, Number(oklch[2]), Number(oklch[3]));
    return [clamp255(r), clamp255(g), clamp255(b)];
  }
  return null;
}

/**
 * `--tw-prose-body` 可能落回 `var(--tw-prose-invert-body)`（在 `.prose` 上声明），
 * 也可能指向 `var(--fg)`（在 `:root`/`[data-theme="light"]` 上声明、应继承下来）。
 * jsdom 的 getComputedStyle 不会把自定义属性继承给后代，所以逐跳解析时先看元素自身、
 * 再回落到 <html>——值仍然全部来自真实的 index.css，只是补上继承语义。
 */
function resolveVar(el: HTMLElement, name: string): string {
  const own = getComputedStyle(el);
  const root = getComputedStyle(document.documentElement);
  const read = (n: string) => own.getPropertyValue(n).trim() || root.getPropertyValue(n).trim();
  let value = read(name);
  for (let hops = 0; hops < 8; hops++) {
    const m = /^var\(\s*(--[\w-]+)\s*\)$/.exec(value);
    if (!m) break;
    value = read(m[1]);
  }
  return value;
}

function relativeLuminance([r, g, b]: [number, number, number]): number {
  const lin = [r, g, b].map((v) => {
    const c = v / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2];
}

function contrastRatio(a: [number, number, number], b: [number, number, number]): number {
  const la = relativeLuminance(a);
  const lb = relativeLuminance(b);
  return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05);
}

/** 真实的 `index.css` 会让 jsdom 跑出 `[data-theme="light"]` 下的真实解析值。 */
function installRealStylesheets(): void {
  const style = document.createElement("style");
  style.textContent = `${TYPOGRAPHY_CSS}\n${readIndexCss()}`;
  document.head.appendChild(style);
}

describe("MarkdownText light-theme transcript readability", () => {
  beforeEach(() => {
    delete document.documentElement.dataset.theme;
  });
  afterEach(() => {
    delete document.documentElement.dataset.theme;
    document.head.querySelectorAll("style").forEach((s) => s.remove());
  });

  it("resolves the body variable to a dark-on-light color under [data-theme=light]", () => {
    installRealStylesheets();
    document.documentElement.dataset.theme = "light";
    const { container } = render(<MarkdownText text={"plain **bold** body"} />);
    const wrap = container.querySelector(".prose") as HTMLElement;
    expect(wrap).not.toBeNull();

    const resolved = resolveVar(wrap, "--tw-prose-body");
    // 关掉 theme 后同一元素应解到 invert 的浅色值——用它作为「near-white」基准。
    delete document.documentElement.dataset.theme;
    const invertBody = getComputedStyle(wrap).getPropertyValue("--tw-prose-invert-body").trim();

    const bodyColor = toRgb(resolved);
    const invertColor = toRgb(invertBody);
    expect(bodyColor).not.toBeNull();
    expect(invertColor).not.toBeNull();

    const ratio = contrastRatio(bodyColor!, invertColor!);
    // 修复前 resolved === var(--tw-prose-invert-body) → 对比度 1:1。
    expect(
      ratio,
      `light-mode prose body ${resolved} is ~identical to the invert value ${invertBody} (ratio ${ratio.toFixed(2)}:1) — the transcript is light-on-light`,
    ).toBeGreaterThan(2);
  });

  it("keeps every prose body/heading/link/pre token dark relative to the light panel", () => {
    installRealStylesheets();
    document.documentElement.dataset.theme = "light";
    const { container } = render(<MarkdownText text={"# title [x](https://e.com)\n\n```js\n1\n```"} />);
    const wrap = container.querySelector(".prose") as HTMLElement;
    const cs = getComputedStyle(wrap);
    const panel = toRgb(getComputedStyle(document.documentElement).getPropertyValue("--surface").trim())!;
    expect(panel).not.toBeNull();

    for (const token of ["--tw-prose-body", "--tw-prose-headings", "--tw-prose-bold", "--tw-prose-links", "--tw-prose-pre-code"]) {
      const raw = cs.getPropertyValue(token).trim();
      const color = toRgb(resolveVar(wrap, token));
      expect(color, `${token} could not be resolved to a color (raw: ${raw})`).not.toBeNull();
      const ratio = contrastRatio(color!, panel);
      expect(
        ratio,
        `${token} = ${raw} has only ${ratio.toFixed(2)}:1 against the light surface — unreadable`,
      ).toBeGreaterThan(3);
    }
  });

  it("does not regress the dark default: the invert mapping still applies", () => {
    installRealStylesheets();
    // 不设 data-theme —— 深色是默认。
    const { container } = render(<MarkdownText text={"plain body"} />);
    const wrap = container.querySelector(".prose") as HTMLElement;
    expect(getComputedStyle(wrap).getPropertyValue("--tw-prose-body").trim()).toBe(
      "var(--tw-prose-invert-body)",
    );
    const color = toRgb(resolveVar(wrap, "--tw-prose-body"));
    expect(color).not.toBeNull();
    // 深色下正文与近黑 surface 的对比度依然足够。
    const surface = toRgb(getComputedStyle(document.documentElement).getPropertyValue("--surface").trim())!;
    expect(contrastRatio(color!, surface)).toBeGreaterThan(3);
  });
});

describe("MarkdownText search highlighting", () => {
  it("marks every occurrence of the query", () => {
    const { container } = render(<MarkdownText text={"alpha beta alpha"} query="alpha" />);
    const hits = container.querySelectorAll("mark.search-hit");
    expect(hits.length).toBe(2);
    expect(hits[0].textContent).toBe("alpha");
  });

  it("marks text inside fenced code", () => {
    const { container } = render(
      <MarkdownText text={"```\nconst needle = 1;\n```"} query="needle" />,
    );
    expect(container.querySelectorAll("mark.search-hit").length).toBe(1);
  });

  it("renders no mark when the query is only whitespace", () => {
    const { container } = render(<MarkdownText text={"alpha"} query="   " />);
    expect(container.querySelectorAll("mark.search-hit").length).toBe(0);
  });

  it("re-parses when the query changes but keeps the text", () => {
    const { container, rerender } = render(<MarkdownText text={"alpha beta"} query="alpha" />);
    expect(container.querySelectorAll("mark.search-hit").length).toBe(1);
    rerender(<MarkdownText text={"alpha beta"} query="beta" />);
    const hits = container.querySelectorAll("mark.search-hit");
    expect(hits.length).toBe(1);
    expect(hits[0].textContent).toBe("beta");
  });

  it("drops all marks when the query is cleared", () => {
    const { container, rerender } = render(<MarkdownText text={"alpha"} query="alpha" />);
    expect(container.querySelectorAll("mark.search-hit").length).toBe(1);
    rerender(<MarkdownText text={"alpha"} query="" />);
    expect(container.querySelectorAll("mark.search-hit").length).toBe(0);
  });
});

describe("MarkdownText LaTeX rendering", () => {
  it("renders inline $...$ and \\(...\\) math with KaTeX", () => {
    const { container } = render(
      <MarkdownText text={"Inline $E = mc^2$ and \\(a^2 + b^2 = c^2\\)."} />,
    );
    const katexNodes = container.querySelectorAll(".katex");
    expect(katexNodes.length).toBe(2);
    expect(container.querySelector(".katex-display")).toBeNull();
  });

  it("renders block $$...$$ and \\[...\\] math with .katex-display", () => {
    const { container } = render(
      <MarkdownText text={"$$\n\\sum_{i=1}^n i\n$$\n\n\\[\\int_0^1 x^2 \\, dx\\]"} />,
    );
    const displays = container.querySelectorAll(".katex-display");
    expect(displays.length).toBe(2);
  });

  it("does not misparse currency amounts as math", () => {
    const { container } = render(<MarkdownText text={"It costs $5 and $10, or $100 total."} />);
    expect(container.querySelector(".katex")).toBeNull();
    expect(container.textContent).toContain("$5");
    expect(container.textContent).toContain("$10");
    expect(container.textContent).toContain("$100");
  });

  it("does not throw on invalid LaTeX or unclosed streaming delimiters", () => {
    expect(() =>
      render(<MarkdownText text={"Bad $\\nonexistentcmd{x}$ and unclosed $$\\frac{1}{2"} />),
    ).not.toThrow();
  });

  it("keeps math syntax untouched inside code blocks and inline code", () => {
    const { container } = render(
      <MarkdownText text={"Inline `$x^2$`\n\n```tex\n\\[y = mx + b\\]\n```"} />,
    );
    expect(container.querySelector(".katex")).toBeNull();
    expect(container.querySelector("code")?.textContent).toContain("$x^2$");
  });

  it("highlights prose search matches without injecting marks inside KaTeX", () => {
    const { container } = render(
      <MarkdownText text={"alpha $alpha + 1$ alpha"} query="alpha" />,
    );
    const hits = container.querySelectorAll("mark.search-hit");
    expect(hits.length).toBe(2);
    expect(container.querySelector(".katex mark.search-hit")).toBeNull();
  });
});

const WORKSPACE_ROOT = "/repo";

/** 与 `WorkspaceFileStatStore` 接口一致的确定性假实现（真实 store 另由 workspaceFileStat.test.ts 覆盖）。 */
function makeFakeStatStore(
  initialEntries: ThreadFsStatEntry[] = [],
  threadId = "t1",
  preferredWorktree: string | null = null,
) {
  const entries = new Map<string, ThreadFsStatEntry>();
  for (const entry of initialEntries) {
    entries.set(workspaceFileStatKey(threadId, entry.path, preferredWorktree), entry);
  }
  const listeners = new Map<string, Set<() => void>>();
  const ensureChecked = vi.fn(
    (_threadId: string, _relPath: string, _preferredWorktree: string | null) => {},
  );
  const invalidateMissing = vi.fn((tid: string) => {
    for (const [key, entry] of [...entries]) {
      const [keyThreadId] = key.split("\u0000");
      if (entry.kind !== "missing" || keyThreadId !== tid) continue;
      entries.delete(key);
      for (const listener of [...(listeners.get(key) ?? [])]) listener();
    }
  });
  const store: WorkspaceFileStatStore = {
    subscribe(key, listener) {
      let set = listeners.get(key);
      if (!set) {
        set = new Set();
        listeners.set(key, set);
      }
      set.add(listener);
      return () => {
        const current = listeners.get(key);
        if (!current) return;
        current.delete(listener);
        if (current.size === 0) listeners.delete(key);
      };
    },
    getSnapshot(tid, relPath, worktree) {
      return entries.get(workspaceFileStatKey(tid, relPath, worktree)) ?? null;
    },
    ensureChecked,
    invalidateMissing,
    markMissing: vi.fn(),
    dispose: vi.fn(),
  };
  const setEntry = (
    entry: ThreadFsStatEntry,
    entryThreadId = threadId,
    entryWorktree = preferredWorktree,
  ) => {
    const key = workspaceFileStatKey(entryThreadId, entry.path, entryWorktree);
    entries.set(key, entry);
    for (const listener of [...(listeners.get(key) ?? [])]) listener();
  };
  return { store, ensureChecked, setEntry, invalidateMissing };
}

function makeOpener(
  store: WorkspaceFileStatStore,
  overrides: Partial<WorkspaceFileOpener> = {},
) {
  const openFile = vi.fn((_relPath: string, _options?: OpenWorkspaceFileOptions) => {});
  const opener: WorkspaceFileOpener = {
    threadId: "t1",
    workspaceRoot: WORKSPACE_ROOT,
    preferredWorktree: null,
    statStore: store,
    openFile,
    ...overrides,
  };
  return { opener, openFile };
}

function renderInOpener(text: string, opener: WorkspaceFileOpener, baseDir?: string) {
  return render(
    <WorkspaceFileOpenerProvider value={opener}>
      <MarkdownText text={text} baseDir={baseDir} />
    </WorkspaceFileOpenerProvider>,
  );
}

describe("MarkdownText workspace file links", () => {
  it("opens a verified relative Markdown file link with openFile", () => {
    const { store, ensureChecked } = makeFakeStatStore([
      { path: "docs/spec.md", kind: "file" },
    ]);
    const { opener, openFile } = makeOpener(store);

    const { container } = renderInOpener("[Spec](docs/spec.md)", opener);
    const link = container.querySelector<HTMLElement>('[role="link"]');
    expect(link).not.toBeNull();
    expect(link!.textContent).toBe("Spec");
    expect(link!.getAttribute("title")).toBe("docs/spec.md");
    expect(container.querySelector("a")).toBeNull();
    expect(ensureChecked).toHaveBeenCalledWith("t1", "docs/spec.md", null);

    const clickAllowed = fireEvent.click(link!);
    expect(clickAllowed).toBe(false);
    expect(openFile).toHaveBeenCalledWith("docs/spec.md", { line: undefined });

    openFile.mockClear();
    fireEvent.keyDown(link!, { key: "Enter" });
    expect(openFile).toHaveBeenCalledWith("docs/spec.md", { line: undefined });

    openFile.mockClear();
    const spaceAllowed = fireEvent.keyDown(link!, { key: " " });
    expect(spaceAllowed).toBe(false);
    expect(openFile).toHaveBeenCalledWith("docs/spec.md", { line: undefined });
  });

  it("opens resolvedPath from a remapped worktree stat and shows it in title", () => {
    const { store } = makeFakeStatStore([
      {
        path: "docs/spec.md",
        kind: "file",
        resolvedPath: ".worktrees/feat-a/docs/spec.md",
      },
    ]);
    const { opener, openFile } = makeOpener(store);

    const { container } = renderInOpener("[Spec](docs/spec.md)", opener);
    const link = container.querySelector<HTMLElement>('[role="link"]');
    expect(link).not.toBeNull();
    expect(link!.getAttribute("title")).toBe(".worktrees/feat-a/docs/spec.md");

    fireEvent.click(link!);
    expect(openFile).toHaveBeenCalledWith(".worktrees/feat-a/docs/spec.md", {
      line: undefined,
    });
  });

  it("resolves relative links against the baseDir prop", () => {
    const { store } = makeFakeStatStore([{ path: "docs/plan.md", kind: "file" }]);
    const { opener, openFile } = makeOpener(store);

    const { container } = renderInOpener("[Plan](../plan.md)", opener, "docs/specs");
    const link = container.querySelector<HTMLElement>('[role="link"]');
    expect(link).not.toBeNull();
    expect(link!.getAttribute("title")).toBe("docs/plan.md");

    fireEvent.click(link!);
    expect(openFile).toHaveBeenCalledWith("docs/plan.md", { line: undefined });
  });

  it("keeps file:// and filename:line hrefs through urlTransform and opens with the line", () => {
    const { store } = makeFakeStatStore([
      { path: "docs/spec.md", kind: "file" },
      { path: "CLAUDE.md", kind: "file" },
    ]);
    const { opener, openFile } = makeOpener(store);

    const { container } = renderInOpener(
      "[Spec](file:///repo/docs/spec.md) and [Claude](CLAUDE.md:42)",
      opener,
    );
    const links = container.querySelectorAll<HTMLElement>('[role="link"]');
    expect(links).toHaveLength(2);
    expect(links[0].textContent).toBe("Spec");
    expect(links[1].textContent).toBe("Claude");
    expect(links[1].getAttribute("title")).toBe("CLAUDE.md");

    fireEvent.click(links[0]);
    fireEvent.click(links[1]);
    expect(openFile).toHaveBeenNthCalledWith(1, "docs/spec.md", { line: undefined });
    expect(openFile).toHaveBeenNthCalledWith(2, "CLAUDE.md", { line: 42 });
  });

  it("linkifies verified inline code and opens on click/Enter/Space", () => {
    const { store, ensureChecked } = makeFakeStatStore([
      { path: "docs/spec.md", kind: "file" },
    ]);
    const { opener, openFile } = makeOpener(store);

    const { container } = renderInOpener("See `docs/spec.md`.", opener);
    const code = container.querySelector<HTMLElement>("code");
    expect(code).not.toBeNull();
    expect(code!.getAttribute("role")).toBe("link");
    expect(code!.getAttribute("tabindex")).toBe("0");
    expect(code!.getAttribute("title")).toBe("docs/spec.md");
    expect(code!.className).toContain("cursor-pointer");
    expect(ensureChecked).toHaveBeenCalledWith("t1", "docs/spec.md", null);

    fireEvent.click(code!);
    expect(openFile).toHaveBeenLastCalledWith("docs/spec.md", { line: undefined });

    fireEvent.keyDown(code!, { key: "Enter" });
    expect(openFile).toHaveBeenLastCalledWith("docs/spec.md", { line: undefined });

    const spaceAllowed = fireEvent.keyDown(code!, { key: " " });
    expect(spaceAllowed).toBe(false);
    expect(openFile).toHaveBeenLastCalledWith("docs/spec.md", { line: undefined });
    expect(openFile).toHaveBeenCalledTimes(3);
  });

  it("keeps missing and directory inline code/links inert", () => {
    const { store, ensureChecked } = makeFakeStatStore([
      { path: "docs/missing.md", kind: "missing" },
      { path: "desktop/src/components", kind: "dir" },
    ]);
    const { opener, openFile } = makeOpener(store);

    const { container } = renderInOpener(
      "`docs/missing.md` `desktop/src/components` [Missing](docs/missing.md) [Dir](desktop/src/components)",
      opener,
    );
    expect(container.querySelector('[role="link"]')).toBeNull();
    expect(container.querySelector("a")).toBeNull();
    expect(ensureChecked).toHaveBeenCalledWith("t1", "docs/missing.md", null);
    expect(ensureChecked).toHaveBeenCalledWith("t1", "desktop/src/components", null);

    const codes = container.querySelectorAll("code");
    expect(codes).toHaveLength(2);
    for (const code of codes) {
      expect(code.getAttribute("role")).toBeNull();
      expect(code.getAttribute("tabindex")).toBeNull();
      expect(code.hasAttribute("title")).toBe(false);
    }
    for (const span of container.querySelectorAll("p > span")) {
      expect(span.getAttribute("role")).toBeNull();
      expect(span.hasAttribute("title")).toBe(false);
    }
    expect(container.querySelectorAll("p > span")).toHaveLength(2);
    expect(openFile).not.toHaveBeenCalled();
  });

  it("still opens http(s) links via the external opener when a provider is present", () => {
    const { store, ensureChecked } = makeFakeStatStore([]);
    const { opener } = makeOpener(store);

    const { container } = renderInOpener("[Docs](https://example.com/docs)", opener);
    const anchor = container.querySelector("a");
    expect(anchor).not.toBeNull();
    expect(container.querySelector('[role="link"]')).toBeNull();
    expect(ensureChecked).not.toHaveBeenCalled();

    fireEvent.click(anchor!);
    expect(openUrl).toHaveBeenCalledWith("https://example.com/docs");
  });

  it("never linkifies fenced code blocks (with or without a language)", () => {
    const { store, ensureChecked } = makeFakeStatStore([
      { path: "docs/spec.md", kind: "file" },
    ]);
    const { opener, openFile } = makeOpener(store);

    const { container } = renderInOpener(
      "```\ndocs/spec.md\n```\n\n```md\ndocs/spec.md\n```",
      opener,
    );
    const codeBlocks = container.querySelectorAll<HTMLElement>("pre code");
    expect(codeBlocks).toHaveLength(2);
    for (const code of codeBlocks) {
      expect(code.getAttribute("role")).toBeNull();
      expect(code.getAttribute("tabindex")).toBeNull();
      expect(code.hasAttribute("title")).toBe(false);
    }
    expect(container.querySelector('[role="link"]')).toBeNull();
    expect(ensureChecked).not.toHaveBeenCalled();

    fireEvent.click(codeBlocks[0]);
    expect(openFile).not.toHaveBeenCalled();
  });

  it("renders inert span/code for file refs without WorkspaceFileOpenerProvider", () => {
    const { container } = render(
      <MarkdownText text={"[Spec](docs/spec.md)\n\nSee `docs/spec.md`."} />,
    );
    expect(container.querySelector("a")).toBeNull();
    expect(container.querySelector('[role="link"]')).toBeNull();

    const span = container.querySelector("p > span");
    expect(span).not.toBeNull();
    expect(span!.textContent).toBe("Spec");

    const code = container.querySelector("code");
    expect(code).not.toBeNull();
    expect(code!.textContent).toBe("docs/spec.md");
    expect(code!.getAttribute("role")).toBeNull();
    expect(code!.getAttribute("tabindex")).toBeNull();
    expect(code!.hasAttribute("title")).toBe(false);
  });

  it("never renders dangerous protocols as active links even with an opener", () => {
    const { store, ensureChecked } = makeFakeStatStore([
      { path: "docs/spec.md", kind: "file" },
    ]);
    const { opener } = makeOpener(store);

    const { container } = renderInOpener(
      "[js](javascript:alert(1)) [data](data:text/html,hi) [vb](vbscript:msgbox(1))",
      opener,
    );
    expect(container.querySelector("a")).toBeNull();
    expect(container.querySelector('[role="link"]')).toBeNull();
    expect(ensureChecked).not.toHaveBeenCalled();
  });

  it("upgrades a link from inert to clickable when the stat result arrives", () => {
    const { store, setEntry } = makeFakeStatStore([]);
    const { opener } = makeOpener(store);

    const { container } = renderInOpener("[Spec](docs/spec.md)", opener);
    expect(container.querySelector('[role="link"]')).toBeNull();
    expect(container.querySelector("p > span")?.textContent).toBe("Spec");

    act(() => {
      setEntry({ path: "docs/spec.md", kind: "file" });
    });
    expect(container.querySelector('[role="link"]')?.textContent).toBe("Spec");

    act(() => {
      setEntry({ path: "docs/spec.md", kind: "missing" });
    });
    expect(container.querySelector('[role="link"]')).toBeNull();
  });

  it("re-checks a path cleared by invalidateMissing and promotes it when the file appears", () => {
    const { store, ensureChecked, setEntry, invalidateMissing } = makeFakeStatStore([
      { path: "docs/spec.md", kind: "missing" },
    ]);
    const { opener } = makeOpener(store);

    const { container } = renderInOpener("[Spec](docs/spec.md)", opener);
    expect(container.querySelector('[role="link"]')).toBeNull();
    const callsBeforeInvalidate = ensureChecked.mock.calls.length;
    expect(callsBeforeInvalidate).toBeGreaterThanOrEqual(1);

    act(() => {
      invalidateMissing("t1");
    });
    // 缓存被清掉的瞬间仍旧是惰性的，但必须重新发起探测。
    expect(container.querySelector('[role="link"]')).toBeNull();
    expect(ensureChecked.mock.calls.length).toBeGreaterThan(callsBeforeInvalidate);
    expect(ensureChecked).toHaveBeenLastCalledWith("t1", "docs/spec.md", null);

    // 模拟下一次 statBatch 报告文件已存在。
    act(() => {
      setEntry({ path: "docs/spec.md", kind: "file" });
    });
    expect(container.querySelector('[role="link"]')?.textContent).toBe("Spec");
  });

  it("does not nest a second link when inline code sits inside a Markdown link", () => {
    const { store } = makeFakeStatStore([{ path: "docs/spec.md", kind: "file" }]);
    const { opener, openFile } = makeOpener(store);

    const { container } = renderInOpener("[`docs/spec.md`](docs/spec.md)", opener);
    const links = container.querySelectorAll<HTMLElement>('[role="link"]');
    expect(links).toHaveLength(1);
    expect(links[0].textContent).toBe("docs/spec.md");

    const code = links[0].querySelector<HTMLElement>("code");
    expect(code).not.toBeNull();
    expect(code!.getAttribute("role")).toBeNull();
    expect(code!.getAttribute("tabindex")).toBeNull();
    expect(code!.hasAttribute("title")).toBe(false);

    // 点击内层 code 只会由外层链接处理器触发一次 openFile。
    fireEvent.click(code!);
    expect(openFile).toHaveBeenCalledTimes(1);
    expect(openFile).toHaveBeenLastCalledWith("docs/spec.md", { line: undefined });

    openFile.mockClear();
    fireEvent.keyDown(code!, { key: "Enter" });
    expect(openFile).toHaveBeenCalledTimes(1);
  });

  it("does not linkify inline code nested inside an http(s) link", () => {
    const { store, ensureChecked } = makeFakeStatStore([
      { path: "docs/spec.md", kind: "file" },
    ]);
    const { opener } = makeOpener(store);

    const { container } = renderInOpener("[`docs/spec.md`](https://example.com/docs)", opener);
    const anchor = container.querySelector("a");
    expect(anchor).not.toBeNull();
    const code = anchor!.querySelector<HTMLElement>("code");
    expect(code).not.toBeNull();
    expect(code!.getAttribute("role")).toBeNull();
    expect(container.querySelectorAll('[role="link"]')).toHaveLength(0);
    expect(ensureChecked).not.toHaveBeenCalled();
  });
});
