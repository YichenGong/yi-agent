/**
 * Browser-only fixture for the right-sidebar workspace (browser-style tabs).
 *
 * Renders the **real** `ThreadDetailPanel` — the tab strip, `WorkspaceNewTab`
 * launcher, `FileExplorerPane`, `FileTabView` + Markdown / code / image / PDF
 * viewers — against the project's own `index.css`. Unlike the sibling fixtures
 * (which hand the panel a static `staticWorkspaceTabs`), this one drives the
 * panel with the real pure reducers from `src/hooks/useWorkspaceTabs.ts`, so
 * clicking tabs, cards, `+` and per-tab close buttons behaves exactly like the
 * shipped app and the DOM the screenshot captures is the genuine article.
 *
 * A tiny in-memory fake filesystem answers `thread/fs/*`:
 * - `thread/fs/list` / `readText` / `writeText` over a small realistic tree;
 * - `thread/fs/readBinary` with a real PNG (painted on a canvas) and a real
 *   minimal PDF (assembled byte-exact with a proper xref table so pdfjs renders
 *   a page canvas rather than its error state).
 *
 * Scenes (`window.workspaceProbe.set({ scene, theme, width })`):
 * - `launcher` — only the `new_tab` launcher (four cards, live counts 2 / 1);
 * - `files`    — the `files` tab (explorer over the fake tree);
 * - `multi`    — files + subagents + README.md + src/App.tsx + assets/logo.png +
 *                docs/spec.pdf, README active & dirty (dirty dot);
 * - `markdown` — files + README.md (preview by default; probe clicks switch mode);
 * - `code`     — files + src/App.tsx (highlighted view; probe clicks Edit);
 * - `image`    — files + assets/logo.png;
 * - `pdf`      — files + docs/spec.pdf.
 */
import { useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";

import { ThreadDetailPanel } from "../../src/components/ThreadDetailPanel";
import { useI18n, type MessageKey } from "../../src/lib/i18n";
import { loadPanelWidth, PANEL_WIDTH_STORAGE_KEY } from "../../src/lib/panelWidth";
import type {
  ProcessInfo,
  ThreadFsEntry,
  ThreadFsListResult,
  ThreadFsReadBinaryResult,
  ThreadFsReadTextResult,
  ThreadFsWriteTextResult,
} from "../../src/lib/protocol";
import type { RpcCall } from "../../src/lib/rpcCall";
import { activeSubagentCount, type SubagentRow } from "../../src/lib/subagents";
import { applyTheme, type Theme } from "../../src/lib/theme";
import {
  activateTab,
  closeTab,
  createInitialWorkspaceState,
  openFileTab,
  openNewTab,
  openSingletonTab,
  removeSingletonTab,
  removeSingletonTabEverywhere,
  setFileTabDirty,
  type SingletonTabKind,
  type ThreadWorkspaceState,
  type UseWorkspaceTabsResult,
  type WorkspaceTab,
} from "../../src/hooks/useWorkspaceTabs";
import "../../src/index.css";

type Scene = "launcher" | "files" | "multi" | "markdown" | "code" | "image" | "pdf";

const ROOT = "/Users/you/Code/web-app";
const BASE_MS = 1_700_000_000_000;

// ---------------------------------------------------------------------------
// Fake filesystem
// ---------------------------------------------------------------------------

const README_MD = [
  "# yi-agent Workspace",
  "",
  "浏览器式右栏与项目文件浏览器的 **视觉验证夹具**，用于在深浅两种主题下检查布局。",
  "",
  "## 功能",
  "",
  "- 多标签：文件、子 agent、后台进程与 Git Diff",
  "- 文件浏览器：懒加载、过滤、隐藏文件开关",
  "- 查看器：Markdown / 代码 / 图片 / PDF",
  "",
  "| 查看器 | 扩展名 | 说明 |",
  "| --- | --- | --- |",
  "| Markdown | `.md` | 预览与源码切换 |",
  "| Code | `.tsx` | 高亮与编辑 |",
  "| Image | `.png` | 棋盘格与缩放 |",
  "| PDF | `.pdf` | 分页画布 |",
  "",
  "```ts",
  "export function openFileTab(state, path) {",
  "  const existing = state.tabs.find((tab) => tab.path === path);",
  "  if (existing) return { ...state, activeTabId: existing.id };",
  "  const tab = { id: `tab-${state.tabs.length + 1}`, kind: \"file\", path };",
  "  return { tabs: [...state.tabs, tab], activeTabId: tab.id };",
  "}",
  "```",
  "",
  "行内代码 `thread/fs/readText` 与链接 [yi-agent](https://example.com)。",
  "",
  "> 提示：切换标签不会丢失草稿，保存失败时会在标签内显示冲突横幅。",
  "",
].join("\n");

const APP_TSX = [
  'import { useCallback, useMemo, useState } from "react";',
  'import { ThreadDetailPanel } from "./components/ThreadDetailPanel";',
  'import { useWorkspaceTabs } from "./hooks/useWorkspaceTabs";',
  "",
  'type Tab = { id: string; kind: "files" | "subagents" | "file"; path?: string };',
  "",
  "export function App() {",
  '  const [tabs, setTabs] = useState<Tab[]>([{ id: "tab-1", kind: "files" }]);',
  "  const active = useMemo(() => tabs[tabs.length - 1], [tabs]);",
  '  const workspace = useWorkspaceTabs("thread-1");',
  "",
  "  const openFile = useCallback((path: string) => {",
  "    setTabs((prev) => [",
  "      ...prev,",
  "      { id: `tab-${prev.length + 1}`, kind: \"file\", path },",
  "    ]);",
  "  }, []);",
  "",
  "  return (",
  '    <main className="flex min-h-0 flex-1 flex-col">',
  '      <nav className="flex items-center gap-1 border-b border-line px-2">',
  "        {tabs.map((tab) => (",
  '          <span key={tab.id} className="text-xs text-fg-muted">',
  "            {tab.path ?? tab.kind}",
  "          </span>",
  "        ))}",
  "      </nav>",
  '      <button type="button" onClick={() => openFile("README.md")}>',
  "        Open README",
  "      </button>",
  "      <ThreadDetailPanel",
  "        workspaceTabs={workspace}",
  '        threadId="thread-1"',
  "        isMobile={false}",
  "      />",
  "    </main>",
  "  );",
  "}",
  "",
  "export default App;",
].join("\n");

const MAIN_TSX = [
  'import { createRoot } from "react-dom/client";',
  'import { App } from "./App";',
  "",
  'createRoot(document.getElementById("root")!).render(<App />);',
  "",
].join("\n");

const NOTES_MD = [
  "# 设计笔记",
  "",
  "- 右栏宽度：260–960px，默认 360px",
  "- 标签条横向滚动，标签不折行",
  "- 文件标签按路径去重",
  "",
].join("\n");

const PACKAGE_JSON = [
  "{",
  '  "name": "yi-agent-workspace-fixture",',
  '  "private": true,',
  '  "version": "0.1.0",',
  '  "type": "module"',
  "}",
  "",
].join("\n");

const NOTES_TXT = "This is a plain text file used by the workspace fixture.\n";
const DOT_ENV = "API_KEY=demo\n";

interface TextFile {
  content: string;
  modifiedMs: number;
}

const textFiles = new Map<string, TextFile>([
  ["README.md", { content: README_MD, modifiedMs: BASE_MS + 10 }],
  ["src/App.tsx", { content: APP_TSX, modifiedMs: BASE_MS + 20 }],
  ["src/main.tsx", { content: MAIN_TSX, modifiedMs: BASE_MS + 30 }],
  ["docs/notes.md", { content: NOTES_MD, modifiedMs: BASE_MS + 40 }],
  ["package.json", { content: PACKAGE_JSON, modifiedMs: BASE_MS + 50 }],
  ["notes.txt", { content: NOTES_TXT, modifiedMs: BASE_MS + 60 }],
  [".env", { content: DOT_ENV, modifiedMs: BASE_MS + 70 }],
]);

const utf8 = new TextEncoder();

function utf8Length(text: string): number {
  return utf8.encode(text).length;
}

function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

function base64ToBytes(base64: string): Uint8Array {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

/** A real 240x140 PNG generated on a canvas so the image viewer renders one. */
function buildLogoPng(): Uint8Array {
  const canvas = document.createElement("canvas");
  canvas.width = 240;
  canvas.height = 140;
  const ctx = canvas.getContext("2d");
  if (ctx === null) throw new Error("fixture: 2d canvas unavailable");
  const gradient = ctx.createLinearGradient(0, 0, 240, 140);
  gradient.addColorStop(0, "#2563eb");
  gradient.addColorStop(1, "#7c3aed");
  ctx.fillStyle = gradient;
  ctx.fillRect(0, 0, 240, 140);
  ctx.fillStyle = "rgba(255, 255, 255, 0.9)";
  ctx.beginPath();
  ctx.arc(70, 70, 38, 0, Math.PI * 2);
  ctx.fill();
  ctx.fillStyle = "rgba(255, 255, 255, 0.55)";
  ctx.fillRect(125, 42, 80, 16);
  ctx.fillRect(125, 68, 56, 12);
  ctx.fillRect(125, 90, 68, 12);
  const url = canvas.toDataURL("image/png");
  return base64ToBytes(url.slice(url.indexOf(",") + 1));
}

/**
 * A minimal but valid two-page PDF, assembled byte-exact (correct xref offsets
 * and stream lengths) so pdfjs-dist parses it and paints real page canvases.
 */
function buildPdf(): Uint8Array {
  const parts: Uint8Array[] = [];
  let length = 0;
  const push = (value: string | Uint8Array) => {
    const bytes = typeof value === "string" ? utf8.encode(value) : value;
    parts.push(bytes);
    length += bytes.length;
  };
  const offsets: number[] = [0, 0, 0, 0, 0, 0, 0, 0];
  const beginObject = (index: number) => {
    offsets[index] = length;
    push(`${index} 0 obj\n`);
  };
  const endObject = () => push("endobj\n");

  push("%PDF-1.4\n");

  beginObject(1);
  push("<< /Type /Catalog /Pages 2 0 R >>\n");
  endObject();

  beginObject(2);
  push("<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>\n");
  endObject();

  beginObject(3);
  push(
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\n",
  );
  endObject();

  const pageOne = [
    "0.20 0.45 0.85 rg",
    "40 742 515 60 re f",
    "1 1 1 rg",
    "BT /F1 26 Tf 60 762 Td (Workspace Spec) Tj ET",
    "0.1 0.1 0.1 rg",
    "BT /F1 14 Tf 60 700 Td (Right sidebar workspace and files) Tj ET",
    "BT /F1 11 Tf 60 676 Td (Browser-style tabs, file explorer, markdown, code, image and PDF viewers.) Tj ET",
    "0.9 0.9 0.95 rg",
    "40 560 515 80 re f",
    "0.5 0.5 0.6 RG 1 w",
    "40 560 515 80 re S",
    "0.1 0.1 0.1 rg",
    "BT /F1 12 Tf 60 610 Td (thread/fs/list) Tj ET",
    "BT /F1 12 Tf 60 590 Td (thread/fs/readText) Tj ET",
    "BT /F1 12 Tf 60 570 Td (thread/fs/readBinary) Tj ET",
    "",
  ].join("\n");
  const streamOneLength = utf8Length(pageOne);
  beginObject(4);
  push(`<< /Length ${streamOneLength} >>\nstream\n`);
  push(pageOne);
  push("endstream\n");
  endObject();

  beginObject(5);
  push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\n");
  endObject();

  beginObject(6);
  push(
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>\n",
  );
  endObject();

  const pageTwo = [
    "0.20 0.45 0.85 rg",
    "40 742 515 60 re f",
    "1 1 1 rg",
    "BT /F1 26 Tf 60 762 Td (Page Two) Tj ET",
    "0.1 0.1 0.1 rg",
    "BT /F1 14 Tf 60 700 Td (Visual verification fixture.) Tj ET",
    "",
  ].join("\n");
  const streamTwoLength = utf8Length(pageTwo);
  beginObject(7);
  push(`<< /Length ${streamTwoLength} >>\nstream\n`);
  push(pageTwo);
  push("endstream\n");
  endObject();

  const xrefOffset = length;
  const count = 8;
  push(`xref\n0 ${count}\n`);
  push("0000000000 65535 f \n");
  for (let index = 1; index < count; index += 1) {
    push(`${String(offsets[index]).padStart(10, "0")} 00000 n \n`);
  }
  push(`trailer\n<< /Size ${count} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);

  const out = new Uint8Array(length);
  let cursor = 0;
  for (const part of parts) {
    out.set(part, cursor);
    cursor += part.length;
  }
  return out;
}

let cachedLogo: Uint8Array | null = null;
let cachedPdf: Uint8Array | null = null;

const binaryFiles: Record<string, { mime: string; bytes: () => Uint8Array }> = {
  "assets/logo.png": {
    mime: "image/png",
    bytes: () => (cachedLogo ??= buildLogoPng()),
  },
  "docs/spec.pdf": {
    mime: "application/pdf",
    bytes: () => (cachedPdf ??= buildPdf()),
  },
};

interface DirectoryItem {
  name: string;
  isDir: boolean;
  hidden?: boolean;
}

const DIRECTORY_TREE: Record<string, DirectoryItem[]> = {
  "": [
    { name: "src", isDir: true },
    { name: "docs", isDir: true },
    { name: "assets", isDir: true },
    { name: "README.md", isDir: false },
    { name: "package.json", isDir: false },
    { name: "notes.txt", isDir: false },
    { name: ".env", isDir: false, hidden: true },
  ],
  src: [
    { name: "App.tsx", isDir: false },
    { name: "main.tsx", isDir: false },
    { name: "useWorkspaceTabs.ts", isDir: false },
  ],
  docs: [
    { name: "spec.pdf", isDir: false },
    { name: "notes.md", isDir: false },
  ],
  assets: [{ name: "logo.png", isDir: false }],
};

function listDir(path: string, includeHidden: boolean): ThreadFsListResult {
  const entries: ThreadFsEntry[] = (DIRECTORY_TREE[path] ?? [])
    .filter((item) => includeHidden || item.hidden !== true)
    .map((item) => {
      const fullPath = path === "" ? item.name : `${path}/${item.name}`;
      if (item.isDir) {
        return { name: item.name, path: fullPath, isDir: true, size: null, modifiedMs: null };
      }
      const text = textFiles.get(fullPath);
      if (text !== undefined) {
        return {
          name: item.name,
          path: fullPath,
          isDir: false,
          size: utf8Length(text.content),
          modifiedMs: text.modifiedMs,
        };
      }
      const binary = binaryFiles[fullPath];
      if (binary !== undefined) {
        return {
          name: item.name,
          path: fullPath,
          isDir: false,
          size: binary.bytes().length,
          modifiedMs: BASE_MS,
        };
      }
      return { name: item.name, path: fullPath, isDir: false, size: 0, modifiedMs: BASE_MS };
    });
  return { root: ROOT, path, entries };
}

function asRecord(value: unknown): Record<string, unknown> {
  return typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
}

/**
 * Fake `thread/fs/*` RPC. Mirrors the real handlers' request/response shapes so
 * the real components (`readThreadBinaryFile`, `FileTabView`, `FileExplorerPane`)
 * exercise their genuine code paths.
 */
async function fakeCall<T = unknown>(method: string, params: unknown): Promise<T> {
  const p = asRecord(params);
  switch (method) {
    case "thread/fs/list": {
      const path = typeof p.path === "string" ? p.path : "";
      const includeHidden = p.includeHidden === true;
      return listDir(path, includeHidden) as T;
    }
    case "thread/fs/readText": {
      const path = typeof p.path === "string" ? p.path : "";
      const file = textFiles.get(path);
      if (file === undefined) throw new Error(`fixture: file not found: ${path}`);
      const result: ThreadFsReadTextResult = {
        path,
        content: file.content,
        size: utf8Length(file.content),
        modifiedMs: file.modifiedMs,
      };
      return result as T;
    }
    case "thread/fs/writeText": {
      const path = typeof p.path === "string" ? p.path : "";
      const content = typeof p.content === "string" ? p.content : "";
      const file = textFiles.get(path);
      if (file === undefined) throw new Error(`fixture: file not found: ${path}`);
      const expected = p.expectedModifiedMs;
      if (typeof expected === "number" && expected !== file.modifiedMs) {
        const conflict = new Error("file changed on disk") as Error & {
          data: { code: "conflict"; currentModifiedMs: number };
        };
        conflict.data = { code: "conflict", currentModifiedMs: file.modifiedMs };
        throw conflict;
      }
      const modifiedMs = Math.max(Date.now(), file.modifiedMs + 1);
      textFiles.set(path, { content, modifiedMs });
      const result: ThreadFsWriteTextResult = {
        path,
        size: utf8Length(content),
        modifiedMs,
      };
      return result as T;
    }
    case "thread/fs/readBinary": {
      const path = typeof p.path === "string" ? p.path : "";
      const binary = binaryFiles[path];
      if (binary === undefined) throw new Error(`fixture: binary not found: ${path}`);
      const bytes = binary.bytes();
      const offset = typeof p.offset === "number" ? Math.max(0, p.offset) : 0;
      const maxBytes = typeof p.maxBytes === "number" && p.maxBytes > 0 ? p.maxBytes : bytes.length;
      const end = Math.min(bytes.length, offset + maxBytes);
      const chunk = bytes.subarray(offset, end);
      const result: ThreadFsReadBinaryResult = {
        path,
        mime: binary.mime,
        totalBytes: bytes.length,
        offset,
        dataBase64: bytesToBase64(chunk),
        eof: end >= bytes.length,
      };
      return result as T;
    }
    default:
      throw new Error(`no rpc in fixture: ${method}`);
  }
}

const fixtureCall: RpcCall = fakeCall;

// ---------------------------------------------------------------------------
// Static panel props
// ---------------------------------------------------------------------------

const TAB_LABELS: Record<SingletonTabKind | "new_tab", MessageKey> = {
  new_tab: "app.detail.tab.newTab",
  files: "app.detail.tab.files",
  subagents: "app.detail.tab.subagents",
  processes: "app.detail.tab.processes",
  diff: "app.detail.tab.diff",
  inference: "app.detail.tab.inference",
  preview: "app.detail.tab.preview",
};

const RAIL_ROWS: SubagentRow[] = [
  {
    taskId: "task-a",
    objective: "检查登录流程",
    state: "running",
    lastStep: "正在读取 auth/session.ts",
    finished: false,
    parentTaskId: null,
    usage: { inputTokens: 9800, outputTokens: 2600, cacheReadTokens: 4900 },
    subagentRole: "explore",
    model: "claude-sonnet-4-5",
  },
  {
    taskId: "task-b",
    objective: "补充回归用例",
    state: "running",
    lastStep: "运行集成测试",
    finished: false,
    parentTaskId: null,
    usage: { inputTokens: 4200, outputTokens: 900, cacheReadTokens: 2100 },
    subagentRole: "coding",
    model: "claude-sonnet-4-5",
  },
  {
    taskId: "task-c",
    objective: "整理变更摘要",
    state: "completed",
    lastStep: null,
    finished: true,
    parentTaskId: null,
    usage: { inputTokens: 3100, outputTokens: 700, cacheReadTokens: 1200 },
    subagentRole: null,
    model: null,
  },
];

const PROCESSES: ProcessInfo[] = [
  {
    process_id: "proc-dev",
    name: "dev server",
    pid: 41207,
    command: "npm run dev -- --port 5173",
    cwd: ROOT,
    status: { state: "running" },
    ready: false,
    on_exit: "kill",
    exit_code: null,
    elapsed_sec: 312,
    prevent_idle_sleep: false,
  },
];

const noop = () => {};
const noopAsync = async (): Promise<void> => {};

// ---------------------------------------------------------------------------
// Scene model
// ---------------------------------------------------------------------------

function buildSceneState(scene: Scene): ThreadWorkspaceState {
  const base = createInitialWorkspaceState();
  switch (scene) {
    case "launcher":
      return base;
    case "files":
      return openSingletonTab(base, "files");
    case "markdown": {
      let state = openSingletonTab(base, "files");
      state = openFileTab(state, "README.md");
      return state;
    }
    case "code": {
      let state = openSingletonTab(base, "files");
      state = openFileTab(state, "src/App.tsx");
      return state;
    }
    case "image": {
      let state = openSingletonTab(base, "files");
      state = openFileTab(state, "assets/logo.png");
      return state;
    }
    case "pdf": {
      let state = openSingletonTab(base, "files");
      state = openFileTab(state, "docs/spec.pdf");
      return state;
    }
    case "multi": {
      let state = openSingletonTab(base, "files");
      state = openSingletonTab(state, "subagents");
      state = openFileTab(state, "README.md");
      state = openFileTab(state, "src/App.tsx");
      state = openFileTab(state, "assets/logo.png");
      state = openFileTab(state, "docs/spec.pdf");
      const readme = state.tabs.find(
        (tab): tab is Extract<WorkspaceTab, { kind: "file" }> =>
          tab.kind === "file" && tab.path === "README.md",
      );
      if (readme !== undefined) state = activateTab(state, readme.id);
      return state;
    }
  }
}

function writeWidth(width: number): void {
  try {
    localStorage.setItem(PANEL_WIDTH_STORAGE_KEY, String(width));
  } catch {
    /* storage unavailable: the panel falls back to its default width */
  }
}

function afterFrames(): Promise<void> {
  return new Promise((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  });
}

function isVisible(element: HTMLElement): boolean {
  const rect = element.getBoundingClientRect();
  return rect.width > 0 && rect.height > 0;
}

function tabTitle(tab: WorkspaceTab, t: ReturnType<typeof useI18n>["t"]): string {
  return tab.kind === "file" ? tab.title : t(TAB_LABELS[tab.kind]);
}

interface FixtureState {
  scene: Scene;
  width: number;
  panelKey: number;
}

function initialWidth(): number {
  return loadPanelWidth();
}

// ---------------------------------------------------------------------------
// Fixture component
// ---------------------------------------------------------------------------

function Fixture() {
  const { t } = useI18n();
  const [fixture, setFixture] = useState<FixtureState>(() => ({
    scene: "launcher",
    width: initialWidth(),
    panelKey: 0,
  }));
  const [tabState, setTabState] = useState<ThreadWorkspaceState>(() =>
    buildSceneState("launcher"),
  );

  const fixtureRef = useRef(fixture);
  fixtureRef.current = fixture;
  const tabStateRef = useRef(tabState);
  tabStateRef.current = tabState;

  const apply = (transition: (current: ThreadWorkspaceState) => ThreadWorkspaceState) => {
    flushSync(() => setTabState((current) => transition(current)));
  };

  const workspaceTabs: UseWorkspaceTabsResult = {
    tabs: tabState.tabs,
    activeTab:
      tabState.tabs.find((tab) => tab.id === tabState.activeTabId) ?? tabState.tabs[0],
    openNewTab: () => apply(openNewTab),
    openSingletonTab: (kind) => apply((current) => openSingletonTab(current, kind)),
    openFileTab: (path) => apply((current) => openFileTab(current, path)),
    activateTab: (tabId) => apply((current) => activateTab(current, tabId)),
    closeTab: (tabId) => apply((current) => closeTab(current, tabId)),
    setFileTabDirty: (tabId, dirty) =>
      apply((current) => setFileTabDirty(current, tabId, dirty)),
    removeSingletonTab: (kind) => apply((current) => removeSingletonTab(current, kind)),
    removeSingletonTabEverywhere: (kind) =>
      apply((current) => {
        const map = new Map([["thread-1", current]]);
        const next = removeSingletonTabEverywhere(map, kind).get("thread-1");
        return next ?? current;
      }),
  };

  useEffect(() => {
    const findFileTab = (pathOrTitle: string) =>
      tabStateRef.current.tabs.find(
        (tab): tab is Extract<WorkspaceTab, { kind: "file" }> =>
          tab.kind === "file" && (tab.path === pathOrTitle || tab.title === pathOrTitle),
      );

    const markDirty = (pathOrTitle: string, dirty: boolean): boolean => {
      const target = findFileTab(pathOrTitle);
      if (target === undefined) return false;
      apply((current) => setFileTabDirty(current, target.id, dirty));
      return true;
    };

    /**
     * The `multi` scene marks the active README.md tab dirty. README is the active
     * tab and sits right of `files` + `subagents`, so the dot is visible in the
     * 420px screenshot instead of being scrolled out with `src/App.tsx` (which is
     * off-screen at 420px — the strip scrolls).
     */
    const applySceneDirty = () => {
      if (fixtureRef.current.scene === "multi") markDirty("README.md", true);
    };

    const clickVisibleButton = (matches: (button: HTMLButtonElement) => boolean): boolean => {
      const buttons = [...document.querySelectorAll<HTMLButtonElement>("button")];
      const target = buttons.find((button) => isVisible(button) && matches(button));
      if (target === undefined) return false;
      target.click();
      return true;
    };

    Object.assign(window, {
      workspaceProbe: {
        async set(opts: { scene?: Scene; theme?: Theme; width?: number }): Promise<void> {
          const theme = opts.theme;
          if (theme !== undefined) flushSync(() => applyTheme(theme));
          const current = fixtureRef.current;
          const widthChanged = opts.width !== undefined && opts.width !== current.width;
          const sceneChanged = opts.scene !== undefined && opts.scene !== current.scene;
          if (widthChanged && opts.width !== undefined) writeWidth(opts.width);
          if (opts.scene !== undefined || widthChanged) {
            flushSync(() => {
              setFixture((old) => ({
                scene: opts.scene ?? old.scene,
                width: opts.width ?? old.width,
                // Width is read at mount and scene changes remount file panes, so
                // both bump the key (the other fixtures do the same).
                panelKey: widthChanged || sceneChanged ? old.panelKey + 1 : old.panelKey,
              }));
              if (opts.scene !== undefined) setTabState(buildSceneState(opts.scene));
            });
          }
          await afterFrames();
          if (opts.scene !== undefined || widthChanged) {
            applySceneDirty();
            await afterFrames();
          }
        },
        theme(theme: Theme): void {
          flushSync(() => applyTheme(theme));
        },
        clickText(text: string): boolean {
          return clickVisibleButton((button) => (button.textContent ?? "").trim() === text);
        },
        clickAria(label: string): boolean {
          return clickVisibleButton((button) => button.getAttribute("aria-label") === label);
        },
        clickCard(kind: SingletonTabKind): boolean {
          return clickVisibleButton(
            (button) => button.getAttribute("data-workspace-card") === kind,
          );
        },
        markDirty,
        state() {
          const current = tabStateRef.current;
          const panel = document.querySelector<HTMLElement>('aside[aria-label="会话详情"]');
          return {
            scene: fixtureRef.current.scene,
            tabs: current.tabs.map((tab) => ({
              id: tab.id,
              kind: tab.kind,
              title: tabTitle(tab, t),
              path: tab.kind === "file" ? tab.path : null,
              dirty: tab.kind === "file" ? Boolean(tab.dirty) : false,
            })),
            activeTabId: current.activeTabId,
            panelWidth: panel === null ? 0 : Math.round(panel.getBoundingClientRect().width),
          };
        },
        tabBar() {
          const panel = document.querySelector<HTMLElement>('aside[aria-label="会话详情"]');
          const tablist = panel?.querySelector<HTMLElement>('[role="tablist"]') ?? null;
          if (panel === null || tablist === null) return null;
          const tabs = [...tablist.querySelectorAll<HTMLElement>('[role="tab"]')].map((tab) => {
            const rect = tab.getBoundingClientRect();
            const style = getComputedStyle(tab);
            return {
              text: (tab.textContent ?? "").trim(),
              height: Math.round(rect.height),
              whiteSpace: style.whiteSpace,
              scrollWidth: tab.scrollWidth,
              clientWidth: tab.clientWidth,
            };
          });
          const doc = document.documentElement;
          return {
            tabs,
            scrollerOverflow: tablist.scrollWidth - tablist.clientWidth,
            documentOverflow: doc.scrollWidth - doc.clientWidth,
          };
        },
      },
    });
  }, []);

  const railRows = RAIL_ROWS;
  const activeCount = activeSubagentCount(railRows);

  return (
    <div className="app-shell flex h-screen flex-col bg-surface text-fg">
      <div className="flex min-h-0 flex-1 flex-row">
        {/* Placeholder for the conversation column: screenshots show the right
            sidebar next to real content instead of floating on an empty page. */}
        <main className="relative flex min-w-0 flex-1 flex-col bg-surface">
          <div className="flex min-h-0 flex-1 items-center justify-center">
            <p className="text-xs text-fg-subtle">会话区（fixture 占位）</p>
          </div>
        </main>
        <ThreadDetailPanel
          key={`${fixture.scene}-${fixture.width}-${fixture.panelKey}`}
          workspaceTabs={workspaceTabs}
          threadId="t-1"
          workspaceRoot={ROOT}
          call={fixtureCall}
          onClose={noop}
          railRows={railRows}
          activeCount={activeCount}
          selectedTaskId={null}
          onOpenTask={noop}
          traceProps={null}
          diffProps={{
            diff: null,
            loading: false,
            error: null,
            activeCommit: null,
            onRefresh: noop,
            onOpenCommit: noop,
            onCloseCommit: noop,
            note: null,
          }}
          processProps={{
            processes: PROCESSES,
            selectedProcessId: null,
            onOpenProcess: noop,
            onCloseProcess: noop,
            output: null,
            onKill: noopAsync,
          }}
          isMobile={false}
        />
      </div>
    </div>
  );
}

// Start in the dark theme (matches the html attribute in workspace.html).
applyTheme("dark");

createRoot(document.getElementById("root")!).render(<Fixture />);
